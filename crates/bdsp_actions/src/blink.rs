//! 测种、校正及预览匹配。视觉评分和 RNG 数学分别由底层 crate 提供。

mod frames;

use std::fmt;

use bdsp_rng::{
    blink::{
        AdvAnchor, AdvanceMode, BlinkError, BlinkMode, BlinkObservation, BlinkProgress,
        BlinkTracker, PokemonBlinkObservation, REGULAR_LAST_ADVANCE, ReidentifyMode,
        ReidentifyResult, is_blink_score, recover_player_seed, reidentify_with_limit,
    },
    munchlax::{MunchlaxAdvanceCounter, recover_munchlax_seed},
    prng::SeedState32,
};
use controller_port::{ControllerError, ControllerLease, SwitchButton, SwitchReport};
use video_hub::{FrameHub, FrameKey, VideoError};
use vision_ops::{
    pixel::{GrayImage, Rect},
    template::{FrameMatch, Match, NccTemplate, TemplateError},
};

use crate::timing::{ActionContext, ActionError, FrameCursor, frame_image};

/// 自动眨眼采集发送唤醒键后等待画面恢复亮度的时长，单位为毫秒。
pub const BLINK_WAKE_SETTLE_MS: u64 = 1_000;

/// 捕获的发起入口决定是否略过暖机眨眼。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BlinkEntryMode {
    /// 手动测种或配置页试测，首个有效眨眼计入结果。
    ManualOrConfigTest,
    /// 自动定点、校正及自动 TID，跳过入口后 `<= 1.0s` 内的首眨。
    Automated,
    /// 同 `Automated`，且持有手柄租约时先按 L 唤醒暗屏、等待画面恢复后再开始采集。
    AutomatedWake,
}

impl BlinkEntryMode {
    fn discard_within_sec(self) -> Option<f64> {
        match self {
            Self::ManualOrConfigTest => None,
            Self::Automated | Self::AutomatedWake => Some(1.0),
        }
    }

    /// 自动流程的入口；`wake` 对应定点与 TID 配置中的「采集前唤醒画面」。
    pub fn automated(wake: bool) -> Self {
        if wake {
            Self::AutomatedWake
        } else {
            Self::Automated
        }
    }
}

/// 已验证的眼睛模板。每次运行可与不同搜索区搭配使用。
#[derive(Debug, Clone)]
pub struct EyeTemplate {
    ncc: NccTemplate,
    width: u32,
    height: u32,
}

impl EyeTemplate {
    /// 输入为裁好的灰度模板，纹理不足时返回 `TemplateError`。
    pub fn new(image: GrayImage) -> Result<Self, TemplateError> {
        Ok(Self {
            width: image.width(),
            height: image.height(),
            ncc: NccTemplate::new(image)?,
        })
    }

    /// 返回模板宽度，单位为源像素。
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 返回模板高度，单位为源像素。
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 校验识别区与画面大小（均为源像素）。区域越界或任一边容不下模板时返回尺寸错误。
    pub fn validate_region(
        &self,
        region: Rect,
        video_size: (u32, u32),
    ) -> Result<(), BlinkActionError> {
        // SPEC-15 / SPEC-LOCK: 捕获与预检共用像素边界，模板恰好放入时仍可匹配。
        if !region.fits(video_size.0, video_size.1) {
            return Err(BlinkActionError::InvalidRegion(
                "识别区域须完整放入当前视频画面".into(),
            ));
        }
        for (axis, template, region) in [
            ("宽度", self.width(), region.width),
            ("高度", self.height(), region.height),
        ] {
            if template > region {
                return Err(BlinkActionError::InvalidRegion(format!(
                    "眼睛模板{axis} {template} 像素大于识别区域{axis} {region} 像素"
                )));
            }
        }
        Ok(())
    }
}

/// 一次采集冻结的视觉参数及入口。
#[derive(Debug, Clone, Copy)]
pub struct BlinkCaptureConfig {
    /// 搜索区是原始帧中的像素矩形。
    pub region: Rect,
    /// 无单位 NCC 阈值，配置范围为 [0, 1]。只有分数严格低于此值才可能判为闭眼。
    pub threshold: f64,
    pub entry: BlinkEntryMode,
    /// 从入口起允许采集的总毫秒数，包含等待最后一眨结束的时长。
    pub timeout_ms: u64,
}

/// 一次动作所需的端口和配置。每次调用建立自己的游标与眨眼状态。
pub struct BlinkCapture<'a> {
    pub ctx: ActionContext<'a>,
    pub hub: &'a dyn FrameHub,
    pub video_generation: u64,
    pub template: &'a EyeTemplate,
    pub config: BlinkCaptureConfig,
    /// 可选且已归中的手柄租约。动作可以借用已有租约，释放仍由上层负责。
    pub keepalive: Option<&'a ControllerLease>,
}

/// 采集循环逐帧产出的眼睛匹配快照，直接复用当次 NCC 计算结果供画面叠加，不做重复匹配。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlinkSample {
    /// 原始帧中的搜索区（源像素）。
    pub roi: Rect,
    /// 眼睛模板最佳命中位置（源像素）。
    pub hit: Rect,
    /// 无单位 NCC 分数，与当次眨眼判定使用同一数值。
    pub score: f64,
    /// 本次采集冻结的闭眼阈值。
    pub threshold: f64,
    /// 按 Project_Xs 规则判定本帧是否处于闭眼区间（主角 `0.01 < score < threshold`，小卡比兽 `0.40 < score < threshold`）。
    pub blinking: bool,
}

/// 进度在一次眨眼实际入样时发出；每帧匹配结果通过 `Sample` 实时透出；保活写入失败通过警告事件汇报，采集可以继续。
#[derive(Debug, Clone, PartialEq)]
pub enum BlinkEvent {
    Progress(BlinkProgress),
    Sample(BlinkSample),
    /// 每次观测退出时供日志记录，帧序号缺口只用于诊断。
    Diagnostics {
        skipped_frames: u64,
        ring_overflows: u64,
    },
    KeepAliveFailed {
        blink: usize,
        error: ControllerError,
    },
}

/// 可区分动作中断、无校正匹配和 RNG 求解失败。
#[derive(Debug, Clone, PartialEq)]
pub enum BlinkActionError {
    Action(ActionError),
    Template(TemplateError),
    Solver(BlinkError),
    InvalidConfig,
    InvalidRegion(String),
    ReidentifyNotFound,
}

impl fmt::Display for BlinkActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Action(err) => err.fmt(f),
            Self::Template(err) => err.fmt(f),
            Self::Solver(err) => write!(f, "眨眼求解失败：{err:?}"),
            Self::InvalidConfig => f.write_str("眨眼采集参数无效"),
            Self::InvalidRegion(reason) => f.write_str(reason),
            Self::ReidentifyNotFound => f.write_str("未找到匹配的推进位置"),
        }
    }
}
impl std::error::Error for BlinkActionError {}
impl From<ActionError> for BlinkActionError {
    fn from(error: ActionError) -> Self {
        Self::Action(error)
    }
}
impl From<TemplateError> for BlinkActionError {
    fn from(error: TemplateError) -> Self {
        Self::Template(error)
    }
}

/// 预览评分、原图像素区域与对应帧的标识、单调毫秒。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TemplateProbe {
    pub frame: FrameKey,
    pub captured_at_ms: u64,
    pub score: f64,
    pub hit: Rect,
}

/// 从该代当前帧获取眼睛匹配分数与原图命中区域。无帧、换代或 ROI 出错时返回错误。
pub fn probe_template_match(
    hub: &dyn FrameHub,
    generation: u64,
    region: Rect,
    template: &EyeTemplate,
) -> Result<TemplateProbe, BlinkActionError> {
    let frame = hub.latest(generation).map_err(ActionError::Video)?;
    if frame.video_generation != generation {
        return Err(ActionError::Video(VideoError::FrameExpired).into());
    }
    template.validate_region(region, (frame.width, frame.height))?;
    let roi = frame_image(&frame)?
        .crop_gray(region)
        .map_err(ActionError::from)?;
    let Match { x, y, score } = template.ncc.find(&roi)?;
    Ok(TemplateProbe {
        frame: frame.key(),
        captured_at_ms: frame.captured_at_ms,
        score,
        hit: Rect {
            x: region.x + x,
            y: region.y + y,
            width: template.width,
            height: template.height,
        },
    })
}

impl BlinkCapture<'_> {
    fn observe(
        &self,
        mode: BlinkMode,
        count: usize,
        mut on_event: impl FnMut(BlinkEvent),
    ) -> Result<(BlinkTracker, f64), BlinkActionError> {
        // SPEC-15: 动作接收含端点的已保存阈值。空识别区间仍采帧，只会一直没有新眨眼。
        if !(0.0..=1.0).contains(&self.config.threshold)
            || self.config.timeout_ms == 0
            || count == 0
        {
            return Err(BlinkActionError::InvalidConfig);
        }
        self.ctx.check()?;
        // SPEC-18：自动入口在已有租约时先唤醒暗屏，等待完成后再创建帧环，避免暗屏帧进入计眨。
        let mut wake_end = None;
        if self.config.entry == BlinkEntryMode::AutomatedWake
            && let Some(lease) = self.keepalive
        {
            let pressed = SwitchReport {
                buttons: vec![SwitchButton::L],
                ..SwitchReport::NEUTRAL
            };
            match self.ctx.tap_report(lease, pressed, 100) {
                Ok(()) => {}
                Err(ActionError::Controller(error)) => {
                    // SPEC-18：唤醒写入失败只告警并继续采集，取消、换代和其他动作错误仍须返回。
                    on_event(BlinkEvent::KeepAliveFailed { blink: 0, error });
                    self.ctx.check()?;
                }
                Err(error) => return Err(error.into()),
            }
            let due = self.ctx.now_ms().saturating_add(BLINK_WAKE_SETTLE_MS);
            self.ctx.wait_until(due)?;
            wake_end = Some(due);
        }
        // 采集起点取唤醒等待的预定结束时刻，而不是醒来后再读时钟：调度迟到不会把
        // 起点后移，起点之后的帧和首眨暖机窗都按同一时刻计算。
        let start = wake_end.unwrap_or_else(|| self.ctx.now_ms());
        let mut frames = frames::EyeFrames::new(self, start, &mut on_event)?;
        let mut tracker = BlinkTracker::new(
            mode,
            self.config.threshold,
            count,
            0.0,
            self.config.entry.discard_within_sec(),
        );
        let mut previous_roi = None;
        let mut open_score = None;
        let mut last_blink_sec = 0.0;
        // SPEC-23：第 64 次闭眼即交接，环内即便已有后续帧也不再消费。
        while !tracker.is_finished() {
            let (captured_at_ms, roi) = frames.next(self)?;
            let matched = self.template.ncc.find_frame(&roi, previous_roi.as_ref())?;
            self.ctx.check()?;
            // 先减整数毫秒，避免较大时钟读数的浮点相减损伤 1.0 秒包含边界。
            let elapsed = (captured_at_ms - start) as f64 / 1000.0;
            let FrameMatch::Matched(best) = matched else {
                // SPEC-15/23：新帧与上次睁眼的像素完全一致时，只省去 NCC 和叠加事件，
                // 仍要让睁眼分数结束 0.7 秒窗口，否则下一眨会被吞掉。重复闭眼不能变成双眨。
                if let Some(score) = open_score {
                    tracker.push(elapsed, score);
                } else {
                    tracker.finish_player_window(elapsed);
                }
                continue;
            };
            previous_roi = Some(roi);
            let blinking = is_blink_score(mode, best.score, self.config.threshold);
            open_score = (!blinking).then_some(best.score);
            // SPEC-15: 直接复用当次 NCC 匹配与 Project_Xs 闭眼二态规则，保证画面识别框与真实计眨 100% 同源。
            (frames.on_event)(BlinkEvent::Sample(BlinkSample {
                roi: self.config.region,
                hit: Rect {
                    x: self.config.region.x + best.x,
                    y: self.config.region.y + best.y,
                    width: self.template.width,
                    height: self.template.height,
                },
                score: best.score,
                threshold: self.config.threshold,
                blinking,
            }));
            if let Some(progress) = tracker.push(elapsed, best.score) {
                last_blink_sec = captured_at_ms as f64 / 1000.0;
                (frames.on_event)(BlinkEvent::Progress(BlinkProgress {
                    timestamp_sec: last_blink_sec,
                    ..progress
                }));
                self.ctx.check()?;
                // SPEC-18: 仅按实际计入的眨眼保活，第十眨适用于 20 眨校正，末眨不按。
                if blink_keepalive_due(progress.done, count)
                    && let Some(lease) = self.keepalive
                {
                    // SPEC-18: 已接纳帧可完成识别，但发送保活前仍须复核期限、代数和硬故障。
                    frames.check(self)?;
                    let pressed = SwitchReport {
                        buttons: vec![SwitchButton::L],
                        ..SwitchReport::NEUTRAL
                    };
                    match self.ctx.tap_report(lease, pressed, 100) {
                        Ok(()) => {}
                        Err(ActionError::Controller(error)) => {
                            // SPEC-18: 手动与自动都应收到写入告警；若设备换代或取消，仍按动作检查终止。
                            (frames.on_event)(BlinkEvent::KeepAliveFailed {
                                blink: progress.done,
                                error,
                            });
                            self.ctx.check()?;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
        self.ctx.check()?;
        Ok((tracker, last_blink_sec))
    }
}

/// 采集指定次数的主角眨眼，可供配置试测直接查看序列。
/// 间隔以玩家推进帧表示，首间隔以采集入口为基准；最后眨眼时间为共享单调秒。
pub fn capture_player_blinks(
    capture: &BlinkCapture<'_>,
    count: usize,
    on_event: impl FnMut(BlinkEvent),
) -> Result<BlinkObservation, BlinkActionError> {
    let (tracker, measured_at_sec) = capture.observe(BlinkMode::Player, count, on_event)?;
    let mut observation = tracker
        .player_observation()
        .ok_or(BlinkActionError::InvalidConfig)?;
    observation.offset_time = measured_at_sec;
    Ok(observation)
}

/// 40 眨测得的观测与 RNG 锚点。`anchor.advances` 为零，状态是末眨调用前的初始 Seed。
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSeedCapture {
    pub observation: BlinkObservation,
    pub anchor: AdvAnchor,
}

/// 手动或自动采集 40 眨。`npc` 是每个主角推进间距内的固定 NPC 推进数量。
/// 无手柄可运行。租约保活在计入第 10、20、30 眨时各按 L 100ms。
pub fn capture_seed_40(
    capture: &BlinkCapture<'_>,
    npc: u8,
    on_event: impl FnMut(BlinkEvent),
) -> Result<PlayerSeedCapture, BlinkActionError> {
    let observation = capture_player_blinks(capture, 40, on_event)?;
    let anchor = player_seed_anchor(&observation, npc);
    capture.ctx.check()?;
    Ok(PlayerSeedCapture {
        observation,
        anchor: anchor?,
    })
}

/// 从已完成分类的主角观测求解零推进锚点。`npc` 为两次玩家调用之间的固定 NPC 推进数。
/// 锚点采用末眨起始的单调秒；求解失败保留具体原因，调用方仍可记录原始观测。
pub fn player_seed_anchor(
    observation: &BlinkObservation,
    npc: u8,
) -> Result<AdvAnchor, BlinkActionError> {
    Ok(AdvAnchor {
        state: recover_player_seed(observation, npc).map_err(BlinkActionError::Solver)?,
        advances: 0,
        measured_at_sec: observation.offset_time,
        // SPEC-25: 1.017 秒仅用于观测量化，稳定实时走表采用 1.018 秒。
        mode: AdvanceMode::Tracking { npc },
    })
}

/// 返回总眨数 `total` 在第 `done` 眨后是否需要发 L 保活。
/// 只在采集尚未完成时保活，避免最终眨眼后多发输入。
pub fn blink_keepalive_due(done: usize, total: usize) -> bool {
    done > 0 && done < total && done.is_multiple_of(10)
}

/// 64 眨测得的观测、RNG 锚点和从零推进开始的小卡比兽计数器。
#[derive(Debug, Clone, PartialEq)]
pub struct MunchlaxSeedCapture {
    pub observation: PokemonBlinkObservation,
    pub anchor: AdvAnchor,
    pub counter: MunchlaxAdvanceCounter,
}

/// 采集 64 次小卡比兽眨眼并初始化推进时钟。保活使用第 10 至 60 眨。
pub fn capture_seed_munchlax_64(
    capture: &BlinkCapture<'_>,
    on_event: impl FnMut(BlinkEvent),
) -> Result<MunchlaxSeedCapture, BlinkActionError> {
    let (tracker, measured_at_sec) = capture.observe(BlinkMode::Pokemon, 64, on_event)?;
    let mut observation = tracker
        .pokemon_observation()
        .ok_or(BlinkActionError::InvalidConfig)?;
    observation.offset_time = measured_at_sec;
    let result = recover_munchlax_seed(&observation);
    capture.ctx.check()?;
    let state = result.map_err(BlinkActionError::Solver)?;
    let anchor = AdvAnchor {
        state,
        advances: 0,
        measured_at_sec,
        mode: AdvanceMode::Munchlax,
    };
    // SPEC-23: 末眨闭眼即停止，求解耗时不计入 Adv=0 锚点；计数器首拍是下一眨。
    let counter = MunchlaxAdvanceCounter::new(state, 0, measured_at_sec)
        .ok_or(BlinkActionError::InvalidConfig)?;
    Ok(MunchlaxSeedCapture {
        observation,
        anchor,
        counter,
    })
}

/// 采集普通 7 眨或宝可梦噪声 20 眨并校正绝对推进。普通模式提示落空时由 RNG
/// 用同一批观测回退到 `0..=1_000_000`，最后一帧包含在内。
pub fn reidentify_seed(
    capture: &BlinkCapture<'_>,
    seed: SeedState32,
    expected_advances_hint: Option<u64>,
    mode: ReidentifyMode,
    on_event: impl FnMut(BlinkEvent),
) -> Result<ReidentifyResult, BlinkActionError> {
    reidentify_seed_with_limit(
        capture,
        seed,
        expected_advances_hint,
        mode,
        0,
        REGULAR_LAST_ADVANCE,
        on_event,
    )
}

/// 采一次校正观测并定位到 `[min_adv, max_adv]`（含端点，单位帧）。
/// 提示窗口落空复用同一份观测重搜，无匹配返回 `ReidentifyNotFound`。
pub fn reidentify_seed_with_limit(
    capture: &BlinkCapture<'_>,
    seed: SeedState32,
    expected_advances_hint: Option<u64>,
    mode: ReidentifyMode,
    min_adv: u64,
    max_adv: u64,
    on_event: impl FnMut(BlinkEvent),
) -> Result<ReidentifyResult, BlinkActionError> {
    let count = match mode {
        ReidentifyMode::Regular { .. } => 7,
        ReidentifyMode::OnePokemonNpc => 20,
    };
    let observation = capture_player_blinks(capture, count, on_event)?;
    // SPEC-03: 首次过场选择无提示的全域搜索；后续窗口落空也不重复采集。
    let result = reidentify_with_limit(
        seed,
        &observation,
        expected_advances_hint,
        mode,
        min_adv,
        max_adv,
    );
    capture.ctx.check()?;
    result.ok_or(BlinkActionError::ReidentifyNotFound)
}
