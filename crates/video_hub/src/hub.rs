use std::{
    collections::VecDeque,
    future::Future,
    num::NonZeroUsize,
    pin::pin,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Wake, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};

use crate::{
    CaptureCancellation, CaptureSource, CapturedFrame, FrameHub, FrameKey, FrameMeta, PinnedFrames,
    PixelFormat, PublishHook, RawFrame, VideoError,
    pixels::{
        Captured, DEFAULT_PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE_TIERS, PendingJpeg, PreviewBuffer,
        preview_jpeg_from_pending, preview_jpeg_sized, preview_tier_index,
    },
    worker::{Worker, join_until, spawn},
};

const RUNNING_FRAME_TIMEOUT: Duration = Duration::from_secs(1);
const RUNNING_FRAME_FAULT: Duration = Duration::from_secs(5);
// SPEC-06: 仅挂入未解码 MJPG 时不推进 updated；存活判定入口按 250ms 节流物化最新帧，
// 连续出帧时每秒最多解码约 4 次且 updated 滞后 < 1s，断流后末帧按原 received 精确落入 1s/5s 边界。
const PENDING_PROBE_INTERVAL: Duration = Duration::from_millis(250);
const CAPTURE_POLL_MS: u64 = 20;
const FALLBACK_STOP_MS: u64 = 1500;
/// MJPG 解码缓冲回收池上限：仅保留最多 2 帧被替换下来的 RGBA 帧，避免空闲时常驻过多大缓冲。
const RECYCLE_POOL_LIMIT: usize = 2;

/// 发布源的实时可读状态。`NoFrames` 可恢复，`Failed` 需要换代。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureStatus {
    Idle,
    WaitingForFirstFrame,
    Live,
    /// 首帧超时，或已运行的源连续 1 秒无新帧。告警码为 `NO_FRAMES`。
    NoFrames,
    Failed(VideoError),
}

#[derive(Clone)]
struct Snapshot {
    generation: u64,
    current: Option<Arc<RawFrame>>,
    pending: Option<Arc<PendingJpeg>>,
    updated: Instant,
    phase: Phase,
}

impl Snapshot {
    fn hard_fault_at(&self, now: Instant) -> Option<VideoError> {
        match &self.phase {
            Phase::Failed(error) => Some(error.clone()),
            // SPEC-06: 首帧后的实机断流满五秒即封住本代。手动发布的回放帧没有持续采集契约。
            Phase::Active(_)
                if self.current.is_some()
                    && now.saturating_duration_since(self.updated) >= RUNNING_FRAME_FAULT =>
            {
                Some(VideoError::NoFramesTimeout(RUNNING_FRAME_FAULT.as_secs()))
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
enum Phase {
    Idle,
    Active(Duration),
    Failed(VideoError),
}

struct PinState {
    generation: u64,
    expired_through: u64,
    frames: VecDeque<Arc<RawFrame>>,
}

/// 同一总线的通知版本。读者先记下版本再检查快照，每次等待单独注册取消信号。
#[derive(Default)]
pub struct FrameWake {
    state: Mutex<WakeState>,
}

#[derive(Default)]
struct WakeState {
    version: u64,
    waiters: Vec<Weak<FrameWaiter>>,
}

#[derive(Default)]
struct FrameWaiter {
    ready: Mutex<bool>,
    changed: Condvar,
}

impl Wake for FrameWaiter {
    fn wake(self: Arc<Self>) {
        *self.ready.lock().unwrap() = true;
        self.changed.notify_one();
    }
}

impl FrameWake {
    /// 返回当前通知版本，版本变化时读者应重新核对所有取帧条件。
    pub fn version(&self) -> u64 {
        self.state.lock().unwrap().version
    }

    /// 在快照或外部等待条件（如判闪动态截止时刻）变更后通知所有读者重新检查。
    pub fn notify(&self) {
        let mut state = self.state.lock().unwrap();
        state.version = state.version.checked_add(1).expect("帧通知版本耗尽");
        let waiters = std::mem::take(&mut state.waiters);
        drop(state);
        for waiter in waiters.into_iter().filter_map(|weak| weak.upgrade()) {
            waiter.wake();
        }
    }

    /// 等待帧状态变化或取消，最长 `budget`。收到通知返回 true，到期返回 false。
    /// 每次返回后须重新检查取消、代数、故障、时钟和帧，不从通知推断业务结果。
    pub fn wait(
        &self,
        version: u64,
        budget: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> bool {
        self.wait_inner(version, Some(budget), cancelled)
    }

    /// 仅供虚拟源唯一的采集线程使用。等到推进、源取消或总线版本变化，返回后复查源与代数。
    pub fn wait_for_change(
        &self,
        version: u64,
        cancel: &CaptureCancellation,
        advanced: impl Future<Output = ()>,
    ) {
        let mut advanced = pin!(advanced);
        let signal = std::future::poll_fn(|cx| {
            if cancel.register_virtual_reader(cx.waker()) {
                advanced.as_mut().poll(cx)
            } else {
                std::task::Poll::Ready(())
            }
        });
        self.wait_inner(version, None, signal);
    }

    fn wait_inner(
        &self,
        version: u64,
        budget: Option<Duration>,
        cancelled: impl Future<Output = ()>,
    ) -> bool {
        let start = Instant::now();
        let waiter = Arc::new(FrameWaiter::default());
        {
            // SPEC-06：注册与版本复查共用通知锁，空读至注册间发生的换代或故障也要立即重查。
            let mut state = self.state.lock().unwrap();
            if state.version != version {
                return true;
            }
            state.waiters.retain(|entry| entry.strong_count() != 0);
            state.waiters.push(Arc::downgrade(&waiter));
        }
        let waker = Waker::from(waiter.clone());
        let cancelled = pin!(cancelled);
        if cancelled.poll(&mut Context::from_waker(&waker)).is_ready() {
            return true;
        }
        // 取消与发布写同一就绪位，注册后、入睡前的通知同样生效。超时丢弃本次等待者。
        let ready = waiter.ready.lock().unwrap();
        let Some(budget) = budget else {
            return *waiter.changed.wait_while(ready, |ready| !*ready).unwrap();
        };
        let (ready, _) = waiter
            .changed
            .wait_timeout_while(ready, budget.saturating_sub(start.elapsed()), |ready| {
                !*ready
            })
            .unwrap();
        *ready
    }
}

struct Hook {
    generation: u64,
    run: PublishHook,
}

/// 同步发布订阅。释放时等正在执行的回调返回，再移除本订阅。
#[must_use]
pub struct PublishGuard<'a> {
    hub: &'a LatestFrameHub,
    hook: Arc<Hook>,
}

impl Drop for PublishGuard<'_> {
    fn drop(&mut self) {
        // 与发布共用注册表锁。持有回调自己的锁时禁止注销，避免反向等待。
        let mut hooks = self.hub.hooks.lock().unwrap();
        hooks.retain(|hook| !Arc::ptr_eq(hook, &self.hook));
    }
}

/// 基于原子快照的帧总线和有界定格帧池。帧发布与最新帧的读取不拿定格池锁。
pub struct LatestFrameHub {
    snapshot: ArcSwap<Snapshot>,
    wake: FrameWake,
    hooks: Mutex<Vec<Arc<Hook>>>,
    pin_capacity: NonZeroUsize,
    pins: Mutex<PinState>,
    /// 被替换下来的 RGBA 帧回收池，仅在无任何读者持有时回收其 `Vec<u8>` 供下次 MJPG 解码复用。
    recycled: Mutex<VecDeque<Arc<RawFrame>>>,
    virtual_generation: AtomicU64,
    #[cfg(all(windows, feature = "capture-bench"))]
    publications: OnceLock<PublicationLog>,
}

impl LatestFrameHub {
    /// 建立代数为 1 的空总线。容量为同一时刻在池内保留的最多帧数。
    pub fn new(pin_capacity: NonZeroUsize) -> Self {
        Self {
            snapshot: ArcSwap::from_pointee(Snapshot {
                generation: 1,
                current: None,
                pending: None,
                updated: Instant::now(),
                phase: Phase::Idle,
            }),
            wake: FrameWake::default(),
            hooks: Mutex::default(),
            pin_capacity,
            pins: Mutex::new(PinState {
                generation: 1,
                expired_through: 0,
                frames: VecDeque::new(),
            }),
            recycled: Mutex::new(VecDeque::with_capacity(RECYCLE_POOL_LIMIT)),
            virtual_generation: AtomicU64::new(0),
            #[cfg(all(windows, feature = "capture-bench"))]
            publications: OnceLock::new(),
        }
    }

    /// 读取当前连接代数。此代数可用于绑定一个只读取当前连接的订阅者。
    pub fn generation(&self) -> u64 {
        self.snapshot.load().generation
    }

    /// 清空当前帧并递增连接代数，原子失效所有旧帧标识。请由单一源控制方调用。
    pub fn advance_generation(&self) -> u64 {
        let previous = self.snapshot.rcu(|old| {
            Arc::new(Snapshot {
                generation: old.generation.checked_add(1).expect("视频连接代数耗尽"),
                current: None,
                pending: None,
                updated: Instant::now(),
                phase: Phase::Idle,
            })
        });
        let generation = previous.generation + 1;
        self.virtual_generation.store(0, Ordering::Release);
        self.wake.notify();
        let mut pins = self.pins.lock().unwrap();
        if pins.generation < generation {
            pins.generation = generation;
            pins.expired_through = 0;
            pins.frames.clear();
        }
        drop(pins);
        self.recycled.lock().unwrap().clear();
        generation
    }

    /// 回收被新快照替换下来的 RGBA 帧（上限 `RECYCLE_POOL_LIMIT`），供后续 MJPG 解码复用其像素缓冲。
    fn recycle_frame(&self, frame: Arc<RawFrame>) {
        if frame.pixel_format != PixelFormat::Rgba8 {
            return;
        }
        let mut pool = self.recycled.lock().unwrap();
        while pool.len() >= RECYCLE_POOL_LIMIT {
            pool.pop_front();
        }
        pool.push_back(frame);
    }

    /// 从回收池取出一个完全无读者持有的 `Vec<u8>`。
    /// 必须同时满足 `Arc::strong_count(frame) == 1` 且 `Arc::strong_count(&frame.bytes) == 1`，
    /// 并以 `Arc::try_unwrap` 原子确认独占所有权，绝不改写仍被任何读者持有的缓冲。
    fn take_reusable_buffer(&self) -> Option<Vec<u8>> {
        let candidate = {
            let mut pool = self.recycled.lock().unwrap();
            let pos = pool
                .iter()
                .position(|frame| Arc::strong_count(frame) == 1 && Arc::strong_count(&frame.bytes) == 1)?;
            pool.remove(pos)
        }?;
        let raw = Arc::try_unwrap(candidate).ok()?;
        Arc::try_unwrap(raw.bytes).ok()
    }

    /// 读取给定代数的当前状态。首次等待与无帧时限均由单调时钟计算。
    pub fn status(&self, generation: u64) -> Result<CaptureStatus, VideoError> {
        self.status_at(generation, Instant::now())
    }

    pub(crate) fn status_at(
        &self,
        generation: u64,
        now: Instant,
    ) -> Result<CaptureStatus, VideoError> {
        // 首帧尚未物化时 status 也须先确认首帧有效，避免首帧已到仍报 WaitingForFirstFrame 或误触短首帧超时。
        let state = self.ensure_materialized(generation, now, false, true);
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        if let Some(error) = self.hard_fault_for(&state, now) {
            return Ok(CaptureStatus::Failed(error));
        }
        Ok(match &state.phase {
            Phase::Idle if state.current.is_none() => CaptureStatus::Idle,
            Phase::Active(first_timeout) if state.current.is_none() => {
                if now.saturating_duration_since(state.updated) >= *first_timeout {
                    CaptureStatus::NoFrames
                } else {
                    CaptureStatus::WaitingForFirstFrame
                }
            }
            _ if now.saturating_duration_since(state.updated) >= RUNNING_FRAME_TIMEOUT => {
                CaptureStatus::NoFrames
            }
            _ => CaptureStatus::Live,
        })
    }

    /// 订阅当前代数。每次读取只返回未读的最新帧，无排队或背压。
    pub fn subscribe(self: &Arc<Self>) -> RawSubscription {
        RawSubscription {
            hub: self.clone(),
            generation: self.generation(),
            seen: None,
        }
    }

    /// 锁定当前最新帧。标识与最新帧不匹配时返回 `FrameExpired`。
    /// 若调用者已保存其他帧的 `Arc`，可用 `PinnedFrames::pin` 直接锁定它。
    pub fn pin_latest(&self, key: FrameKey) -> Result<FrameKey, VideoError> {
        let frame = self.latest(key.video_generation).map_err(|error| {
            if error == VideoError::NoFrames {
                VideoError::FrameExpired
            } else {
                error
            }
        })?;
        if frame.key() != key {
            return Err(VideoError::FrameExpired);
        }
        self.pin(frame)
    }

    fn set_phase(&self, generation: u64, phase: Phase, updated: Instant) {
        let previous = self.snapshot.rcu(|old| {
            if old.generation == generation {
                Arc::new(Snapshot {
                    phase: phase.clone(),
                    updated,
                    ..(**old).clone()
                })
            } else {
                old.clone()
            }
        });
        if previous.generation == generation && matches!(phase, Phase::Failed(_)) {
            self.wake.notify();
        }
    }

    fn set_virtual_generation(&self, generation: u64, virtual_source: bool) {
        self.virtual_generation.store(
            virtual_source.then_some(generation).unwrap_or(0),
            Ordering::Release,
        );
    }

    fn hard_fault_for(&self, state: &Snapshot, now: Instant) -> Option<VideoError> {
        // SPEC-06：暂停虚拟钟只豁免墙钟断流推断，后端明确报告的故障仍须封住本代。
        if matches!(state.phase, Phase::Active(_))
            && self.virtual_generation.load(Ordering::Acquire) == state.generation
        {
            return None;
        }
        state.hard_fault_at(now)
    }

    pub(crate) fn hard_fault_at_time(&self, expected_gen: u64, now: Instant) -> Option<VideoError> {
        let state = self.ensure_materialized(expected_gen, now, false, false);
        if state.generation != expected_gen {
            return None;
        }
        self.hard_fault_for(&state, now)
    }

    /// 按需物化当前代待解码 MJPG 并以 CAS 写回快照。
    /// `force` 为 true 用于像素读取入口；为 false 用于 SPEC-06 存活判定，仅在距上次有效帧满 250ms
    /// （或 `probe_first_frame` 为 true 且尚无首帧）时物化。
    fn ensure_materialized(
        &self,
        expected_gen: u64,
        now: Instant,
        force: bool,
        probe_first_frame: bool,
    ) -> Arc<Snapshot> {
        loop {
            let state = self.snapshot.load_full();
            if state.generation != expected_gen {
                return state;
            }
            let Some(pending) = state.pending.as_ref() else {
                return state;
            };
            // SPEC-06: 距 updated 不足 250ms 时跳过存活探查解码，保证无读者每秒最多约 4 次解码；
            // 满 250ms 后必须先物化，确保连续出帧时 updated 滞后 < 1s 且断流末帧按原 received 精确进入 1s/5s 判定。
            let need_first = probe_first_frame && state.current.is_none();
            if !force
                && !need_first
                && now.saturating_duration_since(state.updated) < PENDING_PROBE_INTERVAL
            {
                return state;
            }
            let decoded = pending.materialize_with_reuse(|| self.take_reusable_buffer());
            let pending_received = pending.received.get().copied().unwrap_or(now);
            loop {
                let current = self.snapshot.load();
                if current.generation != expected_gen {
                    return Arc::clone(&current);
                }
                let same_pending = current
                    .pending
                    .as_ref()
                    .is_some_and(|entry| Arc::ptr_eq(entry, pending));
                let mut replaced = None;
                let next = match &decoded {
                    Some(frame) => {
                        let can_promote = current.current.as_ref().is_none_or(|old| {
                            old.frame_seq < frame.frame_seq && old.frame_id < frame.frame_id
                        });
                        if !can_promote && !same_pending {
                            break;
                        }
                        if can_promote {
                            replaced = current.current.clone();
                        }
                        Arc::new(Snapshot {
                            current: if can_promote {
                                Some(frame.clone())
                            } else {
                                current.current.clone()
                            },
                            updated: if can_promote {
                                pending_received
                            } else {
                                current.updated
                            },
                            // 仅清除本次物化的 pending；若期间已有更新的 pending 到来则保留更新的。
                            pending: if same_pending {
                                None
                            } else {
                                current.pending.clone()
                            },
                            ..(**current).clone()
                        })
                    }
                    None => {
                        if !same_pending {
                            break;
                        }
                        // 解码失败时仅清掉损坏的 pending，current 与 updated 保持不变，序号可能留下诊断空洞。
                        Arc::new(Snapshot {
                            pending: None,
                            ..(**current).clone()
                        })
                    }
                };
                let previous = self.snapshot.compare_and_swap(&current, next.clone());
                if Arc::ptr_eq(&previous, &current) {
                    if let Some(old) = replaced {
                        self.recycle_frame(old);
                    }
                    return next;
                }
            }
            if decoded.is_some() {
                return self.snapshot.load_full();
            }
        }
    }

    fn needs_liveness_probe(state: &Snapshot, now: Instant) -> bool {
        state.pending.is_some()
            && now.saturating_duration_since(state.updated) >= PENDING_PROBE_INTERVAL
    }

    fn is_stale(state: &Snapshot, frame_seq: u64, frame_id: u64) -> bool {
        state
            .current
            .as_ref()
            .is_some_and(|old| old.frame_seq >= frame_seq || old.frame_id >= frame_id)
            || state
                .pending
                .as_ref()
                .is_some_and(|old| old.frame_seq >= frame_seq || old.frame_id >= frame_id)
    }

    #[cfg(all(windows, feature = "capture-bench"))]
    fn record_publication(&self, generation: u64, frame_seq: u64, received: Instant) {
        if let Some(log) = self.publications.get()
            && log.generation == generation
            && (1..=log.times.len() as u64).contains(&frame_seq)
        {
            // 成功发布后记录该次快照的入口时刻。慢读者跳过的帧也要计入发布延迟。
            log.times[frame_seq as usize - 1].set(received).unwrap();
        }
    }

    fn publish_raw_at(&self, frame: Arc<RawFrame>, received: Instant) -> Result<(), VideoError> {
        frame.validate_layout()?;
        'outer: loop {
            let pre = self.snapshot.load();
            if pre.generation == frame.video_generation
                && Self::needs_liveness_probe(&pre, received)
            {
                self.ensure_materialized(frame.video_generation, received, false, false);
            }
            // 注册首帧、快照替换和回调交付使用同一把锁，多发布者也只能按序交付一次。
            let hooks = self.hooks.lock().unwrap();
            loop {
                let current = self.snapshot.load();
                if frame.video_generation != current.generation {
                    return Err(VideoError::FrameExpired);
                }
                if Self::needs_liveness_probe(&current, received) {
                    drop(hooks);
                    self.ensure_materialized(frame.video_generation, received, false, false);
                    continue 'outer;
                }
                // SPEC-06: 超时后即使后端迟到一帧也不能重开放行，缓存末帧必须留给保护动作。
                if self.hard_fault_for(&current, received).is_some() {
                    return Err(VideoError::FrameExpired);
                }
                if Self::is_stale(&current, frame.frame_seq, frame.frame_id) {
                    return Err(VideoError::StaleFrame);
                }
                let next = Arc::new(Snapshot {
                    current: Some(frame.clone()),
                    pending: None,
                    updated: received,
                    ..(**current).clone()
                });
                let previous = self.snapshot.compare_and_swap(&current, next);
                if Arc::ptr_eq(&previous, &current) {
                    if let Some(old) = &previous.current {
                        self.recycle_frame(old.clone());
                    }
                    #[cfg(all(windows, feature = "capture-bench"))]
                    self.record_publication(frame.video_generation, frame.frame_seq, received);
                    for hook in hooks.iter() {
                        if hook.generation == frame.video_generation {
                            (hook.run)(&frame);
                        }
                    }
                    drop(hooks);
                    self.wake.notify();
                    return Ok(());
                }
            }
        }
    }

    /// 内部测试辅助：发布一帧待按需解码的 MJPG，并可附带解码计数器。
    #[doc(hidden)]
    pub fn publish_pending_jpeg_for_test(
        &self,
        generation: u64,
        seq: u64,
        width: u32,
        height: u32,
        jpeg: Arc<[u8]>,
        decode_counter: Option<Arc<AtomicU64>>,
    ) -> Result<(), VideoError> {
        let mut pending = PendingJpeg::new(
            "test-mjpg",
            seq,
            generation,
            crate::monotonic_ms(),
            width,
            height,
            jpeg,
        );
        pending.decode_counter = decode_counter;
        self.publish_pending(Arc::new(pending))
    }

    /// 内部测试辅助：编码一张最小有效 RGB8 JPEG，供跨包 MJPG 按需解码回归使用。
    #[doc(hidden)]
    pub fn encode_test_jpeg(width: u32, height: u32, seed: u8) -> Arc<[u8]> {
        use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
        let rgb: Vec<u8> = (0..(width as usize * height as usize * 3))
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 80)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .unwrap();
        Arc::from(out)
    }

    /// 发布尚未解码的 MJPG 帧：当前代存在发布钩子时立即解码走常规发布；否则挂入 `pending` 按需解码。
    pub(crate) fn publish_pending(&self, pending: Arc<PendingJpeg>) -> Result<(), VideoError> {
        let received = *pending.received.get_or_init(Instant::now);
        'outer: loop {
            let hooks = self.hooks.lock().unwrap();
            if hooks
                .iter()
                .any(|hook| hook.generation == pending.video_generation)
            {
                drop(hooks);
                // 存在同步发布钩子时立即解码；失败则静默丢弃，与采集端解码失败不发布一致（可能留下诊断序号空洞）。
                return match pending.materialize_with_reuse(|| self.take_reusable_buffer()) {
                    Some(frame) => self.publish_raw_at(frame, received),
                    None => Ok(()),
                };
            }
            loop {
                let current = self.snapshot.load();
                if pending.video_generation != current.generation {
                    return Err(VideoError::FrameExpired);
                }
                if Self::needs_liveness_probe(&current, received) {
                    drop(hooks);
                    self.ensure_materialized(pending.video_generation, received, false, false);
                    continue 'outer;
                }
                // SPEC-06: 超时后即使后端迟到一帧也不能重开放行，缓存末帧必须留给保护动作。
                if self.hard_fault_for(&current, received).is_some() {
                    return Err(VideoError::FrameExpired);
                }
                if Self::is_stale(&current, pending.frame_seq, pending.frame_id) {
                    return Err(VideoError::StaleFrame);
                }
                // SPEC-06: 仅挂入待解码帧时不推进 updated，避免无法解码的坏帧掩盖真实断流。
                let next = Arc::new(Snapshot {
                    pending: Some(pending.clone()),
                    ..(**current).clone()
                });
                let previous = self.snapshot.compare_and_swap(&current, next);
                if Arc::ptr_eq(&previous, &current) {
                    if let Some(old) = &previous.current {
                        self.recycle_frame(old.clone());
                    }
                    #[cfg(all(windows, feature = "capture-bench"))]
                    self.record_publication(pending.video_generation, pending.frame_seq, received);
                    drop(hooks);
                    self.wake.notify();
                    return Ok(());
                }
            }
        }
    }
    fn latest_at(&self, generation: u64, now: Instant) -> Result<Arc<RawFrame>, VideoError> {
        let state = self.snapshot.load();
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-06: 后端已明确进入硬故障时直接返回故障，避免无意义的延迟解码。
        if let Phase::Failed(error) = &state.phase {
            return Err(error.clone());
        }
        let state = self.ensure_materialized(generation, now, true, true);
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-06: 采集卡掉线或窗口关闭后不能把缓存帧交给实时流程，避免误以为只是取帧超时。
        if let Some(error) = self.hard_fault_for(&state, now) {
            return Err(error);
        }
        state.current.clone().ok_or(VideoError::NoFrames)
    }

    pub(crate) fn latest_meta_at(
        &self,
        generation: u64,
        now: Instant,
    ) -> Result<FrameMeta, VideoError> {
        let state = self.snapshot.load();
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-06: 后端已明确进入硬故障时直接返回故障，避免无意义的延迟解码。
        if let Phase::Failed(error) = &state.phase {
            return Err(error.clone());
        }
        // SPEC-06: 仅执行与 status_at 相同的 250ms 节流存活探查，避免每 16ms 轮询都强制解码 MJPG。
        let state = self.ensure_materialized(generation, now, false, true);
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        if let Some(error) = self.hard_fault_for(&state, now) {
            return Err(error);
        }
        // 损坏的 pending 可能在尚未解码时先被公告、随后物化失败被丢弃；`/live` 仍按实际编码成功的帧返回。
        if let Some(pending) = state.pending.as_ref()
            && state
                .current
                .as_ref()
                .is_none_or(|cur| pending.frame_seq > cur.frame_seq)
            && !matches!(pending.decoded.get(), Some(None))
        {
            return Ok(FrameMeta {
                key: FrameKey {
                    video_generation: pending.video_generation,
                    frame_id: pending.frame_id,
                },
                frame_seq: pending.frame_seq,
                captured_at_ms: pending.captured_at_ms,
                width: pending.width,
                height: pending.height,
            });
        }
        state
            .current
            .as_deref()
            .map(FrameMeta::of)
            .ok_or(VideoError::NoFrames)
    }

    /// 供预览线程取得当前代最新可读帧源：门控与 `latest_meta_at` 一致，尚未物化的 MJPG 保持 `Pending`。
    fn latest_source(&self, generation: u64) -> Result<PreviewBacking, VideoError> {
        let now = Instant::now();
        let state = self.snapshot.load();
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-06: 后端已明确进入硬故障时直接返回故障，避免无意义的延迟解码。
        if let Phase::Failed(error) = &state.phase {
            return Err(error.clone());
        }
        let state = self.ensure_materialized(generation, now, false, true);
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        if let Some(error) = self.hard_fault_for(&state, now) {
            return Err(error);
        }
        if let Some(pending) = state.pending.as_ref()
            && state
                .current
                .as_ref()
                .is_none_or(|cur| pending.frame_seq > cur.frame_seq)
        {
            match pending.decoded.get() {
                // 已解码成功则直接复用原帧，走常规缩放编码路径。
                Some(Some(raw)) => return Ok(PreviewBacking::Raw(raw.clone())),
                // 已知解码失败则跳过，回退到上一有效帧。
                Some(None) => {}
                // 尚未解码则保留 Pending，允许预览线程走 WIC 缩小解码。
                None => return Ok(PreviewBacking::Pending(pending.clone())),
            }
        }
        state
            .current
            .clone()
            .map(PreviewBacking::Raw)
            .ok_or(VideoError::NoFrames)
    }
}

impl FrameHub for LatestFrameHub {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.publish_raw_at(frame, Instant::now())
    }

    fn frame_wake(&self) -> Option<&FrameWake> {
        Some(&self.wake)
    }

    fn on_publish(
        &self,
        generation: u64,
        run: PublishHook,
    ) -> Result<Option<PublishGuard<'_>>, VideoError> {
        let mut hooks = self.hooks.lock().unwrap();
        // SPEC-06：锁内交付当前代的可读首帧，断流保护保留的末帧不能送给实时观察。
        match self.latest(generation) {
            Ok(frame) => run(&frame),
            Err(VideoError::NoFrames) => {}
            Err(error) => return Err(error),
        }
        let hook = Arc::new(Hook { generation, run });
        hooks.push(hook.clone());
        Ok(Some(PublishGuard { hub: self, hook }))
    }

    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.latest_at(generation, Instant::now())
    }

    fn latest_meta(&self, generation: u64) -> Result<FrameMeta, VideoError> {
        self.latest_meta_at(generation, Instant::now())
    }

    fn hard_fault(&self, expected_gen: u64) -> Option<VideoError> {
        self.hard_fault_at_time(expected_gen, Instant::now())
    }

    fn last_valid_frame(&self, expected_gen: u64) -> Option<Arc<RawFrame>> {
        let state = self.ensure_materialized(expected_gen, Instant::now(), true, true);
        if state.generation == expected_gen {
            state.current.clone()
        } else {
            None
        }
    }
}

impl PinnedFrames for LatestFrameHub {
    fn pin(&self, frame: Arc<RawFrame>) -> Result<FrameKey, VideoError> {
        let key = frame.key();
        let mut pins = self.pins.lock().unwrap();
        let generation = self.generation();
        if key.video_generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // 换代先原子发布，清理池子随后取得锁。并发 pin 可以先完成新代的初始化。
        if pins.generation != generation {
            pins.generation = generation;
            pins.expired_through = 0;
            pins.frames.clear();
        }
        if pins.frames.iter().any(|entry| entry.key() == key) {
            return Ok(key);
        }
        // 容量淘汰推进失效水位，防止迟到请求重新占用已被挤出的槽位。
        if key.frame_id <= pins.expired_through {
            return Err(VideoError::FrameExpired);
        }
        frame.validate_layout()?;
        pins.frames.push_back(frame);
        if pins.frames.len() > self.pin_capacity.get()
            && let Some(old) = pins.frames.pop_front()
        {
            pins.expired_through = pins.expired_through.max(old.frame_id);
        }
        Ok(key)
    }

    fn get(&self, key: FrameKey) -> Result<Arc<RawFrame>, VideoError> {
        let pins = self.pins.lock().unwrap();
        if key.video_generation != self.generation() || pins.generation != key.video_generation {
            return Err(VideoError::FrameExpired);
        }
        pins.frames
            .iter()
            .find(|frame| frame.key() == key)
            .cloned()
            .ok_or(VideoError::FrameExpired)
    }

    fn release(&self, key: FrameKey) {
        let mut pins = self.pins.lock().unwrap();
        if key.video_generation != self.generation() || pins.generation != key.video_generation {
            return;
        }
        if let Some(index) = pins.frames.iter().position(|frame| frame.key() == key) {
            // SPEC-15：静止画面可能始终只有同一帧，主动关闭画布后仍须允许再次抓拍。
            pins.frames.remove(index);
        }
    }
}

/// 每个读者拥有独立的读取进度。读者间共享像素与帧元数据。
pub struct RawSubscription {
    hub: Arc<LatestFrameHub>,
    generation: u64,
    seen: Option<u64>,
}

impl RawSubscription {
    /// 非阻塞读取当前代最新的未读帧。无新帧返回 `Ok(None)`，换代返回 `FrameExpired`。
    pub fn try_next(&mut self) -> Result<Option<Arc<RawFrame>>, VideoError> {
        let frame = match self.hub.latest(self.generation) {
            Ok(frame) => frame,
            Err(VideoError::NoFrames) => return Ok(None),
            Err(error) => return Err(error),
        };
        if self.seen == Some(frame.frame_seq) {
            return Ok(None);
        }
        self.seen = Some(frame.frame_seq);
        Ok(Some(frame))
    }
}

/// 预览帧关联的底层原图来源。纯预览 MJPG 保持 `Pending`，仅在需要原图（编辑/定格）时按需物化。
enum PreviewBacking {
    Raw(Arc<RawFrame>),
    Pending(Arc<PendingJpeg>),
}

impl std::fmt::Debug for PreviewBacking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw(raw) => f.debug_tuple("Raw").field(&raw.key()).finish(),
            Self::Pending(pending) => f
                .debug_tuple("Pending")
                .field(&FrameKey {
                    video_generation: pending.video_generation,
                    frame_id: pending.frame_id,
                })
                .finish(),
        }
    }
}

impl PreviewBacking {
    fn key(&self) -> FrameKey {
        match self {
            Self::Raw(raw) => raw.key(),
            Self::Pending(pending) => FrameKey {
                video_generation: pending.video_generation,
                frame_id: pending.frame_id,
            },
        }
    }

    fn frame_seq(&self) -> u64 {
        match self {
            Self::Raw(raw) => raw.frame_seq,
            Self::Pending(pending) => pending.frame_seq,
        }
    }

    fn captured_at_ms(&self) -> u64 {
        match self {
            Self::Raw(raw) => raw.captured_at_ms,
            Self::Pending(pending) => pending.captured_at_ms,
        }
    }

    fn source_size(&self) -> (u32, u32) {
        match self {
            Self::Raw(raw) => (raw.width, raw.height),
            Self::Pending(pending) => (pending.width, pending.height),
        }
    }
}

/// 某张原始帧对应的共享 JPEG。`width`/`height` 是 JPEG 的像素尺寸，`source_width`/`source_height` 是源画面尺寸，时间沿用原始帧时间。
#[derive(Debug)]
pub struct JpegFrame {
    pub key: FrameKey,
    pub frame_seq: u64,
    pub captured_at_ms: u64,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub bytes: Arc<[u8]>,
    backing: PreviewBacking,
    owner: Weak<LatestFrameHub>,
}

#[derive(Default)]
struct PreviewReaders {
    /// 按 `PREVIEW_MAX_EDGE_TIERS` 顺序记录各档位的在线读者数。
    tier_counts: [usize; PREVIEW_MAX_EDGE_TIERS.len()],
    generation: u64,
}

impl PreviewReaders {
    fn total(&self) -> usize {
        self.tier_counts.iter().sum()
    }

    fn max_edge(&self) -> Option<u32> {
        self.tier_counts
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, &count)| (count > 0).then_some(PREVIEW_MAX_EDGE_TIERS[index]))
    }

    fn clear(&mut self) {
        self.tier_counts = [0; PREVIEW_MAX_EDGE_TIERS.len()];
    }
}

struct Preview {
    readers: Mutex<PreviewReaders>,
    ready: Condvar,
    latest: ArcSwapOption<JpegFrame>,
    attempts: AtomicU64,
    closed: AtomicBool,
}

/// 按需 JPEG 预览订阅。析构最后一位读者时停止安排新的编码工作。
pub struct PreviewSubscription {
    hub: Arc<LatestFrameHub>,
    preview: Arc<Preview>,
    generation: u64,
    max_edge: u32,
    seen: Option<u64>,
}

impl PreviewSubscription {
    /// 非阻塞读取本代最新的未读 JPEG。换代返回 `FrameExpired`，尚无新图返回 `Ok(None)`。
    pub fn try_next(&mut self) -> Result<Option<Arc<JpegFrame>>, VideoError> {
        if self.hub.generation() != self.generation {
            return Err(VideoError::FrameExpired);
        }
        let frame = self.preview.latest.load_full().filter(|frame| {
            frame.key.video_generation == self.generation && self.seen != Some(frame.frame_seq)
        });
        if let Some(frame) = &frame {
            self.seen = Some(frame.frame_seq);
        }
        Ok(frame)
    }

    /// 等待本代 JPEG 的帧序号达到 `min_seq`。超时返回 `None`，换源返回 `FrameExpired`。
    /// 已经完成的 JPEG 立即返回，其余读者在编码完成时一起唤醒。
    pub fn wait_at_least(
        &self,
        min_seq: u64,
        timeout: Duration,
    ) -> Result<Option<Arc<JpegFrame>>, VideoError> {
        let start = Instant::now();
        let mut readers = self.preview.readers.lock().unwrap();
        loop {
            if self.hub.generation() != self.generation {
                return Err(VideoError::FrameExpired);
            }
            if let Some(frame) = self.preview.latest.load_full()
                && frame.key.video_generation == self.generation
                && frame.frame_seq >= min_seq
            {
                return Ok(Some(frame));
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Ok(None);
            }
            (readers, _) = self.preview.ready.wait_timeout(readers, remaining).unwrap();
        }
    }

    /// 取得本订阅读取的 JPEG 所对应的原帧。旧代及其他采集会话的帧返回 `FrameExpired`；
    /// 延迟 MJPG 物化失败返回 `InvalidFrame`。
    pub fn raw_frame(&self, frame: &JpegFrame) -> Result<Arc<RawFrame>, VideoError> {
        if frame.key.video_generation != self.generation
            || self.hub.generation() != self.generation
            || !Weak::ptr_eq(&Arc::downgrade(&self.hub), &frame.owner)
        {
            return Err(VideoError::FrameExpired);
        }
        match &frame.backing {
            PreviewBacking::Raw(raw) => Ok(raw.clone()),
            PreviewBacking::Pending(pending) => {
                pending.materialize().ok_or(VideoError::InvalidFrame)
            }
        }
    }

    /// 保存这张预览对应的原始帧。即使最新帧已更新，仍可定格当前显示的原图。
    /// 换代或原帧已被容量淘汰时返回 `FrameExpired`。
    pub fn pin_frame(&self, frame: &JpegFrame) -> Result<FrameKey, VideoError> {
        self.hub.pin(self.raw_frame(frame)?)
    }
}

impl Drop for PreviewSubscription {
    fn drop(&mut self) {
        let mut readers = self.preview.readers.lock().unwrap();
        if readers.generation != self.generation {
            return;
        }
        // 保留本代最后一张 JPEG，供下个窗口或下一次单图请求复用。
        let index = preview_tier_index(self.max_edge);
        readers.tier_counts[index] -= 1;
    }
}

fn encode_preview(hub: Weak<LatestFrameHub>, preview: Arc<Preview>, period: Duration, quality: u8) {
    let mut buffer = PreviewBuffer::default();
    let mut seen: Option<(u64, u64)> = None;
    let mut next_encode = Instant::now();
    while !preview.closed.load(Ordering::Acquire) {
        let Some(hub) = hub.upgrade() else { break };
        let active = {
            let readers = preview.readers.lock().unwrap();
            readers.max_edge().map(|_| readers.generation)
        };
        let Some(generation) = active.filter(|generation| *generation == hub.generation()) else {
            // 无订阅时释放采样缓冲并停止调度。下个读者负责唤醒线程。
            buffer = PreviewBuffer::default();
            thread::park();
            continue;
        };
        // 新读者会提前唤醒线程，仍须遵守各窗口共用的编码周期。
        let remaining = next_encode.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            thread::park_timeout(remaining);
            continue;
        }
        // 同代按 frame_seq 严格递增去重，避免损坏 pending 回退到旧 current 时把预览画面倒退。
        if let Ok(source) = hub.latest_source(generation)
            && seen.is_none_or(|(seen_gen, seq)| seen_gen != generation || source.frame_seq() > seq)
        {
            let Some(max_edge) = ({
                let readers = preview.readers.lock().unwrap();
                if readers.generation != generation || hub.generation() != generation {
                    None
                } else {
                    readers.max_edge().inspect(|_| {
                        preview.attempts.fetch_add(1, Ordering::Relaxed);
                    })
                }
            }) else {
                continue;
            };
            let key = source.key();
            let frame_seq = source.frame_seq();
            let captured_at_ms = source.captured_at_ms();
            let (source_width, source_height) = source.source_size();
            seen = Some((generation, frame_seq));
            next_encode = Instant::now() + period;
            let encoded = match source {
                PreviewBacking::Raw(frame) => {
                    preview_jpeg_sized(&frame, max_edge, quality, &mut buffer)
                        .ok()
                        .map(|(bytes, width, height)| {
                            (bytes, width, height, PreviewBacking::Raw(frame))
                        })
                }
                PreviewBacking::Pending(pending) => {
                    match preview_jpeg_from_pending(&pending, max_edge, quality, &mut buffer) {
                        Ok((bytes, width, height)) => {
                            Some((bytes, width, height, PreviewBacking::Pending(pending)))
                        }
                        Err(_) => pending.materialize().and_then(|raw| {
                            preview_jpeg_sized(&raw, max_edge, quality, &mut buffer)
                                .ok()
                                .map(|(bytes, width, height)| {
                                    (bytes, width, height, PreviewBacking::Raw(raw))
                                })
                        }),
                    }
                }
            };
            if let Some((bytes, width, height, backing)) = encoded {
                let readers = preview.readers.lock().unwrap();
                if readers.generation == generation && hub.generation() == generation {
                    preview.latest.store(Some(Arc::new(JpegFrame {
                        key,
                        frame_seq,
                        captured_at_ms,
                        width,
                        height,
                        source_width,
                        source_height,
                        bytes,
                        backing,
                        owner: Arc::downgrade(&hub),
                    })));
                    preview.ready.notify_all();
                }
            }
        } else {
            thread::park_timeout(period);
        }
    }
}

struct Running {
    cancel: CaptureCancellation,
    source_cancel: Option<CaptureCancellation>,
    deadline: Arc<OnceLock<(Instant, Duration)>>,
    worker: Worker,
}

/// 持有单个采集会话及独立的预览线程，负责源切换、取消和限时等待释放。
pub struct VideoCapture {
    hub: Arc<LatestFrameHub>,
    preview: Arc<Preview>,
    preview_worker: JoinHandle<()>,
    running: Option<Running>,
    last_stop: Option<Result<(), VideoError>>,
}

impl VideoCapture {
    /// 初始化空会话，预览 FPS 取 1 至 240，JPEG 质量取 1 至 100。
    /// 创建线程失败或参数超界时返回 `Backend`。
    pub fn new(
        pin_capacity: NonZeroUsize,
        preview_fps: u32,
        jpeg_quality: u8,
    ) -> Result<Self, VideoError> {
        if !(1..=240).contains(&preview_fps) || !(1..=100).contains(&jpeg_quality) {
            return Err(VideoError::Backend("无效的 JPEG 预览帧率或质量".into()));
        }
        let hub = Arc::new(LatestFrameHub::new(pin_capacity));
        let preview = Arc::new(Preview {
            readers: Mutex::default(),
            ready: Condvar::new(),
            latest: ArcSwapOption::empty(),
            attempts: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&hub);
        let encoder = preview.clone();
        let period = Duration::from_secs_f64(1.0 / f64::from(preview_fps));
        let preview_worker = spawn("video-preview", move || {
            encode_preview(weak, encoder, period, jpeg_quality)
        })?;
        Ok(Self {
            hub,
            preview,
            preview_worker,
            running: None,
            last_stop: None,
        })
    }

    /// 取得公开的帧总线和定格池。消费者应通过所需 trait 读取。
    pub fn hub(&self) -> Arc<LatestFrameHub> {
        self.hub.clone()
    }

    /// 将已打开的源连接到当前代数并启动读取。传入首帧时限，单位毫秒。
    /// 已有会话时返回 `Backend`。换源时先调用 `stop`，再打开并接入新源。
    pub fn start(
        &mut self,
        mut source: impl CaptureSource + 'static,
        first_frame_timeout_ms: u64,
    ) -> Result<u64, VideoError> {
        if self.running.is_some() {
            return Err(VideoError::Backend("视频源仍处于连接状态".into()));
        }
        let generation = self.hub.generation();
        let virtual_source = source.is_virtual();
        self.hub.set_virtual_generation(generation, virtual_source);
        self.hub.set_phase(
            generation,
            Phase::Active(Duration::from_millis(first_frame_timeout_ms)),
            Instant::now(),
        );
        let hub = self.hub.clone();
        let cancel = CaptureCancellation::default();
        let source_cancel = source.cancellation();
        let run_cancel = cancel.clone();
        let deadline = Arc::new(OnceLock::<(Instant, Duration)>::new());
        let run_deadline = deadline.clone();
        let worker = spawn("video-capture", move || {
            while !run_cancel.is_cancelled() {
                if virtual_source && hub.generation() != generation {
                    break;
                }
                let result = source.next_captured(CAPTURE_POLL_MS);
                // SPEC-06: 长时间阻塞的读取也由快照时钟封住，线程返回时不得覆盖超时原因。
                if run_cancel.is_cancelled() || hub.hard_fault(generation).is_some() {
                    break;
                }
                match result {
                    Ok(CapturedFrame(captured)) => {
                        let publish_result = match captured {
                            Captured::Raw(frame) => {
                                // 保留源的单调时间与序号。改代时仅复制帧头，共用像素缓冲区。
                                let frame = if frame.video_generation == generation {
                                    frame
                                } else {
                                    let mut header = Arc::unwrap_or_clone(frame);
                                    header.video_generation = generation;
                                    Arc::new(header)
                                };
                                hub.publish(frame)
                            }
                            Captured::Jpeg(pending) => {
                                let pending = if pending.video_generation == generation {
                                    pending
                                } else {
                                    Arc::new(pending.with_generation(generation))
                                };
                                hub.publish_pending(pending)
                            }
                        };
                        if publish_result == Err(VideoError::FrameExpired) {
                            break;
                        }
                    }
                    Err(VideoError::NoFrames) => {
                        // 原生源已等满取帧期限。直接重新等待，让到帧、故障和取消都能唤醒。
                        if !source.waits_on_no_frames() {
                            if virtual_source {
                                // SPEC-06：停机先换代再取消，先取版本再查代数，封住空读到登记间的竞态。
                                let version = hub.wake.version();
                                if hub.generation() != generation
                                    || hub.hard_fault(generation).is_some()
                                {
                                    break;
                                }
                                if source.wait_for_advance(&hub.wake, version) {
                                    continue;
                                }
                            }
                            run_cancel.wait(Duration::from_millis(1));
                        }
                    }
                    Err(error) => {
                        // SPEC-06: 保存本代后端错误并沿用最新帧缓存，纯倒计时也能停机，末帧仅供保护动作识别缩放。
                        hub.set_phase(generation, Phase::Failed(error), Instant::now());
                        break;
                    }
                }
            }
            let remaining = run_deadline
                .get()
                .map_or(FALLBACK_STOP_MS, |(begin, limit)| {
                    limit.saturating_sub(begin.elapsed()).as_millis() as u64
                });
            source.stop(remaining)
        })
        .inspect_err(|error| {
            self.hub
                .set_phase(generation, Phase::Failed(error.clone()), Instant::now())
        })?;
        self.last_stop = None;
        self.running = Some(Running {
            cancel,
            source_cancel,
            deadline,
            worker,
        });
        Ok(generation)
    }

    /// 订阅当前代的 JPEG（默认最长边 1280 像素）。预览只保留一张图，慢读者会跳过旧图。
    pub fn subscribe_preview(&self) -> PreviewSubscription {
        self.subscribe_preview_with_max_edge(DEFAULT_PREVIEW_MAX_EDGE)
    }

    /// 按指定最长边像素档位订阅当前代的 JPEG。多读者共存时按当前在线最大档位共享编码。
    pub fn subscribe_preview_with_max_edge(&self, max_edge: u32) -> PreviewSubscription {
        let index = preview_tier_index(max_edge);
        let tier = PREVIEW_MAX_EDGE_TIERS[index];
        let mut readers = self.preview.readers.lock().unwrap();
        let generation = self.hub.generation();
        if readers.generation != generation {
            readers.clear();
            readers.generation = generation;
            self.preview.ready.notify_all();
        }
        if readers.total() == 0 {
            self.preview_worker.thread().unpark();
        }
        readers.tier_counts[index] += 1;
        PreviewSubscription {
            hub: self.hub.clone(),
            preview: self.preview.clone(),
            generation,
            max_edge: tier,
            seen: None,
        }
    }

    /// 返回自创建以来安排的 JPEG 编码次数，含失败的尝试，可用于诊断按需编码。
    pub fn preview_encodes(&self) -> u64 {
        self.preview.attempts.load(Ordering::Relaxed)
    }

    /// 立即推进代数并请求停止。只在给定毫秒时限内等待释放。
    /// 超时返回 `StopTimedOut`，随后仍可尝试打开新源。重复调用返回同一次释放结果。
    pub fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        if let Some(run) = self.running.take() {
            let started = Instant::now();
            let limit = Duration::from_millis(timeout_ms);
            let generation = self.hub.advance_generation();
            {
                let mut readers = self.preview.readers.lock().unwrap();
                readers.clear();
                readers.generation = generation;
                self.preview.latest.store(None);
                self.preview.ready.notify_all();
            }
            let _ = run.deadline.set((started, limit));
            run.cancel.cancel();
            if let Some(signal) = run.source_cancel {
                signal.cancel();
            }
            // 旧代已失效，超过预算即分离采集线程，重复停止返回同一次回执。
            self.last_stop = Some(
                join_until(run.worker, limit.saturating_sub(started.elapsed()))
                    .unwrap_or(Err(VideoError::StopTimedOut)),
            );
        }
        self.last_stop.clone().unwrap_or(Ok(()))
    }
}

impl Drop for VideoCapture {
    fn drop(&mut self) {
        if self.running.is_some() {
            let _ = self.stop(0);
        }
        self.preview.closed.store(true, Ordering::Release);
        self.preview_worker.thread().unpark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::{Fault, SyntheticSource};

    #[cfg(windows)]
    #[test]
    fn registration_and_removal_are_ordered_with_publish_even_across_reconnect() {
        use crate::worker::tests::{LIMIT, frame};
        use std::sync::mpsc;

        for reconnect in [false, true] {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let (entered, blocked) = mpsc::channel();
            let (resume, gate) = mpsc::channel();
            let gate = Mutex::new(gate);
            let (old, old_seen) = mpsc::channel();
            let before = hub
                .on_publish(
                    1,
                    Box::new(move |f| {
                        if f.frame_seq == 11 {
                            entered.send(()).unwrap();
                            gate.lock().unwrap().recv_timeout(LIMIT).unwrap();
                        }
                        old.send((f.video_generation, f.frame_seq)).unwrap();
                    }),
                )
                .unwrap()
                .unwrap();
            hub.publish(frame(10)).unwrap();
            let (new, new_seen) = mpsc::channel();
            let version = hub.wake.version();
            thread::scope(|scope| {
                let publisher = scope.spawn(|| hub.publish(frame(11)).unwrap());
                blocked.recv_timeout(LIMIT).unwrap();
                // CAS 已生效，读快照无锁。注册、注销仍须等回调结束，通知版本也不能抢先变化。
                assert_eq!(hub.latest(1).unwrap().frame_seq, 11);
                assert_eq!(hub.wake.version(), version);
                assert!(hub.hooks.try_lock().is_err());
                let generation = if reconnect {
                    hub.advance_generation()
                } else {
                    1
                };
                let (start, ready) = mpsc::channel();
                let current = &hub;
                let reader = scope.spawn(move || {
                    start.send(()).unwrap();
                    current
                        .on_publish(
                            generation,
                            Box::new(move |f| new.send((f.video_generation, f.frame_seq)).unwrap()),
                        )
                        .unwrap()
                        .unwrap()
                });
                ready.recv_timeout(LIMIT).unwrap();
                resume.send(()).unwrap();
                publisher.join().unwrap();
                let after = reader.join().unwrap();
                let send = |seq| {
                    let mut next = frame(seq);
                    Arc::make_mut(&mut next).video_generation = generation;
                    hub.publish(next).unwrap();
                };
                send(12);
                drop(after);
                send(13);
                drop(before);
                send(14);
            });
            let mut old = vec![(1, 10), (1, 11)];
            let new = if reconnect {
                vec![(2, 12)]
            } else {
                old.extend([(1, 12), (1, 13)]);
                vec![(1, 11), (1, 12)]
            };
            assert_eq!(old_seen.try_iter().collect::<Vec<_>>(), old);
            assert_eq!(new_seen.try_iter().collect::<Vec<_>>(), new);
            assert!(hub.hooks.lock().unwrap().is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_publishers_deliver_every_success_once_in_order() {
        use crate::worker::tests::frame;
        use std::sync::mpsc;

        for writers in 2..=5 {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let (tx, observed) = mpsc::channel();
            let _guard = hub
                .on_publish(1, Box::new(move |f| tx.send(f.frame_seq).unwrap()))
                .unwrap()
                .unwrap();
            let mut accepted = thread::scope(|scope| {
                let mut workers = Vec::new();
                let hub = &hub;
                for offset in 1..=writers {
                    workers.push(scope.spawn(move || {
                        let mut accepted = Vec::new();
                        for i in 0..32 {
                            let seq = i * writers + offset;
                            match hub.publish(frame(seq)) {
                                Ok(()) => accepted.push(seq),
                                Err(VideoError::StaleFrame) => {}
                                other => panic!("发布错误 {other:?}"),
                            }
                        }
                        accepted
                    }));
                }
                workers
                    .into_iter()
                    .flat_map(|worker| worker.join().unwrap())
                    .collect::<Vec<_>>()
            });
            accepted.sort_unstable();
            assert_eq!(observed.try_iter().collect::<Vec<_>>(), accepted);
        }
    }

    #[test]
    fn spec06_all_readers_wake_on_publish_fault_or_generation_even_during_registration() {
        use std::{future::poll_fn, sync::mpsc, task::Poll};

        for event in ["发布", "换代", "硬故障", "取消"] {
            for readers in [1, 2, 4] {
                for early in 0..=readers {
                    let hub = LatestFrameHub::new(NonZeroUsize::MIN);
                    let wake = hub.frame_wake().unwrap();
                    let version = wake.version();
                    let (registered, ready) = mpsc::channel();
                    let (finished, results) = mpsc::channel();
                    let limit = Duration::from_secs(3);
                    thread::scope(|scope| {
                        for _ in 0..readers {
                            scope.spawn(|| {
                                // 取消 future 首次轮询时，帧通知已注册。返回 Pending 前后的通知都须生效。
                                let cancel = poll_fn(|cx| {
                                    registered.send(cx.waker().clone()).unwrap();
                                    Poll::Pending
                                });
                                finished
                                    .send(wake.wait(version, Duration::from_secs(15), cancel))
                                    .unwrap();
                            });
                        }
                        let mut handles = Vec::new();
                        for _ in 0..early {
                            handles.push(ready.recv_timeout(limit).unwrap());
                        }
                        match event {
                            "发布" => {
                                let mut source =
                                    SyntheticSource::color_bars("唤醒", 1, 8, 1, 30, Fault::None)
                                        .unwrap();
                                let frame = source.next_frame(100).unwrap();
                                hub.publish(frame.clone()).unwrap();
                                assert_eq!(hub.publish(frame), Err(VideoError::StaleFrame));
                            }
                            "换代" => assert_eq!(hub.advance_generation(), 2),
                            "硬故障" => hub.set_phase(
                                1,
                                Phase::Failed(VideoError::WindowClosed),
                                Instant::now(),
                            ),
                            _ => {
                                for _ in early..readers {
                                    handles.push(ready.recv_timeout(limit).unwrap());
                                }
                                for handle in handles {
                                    handle.wake();
                                }
                            }
                        }
                        for _ in 0..readers {
                            assert!(results.recv_timeout(limit).unwrap());
                        }
                    });
                    let changed = event != "取消";
                    assert_eq!(wake.version(), version + u64::from(changed));
                    assert_eq!(
                        wake.wait(version, Duration::ZERO, std::future::pending()),
                        changed
                    );
                    assert!(wake.wait(wake.version(), Duration::ZERO, std::future::ready(())));
                    if event == "硬故障" {
                        assert_eq!(hub.latest(1).unwrap_err(), VideoError::WindowClosed);
                    }
                }
            }
        }
    }

    #[test]
    fn spec06_virtual_pause_only_exempts_elapsed_wall_time() {
        for fault in [VideoError::SourceLost, VideoError::WindowClosed] {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let mut source = SyntheticSource::color_bars("虚拟", 1, 8, 1, 30, Fault::None).unwrap();
            hub.set_virtual_generation(1, true);
            hub.publish(source.next_frame(100).unwrap()).unwrap();
            hub.set_phase(1, Phase::Active(Duration::ZERO), Instant::now());
            let later = Instant::now() + RUNNING_FRAME_FAULT;
            assert_eq!(hub.hard_fault_for(&hub.snapshot.load(), later), None);
            let version = hub.wake.version();
            hub.set_phase(1, Phase::Failed(fault.clone()), Instant::now());
            assert_ne!(hub.wake.version(), version);
            assert_eq!(hub.latest(1).unwrap_err(), fault);
            assert_eq!(hub.hard_fault(1), Some(fault));
            assert!(hub.last_valid_frame(1).is_some());
            hub.advance_generation();
            assert_eq!(hub.latest(1).unwrap_err(), VideoError::FrameExpired);
        }
    }

    #[test]
    fn running_frame_fault_has_an_inclusive_five_second_boundary() {
        let mut source =
            SyntheticSource::color_bars("断流边界", 1, 64, 24, 60, Fault::None).unwrap();
        let now = Instant::now();
        let mut state = Snapshot {
            generation: 1,
            current: Some(source.next_frame(100).unwrap()),
            pending: None,
            updated: now,
            phase: Phase::Active(Duration::from_secs(1)),
        };
        for (age_ms, expected) in [
            (999, None),
            (1_000, None),
            (4_999, None),
            (5_000, Some(VideoError::NoFramesTimeout(5))),
            (6_100, Some(VideoError::NoFramesTimeout(5))),
        ] {
            assert_eq!(
                state.hard_fault_at(now + Duration::from_millis(age_ms)),
                expected
            );
        }
        // SPEC-06: 等待首帧和手动送帧没有「最近一张实时帧已断流」的事实。
        state.phase = Phase::Idle;
        assert!(state.hard_fault_at(now + Duration::from_secs(6)).is_none());
        state.phase = Phase::Active(Duration::from_secs(1));
        state.current = None;
        assert!(state.hard_fault_at(now + Duration::from_secs(6)).is_none());
    }

    fn encode_test_jpeg(width: u32, height: u32, seed: u8) -> Arc<[u8]> {
        use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                rgb.push((x.wrapping_mul(13) as u8).wrapping_add(seed));
                rgb.push((y.wrapping_mul(29) as u8).wrapping_add(seed));
                rgb.push(((x ^ y) as u8).wrapping_add(seed));
            }
        }
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .unwrap();
        Arc::from(jpeg)
    }

    fn make_pending_jpeg(
        seq: u64,
        generation: u64,
        width: u32,
        height: u32,
        data: Arc<[u8]>,
        received: Option<Instant>,
        counter: Arc<AtomicU64>,
    ) -> Arc<PendingJpeg> {
        let mut pending =
            PendingJpeg::new("mjpg-test", seq, generation, seq * 16, width, height, data);
        if let Some(at) = received {
            pending.received.set(at).unwrap();
        }
        pending.decode_counter = Some(counter);
        Arc::new(pending)
    }

    #[test]
    fn pending_mjpg_decodes_only_on_demand_and_once_across_concurrent_readers() {
        let jpeg = encode_test_jpeg(16, 12, 7);
        let counter = Arc::new(AtomicU64::new(0));
        let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
        // 连续发布 60 帧 pending 且无钩子、无读者时，不触发任何像素解码。
        for seq in 1..=60 {
            let pending = make_pending_jpeg(seq, 1, 16, 12, jpeg.clone(), None, counter.clone());
            hub.publish_pending(pending).unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 0);

        // 8 个读者并发调用 latest，只解码最新第 60 帧且全局仅解码 1 次。
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let frames: Vec<Arc<RawFrame>> = thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..8 {
                let hub = hub.clone();
                let barrier = barrier.clone();
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    hub.latest(1).unwrap()
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        for frame in &frames {
            assert_eq!(frame.frame_seq, 60);
            assert!(Arc::ptr_eq(frame, &frames[0]));
        }
    }

    #[test]
    fn pending_mjpg_with_hook_decodes_every_frame_matching_eager_bytes() {
        use crate::pixels::Pixels;
        use image::ImageFormat;
        use std::sync::mpsc;

        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        let counter = Arc::new(AtomicU64::new(0));
        let first_jpeg = encode_test_jpeg(16, 12, 1);
        // 注册钩子前挂入的 pending，在 on_publish 注册时也须物化并同步交付首帧。
        hub.publish_pending(make_pending_jpeg(
            1,
            1,
            16,
            12,
            first_jpeg.clone(),
            None,
            counter.clone(),
        ))
        .unwrap();
        assert_eq!(counter.load(Ordering::Relaxed), 0);

        let (tx, rx) = mpsc::channel();
        let _guard = hub
            .on_publish(
                1,
                Box::new(move |f| tx.send((f.frame_seq, f.bytes.as_ref().clone())).unwrap()),
            )
            .unwrap()
            .unwrap();
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        let mut expected = vec![(
            1_u64,
            Pixels::from_image(&first_jpeg, Some(ImageFormat::Jpeg))
                .unwrap()
                .bytes
                .as_ref()
                .clone(),
        )];
        for seq in 2..=6 {
            let jpeg = encode_test_jpeg(16, 12, seq as u8 * 17);
            expected.push((
                seq,
                Pixels::from_image(&jpeg, Some(ImageFormat::Jpeg))
                    .unwrap()
                    .bytes
                    .as_ref()
                    .clone(),
            ));
            hub.publish_pending(make_pending_jpeg(
                seq,
                1,
                16,
                12,
                jpeg,
                None,
                counter.clone(),
            ))
            .unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 6);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn undecodable_pending_mjpg_preserves_previous_frame_and_updated_time() {
        let good_1 = encode_test_jpeg(16, 12, 3);
        let good_3 = encode_test_jpeg(16, 12, 9);
        let corrupt: Arc<[u8]> = Arc::from([0xff, 0xd8, 0xff, 0xd9, 0x00, 0x01]);
        let counter = Arc::new(AtomicU64::new(0));
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        let t0 = Instant::now();
        hub.set_phase(1, Phase::Active(Duration::from_secs(1)), t0);

        hub.publish_pending(make_pending_jpeg(
            1,
            1,
            16,
            12,
            good_1,
            Some(t0 + Duration::from_millis(20)),
            counter.clone(),
        ))
        .unwrap();
        let first = hub.latest(1).unwrap();
        assert_eq!(first.frame_seq, 1);
        let updated_after_first = hub.snapshot.load().updated;
        assert_eq!(updated_after_first, t0 + Duration::from_millis(20));

        // 挂入损坏的 MJPG：latest 尝试物化失败后清除 pending，保留上一帧与原 updated。
        hub.publish_pending(make_pending_jpeg(
            2,
            1,
            16,
            12,
            corrupt,
            Some(t0 + Duration::from_millis(120)),
            counter.clone(),
        ))
        .unwrap();
        let still_first = hub.latest(1).unwrap();
        assert!(Arc::ptr_eq(&first, &still_first));
        assert_eq!(hub.snapshot.load().updated, updated_after_first);
        assert!(hub.snapshot.load().pending.is_none());

        // 后续有效帧正常发布，诊断序号出现 1 -> 3 空洞。
        hub.publish_pending(make_pending_jpeg(
            3,
            1,
            16,
            12,
            good_3,
            Some(t0 + Duration::from_millis(200)),
            counter.clone(),
        ))
        .unwrap();
        assert_eq!(hub.latest(1).unwrap().frame_seq, 3);
    }

    #[test]
    fn spec06_continuous_pending_with_status_polling_stays_live_and_throttles_decodes() {
        let jpeg = encode_test_jpeg(16, 12, 5);
        for (fps, duration_ms) in [(30_u64, 2_000_u64), (60, 2_000), (60, 1_000)] {
            let counter = Arc::new(AtomicU64::new(0));
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let t0 = Instant::now();
            hub.set_phase(1, Phase::Active(Duration::from_secs(1)), t0);

            let step_ms = 1_000 / fps;
            let total_frames = duration_ms / step_ms;
            for seq in 1..=total_frames {
                let at = t0 + Duration::from_millis(seq * step_ms);
                hub.publish_pending(make_pending_jpeg(
                    seq,
                    1,
                    16,
                    12,
                    jpeg.clone(),
                    Some(at),
                    counter.clone(),
                ))
                .unwrap();
                assert_eq!(hub.status_at(1, at), Ok(CaptureStatus::Live));
            }
            let max_decodes = duration_ms.div_ceil(250) + 1;
            let actual = counter.load(Ordering::Relaxed);
            assert!(
                actual <= max_decodes,
                "fps={fps} duration={duration_ms}ms actual={actual} > max={max_decodes}"
            );
        }
    }

    #[test]
    fn spec06_pending_stall_boundaries_match_eager_decoding_for_valid_and_corrupt_tail() {
        let good = encode_test_jpeg(16, 12, 11);
        let corrupt: Arc<[u8]> = Arc::from([0xff, 0xd8, 0xff, 0xd9, 0x00, 0x01]);
        let t0 = Instant::now();

        for tail_corrupt in [false, true] {
            let eager = LatestFrameHub::new(NonZeroUsize::MIN);
            let lazy = LatestFrameHub::new(NonZeroUsize::MIN);
            eager.set_phase(1, Phase::Active(Duration::from_secs(1)), t0);
            lazy.set_phase(1, Phase::Active(Duration::from_secs(1)), t0);

            let counter = Arc::new(AtomicU64::new(0));
            let t_prev = t0 + Duration::from_millis(50);
            let t_last = t0 + Duration::from_millis(120);

            // 第 1 帧有效。
            let p1 = make_pending_jpeg(1, 1, 16, 12, good.clone(), Some(t_prev), counter.clone());
            eager
                .publish_raw_at(p1.materialize().unwrap(), t_prev)
                .unwrap();
            lazy.publish_pending(make_pending_jpeg(
                1,
                1,
                16,
                12,
                good.clone(),
                Some(t_prev),
                counter.clone(),
            ))
            .unwrap();
            // 先让两边都物化第 1 帧，再挂入未物化的第 2 帧（末帧）模拟断流。
            assert_eq!(lazy.latest(1).unwrap().frame_seq, 1);

            let tail_bytes = if tail_corrupt {
                corrupt.clone()
            } else {
                good.clone()
            };
            let p2_eager = make_pending_jpeg(
                2,
                1,
                16,
                12,
                tail_bytes.clone(),
                Some(t_last),
                counter.clone(),
            );
            if let Some(frame) = p2_eager.materialize() {
                eager.publish_raw_at(frame, t_last).unwrap();
            }
            lazy.publish_pending(make_pending_jpeg(
                2,
                1,
                16,
                12,
                tail_bytes,
                Some(t_last),
                counter.clone(),
            ))
            .unwrap();

            let anchor = if tail_corrupt { t_prev } else { t_last };
            for offset_ms in [0, 100, 249, 250, 999, 1_000, 4_999, 5_000, 6_100] {
                let check_at = anchor + Duration::from_millis(offset_ms);
                assert_eq!(
                    lazy.status_at(1, check_at),
                    eager.status_at(1, check_at),
                    "tail_corrupt={tail_corrupt} offset={offset_ms}ms status mismatch"
                );
                assert_eq!(
                    lazy.hard_fault_at_time(1, check_at),
                    eager.hard_fault_at_time(1, check_at),
                    "tail_corrupt={tail_corrupt} offset={offset_ms}ms hard_fault mismatch"
                );
            }
        }

        // 后端明确故障后，last_valid_frame 仍须物化断流前挂入的末帧供停机保护使用。
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        let counter = Arc::new(AtomicU64::new(0));
        hub.set_phase(1, Phase::Active(Duration::from_secs(1)), t0);
        hub.publish_pending(make_pending_jpeg(
            1,
            1,
            16,
            12,
            good,
            Some(t0 + Duration::from_millis(30)),
            counter,
        ))
        .unwrap();
        hub.set_phase(
            1,
            Phase::Failed(VideoError::SourceLost),
            t0 + Duration::from_millis(40),
        );
        assert_eq!(hub.latest(1).unwrap_err(), VideoError::SourceLost);
        assert_eq!(hub.last_valid_frame(1).unwrap().frame_seq, 1);
    }

    #[test]
    fn latest_meta_matches_latest_on_valid_frames_and_throttles_like_status() {
        let jpeg_a = encode_test_jpeg(16, 12, 5);
        let jpeg_b = encode_test_jpeg(24, 16, 19);
        let raw_of = |seq: u64, generation: u64, at_ms: u64, w: u32, h: u32| {
            Arc::new(RawFrame {
                source_id: "raw".into(),
                frame_id: seq,
                frame_seq: seq,
                video_generation: generation,
                captured_at_ms: at_ms,
                width: w,
                height: h,
                pixel_format: crate::PixelFormat::Rgba8,
                planes: vec![crate::PlaneLayout {
                    offset: 0,
                    stride: w as usize * 4,
                }],
                bytes: Arc::new(vec![seq as u8; w as usize * h as usize * 4]),
            })
        };

        for seed in 1_u64..=12 {
            let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let mut next_u64 = || {
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                rng
            };

            let meta_hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let eager_hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let status_hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let meta_decodes = Arc::new(AtomicU64::new(0));
            let eager_decodes = Arc::new(AtomicU64::new(0));
            let status_decodes = Arc::new(AtomicU64::new(0));

            let mut now = Instant::now();
            let mut generation = 1_u64;
            let mut seq = 0_u64;
            let mut at_ms = 1_000_u64;
            for hub in [&meta_hub, &eager_hub, &status_hub] {
                hub.set_phase(generation, Phase::Active(Duration::from_secs(1)), now);
            }

            for step in 0..80 {
                let dt_ms = [0_u64, 16, 33, 120, 260, 1_100, 5_100][(next_u64() as usize) % 7];
                now += Duration::from_millis(dt_ms);
                at_ms += dt_ms;

                match (next_u64() as usize) % 10 {
                    // 发布有效 raw 帧
                    0..=2 => {
                        seq += 1;
                        let (w, h) = if step % 2 == 0 { (16, 12) } else { (24, 16) };
                        let frame = raw_of(seq, generation, at_ms, w, h);
                        let _ = meta_hub.publish_raw_at(frame.clone(), now);
                        let _ = eager_hub.publish_raw_at(frame.clone(), now);
                        let _ = status_hub.publish_raw_at(frame, now);
                    }
                    // 发布有效 pending MJPG 帧
                    3..=6 => {
                        seq += 1;
                        let (w, h, bytes) = if step % 2 == 0 {
                            (16, 12, jpeg_a.clone())
                        } else {
                            (24, 16, jpeg_b.clone())
                        };
                        let make = |counter: &Arc<AtomicU64>| {
                            let mut p = PendingJpeg::new(
                                "mjpg",
                                seq,
                                generation,
                                at_ms,
                                w,
                                h,
                                bytes.clone(),
                            );
                            let _ = p.received.set(now);
                            p.decode_counter = Some(counter.clone());
                            Arc::new(p)
                        };
                        let _ = meta_hub.publish_pending(make(&meta_decodes));
                        let _ = eager_hub.publish_pending(make(&eager_decodes));
                        let _ = status_hub.publish_pending(make(&status_decodes));
                    }
                    // 换代并重新激活
                    7 => {
                        generation = meta_hub.advance_generation();
                        assert_eq!(eager_hub.advance_generation(), generation);
                        assert_eq!(status_hub.advance_generation(), generation);
                        seq = 0;
                        for hub in [&meta_hub, &eager_hub, &status_hub] {
                            hub.set_phase(generation, Phase::Active(Duration::from_secs(1)), now);
                        }
                    }
                    // 置 Failed
                    8 => {
                        for hub in [&meta_hub, &eager_hub, &status_hub] {
                            hub.set_phase(generation, Phase::Failed(VideoError::SourceLost), now);
                        }
                    }
                    // 仅推进时间不发布
                    _ => {}
                }

                // 同时验证当前代与旧代的查询结果完全一致。
                for query_gen in [generation, generation.saturating_sub(1)] {
                    let meta_res = meta_hub.latest_meta_at(query_gen, now);
                    let eager_res = eager_hub
                        .latest_at(query_gen, now)
                        .map(|frame| FrameMeta::of(&frame));
                    let _ = status_hub.status_at(query_gen, now);
                    assert_eq!(
                        meta_res, eager_res,
                        "seed={seed} step={step} query_gen={query_gen} latest_meta 与 latest 不一致"
                    );
                }
            }

            assert!(
                meta_decodes.load(Ordering::Relaxed) <= status_decodes.load(Ordering::Relaxed),
                "seed={seed} latest_meta 解码次数 ({}) 超过 status ({})",
                meta_decodes.load(Ordering::Relaxed),
                status_decodes.load(Ordering::Relaxed),
            );
        }
    }

    #[test]
    fn pending_mjpg_scaled_preview_matches_full_decode_dimensions_psnr_and_fallback() {
        use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};

        // 合成 1080p 平滑渐变 JPEG，检验各档位缩小解码与全解码+缩放的尺寸一致性和 PSNR >= 30 dB。
        let jpeg_1080p: Arc<[u8]> = {
            let mut rgb = Vec::with_capacity(1920 * 1080 * 3);
            for y in 0..1080_u32 {
                for x in 0..1920_u32 {
                    rgb.push(((x * 255) / 1919) as u8);
                    rgb.push(((y * 255) / 1079) as u8);
                    rgb.push((((x + y) * 255) / (1919 + 1079)) as u8);
                }
            }
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, 85)
                .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
                .unwrap();
            Arc::from(out)
        };

        let mut fast_buf = PreviewBuffer::default();
        let mut ref_buf = PreviewBuffer::default();
        for max_edge in PREVIEW_MAX_EDGE_TIERS {
            let counter = Arc::new(AtomicU64::new(0));
            let mut pending = PendingJpeg::new(
                "scaled-test",
                1,
                1,
                100,
                1920,
                1080,
                jpeg_1080p.clone(),
            );
            pending.decode_counter = Some(counter.clone());

            #[cfg(windows)]
            {
                let (fast_bytes, fast_w, fast_h) =
                    preview_jpeg_from_pending(&pending, max_edge, 80, &mut fast_buf).unwrap();
                // 缩小解码路径不应触发全尺寸 materialize。
                assert_eq!(counter.load(Ordering::Relaxed), 0);

                let raw = pending.materialize().unwrap();
                assert_eq!(counter.load(Ordering::Relaxed), 1);
                let (ref_bytes, ref_w, ref_h) =
                    preview_jpeg_sized(&raw, max_edge, 80, &mut ref_buf).unwrap();
                assert_eq!((fast_w, fast_h), (ref_w, ref_h));

                let fast_img = image::load_from_memory_with_format(&fast_bytes, ImageFormat::Jpeg)
                    .unwrap()
                    .to_rgb8();
                let ref_img = image::load_from_memory_with_format(&ref_bytes, ImageFormat::Jpeg)
                    .unwrap()
                    .to_rgb8();
                assert_eq!(fast_img.dimensions(), (ref_w, ref_h));
                assert_eq!(ref_img.dimensions(), (ref_w, ref_h));

                let mse: f64 = fast_img
                    .as_raw()
                    .iter()
                    .zip(ref_img.as_raw())
                    .map(|(&a, &b)| {
                        let d = f64::from(a) - f64::from(b);
                        d * d
                    })
                    .sum::<f64>()
                    / fast_img.as_raw().len() as f64;
                let psnr = if mse <= 1e-12 {
                    100.0
                } else {
                    10.0 * (255.0_f64 * 255.0 / mse).log10()
                };
                assert!(
                    psnr >= 30.0,
                    "max_edge={max_edge} PSNR={psnr:.2} dB < 30 dB"
                );
            }
            #[cfg(not(windows))]
            {
                let _ = (max_edge, &mut fast_buf, &mut ref_buf, pending);
            }
        }

        // 端到端预览线程验证：纯预览不触发全尺寸解码，损坏帧保留上一张 JPEG，编辑会话 raw_frame 对齐 frame_id。
        // 使用轻量 320x180 避免 debug 模式首帧物化超过 250ms 存活探查窗口。
        let jpeg_small = encode_test_jpeg(320, 180, 17);
        let mut capture = VideoCapture::new(NonZeroUsize::new(2).unwrap(), 60, 80).unwrap();
        let hub = capture.hub();
        let generation = hub.generation();
        let sub = capture.subscribe_preview_with_max_edge(800);

        let counter_1 = Arc::new(AtomicU64::new(0));
        hub.publish_pending_jpeg_for_test(
            generation,
            1,
            320,
            180,
            jpeg_small.clone(),
            Some(counter_1.clone()),
        )
        .unwrap();
        let first = sub
            .wait_at_least(1, Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(first.key.frame_id, 1);
        assert_eq!((first.source_width, first.source_height), (320, 180));
        assert_eq!((first.width, first.height), (320, 180));

        // 连续发布第 2 帧有效 pending（250ms 存活探查窗口内不触发全尺寸物化）。
        let counter_2 = Arc::new(AtomicU64::new(0));
        hub.publish_pending_jpeg_for_test(
            generation,
            2,
            1920,
            1080,
            jpeg_1080p,
            Some(counter_2.clone()),
        )
        .unwrap();
        let second = sub
            .wait_at_least(2, Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(second.key.frame_id, 2);
        assert_eq!((second.source_width, second.source_height), (1920, 1080));
        assert_eq!((second.width, second.height), (800, 450));
        #[cfg(windows)]
        assert_eq!(
            counter_2.load(Ordering::Relaxed),
            0,
            "纯预览路径不应触发第 2 帧全尺寸解码"
        );

        // 发布损坏的第 3 帧 pending：不应覆盖第 2 帧预览。
        let corrupt: Arc<[u8]> = Arc::from([0xff, 0xd8, 0xff, 0xd9, 0x00, 0x01]);
        hub.publish_pending_jpeg_for_test(generation, 3, 1920, 1080, corrupt, None)
            .unwrap();
        assert!(
            sub.wait_at_least(3, Duration::from_millis(80))
                .unwrap()
                .is_none()
        );
        let retained = sub
            .wait_at_least(2, Duration::from_millis(50))
            .unwrap()
            .unwrap();
        assert_eq!(retained.key.frame_id, 2);

        // 编辑会话通过 raw_frame 按需取得原图，frame_id 必须与 JPEG 一致。
        let raw = sub.raw_frame(&second).unwrap();
        assert_eq!(raw.frame_id, second.key.frame_id);
        assert_eq!((raw.width, raw.height), (1920, 1080));
        #[cfg(windows)]
        assert_eq!(counter_2.load(Ordering::Relaxed), 1);

        drop(sub);
        capture.stop(2_000).unwrap();
    }

    #[test]
    #[ignore = "1080p MJPG 单帧缩小解码+编码 vs 全解码+原缩放基准，请以 --release --ignored --nocapture 运行"]
    fn bench_mjpg_scaled_decode_single_frame() {
        use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};

        let jpeg: Arc<[u8]> = {
            let rgb: Vec<u8> = (0..1920 * 1080 * 3)
                .map(|i| (i / 23 + i / 5760) as u8)
                .collect();
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, 80)
                .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
                .unwrap();
            Arc::from(out)
        };

        let rounds = 41_usize;
        let mut fast_buf = PreviewBuffer::default();
        let mut ref_buf = PreviewBuffer::default();
        for max_edge in [800_u32, 1280] {
            let mut fast_us = Vec::with_capacity(rounds);
            let mut ref_us = Vec::with_capacity(rounds);
            for round in 0..rounds {
                for first_fast in [round % 2 == 0, round % 2 != 0] {
                    let pending = PendingJpeg::new(
                        "bench-single",
                        round as u64 + 1,
                        1,
                        0,
                        1920,
                        1080,
                        jpeg.clone(),
                    );
                    if first_fast {
                        let start = Instant::now();
                        let (bytes, w, h) =
                            preview_jpeg_from_pending(&pending, max_edge, 80, &mut fast_buf)
                                .unwrap();
                        std::hint::black_box((bytes.len(), w, h));
                        fast_us.push(start.elapsed().as_micros());
                    } else {
                        let start = Instant::now();
                        let raw = pending.materialize().unwrap();
                        let (bytes, w, h) =
                            preview_jpeg_sized(&raw, max_edge, 80, &mut ref_buf).unwrap();
                        std::hint::black_box((bytes.len(), w, h));
                        ref_us.push(start.elapsed().as_micros());
                    }
                }
            }
            fast_us.sort_unstable();
            ref_us.sort_unstable();
            let fast_med = fast_us[rounds / 2];
            let ref_med = ref_us[rounds / 2];
            println!(
                "mjpg_single_frame max_edge={max_edge} n={rounds} scaled_decode_median_us={fast_med} full_decode_median_us={ref_med} speedup={:.2}x",
                ref_med as f64 / fast_med.max(1) as f64
            );
        }
    }

    #[test]
    #[ignore = "30/60 FPS 合成 1080p MJPG 按需解码基准，请以 --release --ignored --nocapture 运行"]
    fn bench_mjpg_demand() {
        #[cfg(windows)]
        use crate::capture_bench::process_metrics;
        #[cfg(not(windows))]
        fn process_metrics() -> (u64, usize, usize) {
            (0, 0, 0)
        }

        struct PacedMjpgSource {
            jpeg: Arc<[u8]>,
            period: Duration,
            next_due: Instant,
            seq: u64,
            generation: u64,
            counter: Arc<AtomicU64>,
            cancel: CaptureCancellation,
        }

        impl CaptureSource for PacedMjpgSource {
            fn cancellation(&self) -> Option<CaptureCancellation> {
                Some(self.cancel.clone())
            }

            fn waits_on_no_frames(&self) -> bool {
                true
            }

            fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
                match self.next_captured(timeout_ms)?.0 {
                    Captured::Raw(frame) => Ok(frame),
                    Captured::Jpeg(pending) => {
                        pending.materialize().ok_or(VideoError::InvalidFrame)
                    }
                }
            }

            fn next_captured(&mut self, timeout_ms: u64) -> Result<CapturedFrame, VideoError> {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    if self.cancel.is_cancelled() {
                        return Err(VideoError::SourceLost);
                    }
                    let now = Instant::now();
                    if now >= self.next_due {
                        self.seq += 1;
                        self.next_due += self.period;
                        if self.next_due < now {
                            self.next_due = now + self.period;
                        }
                        let mut pending = PendingJpeg::new(
                            "bench-mjpg",
                            self.seq,
                            self.generation,
                            crate::monotonic_ms(),
                            1920,
                            1080,
                            self.jpeg.clone(),
                        );
                        pending.decode_counter = Some(self.counter.clone());
                        return Ok(CapturedFrame(Captured::Jpeg(Arc::new(pending))));
                    }
                    let wait = self.next_due.min(deadline).saturating_duration_since(now);
                    if wait.is_zero() {
                        return Err(VideoError::NoFrames);
                    }
                    if self.cancel.wait(wait) {
                        return Err(VideoError::SourceLost);
                    }
                }
            }

            fn stop(&mut self, _: u64) -> Result<(), VideoError> {
                self.cancel.cancel();
                Ok(())
            }
        }

        // 与 bench_dshow_capture_1080p 同口径的平滑渐变 1080p 画面，避免高频噪点扭曲 JPEG 解码吞吐。
        let jpeg: Arc<[u8]> = {
            use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
            let rgb: Vec<u8> = (0..1920 * 1080 * 3)
                .map(|i| (i / 23 + i / 5760) as u8)
                .collect();
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, 80)
                .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
                .unwrap();
            Arc::from(out)
        };
        let duration = Duration::from_secs(2);
        for fps in [30_u32, 60] {
            for mode in [
                "no_reader",
                "status_poll_16ms",
                "latest_poll_16ms",
                "preview_30fps_800",
                "preview_30fps_1280",
                "with_hook",
            ] {
                let mut capture = VideoCapture::new(NonZeroUsize::new(2).unwrap(), 30, 80).unwrap();
                let hub = capture.hub();
                let generation = hub.generation();
                let counter = Arc::new(AtomicU64::new(0));
                let hooked = Arc::new(AtomicU64::new(0));
                let _preview = match mode {
                    "preview_30fps_800" => Some(capture.subscribe_preview_with_max_edge(800)),
                    "preview_30fps_1280" => Some(capture.subscribe_preview_with_max_edge(1280)),
                    _ => None,
                };
                let _hook = if mode == "with_hook" {
                    let hooked = hooked.clone();
                    hub.on_publish(
                        generation,
                        Box::new(move |_| {
                            hooked.fetch_add(1, Ordering::Relaxed);
                        }),
                    )
                    .unwrap()
                } else {
                    None
                };
                let source = PacedMjpgSource {
                    jpeg: jpeg.clone(),
                    period: Duration::from_secs_f64(1.0 / f64::from(fps)),
                    next_due: Instant::now(),
                    seq: 0,
                    generation,
                    counter: counter.clone(),
                    cancel: CaptureCancellation::default(),
                };
                let (cpu_before, _, _) = process_metrics();
                let started = Instant::now();
                capture.start(source, 5_000).unwrap();
                let poll_step = match mode {
                    "status_poll_16ms" | "latest_poll_16ms" => Duration::from_millis(16),
                    _ => Duration::from_millis(50),
                };
                while started.elapsed() < duration {
                    match mode {
                        "no_reader" => {
                            let _ = hub.status(generation);
                        }
                        "status_poll_16ms" => {
                            let _ = hub.latest_meta(generation);
                            let _ = hub.status(generation);
                        }
                        "latest_poll_16ms" => {
                            let _ = hub.latest(generation);
                            let _ = hub.status(generation);
                        }
                        _ => {}
                    }
                    thread::sleep(poll_step);
                }
                let elapsed = started.elapsed().as_secs_f64();
                let decodes = counter.load(Ordering::Relaxed);
                let (cpu_after, _, _) = process_metrics();
                let cpu_ms = cpu_after.saturating_sub(cpu_before) as f64 / 10_000.0;
                capture.stop(2_000).unwrap();
                println!(
                    "mjpg_demand fps={fps} mode={mode} elapsed={elapsed:.2}s decodes={decodes} decodes_per_sec={:.2} cpu_ms={cpu_ms:.1} preview_encodes={} hook_frames={}",
                    decodes as f64 / elapsed,
                    capture.preview_encodes(),
                    hooked.load(Ordering::Relaxed),
                );
            }
        }
    }

    #[test]
    fn mjpg_recycle_pool_never_mutates_held_frames_and_matches_fresh_decode() {
        use crate::pixels::Pixels;
        use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};

        // 构造 6 张不同像素内容的 JPEG，用于检验复用覆写不会污染任何被持有的历史帧。
        let jpegs: Vec<(Arc<[u8]>, Vec<u8>)> = (0u32..6)
            .map(|seed| {
                let w = 64u32;
                let h = 48u32;
                let rgb: Vec<u8> = (0..(w * h * 3) as usize)
                    .map(|i| ((i as u32 * (seed + 3) + seed * 41) & 0xff) as u8)
                    .collect();
                let mut encoded = Vec::new();
                JpegEncoder::new_with_quality(&mut encoded, 80)
                    .encode(&rgb, w, h, ExtendedColorType::Rgb8)
                    .unwrap();
                let expected = Pixels::from_image(&encoded, Some(ImageFormat::Jpeg))
                    .unwrap()
                    .bytes
                    .as_ref()
                    .clone();
                (Arc::from(encoded), expected)
            })
            .collect();

        let hub = LatestFrameHub::new(NonZeroUsize::new(2).unwrap());
        let generation = hub.generation();
        let mut held_frames: Vec<(Arc<RawFrame>, Vec<u8>)> = Vec::new();
        let mut held_bytes: Vec<(Arc<Vec<u8>>, Vec<u8>)> = Vec::new();
        let mut state = 0x1234_5678_u32;
        let mut next_u32 = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state
        };

        for seq in 1u64..=60 {
            let idx = (next_u32() as usize) % jpegs.len();
            let (jpeg, expected) = &jpegs[idx];
            let pending = Arc::new(PendingJpeg::new(
                "mjpg-test",
                seq,
                generation,
                seq * 16,
                64,
                48,
                jpeg.clone(),
            ));
            hub.publish_pending(pending).unwrap();
            let frame = hub.latest(generation).unwrap();
            assert_eq!(frame.bytes.as_slice(), expected.as_slice());

            // 随机决定是否保留整帧引用、仅保留 bytes 引用或立即释放。
            match next_u32() % 4 {
                0 => held_frames.push((frame, expected.clone())),
                1 => held_bytes.push((frame.bytes.clone(), expected.clone())),
                _ => drop(frame),
            }
            // 随机释放部分历史引用。
            if !held_frames.is_empty() && next_u32() % 3 == 0 {
                let i = (next_u32() as usize) % held_frames.len();
                held_frames.swap_remove(i);
            }
            if !held_bytes.is_empty() && next_u32() % 3 == 0 {
                let i = (next_u32() as usize) % held_bytes.len();
                held_bytes.swap_remove(i);
            }
            // 每步均断言所有仍被持有的历史帧与字节缓冲未被改写。
            for (kept, snapshot) in &held_frames {
                assert_eq!(kept.bytes.as_slice(), snapshot.as_slice());
            }
            for (kept, snapshot) in &held_bytes {
                assert_eq!(kept.as_slice(), snapshot.as_slice());
            }
        }

        // 清空所有读者引用后，连续发布并解码应复用回收池中的同一像素缓冲地址。
        held_frames.clear();
        held_bytes.clear();
        let mut seen_ptrs = Vec::new();
        for seq in 61u64..=66 {
            let (jpeg, expected) = &jpegs[(seq as usize) % jpegs.len()];
            let pending = Arc::new(PendingJpeg::new(
                "mjpg-test",
                seq,
                generation,
                seq * 16,
                64,
                48,
                jpeg.clone(),
            ));
            hub.publish_pending(pending).unwrap();
            let frame = hub.latest(generation).unwrap();
            assert_eq!(frame.bytes.as_slice(), expected.as_slice());
            seen_ptrs.push(frame.bytes.as_ptr());
        }
        let reused = seen_ptrs
            .iter()
            .enumerate()
            .any(|(i, p)| seen_ptrs[..i].contains(p));
        assert!(reused, "无读者持有时后续 MJPG 解码应复用已回收的缓冲");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "对比 1080p MJPG 无复用新分配与 LatestFrameHub 缓冲复用解码的耗时及堆申请，使用 release 运行"]
    fn bench_hub_mjpg_recycle_1080p() {
        use crate::{capture_bench::allocations, pixels::Pixels};
        use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};
        use std::hint::black_box;

        // 与 bench_dshow_capture_1080p 同口径的 1080p 平滑渐变 JPEG。
        let pixels = 1920 * 1080;
        let rgb: Vec<u8> = (0..pixels * 3).map(|i| (i / 23 + i / 5760) as u8).collect();
        let mut encoded = Vec::new();
        JpegEncoder::new_with_quality(&mut encoded, 80)
            .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
            .unwrap();
        let jpeg: Arc<[u8]> = Arc::from(encoded);

        let hub = LatestFrameHub::new(NonZeroUsize::new(2).unwrap());
        let generation = hub.generation();
        let mut seq = 0u64;
        let mut decode_reused = || {
            seq += 1;
            let pending = Arc::new(PendingJpeg::new(
                "bench-mjpg",
                seq,
                generation,
                seq * 16,
                1920,
                1080,
                jpeg.clone(),
            ));
            hub.publish_pending(pending).unwrap();
            hub.latest(generation).unwrap()
        };
        // 预热两帧使回收池稳定。
        let _ = decode_reused();
        let _ = decode_reused();

        let (_, fresh_calls, fresh_bytes) = allocations(|| {
            Arc::new(
                Pixels::from_image(&jpeg, Some(ImageFormat::Jpeg))
                    .unwrap()
                    .frame("bench", 1, 1, 0),
            )
        });
        let (_, reuse_calls, reuse_bytes) = allocations(&mut decode_reused);

        let mut fresh = [0.0; 15];
        let mut reused = [0.0; 15];
        for i in 0..15 {
            for idx in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                if idx == 0 {
                    let f = Arc::new(
                        Pixels::from_image(&jpeg, Some(ImageFormat::Jpeg))
                            .unwrap()
                            .frame("bench", 1, 1, 0),
                    );
                    black_box(f);
                    fresh[i] = start.elapsed().as_secs_f64() * 1000.0;
                } else {
                    let f = decode_reused();
                    black_box(f);
                    reused[i] = start.elapsed().as_secs_f64() * 1000.0;
                }
            }
        }
        fresh.sort_by(f64::total_cmp);
        reused.sort_by(f64::total_cmp);
        println!(
            "hub DS/MJPG 1080p n=15 median/max ms fresh={:.3}/{:.3} reused={:.3}/{:.3} speedup={:.2}x allocs={fresh_calls}->{reuse_calls} alloc_B={fresh_bytes}->{reuse_bytes}",
            fresh[7],
            fresh[14],
            reused[7],
            reused[14],
            fresh[7] / reused[7],
        );
    }

    #[cfg(all(windows, feature = "capture-bench"))]
    #[test]
    fn successful_publications_survive_cursor_gaps_and_generation_changes() {
        use crate::worker::tests::frame;

        for seq in [2, 3, 8] {
            let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let mut cursor = hub.subscribe();
            hub.bench_record_publications(8);
            let first = frame(1);
            hub.publish(first.clone()).unwrap();
            let at = hub.bench_publications()[0].unwrap();
            assert_eq!(hub.publish(first), Err(VideoError::StaleFrame));
            let mut second = frame(seq);
            Arc::make_mut(&mut second).frame_id += 10;
            hub.publish(second).unwrap();
            assert_eq!(cursor.try_next().unwrap().unwrap().frame_seq, seq);
            let times = hub.bench_publications();
            assert_eq!(times[0], Some(at));
            assert_eq!(times[seq as usize - 1], Some(hub.snapshot.load().updated));
            assert_eq!(times.iter().flatten().count(), 2);
            let mut next = frame(4);
            Arc::make_mut(&mut next).video_generation = hub.advance_generation();
            assert_eq!(hub.publish(frame(5)), Err(VideoError::FrameExpired));
            hub.publish(next).unwrap();
            assert_eq!(hub.bench_publications(), times);
        }
    }
}

#[cfg(all(windows, feature = "capture-bench"))]
#[derive(Debug)]
struct PublicationLog {
    generation: u64,
    times: Vec<OnceLock<Instant>>,
}

#[cfg(all(windows, feature = "capture-bench"))]
impl LatestFrameHub {
    /// 在首帧前为本代序号 1 至 `count` 开启发布计时。每条基准总线只能开启一次。
    #[doc(hidden)]
    pub fn bench_record_publications(&self, count: usize) {
        self.publications
            .set(PublicationLog {
                generation: self.generation(),
                times: vec![OnceLock::new(); count],
            })
            .expect("重复开启发布计时");
    }

    /// 停止采集后按帧序号读取成功发布的单调时刻，未发布的序号为 `None`。
    #[doc(hidden)]
    pub fn bench_publications(&self) -> Vec<Option<Instant>> {
        let log = self.publications.get().expect("尚未开启发布计时");
        log.times.iter().map(|time| time.get().copied()).collect()
    }
}
