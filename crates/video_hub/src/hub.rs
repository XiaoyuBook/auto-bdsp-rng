use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};

use crate::{
    CaptureCancellation, CaptureSource, FrameHub, FrameKey, PinnedFrames, RawFrame, VideoError,
    pixels::{PreviewBuffer, preview_jpeg, preview_size},
    worker::{Worker, join_until, spawn},
};

const RUNNING_FRAME_TIMEOUT: Duration = Duration::from_secs(1);
const RUNNING_FRAME_FAULT: Duration = Duration::from_secs(5);
const CAPTURE_POLL_MS: u64 = 20;
const FALLBACK_STOP_MS: u64 = 1500;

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

/// 基于原子快照的帧总线和有界定格帧池。帧发布与最新帧的读取不拿定格池锁。
pub struct LatestFrameHub {
    snapshot: ArcSwap<Snapshot>,
    pin_capacity: NonZeroUsize,
    pins: Mutex<PinState>,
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
                updated: Instant::now(),
                phase: Phase::Idle,
            }),
            pin_capacity,
            pins: Mutex::new(PinState {
                generation: 1,
                expired_through: 0,
                frames: VecDeque::new(),
            }),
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
                updated: Instant::now(),
                phase: Phase::Idle,
            })
        });
        let generation = previous.generation + 1;
        let mut pins = self.pins.lock().unwrap();
        if pins.generation < generation {
            pins.generation = generation;
            pins.expired_through = 0;
            pins.frames.clear();
        }
        generation
    }

    /// 读取给定代数的当前状态。首次等待与无帧时限均由单调时钟计算。
    pub fn status(&self, generation: u64) -> Result<CaptureStatus, VideoError> {
        let state = self.snapshot.load();
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        if let Some(error) = state.hard_fault_at(Instant::now()) {
            return Ok(CaptureStatus::Failed(error));
        }
        Ok(match &state.phase {
            Phase::Idle if state.current.is_none() => CaptureStatus::Idle,
            Phase::Active(first_timeout) if state.current.is_none() => {
                if state.updated.elapsed() >= *first_timeout {
                    CaptureStatus::NoFrames
                } else {
                    CaptureStatus::WaitingForFirstFrame
                }
            }
            _ if state.updated.elapsed() >= RUNNING_FRAME_TIMEOUT => CaptureStatus::NoFrames,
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
        self.snapshot.rcu(|old| {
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
    }
}

impl FrameHub for LatestFrameHub {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        let received = Instant::now();
        frame.validate_layout()?;
        loop {
            let current = self.snapshot.load();
            // SPEC-06: 超时后即使后端迟到一帧也不能重开放行，缓存末帧必须留给保护动作。
            if frame.video_generation != current.generation
                || current.hard_fault_at(received).is_some()
            {
                return Err(VideoError::FrameExpired);
            }
            if current.current.as_ref().is_some_and(|old| {
                old.frame_seq >= frame.frame_seq || old.frame_id >= frame.frame_id
            }) {
                return Err(VideoError::StaleFrame);
            }
            let next = Arc::new(Snapshot {
                current: Some(frame.clone()),
                updated: received,
                ..(**current).clone()
            });
            let previous = self.snapshot.compare_and_swap(&current, next);
            if Arc::ptr_eq(&previous, &current) {
                #[cfg(all(windows, feature = "capture-bench"))]
                if let Some(log) = self.publications.get()
                    && log.generation == frame.video_generation
                    && (1..=log.times.len() as u64).contains(&frame.frame_seq)
                {
                    // 成功发布后记录该次快照的入口时刻。慢读者跳过的帧也要计入发布延迟。
                    log.times[frame.frame_seq as usize - 1]
                        .set(received)
                        .unwrap();
                }
                return Ok(());
            }
        }
    }

    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        let state = self.snapshot.load();
        if state.generation != generation {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-06: 采集卡掉线或窗口关闭后不能把缓存帧交给实时流程，避免误以为只是取帧超时。
        if let Some(error) = state.hard_fault_at(Instant::now()) {
            return Err(error);
        }
        state.current.clone().ok_or(VideoError::NoFrames)
    }

    fn hard_fault(&self, expected_gen: u64) -> Option<VideoError> {
        let state = self.snapshot.load();
        if state.generation != expected_gen {
            return None;
        }
        state.hard_fault_at(Instant::now())
    }

    fn last_valid_frame(&self, expected_gen: u64) -> Option<Arc<RawFrame>> {
        let state = self.snapshot.load();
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
        // 失效高水位有界。旧于已淘汰或释放帧号的未定格帧也不再接受。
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
            pins.frames.remove(index);
            pins.expired_through = pins.expired_through.max(key.frame_id);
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

/// 某张原始帧对应的共享 JPEG。宽高是 JPEG 的像素尺寸，时间沿用原始帧时间。
#[derive(Debug)]
pub struct JpegFrame {
    pub key: FrameKey,
    pub frame_seq: u64,
    pub captured_at_ms: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: Arc<[u8]>,
    raw: Arc<RawFrame>,
    owner: Weak<LatestFrameHub>,
}

#[derive(Default)]
struct PreviewReaders {
    count: usize,
    generation: u64,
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

    /// 取得本订阅读取的 JPEG 所对应的原帧。旧代及其他采集会话的帧返回 `FrameExpired`。
    pub fn raw_frame(&self, frame: &JpegFrame) -> Result<Arc<RawFrame>, VideoError> {
        if frame.key.video_generation != self.generation
            || self.hub.generation() != self.generation
            || !Weak::ptr_eq(&Arc::downgrade(&self.hub), &frame.owner)
        {
            return Err(VideoError::FrameExpired);
        }
        Ok(frame.raw.clone())
    }

    /// 保存这张预览对应的原始帧。即使最新帧已更新，仍可定格当前显示的原图。
    /// 换代或原始帧标识已释放时返回 `FrameExpired`。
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
        readers.count -= 1;
    }
}

fn encode_preview(hub: Weak<LatestFrameHub>, preview: Arc<Preview>, period: Duration, quality: u8) {
    let mut buffer = PreviewBuffer::default();
    let mut seen = None;
    let mut next_encode = Instant::now();
    while !preview.closed.load(Ordering::Acquire) {
        let Some(hub) = hub.upgrade() else { break };
        let active = {
            let readers = preview.readers.lock().unwrap();
            (readers.count > 0).then_some(readers.generation)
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
        if let Ok(frame) = hub.latest(generation)
            && seen != Some(frame.key())
        {
            {
                let readers = preview.readers.lock().unwrap();
                if readers.count == 0
                    || readers.generation != generation
                    || hub.generation() != generation
                {
                    continue;
                }
                preview.attempts.fetch_add(1, Ordering::Relaxed);
            }
            seen = Some(frame.key());
            next_encode = Instant::now() + period;
            if let Ok(bytes) = preview_jpeg(&frame, quality, &mut buffer) {
                let readers = preview.readers.lock().unwrap();
                if readers.generation == generation && hub.generation() == generation {
                    let (width, height) = preview_size(frame.width, frame.height);
                    preview.latest.store(Some(Arc::new(JpegFrame {
                        key: frame.key(),
                        frame_seq: frame.frame_seq,
                        captured_at_ms: frame.captured_at_ms,
                        width,
                        height,
                        bytes,
                        raw: frame,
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
                let result = source.next_frame(CAPTURE_POLL_MS);
                // SPEC-06: 长时间阻塞的读取也由快照时钟封住，线程返回时不得覆盖超时原因。
                if run_cancel.is_cancelled() || hub.hard_fault(generation).is_some() {
                    break;
                }
                match result {
                    Ok(frame) => {
                        // 保留源的单调时间与序号。改代时仅复制帧头，共用像素缓冲区。
                        let frame = if frame.video_generation == generation {
                            frame
                        } else {
                            let mut header = Arc::unwrap_or_clone(frame);
                            header.video_generation = generation;
                            Arc::new(header)
                        };
                        if hub.publish(frame) == Err(VideoError::FrameExpired) {
                            break;
                        }
                    }
                    Err(VideoError::NoFrames) => {
                        // 原生源已等满取帧期限。直接重新等待，让到帧、故障和取消都能唤醒。
                        if !source.waits_on_no_frames() {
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

    /// 订阅当前代的 JPEG。预览只保留一张图，慢读者会跳过旧图。
    pub fn subscribe_preview(&self) -> PreviewSubscription {
        let mut readers = self.preview.readers.lock().unwrap();
        let generation = self.hub.generation();
        if readers.generation != generation {
            readers.count = 0;
            readers.generation = generation;
            self.preview.ready.notify_all();
        }
        if readers.count == 0 {
            self.preview_worker.thread().unpark();
        }
        readers.count += 1;
        PreviewSubscription {
            hub: self.hub.clone(),
            preview: self.preview.clone(),
            generation,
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
                readers.count = 0;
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

    #[test]
    fn running_frame_fault_has_an_inclusive_five_second_boundary() {
        let mut source =
            SyntheticSource::color_bars("断流边界", 1, 64, 24, 60, Fault::None).unwrap();
        let now = Instant::now();
        let mut state = Snapshot {
            generation: 1,
            current: Some(source.next_frame(100).unwrap()),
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
