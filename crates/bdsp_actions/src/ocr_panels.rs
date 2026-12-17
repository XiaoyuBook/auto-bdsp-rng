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

/// 笔记页区域。配置独立单行框时优先读该框，仍缺项时依次读取正文框和全图。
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

/// 动作中断原因。OCR 模型错误与读不清分别报告，避免误续跑。
#[derive(Clone, Debug, PartialEq)]
pub enum PanelOcrError {
    Cancelled,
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

impl SummaryNavigationTiming {
    /// SPEC-27 稳定时序。`frame_timeout_ms` 是每张帧在稳定期结束后的等待预算（毫秒）。
    pub const fn spec27(frame_timeout_ms: u64) -> Self {
        Self {
            right_hold_ms: 200,
            settle_ms: 2000,
            frame_timeout_ms,
        }
    }

    /// 反查脚本结束至截取训练家笔记的稳定期（毫秒）。
    pub const NOTES_SETTLE_MS: u64 = 1000;
    /// 能力值或反查未命中时隔多久再重拍（毫秒）。
    pub const RETRY_INTERVAL_MS: u64 = 500;
}

/// 同步 OCR 动作。可由生产 ONNX 引擎或离线 Mock 提供识别结果。
/// 取消检查在截图、翻页和每次 OCR 前后执行。等待新帧及控制器写入由注入的回调负责响应取消。
pub struct PanelOcr<'a> {
    engine: &'a dyn OcrEngine,
    min_confidence: f64,
    cancelled: &'a dyn Fn() -> bool,
}

#[derive(Default)]
pub struct OcrMissCache {
    last: Option<MissKey>,
}

struct MissKey {
    generation: u64,
    source_id: String,
    stage: String,
    region: RectPx,
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}

impl OcrMissCache {
    /// 只缓存当前阶段上一次 `Unreadable` 的裁剪结果。命中、错误、代数或来源变化都会清空。
    pub fn should_skip(
        &self,
        generation: u64,
        source_id: &str,
        stage: &str,
        region: RectPx,
        image: &RgbaImage,
    ) -> bool {
        self.last.as_ref().is_some_and(|last| {
            last.generation == generation
                && last.source_id == source_id
                && last.stage == stage
                && last.region == region
                && last.width == image.width()
                && last.height == image.height()
                && last.bytes == image.bytes()
        })
    }

    /// 记录一次有效的未命中。调用方必须在 `Unreadable` 语义成立时调用。
    pub fn record_miss(
        &mut self,
        generation: u64,
        source_id: &str,
        stage: &str,
        region: RectPx,
        image: &RgbaImage,
    ) {
        self.last = Some(MissKey {
            generation,
            source_id: source_id.to_owned(),
            stage: stage.to_owned(),
            region,
            width: image.width(),
            height: image.height(),
            bytes: image.bytes().to_owned(),
        });
    }

    /// 命中或错误后清除缓存，避免跨阶段复用旧的未命中。
    pub fn clear(&mut self) {
        self.last = None;
    }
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
        capture: impl FnMut(SummaryPage, Option<&RawFrame>) -> Result<Arc<RawFrame>, PanelOcrError>,
        turn_right: impl FnOnce() -> Result<(), PanelOcrError>,
    ) -> Result<PokemonSummary, PanelOcrError> {
        self.read_pokemon_summary_checked(
            regions,
            capture,
            turn_right,
            |_| Ok(()),
            |summary| Ok(Some(summary)),
        )?
        .ok_or(PanelOcrError::StatsUnreadable)
    }

    /// 先读已稳定的笔记，再翻页一次。翻页回调应等待能力页稳定后返回。
    /// 每张可读能力页交给 `accept`，返回 `Some` 即成功，`None` 表示零候选、继续扩框。
    /// 重试前调用 `wait_retry`（毫秒），随后采集序号更大的新帧。回调错误立即终止。
    /// 全部读不清返回 `StatsUnreadable`，有可读帧但零候选返回 `Ok(None)`。
    pub fn read_pokemon_summary_checked<T>(
        &self,
        regions: &SummaryRegions,
        mut capture: impl FnMut(SummaryPage, Option<&RawFrame>) -> Result<Arc<RawFrame>, PanelOcrError>,
        turn_right: impl FnOnce() -> Result<(), PanelOcrError>,
        mut wait_retry: impl FnMut(u64) -> Result<(), PanelOcrError>,
        mut accept: impl FnMut(PokemonSummary) -> Result<Option<T>, PanelOcrError>,
    ) -> Result<Option<T>, PanelOcrError> {
        let notes_frame = self.capture(&mut capture, SummaryPage::Notes, None)?;
        let (notes_width, notes_height) = (notes_frame.width, notes_frame.height);
        // 先验证能力页配置。两页使用同一分辨率，无效校准无需移动游戏界面。
        for region in regions.stats {
            if stat_anchor(region, notes_width, notes_height).is_none() {
                return Err(PanelOcrError::InvalidRegion(region));
            }
        }
        for region in [regions.ability, regions.gender, regions.shiny_mark]
            .into_iter()
            .flatten()
            .map(|region| region.region)
        {
            if clipped(region, notes_width, notes_height).is_none() {
                return Err(PanelOcrError::InvalidRegion(region));
            }
        }
        let (nature, characteristic) = self.read_notes_partial(&notes_frame, regions.notes)?;
        self.check_cancel()?;
        let turned = turn_right();
        self.check_cancel()?;
        turned?;

        let notes_key = notes_frame.key();
        let mut last = notes_frame;
        let mut any_readable = false;
        // SPEC-27: 合理读数仍可能把 6 看成 8。让反查结果决定是否重拍，笔记与翻页只做一次。
        for level in STAT_EXPANSION_LEVELS {
            if level > 0 {
                self.check_cancel()?;
                let waited = wait_retry(SummaryNavigationTiming::RETRY_INTERVAL_MS);
                self.check_cancel()?;
                waited?;
            }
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
                any_readable = true;
                let accepted = accept(PokemonSummary {
                    stats,
                    nature,
                    characteristic,
                    ability,
                    gender,
                    shiny_mark,
                    notes_frame: notes_key,
                    stats_frame: frame.key(),
                });
                // SPEC-27: 反查期间收到停止时，不发布候选，也不再等待或重拍。
                self.check_cancel()?;
                if let Some(value) = accepted? {
                    return Ok(Some(value));
                }
            }
            last = frame;
        }
        if any_readable {
            Ok(None)
        } else {
            Err(PanelOcrError::StatsUnreadable)
        }
    }

    /// 从已经稳定的训练家笔记页开始，用已归中的独占租约翻页一次。
    /// 按键松开后等待 `timing.settle_ms` 毫秒，读不清时等 500 毫秒再重拍。
    pub fn read_pokemon_summary_with_lease(
        &self,
        regions: &SummaryRegions,
        ctx: ActionContext<'_>,
        cursor: &mut FrameCursor<'_>,
        lease: &ControllerLease,
        timing: SummaryNavigationTiming,
    ) -> Result<PokemonSummary, PanelOcrError> {
        self.read_summary_using_lease(regions, (ctx, cursor, lease), timing, None, |summary| {
            Ok(Some(summary))
        })?
        .ok_or(PanelOcrError::StatsUnreadable)
    }

    /// 反查脚本结束后调用。等待笔记稳定、用已归中的独占租约翻页，再按档取新帧并反查。
    /// 生产调用使用 `SummaryNavigationTiming::spec27`。返回值与 `read_pokemon_summary_checked` 相同。
    pub fn read_pokemon_summary_checked_with_lease<T>(
        &self,
        regions: &SummaryRegions,
        ctx: ActionContext<'_>,
        cursor: &mut FrameCursor<'_>,
        lease: &ControllerLease,
        timing: SummaryNavigationTiming,
        accept: impl FnMut(PokemonSummary) -> Result<Option<T>, PanelOcrError>,
    ) -> Result<Option<T>, PanelOcrError> {
        self.check_cancel()?;
        // SPEC-27: 反查脚本结束后，笔记页动画须完全稳定；拒绝稳定前缓存的帧。
        let notes_ready = ctx
            .now_ms()
            .saturating_add(SummaryNavigationTiming::NOTES_SETTLE_MS);
        ctx.wait_until(notes_ready)?;
        self.read_summary_using_lease(
            regions,
            (ctx, cursor, lease),
            timing,
            Some(notes_ready),
            accept,
        )
    }

    fn read_summary_using_lease<T>(
        &self,
        regions: &SummaryRegions,
        (ctx, cursor, lease): (ActionContext<'_>, &mut FrameCursor<'_>, &ControllerLease),
        timing: SummaryNavigationTiming,
        notes_ready: Option<u64>,
        accept: impl FnMut(PokemonSummary) -> Result<Option<T>, PanelOcrError>,
    ) -> Result<Option<T>, PanelOcrError> {
        let not_before = Cell::new(notes_ready.unwrap_or(0));
        let settle = |ms| -> Result<(), PanelOcrError> {
            let ready = ctx.now_ms().saturating_add(ms);
            ctx.wait_until(ready)?;
            not_before.set(ready);
            Ok(())
        };
        self.read_pokemon_summary_checked(
            regions,
            |_, _| {
                let deadline = ctx.now_ms().saturating_add(timing.frame_timeout_ms);
                Ok(cursor.next(ctx, not_before.get(), deadline)?)
            },
            || {
                let right = SwitchReport {
                    hat: HatDir::Right,
                    ..SwitchReport::NEUTRAL
                };
                ctx.tap_report(lease, right, timing.right_hold_ms)?;
                // SPEC-27: 从松键开始等能力页稳定；重拍也只收等待结束后的独立帧。
                settle(timing.settle_ms)
            },
            settle,
            accept,
        )
    }

    // SPEC-24: 自动 TID 取名后交由玩家核对，面板读取仅服务判闪与能力反查。
    /// 在已定位的对话框里检测并读取多行原文。无法读出时返回 `Ok(None)`。
    pub fn read_dialog_text(
        &self,
        frame: &RawFrame,
        region: RectPx,
    ) -> Result<Option<String>, PanelOcrError> {
        self.check_cancel()?;
        self.read_dialog_text_image(crop(frame, region)?)
    }

    /// 识别调用方已裁剪的对话图像，避免阶段内去重时再次裁剪同一帧。
    pub fn read_dialog_text_image(
        &self,
        image: RgbaImage,
    ) -> Result<Option<String>, PanelOcrError> {
        self.recognize_owned(image, OcrPath::DetRec, OcrConstraint::FreeText)
    }

    /// 在一个判闪阶段内按裁剪图像去重未命中，命中或错误都会清空缓存。
    pub fn read_dialog_text_cached(
        &self,
        frame: &RawFrame,
        region: RectPx,
        stage: &str,
        cache: &mut OcrMissCache,
    ) -> Result<Option<String>, PanelOcrError> {
        // SPEC-06: 缓存命中也必须尊重入口取消，避免已停止任务返回旧的未命中结果。
        self.check_cancel()?;
        let image = crop(frame, region)?;
        if cache.should_skip(
            frame.video_generation,
            &frame.source_id,
            stage,
            region,
            &image,
        ) {
            return Ok(None);
        }
        // SPEC-06: 裁剪和去重后再次检查，耗时识别前仍须立即响应停止。
        self.check_cancel()?;
        match self.read_dialog_text_image(image.clone()) {
            Ok(Some(text)) => {
                cache.clear();
                Ok(Some(text))
            }
            Ok(None) => {
                cache.record_miss(
                    frame.video_generation,
                    &frame.source_id,
                    stage,
                    region,
                    &image,
                );
                Ok(None)
            }
            Err(error) => {
                cache.clear();
                Err(error)
            }
        }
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

    fn recognize_owned(
        &self,
        image: RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
    ) -> Result<Option<String>, PanelOcrError> {
        self.check_cancel()?;
        let reading = self
            .engine
            .recognize_owned(image, path, constraint, self.min_confidence);
        // SPEC-06：同步推理返回后再次检查取消，停止优先级高于成功读数或模型故障。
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
        self.recognize_owned(image, OcrPath::RecOnly, OcrConstraint::FreeText)
    }

    /// 在单张笔记帧中读已配置项，框使用原始画面的像素坐标。正文框代表读取性格与个性。
    /// 返回 `(性格下标, 个性下标)`，缺框或无法确认时返回 `None`；不执行翻页或等待。
    pub fn read_notes_partial(
        &self,
        frame: &RawFrame,
        regions: NotesRegions,
    ) -> Result<(Option<u8>, Option<u8>), PanelOcrError> {
        self.check_cancel()?;
        let mut nature = self
            .read_optional(frame, regions.nature)?
            .and_then(|text| parse_nature(&text));
        let mut characteristic = self
            .read_optional(frame, regions.characteristic)?
            .and_then(|text| dictionary_index(&normalize(&text), &CHARACTERISTICS));
        if let Some(panel) = regions.panel
            && (nature.is_none() || characteristic.is_none())
        {
            (nature, characteristic) =
                self.read_notes_panel(frame, panel, nature, characteristic)?;
        }
        let need_nature = nature.is_none() && (regions.nature.is_some() || regions.panel.is_some());
        let need_characteristic = characteristic.is_none()
            && (regions.characteristic.is_some() || regions.panel.is_some());
        // SPEC-27: 地点换行会把个性推离校准框，红字掩码也会漏字。仅笔记页允许从全图补缺。
        if (need_nature || need_characteristic)
            && let Some(text) = self.recognize_owned(
                crop(
                    frame,
                    RectPx {
                        x: 0,
                        y: 0,
                        w: frame.width,
                        h: frame.height,
                    },
                )?,
                OcrPath::DetRec,
                OcrConstraint::FreeText,
            )?
        {
            let lines: Vec<_> = text.lines().map(normalize).collect();
            if need_nature {
                nature = unique_note_match(&NATURES, |word| {
                    lines.iter().any(|line| {
                        let value = line
                            .strip_suffix("的性格")
                            .or_else(|| line.strip_suffix("性格"))
                            .or_else(|| line.strip_prefix("性格"))
                            .unwrap_or(line);
                        value == word
                    })
                });
            }
            if need_characteristic {
                characteristic = unique_note_match(&CHARACTERISTICS, |word| {
                    lines.iter().any(|line| line.contains(word))
                });
            }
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
        // SPEC-27: 第一行红字是性格，最后一行红字上方是个性，优先按页面真实位置读。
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
                    .recognize_owned(nature_image, OcrPath::RecOnly, OcrConstraint::FreeText)?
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
                    .recognize_owned(above, OcrPath::DetRec, OcrConstraint::FreeText)?
                    .and_then(|text| {
                        text.lines()
                            .rfind(|line| !line.trim().is_empty())
                            .and_then(|line| dictionary_index(&normalize(line), &CHARACTERISTICS))
                    });
            }
        } else if let Some(text) =
            self.recognize_owned(image, OcrPath::DetRec, OcrConstraint::FreeText)?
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

    /// 在同一能力页帧上测试已配置的能力框。顺序为 HP、攻击、防御、特攻、特防、速度。
    /// 坐标单位为像素。依次尝试三级扩框，返回可读字段最多的一组；未配置或未读出返回 `None`。
    /// 若六项齐全但疑似掉位，则弃用该组。无有效配置返回全 `None`，非法已配置框返回错误。
    pub fn read_stats_partial(
        &self,
        frame: &RawFrame,
        regions: [Option<RectPx>; 6],
    ) -> Result<[Option<u16>; 6], PanelOcrError> {
        self.check_cancel()?;
        let requested = regions.iter().flatten().count();
        let mut best = [None; 6];
        let mut best_count = 0;
        // SPEC-27: 手动测试只读已选框，也沿用能力页三级扩框与六项掉位防呆。
        for level in STAT_EXPANSION_LEVELS {
            let mut values = [None; 6];
            for (index, region) in regions.into_iter().enumerate() {
                if let Some(region) = region {
                    values[index] = self.read_stat(frame, region, index, level)?;
                }
            }
            if let [
                Some(hp),
                Some(atk),
                Some(def),
                Some(spa),
                Some(spd),
                Some(spe),
            ] = values
                && has_digit_drop([hp, atk, def, spa, spd, spe])
            {
                continue;
            }
            let count = values.iter().flatten().count();
            if count == requested {
                return Ok(values);
            }
            if count > best_count {
                best = values;
                best_count = count;
            }
        }
        Ok(best)
    }

    fn read_stats(
        &self,
        frame: &RawFrame,
        regions: [RectPx; 6],
        level: u32,
    ) -> Result<Option<[u16; 6]>, PanelOcrError> {
        let mut values = [0; 6];
        for (index, region) in regions.into_iter().enumerate() {
            let Some(value) = self.read_stat(frame, region, index, level)? else {
                return Ok(None);
            };
            values[index] = value;
        }
        Ok((!has_digit_drop(values)).then_some(values))
    }

    fn read_stat(
        &self,
        frame: &RawFrame,
        region: RectPx,
        index: usize,
        level: u32,
    ) -> Result<Option<u16>, PanelOcrError> {
        self.check_cancel()?;
        let anchor = stat_anchor(region, frame.width, frame.height)
            .ok_or(PanelOcrError::InvalidRegion(region))?;
        let image = crop(frame, expand(anchor, frame.width, frame.height, level))?;
        Ok(self
            .recognize_owned(image, OcrPath::RecOnly, OcrConstraint::FreeText)?
            .and_then(|text| parse_stat(&text, index)))
    }
}

const STAT_EXPANSION_LEVELS: std::ops::RangeInclusive<u32> = 0..=2;

fn has_digit_drop(values: [u16; 6]) -> bool {
    // SPEC-27: 低等级页面可有个位数；仅六项中最大值至少为 50 才判疑似掉位。
    values.iter().any(|&value| value >= 50) && values.iter().any(|&value| value < 10)
}

fn stat_anchor(region: RectPx, width: u32, height: u32) -> Option<RectPx> {
    clipped(region, width, height).filter(|r| (r.w, r.h) != (width, height))
}

fn clipped(region: RectPx, width: u32, height: u32) -> Option<RectPx> {
    let w = region.w.min(width.saturating_sub(region.x));
    let h = region.h.min(height.saturating_sub(region.y));
    (w != 0 && h != 0).then_some(RectPx { w, h, ..region })
}

fn expand(region: RectPx, width: u32, height: u32, level: u32) -> RectPx {
    // SPEC-27: 只做 0/12/24%（最少 0/4/8 px）扩框；全图会混入等级、经验值及 PP 数字。
    let pad =
        |size| ((u64::from(size) * u64::from(level) * 12).div_ceil(100) as u32).max(4 * level);
    let (dx, dy) = (pad(region.w), pad(region.h));
    let (x, y) = (region.x.saturating_sub(dx), region.y.saturating_sub(dy));
    let right = (region.x + region.w).saturating_add(dx).min(width);
    let bottom = (region.y + region.h).saturating_add(dy).min(height);
    if level > 0 && (right - x, bottom - y) == (width, height) {
        return expand(region, width, height, level - 1);
    }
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

fn unique_note_match(dictionary: &[&str], matches: impl Fn(&str) -> bool) -> Option<u8> {
    // SPEC-27: 全图范围大，只补入唯一标准词；相互冲突的命中不参与反查筛选。
    let mut indices = dictionary
        .iter()
        .enumerate()
        .filter(|(_, word)| matches(word));
    let (index, _) = indices.next()?;
    indices.next().is_none().then_some(index as u8)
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
