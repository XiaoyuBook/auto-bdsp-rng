use std::{
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::VideoError;
#[cfg(windows)]
use crate::{CaptureSource, RawFrame};
#[cfg(windows)]
use std::sync::mpsc;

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
pub struct CaptureCancellation(Arc<(Mutex<bool>, Condvar)>);

impl CaptureCancellation {
    /// 唤醒所有等待者。重复取消无副作用。
    pub fn cancel(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    /// 查询本次采集是否已经请求停止。
    pub fn is_cancelled(&self) -> bool {
        *self.0.0.lock().unwrap()
    }

    /// 等待取消信号或指定时长，收到取消时返回 `true`。
    pub fn wait(&self, duration: Duration) -> bool {
        let (lock, wake) = &*self.0;
        let (cancelled, _) = wake
            .wait_timeout_while(lock.lock().unwrap(), duration, |value| !*value)
            .unwrap();
        *cancelled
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

pub(crate) fn join_until(
    worker: JoinHandle<Result<(), VideoError>>,
    timeout: Duration,
) -> Result<(), VideoError> {
    let started = Instant::now();
    while !worker.is_finished() {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            // 驱动调用可能未返回。丢弃句柄仅分离线程，绝不能在宿主线程无限 join。
            return Err(VideoError::StopTimedOut);
        }
        thread::sleep(remaining.min(Duration::from_millis(2)));
    }
    worker
        .join()
        .map_err(|_| VideoError::Backend("视频线程异常终止".into()))?
}

/// 后端循环以短周期等待并检查取消，回调写入仅替换最新值。
#[cfg(windows)]
pub(crate) const TICK: Duration = Duration::from_millis(5);

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct Inbox {
    pub(crate) frame: arc_swap::ArcSwapOption<RawFrame>,
    pub(crate) fault: arc_swap::ArcSwapOption<VideoError>,
}

#[cfg(windows)]
impl Inbox {
    pub(crate) fn fail(&self, error: VideoError) {
        self.fault.store(Some(Arc::new(error)));
    }
}

#[cfg(windows)]
pub(crate) struct NativeSource {
    inbox: Arc<Inbox>,
    cancel: CaptureCancellation,
    worker: Option<JoinHandle<Result<(), VideoError>>>,
    stopped: Option<Result<(), VideoError>>,
    delivered: u64,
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
        let cancel = CaptureCancellation::default();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let writer = inbox.clone();
        let signal = cancel.clone();
        let worker = spawn(name, move || {
            let result = run(writer.clone(), signal.clone(), ready_tx.clone());
            if let Err(error) = &result {
                let _ = ready_tx.try_send(Err(error.clone()));
                if !signal.is_cancelled() {
                    writer.fail(error.clone());
                }
            }
            result
        })?;
        match ready_rx.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(Ok(())) => Ok(Self {
                inbox,
                cancel,
                worker: Some(worker),
                stopped: None,
                delivered: 0,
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
}

#[cfg(windows)]
impl CaptureSource for NativeSource {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        Some(self.cancel.clone())
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        let started = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        loop {
            if self.cancel.is_cancelled() {
                return Err(VideoError::SourceLost);
            }
            if let Some(error) = self.inbox.fault.load_full() {
                return Err((*error).clone());
            }
            if let Some(frame) = self
                .inbox
                .frame
                .load_full()
                .filter(|frame| frame.frame_seq > self.delivered)
            {
                self.delivered = frame.frame_seq;
                return Ok(frame);
            }
            if self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
                return Err(VideoError::SourceLost);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(VideoError::NoFrames);
            }
            self.cancel.wait(remaining.min(TICK));
        }
    }

    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            self.stopped = Some(join_until(worker, Duration::from_millis(timeout_ms)));
        }
        self.stopped.clone().unwrap_or(Ok(()))
    }
}

#[cfg(windows)]
impl Drop for NativeSource {
    fn drop(&mut self) {
        self.cancel.cancel();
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
