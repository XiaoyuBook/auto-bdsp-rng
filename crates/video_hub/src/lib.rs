//! 视频源、原始帧与代数隔离的只读帧共享接口。

use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Instant,
};

#[cfg(all(windows, any(test, feature = "capture-bench")))]
#[doc(hidden)]
pub mod capture_bench;
#[cfg(windows)]
pub mod dshow;
mod hub;
#[cfg(any(windows, test))]
mod mode_rank;
#[cfg(windows)]
pub mod msmf;
mod pixels;
pub mod synthetic;
pub mod wgc;
mod worker;

pub use hub::{
    CaptureStatus, FrameWake, JpegFrame, LatestFrameHub, PreviewSubscription, PublishGuard,
    RawSubscription, VideoCapture,
};
pub use pixels::{DEFAULT_PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE_TIERS, parse_preview_max_edge};
pub use worker::CaptureCancellation;

/// Windows 采集设备。`id` 为稳定设备路径，`name` 供界面显示。
#[cfg(windows)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureDevice {
    pub id: String,
    pub name: String,
}

/// Windows 设备请求的采集模式。宽高为像素，帧率为 FPS（分子除以分母）。
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceMode {
    pub width: u32,
    pub height: u32,
    pub fps_numerator: u32,
    pub fps_denominator: u32,
}

#[cfg(windows)]
impl DeviceMode {
    fn validate(self) -> Result<(), VideoError> {
        if [
            self.width,
            self.height,
            self.fps_numerator,
            self.fps_denominator,
        ]
        .contains(&0)
        {
            return Err(VideoError::Backend("采集尺寸或帧率无效".into()));
        }
        Ok(())
    }
}

/// 取进程单调时钟读数，单位毫秒。可与 `RawFrame::captured_at_ms` 直接比较。
pub fn monotonic_ms() -> u64 {
    monotonic_us() / 1_000
}

/// 与视频采集同一原点的单调微秒数，超过 `u64` 时饱和。不会改变已采集帧的毫秒时间戳。
pub fn monotonic_us() -> u64 {
    // SPEC-08/14：同一毫秒内可能已过选球或取名时机，不能从截断后的采集毫秒反推微秒。
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// 解码后的内存像素格式。MJPEG 压缩帧在采集端仅校验帧头并保存压缩字节，读取像素或存活判定到期时按需解码为 `Rgba8`。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
    Gray8,
    /// 每两个水平像素共享色度，按 Y0 U Y1 V 排列。宽度为偶数。
    Yuy2,
    /// 全尺寸 Y 平面及交错 UV 平面，UV 高度为原高的一半。宽高均为偶数。
    Nv12,
}

/// 从共享缓冲区起点到平面首字节的偏移，以及相邻行起点的距离，单位均为字节。
/// `stride` 可以包含行尾填充。各行按源画面从上至下存放。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaneLayout {
    pub offset: usize,
    pub stride: usize,
}

/// 源画面整数像素坐标。左上是 `(0, 0)`，右下边缘不包含在区域内。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct RectPx {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl RectPx {
    /// 空区域、坐标加法溢出或超出源画面宽高时返回 `false`。
    pub fn fits_in(self, width: u32, height: u32) -> bool {
        self.w != 0
            && self.h != 0
            && self.x.checked_add(self.w).is_some_and(|end| end <= width)
            && self.y.checked_add(self.h).is_some_and(|end| end <= height)
    }
}

/// 用于解析定格帧的完整标识。即使重新打开同一设备，也要使用新的代数。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FrameKey {
    pub video_generation: u64,
    pub frame_id: u64,
}

/// 帧的轻量元数据（不含像素缓冲）。读取它不会触发待解码 MJPG 的强制物化。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameMeta {
    pub key: FrameKey,
    pub frame_seq: u64,
    pub captured_at_ms: u64,
    pub width: u32,
    pub height: u32,
}

impl FrameMeta {
    /// 从已物化的原始帧提取元数据。
    pub fn of(frame: &RawFrame) -> Self {
        Self {
            key: frame.key(),
            frame_seq: frame.frame_seq,
            captured_at_ms: frame.captured_at_ms,
            width: frame.width,
            height: frame.height,
        }
    }
}

/// 多读者共享的不可变原始帧。帧号用于定位原图，帧序号用于判断是否有新帧。
#[derive(Clone, Debug)]
pub struct RawFrame {
    /// 本次打开视频源的会话标识。
    pub source_id: String,
    pub frame_id: u64,
    /// 同一代内严格递增。新代可以重新从 1 开始。重复读取同一帧不会增加序号。
    pub frame_seq: u64,
    pub video_generation: u64,
    /// 采集时刻，单位毫秒，从进程共享单调时钟原点起算。用于帧间时间比较。
    pub captured_at_ms: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: PixelFormat,
    /// NV12 依次为 Y、UV，其余格式仅有一个平面。
    pub planes: Vec<PlaneLayout>,
    /// 共享采集或解码得到的原始缓冲。按 `planes` 读取各行，长度和偏移均以字节计。
    pub bytes: Arc<Vec<u8>>,
}

impl RawFrame {
    /// 取得本帧的完整定格标识。标识随连接代数失效。
    pub fn key(&self) -> FrameKey {
        FrameKey {
            video_generation: self.video_generation,
            frame_id: self.frame_id,
        }
    }

    /// 发布前检查尺寸、平面数、行距和缓冲区范围。行尾填充允许省略最后一行的尾部。
    /// 返回 `InvalidFrame` 时调用方丢弃该帧，继续保留上次发布结果。
    pub fn validate_layout(&self) -> Result<(), VideoError> {
        if self.width == 0 || self.height == 0 {
            return Err(VideoError::InvalidFrame);
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let packed = |bytes_per_pixel| {
            w.checked_mul(bytes_per_pixel)
                .ok_or(VideoError::InvalidFrame)
        };
        let layouts = match self.pixel_format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => [(packed(4)?, h), (0, 0)],
            PixelFormat::Gray8 => [(w, h), (0, 0)],
            PixelFormat::Yuy2 if w.is_multiple_of(2) => [(packed(2)?, h), (0, 0)],
            PixelFormat::Nv12 if w.is_multiple_of(2) && h.is_multiple_of(2) => [(w, h), (w, h / 2)],
            _ => return Err(VideoError::InvalidFrame),
        };
        let count = if self.pixel_format == PixelFormat::Nv12 {
            2
        } else {
            1
        };
        if self.planes.len() != count {
            return Err(VideoError::InvalidFrame);
        }
        let mut previous_end = 0;
        for (plane, (row_bytes, rows)) in self.planes.iter().zip(layouts) {
            if plane.stride < row_bytes || plane.offset < previous_end {
                return Err(VideoError::InvalidFrame);
            }
            previous_end = plane
                .stride
                .checked_mul(rows - 1)
                .and_then(|span| plane.offset.checked_add(span))
                .and_then(|last_row| last_row.checked_add(row_bytes))
                .filter(|end| *end <= self.bytes.len())
                .ok_or(VideoError::InvalidFrame)?;
        }
        Ok(())
    }
}

/// 内部使用：在采集源与总线之间传递已解码原始帧或待按需解码的 MJPG 帧。
#[doc(hidden)]
pub struct CapturedFrame(pub(crate) pixels::Captured);

/// 单一已打开的视频源。调用者驱动采集，并在源切换或重连时重新分配代数。
pub trait CaptureSource: Send {
    /// 可选的跨线程取消句柄，用于唤醒正等待帧的读取。默认源依靠 `next_frame` 的超时退出。
    fn cancellation(&self) -> Option<CaptureCancellation> {
        None
    }

    /// 虚拟源在没有推进时间时仍保持在线，不触发真实采集的断流时限。
    fn is_virtual(&self) -> bool {
        false
    }

    /// 虚拟源空读后等待下一刻度或总线版本变化。已等待或发现时间已变返回 true。
    /// 不支持外部推进通知时返回 false，交给采集线程执行可取消的退避。
    fn wait_for_advance(&self, _wake: &FrameWake, _version: u64) -> bool {
        false
    }

    /// `next_frame` 是否在等满调用方给出的毫秒预算后才返回 `NoFrames`。
    /// 默认允许立即空读，采集线程会在空读后短暂退避，避免忙等。
    fn waits_on_no_frames(&self) -> bool {
        false
    }

    /// 最多等待 `timeout_ms` 毫秒取得下一帧。`0` 表示只轮询。
    /// 后端在帧抵达时记录单调时间，在同一会话内分配严格递增的帧号及序号。
    /// 等待到期返回 `NoFrames`，断开后返回 `SourceLost`。后端故障立即交付。
    /// 原生源因工作线程退出而报告 `SourceLost` 时，线程已结束，可用 `stop(0)` 收取回执。
    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError>;

    /// 内部使用：读取下一帧，原生 MJPG 源可返回尚未解码的压缩帧，其余源默认沿用 `next_frame`。
    #[doc(hidden)]
    fn next_captured(&mut self, timeout_ms: u64) -> Result<CapturedFrame, VideoError> {
        self.next_frame(timeout_ms)
            .map(|frame| CapturedFrame(pixels::Captured::Raw(frame)))
    }

    /// 请求停止并释放源，等待上限为 `timeout_ms` 毫秒。已收取的释放结果可重复读取。
    /// 原生源已向读方交付具体故障而线程仍在收尾时，超时后可再次限时收取回执。
    /// 其余情况下停止到期即分离线程，重复调用返回 `StopTimedOut`。
    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError>;
}

impl<T: CaptureSource + ?Sized> CaptureSource for Box<T> {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        (**self).cancellation()
    }

    fn is_virtual(&self) -> bool {
        (**self).is_virtual()
    }

    fn wait_for_advance(&self, wake: &FrameWake, version: u64) -> bool {
        (**self).wait_for_advance(wake, version)
    }

    fn waits_on_no_frames(&self) -> bool {
        (**self).waits_on_no_frames()
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        (**self).next_frame(timeout_ms)
    }

    fn next_captured(&mut self, timeout_ms: u64) -> Result<CapturedFrame, VideoError> {
        (**self).next_captured(timeout_ms)
    }

    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        (**self).stop(timeout_ms)
    }
}

/// 在发布线程上同步执行的回调。只允许短时提取局部数据，禁止重入总线或等待业务处理。
pub type PublishHook = Box<dyn Fn(&RawFrame) + Send + Sync>;

/// 进程内一写多读的帧共享边界。读者复制 `Arc`，共享同一份像素缓冲区。
/// 实现者在换源时清空最新帧并切换代数。迟到的发布不能恢复已关闭的代数。
pub trait FrameHub: Send + Sync {
    /// 同一代发布时校验布局、帧号和帧序号。编号未递增返回 `StaleFrame`，旧代返回 `FrameExpired`。
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError>;

    /// 非阻塞地读该代的最新帧。尚无帧返回 `NoFrames`，非当前代返回 `FrameExpired`，硬故障返回原始错误。
    fn latest(&self, video_generation: u64) -> Result<Arc<RawFrame>, VideoError>;

    /// 非阻塞地读该代最新帧的元数据（不含像素）。默认退回 `latest()`；支持按需解码的总线应覆盖它，避免为轮询状态或去重而强制解码。
    fn latest_meta(&self, video_generation: u64) -> Result<FrameMeta, VideoError> {
        self.latest(video_generation)
            .map(|frame| FrameMeta::of(&frame))
    }

    /// 帧、代数和硬故障的只读通知。由读操作驱动的回放源默认沿用调用方的时钟。
    fn frame_wake(&self) -> Option<&FrameWake> {
        None
    }

    /// 订阅指定代数的成功发布，注册时先同步交付已有的最新帧。换代或硬故障返回对应错误。
    /// 返回的守卫控制注销。无此能力的源返回 `Ok(None)`，由调用方按原进度读取。
    fn on_publish(
        &self,
        _generation: u64,
        _hook: PublishHook,
    ) -> Result<Option<PublishGuard<'_>>, VideoError> {
        Ok(None)
    }

    /// 查询绑定代数是否已发生硬故障。不取帧或改变状态；其他代或仍在线时返回 `None`。
    fn hard_fault(&self, _expected_gen: u64) -> Option<VideoError> {
        None
    }

    /// 只读该代最后一张有效帧，供断流保护使用。没有缓存或代数已变更时返回 `None`。
    fn last_valid_frame(&self, _expected_gen: u64) -> Option<Arc<RawFrame>> {
        None
    }
}

/// 与帧总线共享当前代数的定格帧缓存。代数切换立即使旧标识失效。
/// 已取得的 `Arc` 仍可供原读者完成处理。
pub trait PinnedFrames: Send + Sync {
    /// 保存当前代帧的引用。重复锁定仍在池内的同一帧，返回相同标识。
    fn pin(&self, frame: Arc<RawFrame>) -> Result<FrameKey, VideoError>;

    /// 仅返回当前代且仍在池内的帧。旧代或池中缺失的标识返回 `FrameExpired`。
    fn get(&self, key: FrameKey) -> Result<Arc<RawFrame>, VideoError>;

    /// 移除池内的引用。重复释放或释放旧代标识没有副作用，主动释放允许静帧再次定格。
    fn release(&self, key: FrameKey);
}

/// 视频读取、发布及释放的失败结果。`Display` 返回可记录的状态码或后端详情。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoError {
    FrameExpired,
    StaleFrame,
    InvalidFrame,
    NoFrames,
    /// 实时采集首帧后持续断流，记录达到的超时阈值，单位秒。
    NoFramesTimeout(u64),
    SourceLost,
    /// 指定的窗口存在，但处于最小化状态。
    WindowMinimized,
    /// 指定的窗口已关闭或原句柄已经失效。
    WindowClosed,
    StopTimedOut,
    Backend(String),
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameExpired => f.write_str("FRAME_EXPIRED"),
            Self::StaleFrame => f.write_str("STALE_FRAME"),
            Self::InvalidFrame => f.write_str("INVALID_FRAME"),
            Self::NoFrames => f.write_str("NO_FRAMES"),
            Self::NoFramesTimeout(seconds) => write!(f, "连续 {seconds} 秒无新帧"),
            Self::SourceLost => f.write_str("SOURCE_LOST"),
            Self::WindowMinimized => f.write_str("VIDEO_WINDOW_MINIMIZED"),
            Self::WindowClosed => f.write_str("VIDEO_WINDOW_CLOSED"),
            Self::StopTimedOut => f.write_str("VIDEO_STOP_TIMEOUT"),
            Self::Backend(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for VideoError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_allows_padding_but_rejects_overlapping_or_truncated_planes() {
        let mut frame = RawFrame {
            source_id: "source-1".into(),
            frame_id: 1,
            frame_seq: 1,
            video_generation: 1,
            captured_at_ms: 10,
            width: 4,
            height: 2,
            pixel_format: PixelFormat::Nv12,
            planes: vec![
                PlaneLayout {
                    offset: 0,
                    stride: 8,
                },
                PlaneLayout {
                    offset: 16,
                    stride: 8,
                },
            ],
            bytes: Arc::new(vec![0; 20]),
        };
        assert_eq!(frame.validate_layout(), Ok(()));
        frame.planes[1].offset = 11;
        assert_eq!(frame.validate_layout(), Err(VideoError::InvalidFrame));
        frame.planes[1].offset = 17;
        assert_eq!(frame.validate_layout(), Err(VideoError::InvalidFrame));
    }

    #[test]
    fn crop_rejects_overflow_and_accepts_exact_source_edge() {
        assert!(
            RectPx {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            }
            .fits_in(3, 3)
        );
        assert!(
            !RectPx {
                x: u32::MAX,
                y: 0,
                w: 1,
                h: 1
            }
            .fits_in(u32::MAX, 3)
        );
    }
}
