# 视频采集与帧共享

`CaptureSource` 提供统一的读取、取消和限时释放接口。`VideoCapture` 管理一条连接，对外提供 `LatestFrameHub`。消费者通过 `FrameHub::latest` 读最新原始帧，通过 `FrameHub::latest_meta` 读取不含像素的 `FrameMeta`（仅做与 `status` 相同的 250 ms 节流存活探查，避免状态轮询或去重触发逐帧 MJPG 解码），通过 `PinnedFrames` 锁定并查找原始帧。

| 来源 | 打开方式 | 原始画面 |
| --- | --- | --- |
| `synthetic` | `SyntheticSource::color_bars` 或 `SyntheticSource::recordings` | 内存 BGRA 彩条，PNG/JPEG 解码后的 RGBA，或者按录制布局读取的裸像素 |
| `msmf` | `enumerate_devices` 返回 Media Foundation 设备符号链接，传给 `open` | 原生 NV12、YUY2、RGB32，或按需解码的 MJPEG（物化为 RGBA） |
| `dshow` | `enumerate_devices` 返回 DirectShow 设备路径，传给 `open` | 按需解码的 MJPEG（物化为 RGBA）、YUY2、NV12，以及归一化行序后的 RGB24 |
| `wgc` | `enumerate_windows` 返回经标题与进程名确认的 OBS 窗口，传给 `open` | 按客户区裁剪后的 BGRA |

不指定模式时，`msmf` 和 `dshow` 优先尝试能达到约 30 FPS（含 29.97）的设备模式，在该档中优先接近 1920×1080 的尺寸，其次优先接近 30 FPS 的帧率，最后按后端原生像素格式偏好排序。所有已知模式都慢于目标时优先较快的，无法取得帧率的模式用于回退。OBS 窗口使用客户区尺寸。

Windows 后端在工作线程持有系统对象。`msmf` 按原生设备格式选择并关闭读取器转换，`dshow` 在连接过滤器之前应用驱动支持的分辨率、帧率与媒体子类型。`wgc` 使用 Windows Graphics Capture 与 D3D11，会在窗口调整大小后重建帧池，并根据映射的行距逐行复制客户区。最小化和关闭分别返回 `VIDEO_WINDOW_MINIMIZED` 和 `VIDEO_WINDOW_CLOSED`。

原生回调只保留最新序号的帧。新帧、故障、取消和驱动线程退出都会唤醒读取方。同刻就绪时先检查取消和故障，再交付新帧，最后检查驱动退出和期限。`next_frame(0)` 只检查当前状态。`CaptureSource::waits_on_no_frames()` 默认返回 `false`，允许立即空读后短暂退避。原生源等满给定期限才返回 `NoFrames`，采集线程可直接再次等待。WGC 窗口到帧或关闭直接唤醒，缺少回调时定期检查最小化和句柄复用。

虚拟源可实现 `CaptureSource::wait_for_advance`。空读后先核对刻度，刻度未变时由唯一的采集线程调用 `FrameWake::wait_for_change`，同时监听时钟、源取消和总线版本。暂停回放豁免墙钟的五秒断流推断，明确的后端故障和换代仍会中断读取。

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
- `RawFrame.bytes` 为 `Arc<Vec<u8>>`。采集端将填好的 `Vec<u8>` 移入 `Arc::new`，读者用 `frame.bytes.as_slice()` 和 `frame.planes` 读取各行。DirectShow 的 NV12、YUY2 在回调返回前复制一次驱动样本，保留行尾填充。MJPEG 压缩帧在采集端仅解析帧头校验宽高并复制压缩字节，无发布钩子且无读者读取像素时不逐帧解码，仅在像素读取或存活判定节流到期（250 ms）时按需物化为 RGBA；`LatestFrameHub` 保留最多 2 帧被替换下来的 RGBA 帧，仅在无任何读者持有（`Arc::strong_count` 均为 1 且 `try_unwrap` 成功）时回收其 `Vec<u8>` 供下次解码复用，换代时清空回收池；若延迟解码失败则丢弃该帧并保留上一有效帧，可能使诊断序号 `frame_seq` 出现空洞。预览的 `JpegFrame.bytes` 为 `Arc<[u8]>`。
- 原始帧订阅无队列。每次轮询最多取得一张当前代尚未读过的最新帧，多读者克隆同一个 `Arc<RawFrame>`。预览线程仅为当前代仍有订阅的连接编码，并保留单张最新 JPEG。最后一位读者离开后，正在执行的编码可以结束，当前代最后的 JPEG 供后续请求复用。桌面宿主的目标为 30 FPS。实时 JPEG 按当前在线订阅的最大档位编码（支持 480、640、800、960、1280 像素，默认 1280），`JpegFrame.width/height` 对应实际 JPEG 尺寸，`source_width/source_height` 对应源画面尺寸，`raw_frame`、`pin_frame` 按需提供原始分辨率帧。Windows 下未物化的 MJPG 纯预览优先经 WIC 解码器 + `IWICBitmapScaler` 缩小解码后编码（失败则回退全解码路径），避免无编辑/OCR 时的全尺寸 RGBA 物化；其余格式及后备使用 WIC / `image` 编码器。
- NV12、YUY2 预览按目标像素中心采样，以视频范围 BT.601 直接输出 BGR24（跨平台后备输出 RGB24）；Rgba8 在 Windows WIC 路径经 6 位定点双线性直接输出 BGR24，省去 WIC 颜色转换；Bgra8 与 Gray8 保持原生 WIC 缩放编码。编码线程按源尺寸、目标尺寸和格式复用列偏移、像素缓冲及 WIC 编码工厂，进入无订阅休眠时统一释放。
- `status` 报告等待首帧、运行、无帧及失败。达到首帧超时或运行中 1 秒未发布新帧时报告 `NoFrames`。最后一张原始帧仍可读，接收有效帧后状态恢复。
- `stop` 先推进连接代数再取消源。旧订阅、定格标识和迟到的发布随之失效。已经交给读者的帧引用可以继续使用。定格池按插入顺序淘汰。仅容量淘汰推进失效水位，水位及以下未保留的帧拒绝再次锁定。主动 `release` 只移除池内引用，静止画面仍可按同一帧键重新抓拍。
- `VideoCapture::stop` 到期时分离仍阻塞的线程，返回 `VIDEO_STOP_TIMEOUT`，可继续尝试重新打开设备。若驱动持续占用设备句柄，后续打开仍可能失败。该情况下需要在具备故障设备的 Windows 主机上验证，并决定是否采用独立采集进程。
- 直接使用原生 `CaptureSource` 时，退出通知唤醒读取方，`next_frame` 在剩余预算内等线程结束。收尾中到期返回 `NoFrames`，确认线程结束后返回 `SourceLost`，此时 `stop(0)` 可取得真实回执。后端具体故障立即交付，读方已收到故障时若 `stop` 超时，可再次限时回收。未读到故障就直接停止时，到期分离线程并缓存超时。

## 验证

在 Rust 工作区执行：

```powershell
cargo test -p video_hub --all-features
cargo clippy -p video_hub --all-features -- -D warnings
cargo test --release -p video_hub --lib benchmark_preview_1080p -- --ignored --nocapture
cargo test --release -p video_hub --all-features -- --ignored --nocapture --test-threads=1 bench
```

`capture-bench` 功能在 Windows 上提供合成采集回调、按代数和序号计时的发布记录及进程计量入口，供跨包基准通过 `--all-features` 启用。合成回调以 `NoFrames` 结束时，读方收到 `SourceLost`，采集线程随即退出。分配计数器由运行基准的测试程序安装。

采集基准的 `copy_B` 累计实际复制的像素切片长度，排除清零、格式展开、解码器内部处理和 GPU 下载。`frame_allocs` 和 `frame_B` 分别为本次构帧中单笔申请达到原帧缓冲长度的 Rust 堆申请次数和字节总数。

仍需在实际 Windows 主机验证采集卡的格式协商、拔线后释放与重开，以及 OBS 投影窗口的最小化、关闭、跨 DPI 屏幕移动和连续缩放。
