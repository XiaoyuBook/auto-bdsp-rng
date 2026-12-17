//! 动作时钟、可取消等待及共享视频帧读取。

use std::{fmt, sync::Arc, time::Duration};

use controller_port::{ControllerError, ControllerLease, SwitchButton, SwitchReport};
use video_hub::{FrameHub, FrameWake, RawFrame, VideoError};
use vision_ops::pixel::{
    Connectivity, HsvRange, ImageView, PixelError, PixelFormat, Plane, Rect, connected_components,
};

/// 动作使用的单调时钟。涉及视频时，原点须与 `RawFrame::captured_at_ms` 相同。
pub trait ActionClock: Send + Sync {
    /// 返回自共享单调原点起的整数毫秒。
    fn now_ms(&self) -> u64;

    /// 复核当前单调毫秒。读钟会推进回放的实现须提供无副作用的读数。
    fn peek_ms(&self) -> u64 {
        self.now_ms()
    }

    /// 等待给定时长，回放可推进虚拟时间并发布到期帧。允许提前醒来。
    fn sleep(&self, duration: Duration);

    /// 空读后尝试按版本和剩余时长等待。已等待返回 true，false 交由原有时钟推进。
    fn try_wait_frame(&self, _wake: &FrameWake, _version: u64, _budget: Duration) -> bool {
        false
    }
}

/// 生产时钟，沿用视频采集的单调原点。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemActionClock;

impl ActionClock for SystemActionClock {
    fn now_ms(&self) -> u64 {
        video_hub::monotonic_ms()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn try_wait_frame(&self, wake: &FrameWake, version: u64, budget: Duration) -> bool {
        wake.wait(version, budget, std::future::pending());
        true
    }
}

/// 将上层的时钟读数和等待实现注入动作，无须增加 workspace 依赖。
pub struct ClockFns<N, S> {
    pub now_ms: N,
    pub sleep: S,
}

impl<N, S> ActionClock for ClockFns<N, S>
where
    N: Fn() -> u64 + Send + Sync,
    S: Fn(Duration) + Send + Sync,
{
    fn now_ms(&self) -> u64 {
        (self.now_ms)()
    }

    fn sleep(&self, duration: Duration) {
        (self.sleep)(duration);
    }
}

/// `true` 表示上层已请求停止，需尽快退出当前动作。
pub trait CancelCheck: Send + Sync {
    fn is_cancelled(&self) -> bool;
}

impl<F: Fn() -> bool + Send + Sync> CancelCheck for F {
    fn is_cancelled(&self) -> bool {
        self()
    }
}

/// 定时、帧等待、按键或图像处理的公共失败类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionError {
    Cancelled,
    TimedOut,
    Video(VideoError),
    Pixel(PixelError),
    Controller(ControllerError),
}

impl fmt::Display for ActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("动作已停止"),
            Self::TimedOut => f.write_str("动作等待超时"),
            Self::Video(err) => err.fmt(f),
            Self::Pixel(err) => err.fmt(f),
            Self::Controller(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ActionError {}

impl From<PixelError> for ActionError {
    fn from(error: PixelError) -> Self {
        Self::Pixel(error)
    }
}

impl From<ControllerError> for ActionError {
    fn from(error: ControllerError) -> Self {
        Self::Controller(error)
    }
}

const POLL_MS: u64 = 10;

/// 同一动作运行的时钟与停止信号，可将副本交给独立的视频观察线程。
#[derive(Clone, Copy)]
pub struct ActionContext<'a> {
    clock: &'a dyn ActionClock,
    cancel: &'a dyn CancelCheck,
}

impl<'a> ActionContext<'a> {
    pub fn new(clock: &'a dyn ActionClock, cancel: &'a dyn CancelCheck) -> Self {
        Self { clock, cancel }
    }

    /// 当前共享单调毫秒。
    pub fn now_ms(self) -> u64 {
        self.clock.now_ms()
    }

    pub(crate) fn peek_ms(self) -> u64 {
        self.clock.peek_ms()
    }

    /// 在耗时操作前后检查停止。收到停止返回 `Cancelled`。
    pub fn check(self) -> Result<(), ActionError> {
        if self.cancel.is_cancelled() {
            Err(ActionError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// 按绝对单调毫秒等待。返回实际迟到毫秒数，已到时立即返回。
    /// 每次最多等待 10ms 后复查停止及绝对时钟，避免累积调度误差。
    pub fn wait_until(self, due_ms: u64) -> Result<u64, ActionError> {
        loop {
            self.check()?;
            let now = self.now_ms();
            if now >= due_ms {
                return Ok(now - due_ms);
            }
            self.clock
                .sleep(Duration::from_millis((due_ms - now).min(POLL_MS)));
        }
    }

    /// 从当前时刻等待指定毫秒数，可在等待中停止。
    pub fn wait_ms(self, millis: u64) -> Result<(), ActionError> {
        self.wait_until(self.now_ms().saturating_add(millis))
            .map(|_| ())
    }

    /// 在已归中的租约内按下并松开一个按钮。对话推进通常发送 `SwitchButton::A`。
    /// 持续时间为毫秒，写入失败或停止时返回对应错误。
    pub fn tap_button(
        self,
        lease: &ControllerLease,
        button: SwitchButton,
        hold_ms: u64,
    ) -> Result<(), ActionError> {
        self.tap_report(
            lease,
            SwitchReport {
                buttons: vec![button],
                ..SwitchReport::NEUTRAL
            },
            hold_ms,
        )
    }

    /// 发一次完整按下状态，再发送中立报告。调用方须独占租约且手柄已经归中。
    /// 保持时间从按下写入完成后起算。停止发生在按下期间仍尝试松键，
    /// 如租约已由上层停止或失效，则由租约所有者的归中或断连回执接管。
    pub fn tap_report(
        self,
        lease: &ControllerLease,
        pressed: SwitchReport,
        hold_ms: u64,
    ) -> Result<(), ActionError> {
        self.check()?;
        lease.send_report(pressed)?;
        let waited = self.wait_ms(hold_ms);
        let released = lease.send_report(SwitchReport::NEUTRAL);
        waited?;
        released?;
        self.check()
    }
}

/// 当前视频代的独立读游标。仅接受序号递增的帧，保留最近接受的帧号。
pub struct FrameCursor<'a> {
    hub: &'a dyn FrameHub,
    generation: u64,
    last_seq: Option<u64>,
    skipped_frames: u64,
}

impl<'a> FrameCursor<'a> {
    /// 建立游标时不读取视频。每次重新连接应构造新游标并传入新代数。
    pub fn new(hub: &'a dyn FrameHub, generation: u64) -> Self {
        Self {
            hub,
            generation,
            last_seq: None,
            skipped_frames: 0,
        }
    }

    /// 已接受的相邻帧之间缺少的序号总数。首帧没有参照，不计入缺口。
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    fn accept(&mut self, seq: u64) {
        if let Some(last) = self.last_seq {
            self.skipped_frames = self.skipped_frames.saturating_add(seq - last - 1);
        }
        self.last_seq = Some(seq);
    }

    /// 等待下一张独立帧。`not_before_ms` 和 `deadline_ms` 均为包含边界的绝对单调毫秒。
    /// 旧帧和暂时无帧会继续等待。换代、源错误、停止和超时直接返回。
    pub fn next(
        &mut self,
        ctx: ActionContext<'_>,
        not_before_ms: u64,
        deadline_ms: u64,
    ) -> Result<Arc<RawFrame>, ActionError> {
        self.next_with_deadline(ctx, not_before_ms, || deadline_ms)
    }

    /// 等待下一张独立帧，每轮读取最新期限。起始和截止均是含边界的绝对单调毫秒。
    /// 成功时推进游标，断流、换代、停止或超时返回对应错误。
    pub fn next_with_deadline(
        &mut self,
        ctx: ActionContext<'_>,
        not_before_ms: u64,
        deadline_ms: impl Fn() -> u64,
    ) -> Result<Arc<RawFrame>, ActionError> {
        self.next_from(ctx, not_before_ms, deadline_ms, |frame| {
            Ok(Some((frame.frame_seq, frame.captured_at_ms, frame)))
        })
    }

    // SPEC-06：单槽与局部缓存共用同一等待和门禁。先读通知版本，再核对实时快照并取一项。
    pub(crate) fn next_from<T>(
        &mut self,
        ctx: ActionContext<'_>,
        not_before_ms: u64,
        deadline_ms: impl Fn() -> u64,
        mut take: impl FnMut(Arc<RawFrame>) -> Result<Option<(u64, u64, T)>, ActionError>,
    ) -> Result<T, ActionError> {
        let wake = self.hub.frame_wake();
        loop {
            let observed = wake.map(|wake| (wake, wake.version()));
            ctx.check()?;
            let now = ctx.now_ms();
            // SPEC-11: 撞闪脚本和取帧并发，首段等待期间脚本结束后需立即启用真实期限。
            let deadline_ms = deadline_ms();
            if now > deadline_ms {
                return Err(ActionError::TimedOut);
            }
            let result = self.hub.latest(self.generation);
            ctx.check()?;
            match result {
                Ok(frame) if frame.video_generation != self.generation => {
                    return Err(ActionError::Video(VideoError::FrameExpired));
                }
                Ok(frame) => {
                    if let Some((seq, at, item)) = take(frame)?
                        && (not_before_ms..=deadline_ms).contains(&at)
                        && self.last_seq.is_none_or(|last| seq > last)
                    {
                        self.accept(seq);
                        return Ok(item);
                    }
                }
                Err(VideoError::NoFrames) => {}
                Err(err) => return Err(ActionError::Video(err)),
            }
            if now == deadline_ms {
                return Err(ActionError::TimedOut);
            }
            // SPEC-06/11：版本在读快照前取得。未收到通知时最多等 10 ms，复查推导的断流和动态期限。
            let due = now.saturating_add(POLL_MS).min(deadline_ms);
            if let Some((wake, version)) = observed {
                let remaining = due.saturating_sub(ctx.peek_ms());
                if remaining == 0 || wake.version() != version {
                    continue;
                }
                // SPEC-15：同一虚拟毫秒也可能先空读再入环，必须让发布通知直接打断取帧等待。
                if ctx
                    .clock
                    .try_wait_frame(wake, version, Duration::from_millis(remaining))
                {
                    continue;
                }
            }
            ctx.wait_until(due)?;
        }
    }
}

/// 将视频帧映射为零拷贝视觉视图。各平面的偏移、行距与源帧一致。
pub fn frame_image(frame: &RawFrame) -> Result<ImageView<'_>, ActionError> {
    frame.validate_layout().map_err(ActionError::Video)?;
    let format = match frame.pixel_format {
        video_hub::PixelFormat::Bgra8 => PixelFormat::Bgra8,
        video_hub::PixelFormat::Rgba8 => PixelFormat::Rgba8,
        video_hub::PixelFormat::Gray8 => PixelFormat::Gray8,
        video_hub::PixelFormat::Yuy2 => PixelFormat::Yuy2,
        video_hub::PixelFormat::Nv12 => PixelFormat::Nv12,
    };
    let plane = |index: usize| Plane {
        offset: frame.planes[index].offset,
        stride: frame.planes[index].stride,
    };
    Ok(ImageView::new(
        &frame.bytes,
        frame.width,
        frame.height,
        format,
        plane(0),
        (format == PixelFormat::Nv12).then(|| plane(1)),
    )?)
}

/// 从指定像素区域测量黑像素占比（`0.0..=1.0`）。亮度不超过 `max_luma` 即计作黑色。
/// `region` 为空表示整帧。布局无效或区域出界时返回错误。
pub fn dark_fraction(
    frame: &RawFrame,
    region: Option<Rect>,
    max_luma: u8,
) -> Result<f64, ActionError> {
    let gray =
        frame_image(frame)?.crop_gray(region.unwrap_or(Rect::full(frame.width, frame.height)))?;
    let dark = gray
        .bytes()
        .iter()
        .filter(|&&value| value <= max_luma)
        .count();
    Ok(dark as f64 / gray.bytes().len() as f64)
}

/// 从黑屏到淡入的两阶段检测器。确认连续两帧变亮后返回首张亮帧的单调毫秒。
/// `max_black` 为 `0..=1` 黑像素占比阈值，必须先看到一张达到阈值的帧。
/// 调用方以 `FrameCursor` 保证传入独立帧。完成后可新建检测器再测下一次。
#[derive(Debug, Clone)]
pub struct FadeInDetector {
    max_black: f64,
    saw_black: bool,
    first_clear_ms: Option<u64>,
}

impl FadeInDetector {
    /// 阈值越界或非有限时返回 `None`。BDSP 起步可用 `0.95`。
    pub fn new(max_black: f64) -> Option<Self> {
        (0.0..=1.0).contains(&max_black).then_some(Self {
            max_black,
            saw_black: false,
            first_clear_ms: None,
        })
    }

    /// 输入当前独立帧的采集时刻与黑像素占比。再次转黑时重新计算连续亮帧。
    pub fn observe(&mut self, captured_at_ms: u64, fraction: f64) -> Option<u64> {
        if fraction >= self.max_black {
            self.saw_black = true;
            self.first_clear_ms = None;
            return None;
        }
        if !self.saw_black {
            return None;
        }
        if let Some(first) = self.first_clear_ms {
            return Some(first);
        }
        self.first_clear_ms = Some(captured_at_ms);
        None
    }
}

/// 从当前时刻采样，等待 `FadeInDetector` 确认黑屏淡入。返回第一张亮帧的单调毫秒。
/// `deadline_ms` 是绝对时刻。视频丢失、停止或到期时返回相应错误。
pub fn wait_for_fade_in(
    ctx: ActionContext<'_>,
    cursor: &mut FrameCursor<'_>,
    region: Option<Rect>,
    max_luma: u8,
    detector: &mut FadeInDetector,
    deadline_ms: u64,
) -> Result<u64, ActionError> {
    let start = ctx.now_ms();
    loop {
        let frame = cursor.next(ctx, start, deadline_ms)?;
        let fraction = dark_fraction(&frame, region, max_luma)?;
        ctx.check()?;
        if let Some(first_clear_ms) = detector.observe(frame.captured_at_ms, fraction) {
            return Ok(first_clear_ms);
        }
    }
}

/// 检测 BDSP 画面下部的浅色对话框，命中时返回原帧中的像素区域。
/// 按归档的相对尺寸、低饱和度和暗边约束过滤亮色背景。出界或不合法的帧返回错误。
pub fn find_bdsp_dialog_box(frame: &RawFrame) -> Result<Option<Rect>, ActionError> {
    let (width, height) = (frame.width, frame.height);
    let view = frame_image(frame)?;
    if width < 10 || height < 10 {
        return Ok(None);
    }
    let bottom = (u64::from(height) * 66 / 100) as u32;
    let image = view.crop_rgba(Rect {
        x: 0,
        y: bottom,
        width,
        height: height - bottom,
    })?;
    let white = image.to_hsv().mask(HsvRange {
        low: [0, 0, 211],
        high: [179, 69, 255],
    })?;
    let min_area = (f64::from(width) * f64::from(height) * 0.045).ceil() as usize;
    let margin = ((f64::from(height) * 0.006) as u32).max(2);
    for component in connected_components(&white, Connectivity::Eight, min_area) {
        let mut rect = component.bounds;
        rect.y += bottom;
        let h = f64::from(rect.height) / f64::from(height);
        let center = (f64::from(rect.y) + f64::from(rect.height) / 2.0) / f64::from(height);
        if f64::from(rect.width) < 0.55 * f64::from(width)
            || !(0.055..=0.20).contains(&h)
            || !(0.68..=0.90).contains(&center)
            || rect.y == 0
            || rect.y + rect.height == height
        {
            continue;
        }
        let dark_edge = |y, edge_height| {
            dark_fraction(
                frame,
                Some(Rect {
                    x: rect.x,
                    y,
                    width: rect.width,
                    height: edge_height,
                }),
                89,
            )
        };
        let top = rect.y.saturating_sub(margin);
        let end = rect.y + rect.height;
        if dark_edge(top, rect.y - top)? >= 0.2 || dark_edge(end, margin.min(height - end))? >= 0.2
        {
            return Ok(Some(rect));
        }
    }
    Ok(None)
}

/// 对话的两阶段观察结果，时刻及间隔均为毫秒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogInterval {
    pub first_ms: u64,
    pub second_ms: u64,
}

impl DialogInterval {
    /// 第二段与第一段的测量间隔，单位毫秒。
    pub fn interval_ms(&self) -> u64 {
        self.second_ms.saturating_sub(self.first_ms)
    }

    /// 兼容手动校准，建议阈值是测量间隔乘以 1.2，再取到毫秒。
    pub fn suggested_threshold_ms(&self) -> u64 {
        (self.interval_ms() as f64 * 1.2).round_ties_even() as u64
    }
}

/// BDSP 两阶段对话的观察目标。第二阶段可以换用另一位置或另一类探测器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogStage {
    First,
    Second,
}

/// 在独立视频观察线程中测量两段对话。`observe` 可按阶段切换 ROI、OCR 或框检测。
/// 每阶段最多等待 `stage_timeout_ms`，用采集时刻记账。OCR 阻塞期间的停止在返回后检查。
pub fn measure_dialog_interval<E: From<ActionError>>(
    ctx: ActionContext<'_>,
    cursor: &mut FrameCursor<'_>,
    stage_timeout_ms: u64,
    mut observe: impl FnMut(DialogStage, &RawFrame) -> Result<bool, E>,
) -> Result<DialogInterval, E> {
    let mut next_stage = |stage| -> Result<u64, E> {
        let start = ctx.now_ms();
        loop {
            let frame = cursor.next(ctx, start, start.saturating_add(stage_timeout_ms))?;
            let observed = observe(stage, &frame);
            ctx.check()?;
            if observed? {
                return Ok(frame.captured_at_ms);
            }
        }
    };
    let first_ms = next_stage(DialogStage::First)?;
    let second_ms = next_stage(DialogStage::Second)?;
    Ok(DialogInterval {
        first_ms,
        second_ms,
    })
}

/// 匹配任一非空关键词。忽略识别产生的空白、干扰标点及 `出現` 的简繁差异。
pub fn contains_dialog_keyword(text: &str, keywords: &[&str]) -> bool {
    fn normalize(text: &str) -> String {
        text.chars()
            .filter_map(|ch| match ch {
                '!' => Some('！'),
                '現' => Some('现'),
                '！' | '_' => Some(ch),
                ch if ch.is_alphanumeric() => Some(ch),
                _ => None,
            })
            .collect()
    }
    let text = normalize(text);
    keywords.iter().any(|word| {
        let word = normalize(word);
        !word.is_empty() && text.contains(&word)
    })
}
