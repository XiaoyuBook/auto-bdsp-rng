use std::{
    sync::{Arc, Condvar, Mutex},
    task::Waker,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::VideoError;
#[cfg(windows)]
use crate::{CaptureSource, CapturedFrame, RawFrame, pixels::Captured};
#[cfg(windows)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[cfg(all(windows, test))]
pub(crate) mod tests;

#[cfg(windows)]
pub(crate) struct Apartment;

#[cfg(windows)]
impl Apartment {
    pub(crate) fn enter() -> Result<Self, VideoError> {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        // 本线程刚启动，使用 MTA，保证图和读取器的创建/释放都在同一线程。
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(backend)?;
        }
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}

#[cfg(windows)]
pub(crate) type Ready = mpsc::SyncSender<Result<(), VideoError>>;

/// 一次性跨线程取消信号。取消后新开的会话需使用新的句柄。
#[derive(Clone, Default)]
pub struct CaptureCancellation(Arc<Signal>);

#[derive(Default)]
struct Signal {
    cancelled: Mutex<bool>,
    virtual_reader: Mutex<Option<Waker>>,
    wake: Condvar,
    #[cfg(all(windows, test))]
    probe: tests::Probe,
}

impl CaptureCancellation {
    /// 唤醒所有等待者。重复取消无副作用。
    pub fn cancel(&self) {
        #[cfg(all(windows, test))]
        self.0.probe.before_lock();
        *self.0.cancelled.lock().unwrap() = true;
        self.0.wake.notify_all();
        let reader = self.0.virtual_reader.lock().unwrap().take();
        if let Some(reader) = reader {
            reader.wake();
        }
    }

    // SPEC-06：每个源只有一个采集线程。先登记再复查，源单独取消也能打断停钟等待。
    pub(crate) fn register_virtual_reader(&self, waker: &Waker) -> bool {
        *self.0.virtual_reader.lock().unwrap() = Some(waker.clone());
        !self.is_cancelled()
    }

    /// 查询本次采集是否已经请求停止。
    pub fn is_cancelled(&self) -> bool {
        *self.0.cancelled.lock().unwrap()
    }

    /// 等待取消信号或指定时长，收到取消时返回 `true`。
    pub fn wait(&self, duration: Duration) -> bool {
        let cancelled = self.0.cancelled.lock().unwrap();
        let (cancelled, _) = self
            .0
            .wake
            .wait_timeout_while(cancelled, duration, |value| !*value)
            .unwrap();
        *cancelled
    }

    /// 写完原子单槽后与等待者同步，避免通知落在最后一次检查与实际入睡之间。
    #[cfg(windows)]
    pub(crate) fn notify(&self) {
        #[cfg(test)]
        self.0.probe.before_lock();
        let _guard = self.0.cancelled.lock().unwrap();
        #[cfg(test)]
        self.0.probe.notified();
        self.0.wake.notify_all();
    }

    /// 锁内检查取消标志和原子状态。检查方可缩短本次休眠，所有复查共用入口时的预算。
    #[cfg(windows)]
    pub(crate) fn wait_for<T>(
        &self,
        timeout: Duration,
        mut check: impl FnMut(bool, &mut Duration) -> Option<T>,
    ) -> Option<T> {
        let started = Instant::now();
        let mut cancelled = self.0.cancelled.lock().unwrap();
        loop {
            let mut interval = timeout;
            if let Some(value) = check(*cancelled, &mut interval) {
                return Some(value);
            }
            let elapsed = started.elapsed();
            #[cfg(test)]
            let elapsed = self.0.probe.elapsed(elapsed);
            let remaining = timeout.saturating_sub(elapsed).min(interval);
            #[cfg(test)]
            let remaining = self.0.probe.remaining(remaining);
            if remaining.is_zero() {
                return None;
            }
            #[cfg(test)]
            self.0.probe.sleeping(started, remaining);
            (cancelled, _) = self.0.wake.wait_timeout(cancelled, remaining).unwrap();
        }
    }
}

pub(crate) fn spawn<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<JoinHandle<T>, VideoError> {
    thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .map_err(backend)
}

pub(crate) fn backend(error: impl std::fmt::Display) -> VideoError {
    VideoError::Backend(error.to_string())
}

pub(crate) type Worker = JoinHandle<Result<(), VideoError>>;

/// 在给定时长内回收线程并返回驱动的实际回执。超时交还句柄，由调用方决定是否分离。
pub(crate) fn join_until(
    worker: Worker,
    timeout: Duration,
) -> Result<Result<(), VideoError>, Worker> {
    let started = Instant::now();
    while !worker.is_finished() {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(worker);
        }
        thread::sleep(remaining.min(Duration::from_millis(2)));
    }
    Ok(worker
        .join()
        .unwrap_or_else(|_| Err(backend("视频线程异常终止"))))
}

/// 用于检查缺少主动通知的驱动状态和窗口状态。
#[cfg(windows)]
pub(crate) const TICK: Duration = Duration::from_millis(5);

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct Inbox {
    frame: arc_swap::ArcSwapOption<Captured>,
    fault: arc_swap::ArcSwapOption<VideoError>,
    exited: AtomicBool,
    cancel: CaptureCancellation,
}

#[cfg(windows)]
impl Inbox {
    pub(crate) fn publish(&self, frame: Arc<RawFrame>) {
        self.publish_captured(Captured::Raw(frame));
    }

    pub(crate) fn publish_captured(&self, frame: Captured) {
        // DirectShow 可并发回调，先取序号的慢回调不能覆盖更新的单槽。
        let seq = frame.frame_seq();
        let entry = Arc::new(frame);
        let newer = |latest: &Option<Arc<Captured>>| {
            latest.as_ref().is_none_or(|old| old.frame_seq() < seq)
        };
        let previous = self.frame.rcu(|latest| {
            if newer(latest) {
                Some(entry.clone())
            } else {
                latest.clone()
            }
        });
        if newer(&previous) {
            self.cancel.notify();
        }
    }

    pub(crate) fn fail(&self, error: VideoError) {
        self.fault.store(Some(Arc::new(error)));
        self.cancel.notify();
    }

    pub(crate) fn failed(&self) -> bool {
        self.fault.load().is_some()
    }
}

#[cfg(windows)]
struct WorkerExit<'a>(&'a Inbox);

#[cfg(windows)]
impl Drop for WorkerExit<'_> {
    fn drop(&mut self) {
        // SPEC-06：正常返回和 panic 展开都必须唤醒取帧方，线程的实际结果由 stop 回收。
        self.0.exited.store(true, Ordering::Release);
        self.0.cancel.notify();
    }
}

#[cfg(windows)]
pub(crate) struct NativeSource {
    inbox: Arc<Inbox>,
    worker: Option<Worker>,
    stopped: Option<Result<(), VideoError>>,
    delivered: u64,
    fault_delivered: bool,
}

#[cfg(windows)]
impl NativeSource {
    pub(crate) fn open(
        name: &str,
        timeout_ms: u64,
        run: impl FnOnce(
            Arc<Inbox>,
            CaptureCancellation,
            mpsc::SyncSender<Result<(), VideoError>>,
        ) -> Result<(), VideoError>
        + Send
        + 'static,
    ) -> Result<Self, VideoError> {
        let inbox = Arc::new(Inbox::default());
        let cancel = inbox.cancel.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let writer = inbox.clone();
        let signal = cancel.clone();
        let worker = spawn(name, move || {
            let _exit = WorkerExit(&writer);
            let result = run(writer.clone(), signal.clone(), ready_tx.clone());
            if let Err(error) = &result {
                let _ = ready_tx.try_send(Err(error.clone()));
                #[cfg(test)]
                signal.0.probe.before_lock();
                if !signal.is_cancelled() {
                    writer.fail(error.clone());
                    #[cfg(test)]
                    if let Some(gate) = signal.0.probe.after_fault.get() {
                        gate.send(()).unwrap();
                    }
                }
            }
            result
        })?;
        match ready_rx.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(Ok(())) => Ok(Self {
                inbox,
                worker: Some(worker),
                stopped: None,
                delivered: 0,
                fault_delivered: false,
            }),
            Ok(Err(error)) => {
                cancel.cancel();
                Err(error)
            }
            Err(_) => {
                cancel.cancel();
                Err(VideoError::Backend("打开视频源超时或线程已退出".into()))
            }
        }
    }

    fn next_captured_duration(&mut self, timeout: Duration) -> Result<Captured, VideoError> {
        let inbox = &self.inbox;
        let next = inbox.cancel.wait_for(timeout, |cancelled, interval| {
            if cancelled {
                return Some(Err(VideoError::SourceLost));
            }
            // SPEC-06：先观察退出，再取帧和故障，确保退出前写入的末帧或具体故障可见。
            // 同时就绪时故障优先于帧，未交付的新帧优先于正常退出。
            let exited = inbox.exited.load(Ordering::Acquire);
            let latest = inbox.frame.load();
            if let Some(error) = inbox.fault.load().as_ref() {
                self.fault_delivered = true;
                return Some(Err((**error).clone()));
            }
            if let Some(frame) = latest.as_ref().filter(|f| f.frame_seq() > self.delivered) {
                return Some(Ok((**frame).clone()));
            }
            if exited {
                // SPEC-06：守卫通知时线程还可能在收尾。确认已结束，读方随后 stop(0) 才能拿到回执。
                // JoinHandle 完成时没有第二次通知，放锁短等后复查，仍受本次取帧期限约束。
                if self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
                    return Some(Err(VideoError::SourceLost));
                }
                *interval = TICK;
            }
            None
        });
        let frame = next.unwrap_or(Err(VideoError::NoFrames))?;
        self.delivered = frame.frame_seq();
        Ok(frame)
    }
}

#[cfg(windows)]
impl CaptureSource for NativeSource {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        Some(self.inbox.cancel.clone())
    }

    fn waits_on_no_frames(&self) -> bool {
        true
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        let timeout = Duration::from_millis(timeout_ms);
        let started = Instant::now();
        let mut budget = timeout;
        loop {
            match self.next_captured_duration(budget)? {
                Captured::Raw(frame) => return Ok(frame),
                Captured::Jpeg(pending) => {
                    if let Some(frame) = pending.materialize() {
                        return Ok(frame);
                    }
                    // 解码失败与采集端丢帧保持一致：不向调用方返回损坏帧，在剩余预算内继续等待下一帧。
                    budget = timeout.saturating_sub(started.elapsed());
                    if budget.is_zero() {
                        return Err(VideoError::NoFrames);
                    }
                }
            }
        }
    }

    fn next_captured(&mut self, timeout_ms: u64) -> Result<CapturedFrame, VideoError> {
        self.next_captured_duration(Duration::from_millis(timeout_ms))
            .map(CapturedFrame)
    }

    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        self.inbox.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            match join_until(worker, Duration::from_millis(timeout_ms)) {
                Ok(result) => self.stopped = Some(result),
                Err(worker) if self.fault_delivered => {
                    // SPEC-06：具体故障必须立即交付，线程可能仍在释放设备。允许再次限时回收真实回执。
                    self.worker = Some(worker);
                    return Err(VideoError::StopTimedOut);
                }
                // 未交付具体故障就直接停止时，到期分离线程，重复停止沿用本次超时回执。
                Err(_) => self.stopped = Some(Err(VideoError::StopTimedOut)),
            }
        }
        self.stopped.clone().unwrap_or(Ok(()))
    }
}

#[cfg(windows)]
impl Drop for NativeSource {
    fn drop(&mut self) {
        self.inbox.cancel.cancel();
    }
}

#[cfg(windows)]
pub(crate) fn enumerate<T: Send + 'static>(
    name: &str,
    timeout_ms: u64,
    enumerate: impl FnOnce() -> Result<T, VideoError> + Send + 'static,
) -> Result<T, VideoError> {
    let (send, recv) = mpsc::sync_channel(1);
    spawn(name, move || {
        let _ = send.send(enumerate());
    })?;
    recv.recv_timeout(Duration::from_millis(timeout_ms))
        .map_err(backend)?
}
