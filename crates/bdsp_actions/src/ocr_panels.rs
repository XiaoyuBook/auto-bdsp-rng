//! BDSP 训练家笔记、能力页、对话及 Display TID 识别。

use std::{cell::Cell, fmt, sync::Arc};

use bdsp_rng::species::{CHARACTERISTICS, NATURES};
use controller_port::{ControllerLease, HatDir, SwitchReport};
use video_hub::{FrameKey, RawFrame, RectPx, VideoError};
use vision_ops::{
    image_label::normalized_levenshtein,
    ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath},
    pixel::{GrayImage, HsvRange, PixelError, Rect, RgbaImage},
};

use crate::timing::{ActionContext, ActionError, FrameCursor, frame_image};

/// 识别框中要保留的文字颜色。红、蓝文字阈值基于 OpenCV HSV（色相 `0..=179`）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TextInk {
    #[default]
    Any,
    Red,
    Blue,
}

/// 单行文字识别框，位置与大小均为原始采集画面的像素。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextRegion {
    pub region: RectPx,
    pub ink: TextInk,
}

/// 笔记页区域。配置独立单行框时优先读该框，缺项或无法读出时可由 `panel` 补齐。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NotesRegions {
    /// 笔记正文范围，需包含性格、相遇叙述、个性、口味行，避开页签、标题和图标。
    pub panel: Option<RectPx>,
    pub nature: Option<TextRegion>,
    pub characteristic: Option<TextRegion>,
}

/// 双页面板的校准配置。所有区域采用原始采集画面的像素坐标。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SummaryRegions {
    pub notes: NotesRegions,
    /// 六项能力框，固定顺序为 HP、攻击、防御、特攻、特防、速度。
    pub stats: [RectPx; 6],
    /// 能力页上的可选字段。图标若无法由 OCR 明确读出，结果为 `None`。
    pub ability: Option<TextRegion>,
    pub gender: Option<TextRegion>,
    pub shiny_mark: Option<TextRegion>,
}

/// 帧回调本次应采集的页面。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryPage {
    Notes,
    Stats,
}

/// 由文字或明确的性别符号得到的性别。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelGender {
    Male,
    Female,
    Genderless,
}

/// 图标读取结果。星标只能确认异色标记，无法区分捕捉时的闪光动画。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShinyMark {
    Present,
    Absent,
}

/// 双页读取结果。性格与个性使用 `bdsp_rng::species` 词表下标。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PokemonSummary {
    /// HP 取最大值，顺序为 HP、攻击、防御、特攻、特防、速度。
    pub stats: [u16; 6],
    pub nature: Option<u8>,
    pub characteristic: Option<u8>,
    pub ability: Option<String>,
    pub gender: Option<PanelGender>,
    /// 未配置、空白或低置信度为 `None`。`Absent` 需要明确的普通标记文字。
    pub shiny_mark: Option<ShinyMark>,
    /// 用于复核的笔记页及最终读出六项能力值的原始帧键。
    pub notes_frame: FrameKey,
    pub stats_frame: FrameKey,
}

/// 只有完整的六位读数才能得到吻合或明确不符。`observed` 保留前导零。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TidOcrStatus {
    Verified { observed: String },
    Mismatch { observed: String },
    Unreadable,
}

/// 动作中断原因。OCR 模型错误与读不清分别报告，避免误续跑。
#[derive(Clone, Debug, PartialEq)]
pub enum PanelOcrError {
    Cancelled,
    InvalidTid,
    InvalidRegion(RectPx),
    Video(VideoError),
    Image(PixelError),
    Ocr(OcrError),
    /// 翻页或等待新帧超出时间预算。
    TimedOut,
    /// 回调返回旧帧或重复帧。
    StaleFrame,
    /// 两次截图之间切换了视频代数、源或分辨率。
    VideoChanged,
    /// 控制器无法完成翻页。调用方可保留驱动错误的说明。
    Navigation(String),
    /// 三张独立能力页帧仍未读出完整且合理的六项数值。
    StatsUnreadable,
}

impl fmt::Display for PanelOcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("面板识别已取消"),
            Self::InvalidTid => f.write_str("目标 Display TID 必须在 0..=999999 内"),
            Self::InvalidRegion(region) => write!(f, "识别区域无效：{region:?}"),
            Self::Video(error) => write!(f, "读取识别画面失败：{error}"),
            Self::Image(error) => write!(f, "裁剪识别画面失败：{error}"),
            Self::Ocr(error) => write!(f, "OCR 失败：{error}"),
            Self::TimedOut => f.write_str("等待面板画面超时"),
            Self::StaleFrame => f.write_str("未取得较新的识别画面"),
            Self::VideoChanged => f.write_str("面板识别期间视频源已改变"),
            Self::Navigation(error) => write!(f, "切换到能力页失败：{error}"),
            Self::StatsUnreadable => f.write_str("连续三次未识别到完整的六项能力值"),
        }
    }
}

impl std::error::Error for PanelOcrError {}

impl From<VideoError> for PanelOcrError {
    fn from(error: VideoError) -> Self {
        Self::Video(error)
    }
}

impl From<PixelError> for PanelOcrError {
    fn from(error: PixelError) -> Self {
        Self::Image(error)
    }
}

impl From<ActionError> for PanelOcrError {
    fn from(error: ActionError) -> Self {
        match error {
            ActionError::Cancelled => Self::Cancelled,
            ActionError::TimedOut => Self::TimedOut,
            ActionError::Video(error) => Self::Video(error),
            ActionError::Pixel(error) => Self::Image(error),
            ActionError::Controller(error) => Self::Navigation(error.to_string()),
        }
    }
}

/// 双页识别的控制器和取帧时序，所有字段单位都是毫秒。
#[derive(Debug, Clone, Copy)]
pub struct SummaryNavigationTiming {
    pub right_hold_ms: u64,
    pub settle_ms: u64,
    pub frame_timeout_ms: u64,
}

/// 同步 OCR 动作。可由生产 ONNX 引擎或离线 Mock 提供识别结果。
/// 取消检查在截图、翻页和每次 OCR 前后执行。等待新帧及控制器写入由注入的回调负责响应取消。
pub struct PanelOcr<'a> {
    engine: &'a dyn OcrEngine,
    min_confidence: f64,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> PanelOcr<'a> {
    /// 置信度下限包含端点，必须在 `0..=1` 内。无效选项在执行任何外部操作前返回。
    pub fn new(
        engine: &'a dyn OcrEngine,
        min_confidence: f64,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Result<Self, PanelOcrError> {
        if !(0.0..=1.0).contains(&min_confidence) {
            return Err(PanelOcrError::Ocr(OcrError::InvalidOptions));
        }
        Ok(Self {
            engine,
            min_confidence,
            cancelled,
        })
    }

    /// 从训练家笔记起步，读取笔记后调用一次 `turn_right`，再读取能力页。
    /// 回调在 `after` 为 `Some` 时要等待同一视频代内序号更大的帧。`turn_right` 返回前应
    /// 完成一次 RIGHT 并等待翻页稳定，首张能力页帧应在稳定后采集。重试只重拍能力页。
    /// 六项能力框按原始尺寸、每边扩大约 12%（至少 4 px）、每边扩大约 24%（至少 8 px）尝试。
    /// 对任意一张帧，若能力值缺失或疑似掉位，该张的六项一起丢弃。
    pub fn read_pokemon_summary(
        &self,
        regions: &SummaryRegions,
        mut capture: impl FnMut(SummaryPage, Option<&RawFrame>) -> Result<Arc<RawFrame>, PanelOcrError>,
        turn_right: impl FnOnce() -> Result<(), PanelOcrError>,
    ) -> Result<PokemonSummary, PanelOcrError> {
        let notes_frame = self.capture(&mut capture, SummaryPage::Notes, None)?;
        let (notes_width, notes_height) = (notes_frame.width, notes_frame.height);
        // 先验证能力页配置。两页使用同一分辨率，无效校准无需移动游戏界面。
        for region in regions.stats.into_iter().chain(
            [regions.ability, regions.gender, regions.shiny_mark]
                .into_iter()
                .flatten()
                .map(|region| region.region),
        ) {
            if clipped(region, notes_width, notes_height).is_none() {
                return Err(PanelOcrError::InvalidRegion(region));
            }
        }
        let (nature, characteristic) = self.read_notes(&notes_frame, regions.notes)?;
        self.check_cancel()?;
        let turned = turn_right();
        self.check_cancel()?;
        turned?;

        let notes_key = notes_frame.key();
        let mut last = notes_frame;
        for level in 0..=2 {
            let frame = self.capture(&mut capture, SummaryPage::Stats, Some(&last))?;
            if let Some(stats) = self.read_stats(&frame, regions.stats, level)? {
                let ability = self
                    .read_optional(&frame, regions.ability)?
                    .and_then(|text| parse_ability(&text));
                let gender = self
                    .read_optional(&frame, regions.gender)?
                    .and_then(|text| parse_gender(&text));
                let shiny_mark = self
                    .read_optional(&frame, regions.shiny_mark)?
                    .and_then(|text| parse_shiny_mark(&text));
                self.check_cancel()?;
                return Ok(PokemonSummary {
                    stats,
                    nature,
                    characteristic,
                    ability,
                    gender,
                    shiny_mark,
                    notes_frame: notes_key,
                    stats_frame: frame.key(),
                });
            }
            last = frame;
        }
        Err(PanelOcrError::StatsUnreadable)
    }

    /// 从当前训练家笔记页读取并用已归中的独占租约翻页一次。
    /// 方向帽松开并经过稳定期后才采集能力页帧。每次重拍继续等待同一代的独立帧。
    pub fn read_pokemon_summary_with_lease(
        &self,
        regions: &SummaryRegions,
        ctx: ActionContext<'_>,
        cursor: &mut FrameCursor<'_>,
        lease: &ControllerLease,
        timing: SummaryNavigationTiming,
    ) -> Result<PokemonSummary, PanelOcrError> {
        let stats_ready_ms = Cell::new(0_u64);
        self.read_pokemon_summary(
            regions,
            |page, _after| {
                let now = ctx.now_ms();
                let earliest = match page {
                    SummaryPage::Notes => 0,
                    SummaryPage::Stats => stats_ready_ms.get(),
                };
                Ok(cursor.next(ctx, earliest, now.saturating_add(timing.frame_timeout_ms))?)
            },
            || {
                let right = SwitchReport {
                    hat: HatDir::Right,
                    ..SwitchReport::NEUTRAL
                };
                ctx.tap_report(lease, right, timing.right_hold_ms)?;
                let ready = ctx.now_ms().saturating_add(timing.settle_ms);
                ctx.wait_until(ready)?;
                stats_ready_ms.set(ready);
                Ok(())
            },
        )
    }

    /// 读取已定位的单行 Display TID 框。目标为 `0..=999999` 内的整数。
    /// 识别仅接受六位 ASCII 或全角数字。短读、空白和低置信度返回 `Unreadable`。
    pub fn read_tid(
        &self,
        frame: &RawFrame,
        region: RectPx,
        expected: u32,
    ) -> Result<TidOcrStatus, PanelOcrError> {
        self.check_cancel()?;
        if expected > 999_999 {
            return Err(PanelOcrError::InvalidTid);
        }
        let image = crop(frame, region)?;
        let text = self.recognize(
            &image,
            OcrPath::RecOnly,
            OcrConstraint::DigitsOnly {
                min_len: 6,
                max_len: 6,
            },
        )?;
        Ok(match text {
            Some(observed) if observed == format!("{expected:06}") => {
                TidOcrStatus::Verified { observed }
            }
            Some(observed) => TidOcrStatus::Mismatch { observed },
            None => TidOcrStatus::Unreadable,
        })
    }

    /// 在已定位的对话框里检测并读取多行原文。无法读出时返回 `Ok(None)`。
    pub fn read_dialog_text(
        &self,
        frame: &RawFrame,
        region: RectPx,
    ) -> Result<Option<String>, PanelOcrError> {
        self.check_cancel()?;
        self.recognize(
            &crop(frame, region)?,
            OcrPath::DetRec,
            OcrConstraint::FreeText,
        )
    }

    fn check_cancel(&self) -> Result<(), PanelOcrError> {
        if (self.cancelled)() {
            Err(PanelOcrError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn capture(
        &self,
        capture: &mut impl FnMut(SummaryPage, Option<&RawFrame>) -> Result<Arc<RawFrame>, PanelOcrError>,
        page: SummaryPage,
        after: Option<&RawFrame>,
    ) -> Result<Arc<RawFrame>, PanelOcrError> {
        self.check_cancel()?;
        let acquired = capture(page, after);
        self.check_cancel()?;
        let frame = acquired?;
        if let Some(last) = after {
            if frame.video_generation != last.video_generation
                || frame.source_id != last.source_id
                || (frame.width, frame.height) != (last.width, last.height)
            {
                return Err(PanelOcrError::VideoChanged);
            }
            if frame.frame_seq <= last.frame_seq || frame.key() == last.key() {
                return Err(PanelOcrError::StaleFrame);
            }
        }
        frame.validate_layout()?;
        Ok(frame)
    }

    fn recognize(
        &self,
        image: &RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
    ) -> Result<Option<String>, PanelOcrError> {
        self.check_cancel()?;
        let reading = self
            .engine
            .recognize(image, path, constraint, self.min_confidence);
        // 推理是同步操作。期间收到的停止优先于成功读数或模型故障。
        self.check_cancel()?;
        match reading {
            Ok(reading) => Ok(Some(reading.text)),
            Err(OcrError::Unreadable) => Ok(None),
            Err(error) => Err(PanelOcrError::Ocr(error)),
        }
    }

    fn read_optional(
        &self,
        frame: &RawFrame,
        region: Option<TextRegion>,
    ) -> Result<Option<String>, PanelOcrError> {
        let Some(TextRegion { region, ink }) = region else {
            return Ok(None);
        };
        self.check_cancel()?;
        let image = crop(frame, region)?;
        let image = if let Some(mask) = ink_mask(&image, ink)? {
            if !mask.bytes().contains(&255) {
                return Ok(None);
            }
            dark_ink(&mask, 0, mask.height())?
        } else {
            image
        };
        self.recognize(&image, OcrPath::RecOnly, OcrConstraint::FreeText)
    }

    fn read_notes(
        &self,
        frame: &RawFrame,
        regions: NotesRegions,
    ) -> Result<(Option<u8>, Option<u8>), PanelOcrError> {
        let nature = self
            .read_optional(frame, regions.nature)?
            .and_then(|text| parse_nature(&text));
        let characteristic = self
            .read_optional(frame, regions.characteristic)?
            .and_then(|text| dictionary_index(&normalize(&text), &CHARACTERISTICS));
        if let Some(panel) = regions.panel
            && (nature.is_none() || characteristic.is_none())
        {
            return self.read_notes_panel(frame, panel, nature, characteristic);
        }
        Ok((nature, characteristic))
    }

    fn read_notes_panel(
        &self,
        frame: &RawFrame,
        panel: RectPx,
        mut nature: Option<u8>,
        mut characteristic: Option<u8>,
    ) -> Result<(Option<u8>, Option<u8>), PanelOcrError> {
        self.check_cancel()?;
        let panel =
            clipped(panel, frame.width, frame.height).ok_or(PanelOcrError::InvalidRegion(panel))?;
        let image = crop(frame, panel)?;
        let red = ink_mask(&image, TextInk::Red)?.expect("红字使用 HSV 掩码");
        let bands = ink_bands(&red);
        if let Some(&(top, bottom)) = bands.first() {
            if nature.is_none() {
                let nature_image = dark_ink(
                    &red,
                    top.saturating_sub(2),
                    bottom.saturating_add(2).min(panel.h),
                )?;
                nature = self
                    .recognize(&nature_image, OcrPath::RecOnly, OcrConstraint::FreeText)?
                    .and_then(|text| parse_nature(&text));
            }
            if let [_, .., (last_top, _)] = bands.as_slice()
                && characteristic.is_none()
            {
                // 阅读顺序 OCR 只接收末行红字之上的区域，末条识别行就是邻接的个性候选。
                let above = crop(
                    frame,
                    RectPx {
                        h: *last_top,
                        ..panel
                    },
                )?;
                characteristic = self
                    .recognize(&above, OcrPath::DetRec, OcrConstraint::FreeText)?
                    .and_then(|text| {
                        text.lines()
                            .rfind(|line| !line.trim().is_empty())
                            .and_then(|line| dictionary_index(&normalize(line), &CHARACTERISTICS))
                    });
            }
        } else if let Some(text) =
            self.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText)?
        {
            let lines: Vec<_> = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            nature = nature.or_else(|| lines.first().and_then(|line| parse_nature(line)));
            if lines.len() > 2 {
                characteristic = characteristic.or_else(|| {
                    dictionary_index(&normalize(lines[lines.len() - 2]), &CHARACTERISTICS)
                });
            }
        }
        Ok((nature, characteristic))
    }

    fn read_stats(
        &self,
        frame: &RawFrame,
        regions: [RectPx; 6],
        level: u32,
    ) -> Result<Option<[u16; 6]>, PanelOcrError> {
        let mut values = [0; 6];
        for (index, region) in regions.into_iter().enumerate() {
            self.check_cancel()?;
            let anchor = clipped(region, frame.width, frame.height)
                .ok_or(PanelOcrError::InvalidRegion(region))?;
            let expanded = expand(anchor, frame.width, frame.height, level);
            let image = crop(frame, expanded)?;
            let Some(value) = self
                .recognize(&image, OcrPath::RecOnly, OcrConstraint::FreeText)?
                .and_then(|text| parse_stat(&text, index))
            else {
                return Ok(None);
            };
            values[index] = value;
        }
        // 低等级页面可能确实有个位数。与旧版一致，仅在整页最大值至少为 50 时判疑似掉位。
        let digit_drop =
            values.iter().any(|&value| value >= 50) && values.iter().any(|&value| value < 10);
        Ok((!digit_drop).then_some(values))
    }
}

fn clipped(region: RectPx, width: u32, height: u32) -> Option<RectPx> {
    let w = region.w.min(width.saturating_sub(region.x));
    let h = region.h.min(height.saturating_sub(region.y));
    (w != 0 && h != 0).then_some(RectPx { w, h, ..region })
}

fn expand(region: RectPx, width: u32, height: u32, level: u32) -> RectPx {
    let pad =
        |size| ((u64::from(size) * u64::from(level) * 12).div_ceil(100) as u32).max(4 * level);
    let (dx, dy) = (pad(region.w), pad(region.h));
    let (x, y) = (region.x.saturating_sub(dx), region.y.saturating_sub(dy));
    let right = (region.x + region.w).saturating_add(dx).min(width);
    let bottom = (region.y + region.h).saturating_add(dy).min(height);
    RectPx {
        x,
        y,
        w: right - x,
        h: bottom - y,
    }
}

fn crop(frame: &RawFrame, region: RectPx) -> Result<RgbaImage, PanelOcrError> {
    let rect =
        clipped(region, frame.width, frame.height).ok_or(PanelOcrError::InvalidRegion(region))?;
    Ok(frame_image(frame)?.crop_rgba(Rect {
        x: rect.x,
        y: rect.y,
        width: rect.w,
        height: rect.h,
    })?)
}

fn ink_mask(image: &RgbaImage, ink: TextInk) -> Result<Option<GrayImage>, PixelError> {
    let (low, high) = match ink {
        TextInk::Any => return Ok(None),
        TextInk::Red => ([170, 70, 50], [10, 255, 255]),
        TextInk::Blue => ([95, 70, 50], [135, 255, 255]),
    };
    image.to_hsv().mask(HsvRange { low, high }).map(Some)
}

fn dark_ink(mask: &GrayImage, top: u32, bottom: u32) -> Result<RgbaImage, PixelError> {
    let stride = mask.width() as usize;
    let bytes = mask.bytes()[top as usize * stride..bottom as usize * stride]
        .iter()
        .flat_map(|&pixel| {
            let shade = 255 - pixel;
            [shade, shade, shade, 255]
        })
        .collect();
    RgbaImage::new(mask.width(), bottom - top, bytes)
}

fn ink_bands(mask: &GrayImage) -> Vec<(u32, u32)> {
    // OCR 接口目前只返回按阅读顺序合并的文字。先在笔记正文内通过红字像素定位行。
    // 保留至少两扫描行的文字带，并跨过笔画内部至多两行的空隙。
    let mut bands: Vec<(u32, u32)> = Vec::new();
    for (y, row) in mask.bytes().chunks_exact(mask.width() as usize).enumerate() {
        if row.iter().filter(|&&pixel| pixel != 0).take(5).count() < 5 {
            continue;
        }
        let y = y as u32;
        if let Some((_, bottom)) = bands.last_mut()
            && y <= bottom.saturating_add(2)
        {
            *bottom = y + 1;
        } else {
            bands.push((y, y + 1));
        }
    }
    bands.retain(|&(top, bottom)| bottom - top >= 2);
    bands
}

fn parse_stat(text: &str, index: usize) -> Option<u16> {
    const LABELS: [&str; 6] = ["HP", "攻击", "防御", "特攻", "特防", "速度"];
    let text: String = text.chars().map(simplified).collect();
    let text = text.trim().to_ascii_uppercase();
    let value = text
        .strip_prefix(LABELS[index])
        .unwrap_or(&text)
        .trim_start();
    let value = value
        .strip_prefix([':', '：'])
        .unwrap_or(value)
        .trim_start();
    if index == 0
        && let Some((current, max)) = value.split_once('/')
    {
        let current = stat_integer(current)?;
        let max = stat_integer(max)?;
        return (max > 0 && current <= max).then_some(max);
    }
    stat_integer(value).filter(|&value| value > 0)
}

fn stat_integer(text: &str) -> Option<u16> {
    // 扩框可能纳入邻近文字。保留数字间的分隔，避免把 `6 7` 悄悄合成 `67`。
    let value = text.trim();
    if (1..=3).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse().ok()
    } else {
        None
    }
}

fn parse_nature(text: &str) -> Option<u8> {
    let value = normalize(text).replace("的性格", "").replace("性格", "");
    dictionary_index(&value, &NATURES)
}

fn dictionary_index(value: &str, dictionary: &[&str]) -> Option<u8> {
    if let Some(index) = dictionary.iter().position(|&word| word == value) {
        return Some(index as u8);
    }
    if value.chars().count() < 2 {
        return None;
    }
    let mut contained = dictionary
        .iter()
        .enumerate()
        .filter(|(_, word)| value.contains(**word) || word.contains(value));
    if let Some((index, _)) = contained.next() {
        return contained.next().is_none().then_some(index as u8);
    }
    let mut best = None;
    let mut score = 0.0;
    for (index, word) in dictionary.iter().enumerate() {
        let similarity = normalized_levenshtein(value, word);
        if similarity > score {
            score = similarity;
            best = Some(index as u8);
        } else if similarity == score {
            best = None;
        }
    }
    (score >= 0.6).then_some(best).flatten()
}

fn parse_ability(text: &str) -> Option<String> {
    let name = normalize(text);
    let name = name.strip_prefix("特性").unwrap_or(&name);
    (!name.is_empty() && name.chars().all(char::is_alphabetic)).then(|| name.to_owned())
}

fn parse_gender(text: &str) -> Option<PanelGender> {
    let value = normalize(text);
    match value.strip_prefix("性别").unwrap_or(&value) {
        "♂" | "雄" | "雄性" | "公" => Some(PanelGender::Male),
        "♀" | "雌" | "雌性" | "母" => Some(PanelGender::Female),
        "无性别" | "无性" | "无" => Some(PanelGender::Genderless),
        _ => None,
    }
}

fn parse_shiny_mark(text: &str) -> Option<ShinyMark> {
    match normalize(text).as_str() {
        "★" | "☆" | "✦" | "✧" | "闪光" | "异色" => Some(ShinyMark::Present),
        "普通" | "未闪" | "非异色" | "非闪光" => Some(ShinyMark::Absent),
        _ => None,
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .map(simplified)
        .filter(|&ch| ch.is_alphanumeric() || "♂♀★☆✦✧".contains(ch))
        .collect()
}

fn simplified(ch: char) -> char {
    match ch {
        '０'..='９' => (b'0' + (ch as u32 - '０' as u32) as u8) as char,
        '／' => '/',
        '奮' => '奋',
        '執' => '执',
        '頑' => '顽',
        '膽' => '胆',
        '閒' | '閑' => '闲',
        '氣' => '气',
        '樂' => '乐',
        '認' => '认',
        '內' => '内',
        '斂' => '敛',
        '靜' => '静',
        '馬' => '马',
        '溫' => '温',
        '順' => '顺',
        '歡' => '欢',
        '東' => '东',
        '經' => '经',
        '覺' => '觉',
        '亂' => '乱',
        '為' => '为',
        '鬧' => '闹',
        '點' => '点',
        '剛' => '刚',
        '體' => '体',
        '強' => '强',
        '壯' => '壮',
        '勞' => '劳',
        '於' => '于',
        '惡' => '恶',
        '劇' => '剧',
        '萬' => '万',
        '無' => '无',
        '絲' => '丝',
        '勢' => '势',
        '愛' => '爱',
        '虛' => '虚',
        '榮' => '荣',
        '爭' => '争',
        '勝' => '胜',
        '輸' => '输',
        '誰' => '谁',
        '對' => '对',
        '聲' => '声',
        '擊' => '击',
        '禦' => '御',
        '別' => '别',
        '閃' => '闪',
        '異' => '异',
        _ => ch,
    }
}
