# 视频采集与帧共享

`CaptureSource` 提供统一的读取、取消和限时释放接口。`VideoCapture` 管理一条连接，对外提供 `LatestFrameHub`。消费者通过 `FrameHub` 读最新原始帧，通过 `PinnedFrames` 锁定并查找原始帧。

| 来源 | 打开方式 | 原始画面 |
| --- | --- | --- |
| `synthetic` | `SyntheticSource::color_bars` 或 `SyntheticSource::recordings` | 内存 BGRA 彩条，PNG/JPEG 解码后的 RGBA，或者按录制布局读取的裸像素 |
| `msmf` | `enumerate_devices` 返回 Media Foundation 设备符号链接，传给 `open` | 原生 NV12、YUY2、RGB32，或解码后的 MJPEG |
| `dshow` | `enumerate_devices` 返回 DirectShow 设备路径，传给 `open` | MJPEG、YUY2、NV12，以及归一化行序后的 RGB24 |
| `wgc` | `enumerate_windows` 返回经标题与进程名确认的 OBS 窗口，传给 `open` | 按客户区裁剪后的 BGRA |

不指定模式时，`msmf` 和 `dshow` 优先尝试能达到约 30 FPS（含 29.97）的设备模式，在该档中优先接近 1920×1080 的尺寸，其次优先接近 30 FPS 的帧率，最后按后端原生像素格式偏好排序。所有已知模式都慢于目标时优先较快的，无法取得帧率的模式用于回退。OBS 窗口使用客户区尺寸。

Windows 后端在工作线程持有系统对象。`msmf` 按原生设备格式选择并关闭读取器转换，`dshow` 在连接过滤器之前应用驱动支持的分辨率、帧率与媒体子类型。`wgc` 使用 Windows Graphics Capture 与 D3D11，会在窗口调整大小后重建帧池，并根据映射的行距逐行复制客户区。最小化和关闭分别返回 `VIDEO_WINDOW_MINIMIZED` 和 `VIDEO_WINDOW_CLOSED`。

## 接入示例

```rust
use std::num::NonZeroUsize;
use video_hub::{FrameHub, VideoCapture, VideoError, synthetic::{Fault, SyntheticSource}};

fn example() -> Result<(), VideoError> {
    let mut capture = VideoCapture::new(NonZeroUsize::new(4).unwrap(), 15, 80)?;
    let hub = capture.hub();
    let source = SyntheticSource::color_bars("local-bars", hub.generation(), 640, 360, 30, Fault::None)?;
    let generation = capture.start(source, 5_000)?;
    let mut raw = hub.subscribe();
    let mut preview = capture.subscribe_preview();
    // 初次调用可能尚未收到帧。消费者可在各自的循环中轮询。
    let _status = hub.status(generation)?;
    let _next_raw = raw.try_next()?;
    if let Some(jpeg) = preview.try_next()? {
        let _frozen_key = preview.pin_frame(&jpeg)?;
    }
    capture.stop(1_500)?;
    assert!(matches!(hub.latest(generation), Err(VideoError::FrameExpired)));
    Ok(())
}
```

- 超时、采集时间及录制时间使用毫秒，画面尺寸和裁剪位置使用像素，平面偏移及行步长使用字节。帧头时间来自进程单调时钟。离线录制以同一个单调时钟为基点叠加录制时间。
- 原始帧订阅无队列。每次轮询最多取得一张当前代尚未读过的最新帧，多读者克隆同一个 `Arc<RawFrame>`。预览线程仅为当前代仍有订阅的连接编码，并保留单张最新 JPEG。最后一位读者离开后，正在执行的编码可以结束，当前代最后的 JPEG 供后续请求复用。桌面宿主的目标为 30 FPS。实时 JPEG 最长边 1280 像素，`JpegFrame.width/height` 对应 JPEG 尺寸，`raw_frame`、`pin_frame` 保留原始分辨率。Windows 使用系统 WIC 编码，后备使用 `image` 编码器。
- `status` 报告等待首帧、运行、无帧及失败。达到首帧超时或运行中 1 秒未发布新帧时报告 `NoFrames`。最后一张原始帧仍可读，接收有效帧后状态恢复。
- `stop` 先推进连接代数再取消源。旧订阅、定格标识和迟到的发布随之失效。已经交给读者的帧引用可以继续使用。定格池按插入顺序淘汰，已释放或淘汰的标识不可重新锁定。高水位以下、未保留在池中的老帧也不再接受定格请求。
- 在调用方截止时间内未完成的驱动收尾返回 `VIDEO_STOP_TIMEOUT`，负责驱动收尾的线程与宿主调用方分离。可继续尝试重新打开设备。若驱动持续占用设备句柄，后续打开仍可能失败。该情况下需要在具备故障设备的 Windows 主机上验证，并决定是否采用独立采集进程。

## 验证

在 Rust 工作区执行：

```powershell
cargo test -p video_hub --all-features
cargo clippy -p video_hub --all-features -- -D warnings
cargo test --release -p video_hub --lib benchmark_preview_1080p -- --ignored --nocapture
```

仍需在实际 Windows 主机验证采集卡的格式协商、拔线后释放与重开，以及 OBS 投影窗口的最小化、关闭、跨 DPI 屏幕移动和连续缩放。
