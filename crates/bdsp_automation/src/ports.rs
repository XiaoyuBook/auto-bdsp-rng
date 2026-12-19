//! 自动流程与设备、计时、账本和宿主事件的边界。

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use arbiter::{AutomationRunSlot, CancelToken, Clock, NeutralReceipt, RunPermit};
use bdsp_actions::{
    blink::BlinkSample,
    controller_port::{
        ControllerError, ControllerLease, ControllerPort, NeutralReceipt as ControllerReceipt,
    },
    timing::{ActionClock, ActionContext, ActionError, CancelCheck, FrameCursor, frame_image},
    video_hub::{FrameHub, FrameWake, VideoError},
    vision_ops::{
        ocr::OcrEngine,
        pixel::{Rect, encode_png},
    },
    zoom::{
        ZoomError, detect_zoom_overlay, park_to_switch_home_after_video_fault, recover_zoom_overlay,
    },
};
use bdsp_config_store::configs::{LoopMode, StartPoint};
use bdsp_ledger::{
    Candidate, ControllerNeutral, FrameSnapshot, LedgerError, NeutralStatus, Phase, Progress,
    RoundFrozen, RoundKey, RoundOutcome, RoundSummary, RunLedger, StopCode, StopReport, TaskKind,
    TidOutcome, TimelineItem,
};
use bdsp_rng::SeedPair64;

/// 采集进度的用途。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureWireMode {
    Seed,
    Tid,
    Correction,
}

/// 搜索快照的产生原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchSnapshotKind {
    Initial,
    Refilter,
    Reseed,
    Legacy,
}

/// 可投影到桌面契约的候选表元数据。时间为 Unix epoch 毫秒，推进量为帧。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSnapshotWire {
    pub run_id: String,
    pub round: u32,
    pub snapshot_id: String,
    pub seed_epoch: u64,
    pub kind: SearchSnapshotKind,
    pub reason: Option<String>,
    pub parent_snapshot_id: Option<String>,
    pub seed0: Option<String>,
    pub seed1: Option<String>,
    pub created_at: u64,
    pub status: String,
    pub raw_count: usize,
    pub reachable_count: usize,
    pub locked_row_id: Option<String>,
    pub locked_adv: Option<u64>,
}

/// 取名完成或双时钟门禁的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamingStatus {
    Done,
    SkippedLate,
    Failed,
}

/// 取名结果。推进量单位为帧，等待时间单位为毫秒。
#[derive(Clone, Debug, PartialEq)]
pub struct NamingResultWire {
    pub run_id: String,
    pub round: u32,
    pub status: NamingStatus,
    pub target_tid: u32,
    pub target_adv: u64,
    pub trigger_adv: i64,
    pub actual_adv: u64,
    pub waited_ms: f64,
}

/// 与账本提交顺序一致的运行增量，由网关投影到桌面契约。
#[derive(Clone, Debug)]
pub enum WorkflowEvent {
    RunPreparing {
        run_id: String,
        kind: TaskKind,
        start_point: StartPoint,
        loop_mode: LoopMode,
        started_at: u64,
        video_gen: u64,
        controller_gen: u64,
    },
    RunStarted {
        run_id: String,
        kind: TaskKind,
        start_point: StartPoint,
        loop_mode: LoopMode,
        started_at: u64,
    },
    RoundStarted {
        summary: Arc<RoundSummary>,
    },
    RoundUpdated {
        summary: Arc<RoundSummary>,
    },
    PhaseChanged {
        key: RoundKey,
        phase: Phase,
        label: String,
        attempt: Option<u32>,
        of: Option<u32>,
    },
    CaptureProgress {
        key: RoundKey,
        done: u32,
        total: u32,
        mode: CaptureWireMode,
    },
    SearchSnapshotPublished {
        snapshot: SearchSnapshotWire,
    },
    TargetLocked {
        key: RoundKey,
        candidate: Candidate,
        researched: bool,
        snapshot_id: String,
    },
    TargetCleared {
        key: RoundKey,
    },
    ProgressUpdated {
        progress: Progress,
    },
    ProgressCleared {
        run_id: String,
    },
    TimelineAppended {
        item: TimelineItem,
    },
    NamingFinished {
        result: NamingResultWire,
    },
    TidRowsPublished {
        key: RoundKey,
        total: usize,
        matches: Vec<u64>,
    },
    DelayEstimateChanged {
        species: u16,
        /// SPEC-09：产生估算的样本桶，不能由接收窗口当前的页面推断。
        starter: bool,
        next_estimate: u32,
        /// SPEC-09：产生该估算的提交序号。冻结前已纳入的修订不会覆盖新轮。
        delay_revision: u64,
        reason: String,
    },
    RunStopping {
        run_id: String,
        by_user: bool,
    },
    RunReleasing {
        run_id: String,
    },
    RunStopped {
        report: Arc<StopReport>,
    },
}

/// 同步、线程安全的运行事件出口。回调应快速返回。
pub trait AutomationSink: Send + Sync {
    fn on_event(&self, event: WorkflowEvent);

    /// 通知宿主自动测种成功，供工具页更新基准 Seed；校正不触发。
    fn on_seed_captured(&self, _seed: SeedPair64, _kind: TaskKind) {}
    /// 上报自动测种或校正期间的实时眼睛识别状态；传 `None` 表示当前采集阶段已结束、清除识别框。
    fn on_blink_sample(&self, _video_gen: u64, _sample: Option<BlinkSample>) {}
    fn on_log(
        &self,
        phase: Phase,
        source: &'static str,
        key: Option<&RoundKey>,
        level: AutomationLogLevel,
        text: String,
    );
    /// 转发脚本输出及原始位置。自动化调用附带对应轮次。
    fn on_script_output(
        &self,
        _alert: bool,
        _message: &str,
        _location: &ecs_runtime::ScriptLocation,
        _key: Option<&RoundKey>,
    ) {
    }
}

/// 自动流程日志等级。网关在边界映射为结构化日志等级。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomationLogLevel {
    Debug,
    Info,
    Warn,
}

/// 保证任意退出路径（成功、失败、取消、提前返回）均清除测种/校正阶段的实时眼睛识别框。
pub(crate) struct BlinkOverlayGuard<'a> {
    sink: &'a dyn AutomationSink,
    video_gen: u64,
}

impl<'a> BlinkOverlayGuard<'a> {
    pub(crate) fn new(sink: &'a dyn AutomationSink, video_gen: u64) -> Self {
        Self { sink, video_gen }
    }
}

impl Drop for BlinkOverlayGuard<'_> {
    fn drop(&mut self) {
        self.sink.on_blink_sample(self.video_gen, None);
    }
}

/// 运行启动时冻结的任务元数据，时间为 Unix epoch 毫秒。
#[derive(Clone, Copy, Debug)]
pub struct RunInfo {
    pub kind: TaskKind,
    pub start_point: StartPoint,
    pub loop_mode: LoopMode,
    pub started_at: u64,
}

/// 流程中止的机器原因和诊断，由运行器写入停机报告。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkflowFailure {
    pub code: StopCode,
    pub message: String,
}

impl WorkflowFailure {
    pub fn new(code: StopCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn script(error: impl fmt::Display) -> Self {
        Self::new(StopCode::ScriptError, error.to_string())
    }
}

impl fmt::Display for WorkflowFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for WorkflowFailure {}

impl From<ControllerError> for WorkflowFailure {
    fn from(error: ControllerError) -> Self {
        if matches!(
            error,
            ControllerError::ControllerLost | ControllerError::LeaseExpired
        ) {
            Self::new(StopCode::DeviceLost, error.to_string())
        } else {
            Self::script(error)
        }
    }
}
impl From<VideoError> for WorkflowFailure {
    fn from(error: VideoError) -> Self {
        if matches!(
            error,
            VideoError::FrameExpired
                | VideoError::SourceLost
                | VideoError::WindowClosed
                | VideoError::NoFramesTimeout(_)
        ) {
            Self::new(StopCode::DeviceLost, error.to_string())
        } else {
            Self::script(error)
        }
    }
}
impl From<ActionError> for WorkflowFailure {
    fn from(error: ActionError) -> Self {
        match error {
            ActionError::Cancelled => Self::new(StopCode::UserStopped, "运行已取消"),
            ActionError::Video(error) => error.into(),
            ActionError::Controller(error) => error.into(),
            other => Self::script(other),
        }
    }
}
impl From<LedgerError> for WorkflowFailure {
    fn from(error: LedgerError) -> Self {
        Self::script(error)
    }
}

/// 回放可推进单调时钟并发布到期帧。允许提前醒来，并应响应取消。
pub type AutomationSleeper<'a> = dyn Fn(Duration, &CancelToken) + Send + Sync + 'a;

/// 手动采集与并发判闪共用任务令牌。帧等待监听取消和总线通知，虚拟钟还监听外部推进。
pub struct CaptureClock<'a> {
    pub clock: &'a dyn Clock,
    pub token: &'a CancelToken,
}

impl CaptureClock<'_> {
    fn wait_virtual(
        &self,
        wake: &FrameWake,
        version: u64,
        target_ms: u64,
        budget: Duration,
    ) -> bool {
        use std::{future::poll_fn, pin::pin, task::Poll};

        let Some((now_ms, advanced)) = self.clock.advance_signal() else {
            // 由读钟驱动的场景或注入的 sleeper 必须自行推进，不能等一个不存在的外部生产者。
            return false;
        };
        if now_ms >= target_ms {
            return true;
        }
        // SPEC-06/11：两个 Future 都保留到阻塞结束。时间先到、同刻稍后才发布也要分别复查。
        let mut tick = pin!(advanced.cancelled());
        let mut cancel = pin!(self.token.cancelled());
        let signal = poll_fn(|cx| {
            if cancel.as_mut().poll(cx).is_ready() {
                Poll::Ready(())
            } else {
                tick.as_mut().poll(cx)
            }
        });
        wake.wait(version, budget, signal);
        true
    }
}

impl ActionClock for CaptureClock<'_> {
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn sleep(&self, duration: Duration) {
        // SPEC-18：普通按键租期由虚拟时间决定，墙钟预算只用于复核其他停止条件。
        let target_ms = self
            .clock
            .peek_ms()
            .saturating_add(duration.as_millis().try_into().unwrap_or(u64::MAX));
        if self.clock.is_virtual()
            && self.wait_virtual(&FrameWake::default(), 0, target_ms, duration)
        {
            return;
        }
        self.token.wait_cancelled_until(Instant::now() + duration);
    }

    fn try_wait_frame(&self, wake: &FrameWake, version: u64, budget: Duration) -> bool {
        if self.clock.is_virtual() {
            let target_ms = self
                .clock
                .peek_ms()
                .saturating_add(budget.as_millis().try_into().unwrap_or(u64::MAX));
            return self.wait_virtual(wake, version, target_ms, budget);
        }
        wake.wait(version, budget, self.token.cancelled());
        true
    }

    fn peek_ms(&self) -> u64 {
        self.clock.peek_ms()
    }
}

/// 桌面流程使用的视频采集单调时钟。帧时间戳用毫秒，动作边界用同一原点的微秒。
#[derive(Clone, Copy, Debug, Default)]
pub struct VideoClock;

impl Clock for VideoClock {
    fn now_ms(&self) -> u64 {
        bdsp_actions::video_hub::monotonic_ms()
    }

    fn now_us(&self) -> u64 {
        // SPEC-08/14：解释器交接与首键检查使用实际单调读数，避免毫秒取整放行迟到输入。
        bdsp_actions::video_hub::monotonic_us()
    }
}

/// 每次运行注入的端口。视频采集与 `clock` 必须共享时间原点。
/// `video_generation` 只读取连接状态，使默认 TID 校验路径无需请求画面。
/// 设备代数在准备阶段读取，运行期间不跟随重连。调用方须在所有出口排空槽位。
pub struct AutomationContext<'a> {
    pub permit: &'a RunPermit,
    pub slot: &'a AutomationRunSlot,
    pub clock: &'a Arc<dyn Clock>,
    pub wall_now_ms: &'a (dyn Fn() -> u64 + Send + Sync),
    pub frame_hub: &'a Arc<dyn FrameHub>,
    pub video_generation: &'a (dyn Fn() -> u64 + Send + Sync),
    pub expected_video_gen: u64,
    pub controller: &'a ControllerPort,
    pub expected_controller_gen: u64,
    pub ocr: Option<&'a Arc<dyn OcrEngine>>,
    pub ledger: &'a RunLedger,
    pub sink: &'a dyn AutomationSink,
    /// `None` 使用真实的可中断等待。
    pub sleeper: Option<&'a AutomationSleeper<'a>>,
}

impl AutomationContext<'_> {
    /// 在设备操作和等待边界拒绝取消、设备换代及视频硬故障。取消与设备故障并发时保留取消原因。
    pub fn check(&self) -> Result<(), WorkflowFailure> {
        if self.permit.cancel_token().is_cancelled() {
            return Err(WorkflowFailure::new(StopCode::UserStopped, "运行已取消"));
        }
        // SPEC-06: 后端故障原因优先于代数变化；纯等待也必须拦住后续游戏按键。
        if let Some(error) = self.frame_hub.hard_fault(self.expected_video_gen) {
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                video_fault_detail(&error),
            ));
        }
        if (self.video_generation)() != self.expected_video_gen {
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                "视频主动断开或已切换采集源",
            ));
        }
        let controller = self.controller.output();
        if controller.connection_generation != self.expected_controller_gen
            || controller.baud_rate.is_none()
        {
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                "控制器已经断开或换代",
            ));
        }
        Ok(())
    }

    /// 相同单调原点的秒数，保留微秒精度用于触发帧比较。
    pub fn now_sec(&self) -> f64 {
        self.clock.now_us() as f64 / 1_000_000.0
    }

    /// 等待指定毫秒，期间轮询取消、设备代数和视频硬故障。
    pub fn wait_ms(&self, millis: u64) -> Result<(), WorkflowFailure> {
        self.with_action(self.action_context().wait_ms(millis))
    }

    /// 将动作层的通用取消恢复为当前真实原因，例如设备已经换代。
    pub fn with_action<T>(&self, result: Result<T, ActionError>) -> Result<T, WorkflowFailure> {
        self.check()?;
        result.map_err(Into::into)
    }

    /// 将同一时钟、取消及代数门禁桥接给单步动作。
    pub fn action_context(&self) -> ActionContext<'_> {
        ActionContext::new(self, self)
    }

    /// 获取动作租约并完成接管归中。等待握手后重新核验代数和取消。
    pub fn lease(&self) -> Result<ControllerLease, WorkflowFailure> {
        self.lease_with_warning(|_| {})
    }

    /// 与普通租约沿用同一接管门禁。只有占锁或归中写入失败才回调一次，返回原有错误。
    pub(crate) fn lease_with_warning(
        &self,
        warn: impl FnOnce(&ControllerError),
    ) -> Result<ControllerLease, WorkflowFailure> {
        self.check()?;
        // SPEC-18/LOCK：先在控制器错误仍有类型时记录失败。归中后取消、视频故障或换代
        // 由后面的门禁报告，不能把这些独立的停机原因误写成保活失败。
        let lease = self.controller.acquire().inspect_err(warn)?;
        if lease.token().connection_generation != self.expected_controller_gen {
            let _ = lease.release_neutral();
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                "控制器接管期间换代",
            ));
        }
        if let Err(error) = self.check() {
            let _ = lease.release_neutral();
            return Err(error);
        }
        Ok(lease)
    }

    /// 轮前检测并恢复 Switch 缩放。无 OCR 时使用几何检测；复验失败时阻止测种脚本。
    pub fn recover_zoom(&self) -> Result<(), WorkflowFailure> {
        self.check()?;
        let ocr = self.ocr.map(Arc::as_ref);
        // SPEC-01: 无 OCR 仍要检查现有画面。当前代完全无帧时无法几何检测，由后续采集处理。
        if ocr.is_none()
            && matches!(
                self.frame_hub.latest(self.expected_video_gen),
                Err(VideoError::NoFrames)
            )
        {
            return self.check();
        }
        let lease = self.lease()?;
        let mut cursor = FrameCursor::new(self.frame_hub.as_ref(), self.expected_video_gen);
        let result =
            recover_zoom_overlay(self.action_context(), &mut cursor, &lease, 1_000, |frame| {
                detect_zoom_overlay(frame, ocr)
            });
        let released = lease.release_neutral();
        self.check()?;
        match result {
            Ok(_)
            | Err(ZoomError::Action(
                ActionError::TimedOut | ActionError::Video(VideoError::NoFrames),
            )) => {
                released?;
                Ok(())
            }
            Err(ZoomError::Action(error)) => Err(error.into()),
            Err(error) => Err(WorkflowFailure::script(error)),
        }
    }

    /// 锁存当前代最新画面，以内存 PNG 保存到正在运行的轮次。
    pub fn preserve_frame(&self, key: &RoundKey) -> Result<(), WorkflowFailure> {
        self.check()?;
        let frame = self.frame_hub.latest(self.expected_video_gen)?;
        let frame_age = self.clock.now_ms().saturating_sub(frame.captured_at_ms);
        let captured_at = (self.wall_now_ms)().saturating_sub(frame_age);
        let image = frame_image(&frame)?
            .crop_rgba(Rect {
                x: 0,
                y: 0,
                width: frame.width,
                height: frame.height,
            })
            .map_err(WorkflowFailure::script)?;
        let bytes = encode_png(&image).map_err(WorkflowFailure::script)?;
        self.check()?;
        let snapshot = FrameSnapshot::from_png(captured_at, bytes)
            .ok_or_else(|| WorkflowFailure::script("现场 PNG 编码为空"))?;
        self.ledger.preserve_frame(key, Arc::new(snapshot))?;
        Ok(())
    }

    /// 签发后的准备阶段转运行阶段。失败时调用方应调用 `abort_run` 排空槽位。
    pub fn start_run(&self, info: RunInfo) -> Result<(), WorkflowFailure> {
        let RunInfo {
            kind,
            start_point,
            loop_mode,
            started_at,
        } = info;
        let run_id = self.permit.run_id();
        self.sink.on_event(WorkflowEvent::RunPreparing {
            run_id: run_id.into(),
            kind,
            start_point,
            loop_mode,
            started_at,
            video_gen: self.expected_video_gen,
            controller_gen: self.expected_controller_gen,
        });
        self.check()?;
        if !self.slot.mark_running(self.permit) {
            return Err(WorkflowFailure::new(
                StopCode::UserStopped,
                "主槽未进入运行状态",
            ));
        }
        self.sink.on_event(WorkflowEvent::RunStarted {
            run_id: run_id.into(),
            kind,
            start_point,
            loop_mode,
            started_at,
        });
        Ok(())
    }

    /// 锁定轮次参数并发布相同快照。时间由注入的墙钟提供。
    pub fn start_round(
        &self,
        key: &RoundKey,
        kind: TaskKind,
        phase: Phase,
        frozen: RoundFrozen,
    ) -> Result<(), WorkflowFailure> {
        self.ledger
            .start_round(key.clone(), kind, phase, (self.wall_now_ms)(), frozen)?;
        let view = self.ledger.snapshot();
        let round = view
            .round(key)
            .ok_or_else(|| WorkflowFailure::script("新轮次未写入账本"))?;
        self.sink.on_event(WorkflowEvent::RoundStarted {
            summary: round.summary.clone(),
        });
        Ok(())
    }

    /// 同时更新账本阶段与推送阶段标签。
    pub fn phase(&self, key: &RoundKey, phase: Phase, label: &str) -> Result<(), WorkflowFailure> {
        self.ledger.set_phase(key, phase)?;
        self.sink.on_event(WorkflowEvent::PhaseChanged {
            key: key.clone(),
            phase,
            label: label.into(),
            attempt: None,
            of: None,
        });
        Ok(())
    }

    /// 从账本推送轮次的最新摘要。
    pub fn round_updated(&self, key: &RoundKey) {
        if let Some(round) = self.ledger.snapshot().round(key) {
            self.sink.on_event(WorkflowEvent::RoundUpdated {
                summary: round.summary.clone(),
            });
        }
    }

    /// 归档本轮，保留运行槽位供下一轮继续。
    pub fn finish_round(
        &self,
        key: &RoundKey,
        outcome: RoundOutcome,
    ) -> Result<(), WorkflowFailure> {
        let summary = self
            .ledger
            .finish_round(key, (self.wall_now_ms)(), outcome)?;
        self.sink.on_event(WorkflowEvent::RoundUpdated { summary });
        Ok(())
    }

    /// 一轮尚未建立时执行需要的断流保护，再排空运行槽位；故障及保护结果记入日志。
    pub fn abort_run(&self, code: StopCode) {
        if let Some(error) = self.video_fault_at_stop(code) {
            self.protect_after_video_fault(Phase::Idle, None, &error);
        }
        self.release_run(code);
    }

    fn video_fault_at_stop(&self, code: StopCode) -> Option<VideoError> {
        // SPEC-06: 玩家已要求停止时不再按 HOME；已排空的运行也不得再次取得租约。
        if matches!(code, StopCode::User | StopCode::UserStopped)
            || self.permit.cancel_token().is_cancelled()
        {
            return None;
        }
        self.frame_hub.hard_fault(self.expected_video_gen)
    }

    fn protect_after_video_fault(
        &self,
        phase: Phase,
        key: Option<&RoundKey>,
        error: &VideoError,
    ) -> (String, ControllerNeutral) {
        let mut detail = video_fault_detail(error);
        self.sink.on_log(
            phase,
            "video",
            key,
            AutomationLogLevel::Warn,
            detail.clone(),
        );
        let token = self.permit.cancel_token();
        let operation = || -> Result<_, ControllerError> {
            // SPEC-LOCK / SPEC-06: 保持运行槽独占，HOME 只允许发给运行绑定的控制器，禁止对重连后的控制器发键。
            let output = self.controller.output();
            if output.connection_generation != self.expected_controller_gen
                || output.baud_rate.is_none()
            {
                return Err(ControllerError::ControllerLost);
            }
            let lease = match self.controller.acquire_neutral() {
                Err(ControllerError::Busy) if !self.controller.output().lease_active => {
                    self.controller.acquire()?
                }
                result => result?,
            };
            if lease.token().connection_generation != self.expected_controller_gen {
                let _ = lease.release_neutral();
                return Err(ControllerError::ControllerLost);
            }
            // SPEC-06: 原始视频门禁封住所有游戏动作；只有此处的 HOME 保护动作只检查取消信号。
            let frame = self.frame_hub.last_valid_frame(self.expected_video_gen);
            let result = park_to_switch_home_after_video_fault(
                ActionContext::new(self, &|| token.is_cancelled()),
                &lease,
                frame.as_deref(),
                self.ocr.map(Arc::as_ref),
            );
            // SPEC-06: 正常松键后静默释放，失败时同步尝试归中并保留真实回执。
            let neutral = match lease.release_neutral() {
                Ok(()) => neutral_status(NeutralStatus::Unconfirmed, None, None),
                Err(_) => {
                    match lease.release_with_deadline(Instant::now() + Duration::from_secs(1)) {
                        ControllerReceipt::SerialWrite { .. } => {
                            neutral_status(NeutralStatus::Unconfirmed, None, None)
                        }
                        ControllerReceipt::DeviceAck { .. } => {
                            neutral_status(NeutralStatus::Confirmed, None, None)
                        }
                        ControllerReceipt::Failed { error, .. } => neutral_status(
                            NeutralStatus::Failed,
                            Some(error.to_string()),
                            Some("neutral_failed".into()),
                        ),
                    }
                }
            };
            Ok((result, neutral))
        };
        let (warning, neutral) = match operation() {
            Ok((Ok(None), neutral)) => (None, neutral),
            Ok((Ok(Some(error)), neutral)) => (
                Some(format!("末帧缩放识别失败，已尝试单次 HOME：{error}")),
                neutral,
            ),
            Ok((Err(error), neutral)) => (Some(format!("返回 Switch 桌面失败：{error}")), neutral),
            Err(error) => {
                let message = error.to_string();
                (
                    Some(format!("无法取得原控制器执行停机保护：{message}")),
                    neutral_status(
                        NeutralStatus::Failed,
                        Some(message),
                        Some("neutral_failed".into()),
                    ),
                )
            }
        };
        if let Some(warning) = warning {
            self.sink.on_log(
                phase,
                "video",
                key,
                AutomationLogLevel::Warn,
                warning.clone(),
            );
            detail.push('\n');
            detail.push_str(&warning);
        }
        (detail, neutral)
    }

    /// SPEC-06/LOCK：宿主在首轮建立前失败时调用。排空任务并将本次保护结果写回原报告，
    /// 不创建虚假的轮次。用户取消时只释放预留，不追加 HOME。
    pub fn abort_with_report(&self, report: &mut StopReport) {
        if !self.stop_for_video_fault(None, report) {
            self.release_run(report.code);
        }
    }

    // SPEC-06：第 0 轮和运行中的故障必须使用同一套保护与回执。只有实际接管停机才返回 true。
    fn stop_for_video_fault(&self, key: Option<&RoundKey>, report: &mut StopReport) -> bool {
        // SPEC-06: 在释放运行槽位前完成保护，避免用户手柄输入与退回桌面的串口动作争抢。
        if let Some(error) = self.video_fault_at_stop(report.code) {
            let (detail, neutral) = self.protect_after_video_fault(report.phase, key, &error);
            report.title = "视频采集硬故障".into();
            report.detail = detail;
            report.code = StopCode::DeviceLost;
            report.controller_neutral = Some(neutral);
            if report.outcome.is_some() {
                report.outcome = Some(TidOutcome::DeviceLost);
            }
            self.release_run(report.code);
            let output = self.controller.output();
            report.inputs_stopped = Some(
                !output.lease_active
                    || output.connection_generation != self.expected_controller_gen,
            );
            return true;
        }
        false
    }

    /// 排空后提交停机报告与最终轮次。宿主归中计划应只接管未释放的输入，避免保护停机后追加报文。
    pub fn finish_run(
        &self,
        key: &RoundKey,
        mut outcome: RoundOutcome,
        mut report: StopReport,
    ) -> Result<Arc<StopReport>, WorkflowFailure> {
        if report.key != *key || key.run_id != self.permit.run_id() {
            return Err(WorkflowFailure::script("停机报告不属于当前运行轮次"));
        }
        if self.stop_for_video_fault(Some(key), &mut report) {
            outcome = RoundOutcome::DeviceLost;
        } else if let Some(stopped) = self.release_run(report.code) {
            report.inputs_stopped =
                Some(!self.controller.output().lease_active || report.code == StopCode::DeviceLost);
            if let Some(neutral) = stopped.neutral.as_ref() {
                report.controller_neutral = Some(match neutral {
                    NeutralReceipt::SerialWrite { .. } => {
                        neutral_status(NeutralStatus::Unconfirmed, None, None)
                    }
                    NeutralReceipt::DeviceAck { .. } => {
                        neutral_status(NeutralStatus::Confirmed, None, None)
                    }
                    NeutralReceipt::Failed { failure, .. } => neutral_status(
                        NeutralStatus::Failed,
                        Some(failure.message.clone()),
                        Some(failure.code.clone()),
                    ),
                });
            }
        }
        let terminal = self
            .ledger
            .finish_run((self.wall_now_ms)(), outcome, report)?;
        self.sink.on_event(WorkflowEvent::RoundUpdated {
            summary: terminal.summary,
        });
        self.sink
            .on_event(WorkflowEvent::TargetCleared { key: key.clone() });
        self.sink.on_event(WorkflowEvent::ProgressCleared {
            run_id: key.run_id.clone(),
        });
        self.sink.on_event(WorkflowEvent::RunStopped {
            report: terminal.report.clone(),
        });
        Ok(terminal.report)
    }

    fn release_run(&self, code: StopCode) -> Option<Arc<arbiter::StopOutcome>> {
        let run_id = self.permit.run_id();
        let by_user = matches!(code, StopCode::User | StopCode::UserStopped);
        self.sink.on_event(WorkflowEvent::RunStopping {
            run_id: run_id.into(),
            by_user,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let outcome = self
            .slot
            .request_stop(self.permit, deadline)
            .and_then(|ticket| {
                self.sink.on_event(WorkflowEvent::RunReleasing {
                    run_id: run_id.into(),
                });
                ticket.wait_until(deadline)
            });
        // SPEC-LOCK: 所有保护与停机排空均已结束，必须在 RunStopped 对外可见前释放任务预留；
        // 否则玩家或前端看到 run.stopped / app.activity 空闲后立刻重新接管会偶发 CONTROLLER_BUSY。
        self.controller.release_automation_reservation();
        outcome
    }
}

/// 保留视频后端的具体原因，供日志与停机报告使用。
fn video_fault_detail(error: &VideoError) -> String {
    format!("视频采集硬故障：{error}")
}

fn neutral_status(
    status: NeutralStatus,
    reason: Option<String>,
    error_code: Option<String>,
) -> ControllerNeutral {
    ControllerNeutral {
        status,
        evidence: None,
        reason,
        error_code,
        cleanup_error: None,
        guidance: None,
    }
}

impl ActionClock for AutomationContext<'_> {
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn sleep(&self, duration: Duration) {
        let token = self.permit.cancel_token();
        if let Some(sleeper) = self.sleeper {
            sleeper(duration, &token);
        } else {
            CaptureClock {
                clock: self.clock.as_ref(),
                token: &token,
            }
            .sleep(duration);
        }
    }

    fn try_wait_frame(&self, wake: &FrameWake, version: u64, budget: Duration) -> bool {
        if self.sleeper.is_some() {
            return false;
        }
        CaptureClock {
            clock: self.clock.as_ref(),
            token: &self.permit.cancel_token(),
        }
        .try_wait_frame(wake, version, budget)
    }

    fn peek_ms(&self) -> u64 {
        self.clock.peek_ms()
    }
}

impl CancelCheck for AutomationContext<'_> {
    fn is_cancelled(&self) -> bool {
        self.check().is_err()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_actions::video_hub::LatestFrameHub;
    use std::{future::poll_fn, num::NonZeroUsize, pin::pin, sync::mpsc, thread};

    #[test]
    fn virtual_wait_subscribes_before_parking_and_rechecks_each_exit() {
        // 在取到本刻度的信号、尚未注册 waker 时触发事件，刻意覆盖提前到达的通知。
        struct Driven {
            time: arbiter::VirtualClock,
            subscribed: mpsc::Sender<u64>,
        }
        impl Clock for Driven {
            fn now_ms(&self) -> u64 {
                self.time.now_ms()
            }
            fn is_virtual(&self) -> bool {
                true
            }
            fn advance_signal(&self) -> Option<(u64, CancelToken)> {
                let pair = self.time.advance_signal().unwrap();
                self.subscribed.send(pair.0).unwrap();
                Some(pair)
            }
        }

        for event in ["推进", "取消", "换代", "期限"] {
            let (subscribed, waits) = mpsc::channel();
            let driven = Driven {
                time: arbiter::VirtualClock::default(),
                subscribed,
            };
            let token = CancelToken::default();
            let clock = CaptureClock {
                clock: &driven,
                token: &token,
            };
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let (done, result) = mpsc::channel();
            let limit = Duration::from_secs(5);
            thread::scope(|scope| {
                scope.spawn(|| {
                    let cancelled = || token.is_cancelled();
                    let ctx = ActionContext::new(&clock, &cancelled);
                    let outcome = match event {
                        "推进" | "取消" => ctx.wait_ms(100),
                        _ => FrameCursor::new(&hub, 1).next(ctx, 0, 100).map(|_| ()),
                    };
                    done.send(outcome).unwrap();
                });
                let registered = waits.recv_timeout(limit);
                if registered.is_err() {
                    token.cancel();
                }
                assert_eq!(registered, Ok(0), "虚拟等待未订阅推进信号");
                assert!(driven.time.advance_to_us(999));
                let expected = match event {
                    "取消" => {
                        token.cancel();
                        Err(ActionError::Cancelled)
                    }
                    "换代" => {
                        hub.advance_generation();
                        Err(ActionError::Video(VideoError::FrameExpired))
                    }
                    "期限" => {
                        driven.time.advance_to(101);
                        Err(ActionError::TimedOut)
                    }
                    _ => {
                        driven.time.advance_to(100);
                        Ok(())
                    }
                };
                let actual = result.recv_timeout(limit);
                token.cancel();
                assert_eq!(actual, Ok(expected), "{event}");
            });
        }
    }

    #[test]
    fn parent_and_local_cancel_share_the_frame_waiter_at_every_registration_boundary() {
        for parent in [false, true] {
            for when in ["注册前", "注册中", "注册后"] {
                let root = CancelToken::default();
                let child = root.child_token();
                let target = if parent { &root } else { &child };
                let hub = LatestFrameHub::new(NonZeroUsize::MIN);
                let wake = hub.frame_wake().unwrap();
                let (registered, ready) = mpsc::channel();
                let (done, finished) = mpsc::channel();
                let limit = Duration::from_secs(3);
                if when == "注册前" {
                    target.cancel();
                }
                thread::scope(|scope| {
                    scope.spawn(|| {
                        let mut cancelled = pin!(child.cancelled());
                        let signal = poll_fn(|cx| {
                            let result = cancelled.as_mut().poll(cx);
                            if when == "注册中" {
                                target.cancel();
                            }
                            registered.send(()).unwrap();
                            result
                        });
                        done.send(wake.wait(wake.version(), Duration::from_secs(15), signal))
                            .unwrap();
                    });
                    ready.recv_timeout(limit).unwrap();
                    if when == "注册后" {
                        target.cancel();
                    }
                    assert!(finished.recv_timeout(limit).unwrap());
                });
                assert!(child.is_cancelled());
                assert_eq!(root.is_cancelled(), parent);
            }
        }
    }

    #[test]
    fn virtual_wait_returns_when_advance_signal_already_reached_the_target() {
        struct RacedClock {
            advanced: std::sync::atomic::AtomicBool,
        }

        impl Clock for RacedClock {
            fn now_ms(&self) -> u64 {
                if self.advanced.load(std::sync::atomic::Ordering::Acquire) {
                    100
                } else {
                    0
                }
            }

            fn is_virtual(&self) -> bool {
                true
            }

            fn advance_signal(&self) -> Option<(u64, CancelToken)> {
                self.advanced
                    .store(true, std::sync::atomic::Ordering::Release);
                Some((100, CancelToken::default()))
            }
        }

        let clock = RacedClock {
            advanced: std::sync::atomic::AtomicBool::new(false),
        };
        let token = CancelToken::default();
        let capture_clock = CaptureClock {
            clock: &clock,
            token: &token,
        };
        let action = ActionContext::new(&capture_clock, &|| false);
        assert_eq!(action.wait_ms(100), Ok(()));
    }

    #[test]
    fn virtual_wait_does_not_register_when_signal_is_already_at_target() {
        struct ReachedClock;

        impl Clock for ReachedClock {
            fn now_ms(&self) -> u64 {
                100
            }

            fn is_virtual(&self) -> bool {
                true
            }

            fn advance_signal(&self) -> Option<(u64, CancelToken)> {
                Some((100, CancelToken::default()))
            }
        }

        let clock = ReachedClock;
        let token = CancelToken::default();
        let capture = CaptureClock {
            clock: &clock,
            token: &token,
        };
        let wake = FrameWake::default();
        let (done, finished) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                done.send(capture.wait_virtual(&wake, 0, 100, Duration::from_secs(5)))
                    .unwrap();
            });
            assert!(finished.recv_timeout(Duration::from_millis(200)).is_ok());
            token.cancel();
        });
    }
}
