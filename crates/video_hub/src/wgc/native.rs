use std::{
    mem::size_of,
    path::Path,
    slice,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Dxgi::IDXGIDevice,
            Gdi::ClientToScreen,
        },
        System::{
            Threading::{
                OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{
                EnumWindows, GetClientRect, GetWindowTextLengthW, GetWindowTextW,
                GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
            },
        },
    },
    core::{BOOL, IInspectable, Interface, PWSTR, factory},
};

use crate::{
    CaptureCancellation, CaptureSource, PixelFormat, PlaneLayout, RectPx, VideoError, monotonic_ms,
    pixels::Pixels,
    worker::{Inbox, NativeSource, Ready, TICK, backend},
};

/// OBS 顶层投影窗口。句柄仅在窗口当前生命周期内有效，进程号用于检查句柄是否复用。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObsWindow {
    pub hwnd: isize,
    pub process_id: u32,
    pub title: String,
}

/// 枚举当前可见的 OBS 投影窗口，包含最小化窗口。按标题与进程名双重识别。
/// 若候选标题的进程身份无法确认，返回错误并保留原因。
pub fn enumerate_windows() -> Result<Vec<ObsWindow>, VideoError> {
    #[derive(Default)]
    struct Context {
        windows: Vec<ObsWindow>,
        inaccessible: Vec<String>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, context: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return true.into();
            }
            let mut text = vec![0u16; len as usize + 1];
            let written = GetWindowTextW(hwnd, &mut text).max(0) as usize;
            let title = String::from_utf16_lossy(&text[..written]);
            if !super::is_obs_projector_title(&title) {
                return true.into();
            }
            let context = &mut *(context.0 as *mut Context);
            let process_id = window_pid(hwnd);
            match process_name(process_id) {
                Some(name) if matches!(name.as_str(), "obs.exe" | "obs32.exe" | "obs64.exe") => {
                    context.windows.push(ObsWindow {
                        hwnd: hwnd.0 as isize,
                        process_id,
                        title,
                    });
                }
                None => context.inaccessible.push(title),
                _ => {}
            }
            true.into()
        }
    }

    let mut context = Context::default();
    unsafe {
        EnumWindows(Some(visit), LPARAM((&raw mut context) as isize)).map_err(backend)?;
    }
    if !context.inaccessible.is_empty() {
        return Err(backend(format!(
            "无法确认 OBS 投影窗口所属进程，请确认两个程序以相同权限运行：{}",
            context.inaccessible.join("、")
        )));
    }
    Ok(context.windows)
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut data = vec![0u16; 32768];
        let mut size = data.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(data.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(process);
        queried.ok()?;
        let path = String::from_utf16_lossy(&data[..size as usize]);
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
    }
}

/// 在 `timeout_ms` 毫秒内打开指定 HWND。窗口关闭、句柄失效或最小化时返回对应的错误。
/// `generation` 用于帧头。窗口调整尺寸时采集线程重建帧池与暂存纹理。
pub fn open(
    window: ObsWindow,
    generation: u64,
    timeout_ms: u64,
) -> Result<impl CaptureSource, VideoError> {
    NativeSource::open("video-wgc", timeout_ms, move |inbox, cancel, ready| {
        run(window, generation, inbox, cancel, ready)
    })
}

fn ensure_window(hwnd: HWND, pid: u32) -> Result<(), VideoError> {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || window_pid(hwnd) != pid {
            return Err(VideoError::WindowClosed);
        }
        if IsIconic(hwnd).as_bool() {
            return Err(VideoError::WindowMinimized);
        }
    }
    Ok(())
}

struct WinRt;
impl WinRt {
    fn enter() -> Result<Self, VideoError> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED).map_err(backend)?;
        }
        Ok(Self)
    }
}
impl Drop for WinRt {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

/// WGC 的到帧和关闭回调只更新单槽。窗口状态检查和帧池操作留在拥有设备的线程。
struct WindowEvents {
    cancel: CaptureCancellation,
    stamp: AtomicU64,
    closed: AtomicBool,
}

impl WindowEvents {
    fn new(cancel: CaptureCancellation) -> Self {
        Self {
            cancel,
            stamp: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    fn arrived(&self, captured_ms: u64) {
        // 单调时钟起点 0 也是有效采集时间，槽内加一以区分空槽。
        self.stamp
            .store(captured_ms.saturating_add(1), Ordering::Release);
        self.cancel.notify();
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel.notify();
    }

    fn ensure_open(
        &self,
        check_window: impl FnOnce() -> Result<(), VideoError>,
    ) -> Result<(), VideoError> {
        // SPEC-06：先报关闭和最小化，不能让待取的帧盖住窗口硬故障。
        if self.closed.load(Ordering::Acquire) {
            return Err(VideoError::WindowClosed);
        }
        check_window()
    }

    fn take_stamp(
        &self,
        check_window: impl FnOnce() -> Result<(), VideoError>,
    ) -> Result<Option<u64>, VideoError> {
        self.ensure_open(check_window)?;
        Ok(self.stamp.swap(0, Ordering::AcqRel).checked_sub(1))
    }

    fn download_and_publish(
        &self,
        download: impl FnOnce() -> Result<Pixels, VideoError>,
        check_window: impl FnOnce() -> Result<(), VideoError>,
        publish: impl FnOnce(Pixels),
    ) -> Result<(), VideoError> {
        let pixels = download()?;
        if self.cancel.is_cancelled() {
            return Ok(());
        }
        // SPEC-06：GPU 映射可能阻塞到窗口已关闭或句柄被复用，写入单槽前须重新确认来源。
        self.ensure_open(check_window)?;
        publish(pixels);
        Ok(())
    }

    fn wait(&self, timeout: Duration) {
        // 最小化和句柄复用可能没有回调，超时后也要回到窗口检查。
        self.cancel.wait_for(timeout, |cancelled, _| {
            (cancelled
                || self.closed.load(Ordering::Acquire)
                || self.stamp.load(Ordering::Acquire) != 0)
                .then_some(())
        });
    }
}

fn run(
    window: ObsWindow,
    generation: u64,
    inbox: Arc<Inbox>,
    cancel: CaptureCancellation,
    ready: Ready,
) -> Result<(), VideoError> {
    let hwnd = HWND(window.hwnd as *mut _);
    ensure_window(hwnd, window.process_id)?;
    let _runtime = WinRt::enter()?;
    // DWM 的扩展边界是物理像素。将本线程置于逐显示器 DPI 模式以统一 Win32 客户区坐标。
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if !GraphicsCaptureSession::IsSupported().map_err(backend)? {
        return Err(backend("系统不支持 Windows Graphics Capture"));
    }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(backend)?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd).map_err(backend)? };
    let (device, context) = create_device()?;
    let dxgi = device.cast::<IDXGIDevice>().map_err(backend)?;
    let rt_device: IDirect3DDevice = unsafe {
        CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
            .and_then(|device| device.cast())
            .map_err(backend)?
    };
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let mut size = item.Size().map_err(backend)?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&rt_device, format, 2, size)
        .map_err(backend)?;
    let session = pool.CreateCaptureSession(&item).map_err(backend)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    let events = Arc::new(WindowEvents::new(cancel.clone()));
    let on_arrived = events.clone();
    let arrive_handler =
        TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
            on_arrived.arrived(monotonic_ms());
            Ok(())
        });
    let on_closed = events.clone();
    let closed_handler =
        TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            on_closed.close();
            Ok(())
        });
    let arrival_registration = pool.FrameArrived(&arrive_handler).map_err(backend)?;
    let closed_registration = item.Closed(&closed_handler).map_err(backend)?;
    let result: Result<(), VideoError> = (|| {
        session.StartCapture().map_err(backend)?;
        if ready.send(Ok(())).is_err() {
            return Ok(());
        }
        let name = format!("wgc:{}:{}", window.process_id, window.hwnd);
        let mut staging = None;
        let mut sequence = 0;
        while !cancel.is_cancelled() {
            if let Some(captured) = events.take_stamp(|| ensure_window(hwnd, window.process_id))?
                && let Ok(mut frame) = pool.TryGetNextFrame()
            {
                // 池内最多两帧。优先处理最近一帧，避免把落后的捕获堆积到宿主。
                if let Ok(newer) = pool.TryGetNextFrame() {
                    let _ = frame.Close();
                    frame = newer;
                }
                let content = frame.ContentSize().map_err(backend)?;
                if (content.Width, content.Height) != (size.Width, size.Height) {
                    frame.Close().map_err(backend)?;
                    drop(frame);
                    if content.Width > 0 && content.Height > 0 {
                        pool.Recreate(&rt_device, format, 2, content)
                            .map_err(backend)?;
                        size = content;
                        staging = None;
                    }
                } else if let Some(crop) = client_crop(hwnd, content)? {
                    let surface = frame.Surface().map_err(backend)?;
                    let access = surface
                        .cast::<IDirect3DDxgiInterfaceAccess>()
                        .map_err(backend)?;
                    let texture: ID3D11Texture2D =
                        unsafe { access.GetInterface().map_err(backend)? };
                    events.download_and_publish(
                        || download(&device, &context, &texture, crop, &mut staging),
                        || ensure_window(hwnd, window.process_id),
                        |pixels| {
                            sequence += 1;
                            inbox.publish(Arc::new(
                                pixels.frame(&name, sequence, generation, captured),
                            ));
                        },
                    )?;
                }
            }
            events.wait(TICK);
        }
        Ok(())
    })();
    // 错误应先写给读者，即使系统的关闭调用没有及时返回。
    if let Err(error) = &result {
        inbox.fail(error.clone());
    }
    let _ = item.RemoveClosed(closed_registration);
    let _ = pool.RemoveFrameArrived(arrival_registration);
    let session_close = session.Close().map_err(backend);
    let pool_close = pool.Close().map_err(backend);
    result.and(session_close).and(pool_close)
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), VideoError> {
    let mut device = None;
    let mut context = None;
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        unsafe {
            if D3D11CreateDevice(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .is_ok()
                && let (Some(device), Some(context)) = (device.take(), context.take())
            {
                return Ok((device, context));
            }
        }
    }
    Err(backend("无法创建设备 D3D11"))
}

fn client_crop(hwnd: HWND, size: SizeInt32) -> Result<Option<RectPx>, VideoError> {
    let mut client = RECT::default();
    let mut origin = POINT::default();
    let mut end = POINT::default();
    let mut bounds = RECT::default();
    unsafe {
        if GetClientRect(hwnd, &mut client).is_err() {
            return Ok(None);
        }
        end.x = client.right;
        end.y = client.bottom;
        if !ClientToScreen(hwnd, &mut origin).as_bool() || !ClientToScreen(hwnd, &mut end).as_bool()
        {
            return Ok(None);
        }
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut bounds).cast(),
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            return Ok(None);
        }
    }
    Ok(crop_rect(origin, end, bounds, size))
}

fn crop_rect(origin: POINT, end: POINT, bounds: RECT, size: SizeInt32) -> Option<RectPx> {
    // 移动与缩放过程中，快照和 DWM 边界可能来自不同帧。跳过不匹配的图，不用近似边界裁切。
    if (
        bounds.right.checked_sub(bounds.left)?,
        bounds.bottom.checked_sub(bounds.top)?,
    ) != (size.Width, size.Height)
    {
        return None;
    }
    let crop = RectPx {
        x: u32::try_from(origin.x.checked_sub(bounds.left)?).ok()?,
        y: u32::try_from(origin.y.checked_sub(bounds.top)?).ok()?,
        w: u32::try_from(end.x.checked_sub(origin.x)?).ok()?,
        h: u32::try_from(end.y.checked_sub(origin.y)?).ok()?,
    };
    crop.fits_in(
        u32::try_from(size.Width).ok()?,
        u32::try_from(size.Height).ok()?,
    )
    .then_some(crop)
}

fn download(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    crop: RectPx,
    staging: &mut Option<ID3D11Texture2D>,
) -> Result<Pixels, VideoError> {
    unsafe {
        let mut spec = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut spec);
        if !crop.fits_in(spec.Width, spec.Height) {
            return Err(VideoError::InvalidFrame);
        }
        if staging.is_none() {
            spec.Usage = D3D11_USAGE_STAGING;
            spec.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            spec.BindFlags = 0;
            spec.MiscFlags = 0;
            device
                .CreateTexture2D(&spec, None, Some(staging))
                .map_err(backend)?;
        }
        let staging = staging.as_ref().ok_or(VideoError::InvalidFrame)?;
        context.CopyResource(staging, texture);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .map_err(backend)?;
        let result = copy_crop(map.pData.cast(), map.RowPitch as usize, crop);
        context.Unmap(staging, 0);
        result
    }
}

// 由下载方持有有效 D3D11 映射，且 crop 已在映射纹理尺寸内。
unsafe fn copy_crop(data: *const u8, pitch: usize, crop: RectPx) -> Result<Pixels, VideoError> {
    let stride = (crop.w as usize)
        .checked_mul(4)
        .ok_or(VideoError::InvalidFrame)?;
    let left = (crop.x as usize)
        .checked_mul(4)
        .ok_or(VideoError::InvalidFrame)?;
    let size = stride
        .checked_mul(crop.h as usize)
        .ok_or(VideoError::InvalidFrame)?;
    if data.is_null() || left.checked_add(stride).is_none_or(|right| right > pitch) {
        return Err(VideoError::InvalidFrame);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(backend)?;
    for y in crop.y..crop.y + crop.h {
        let start = (y as usize)
            .checked_mul(pitch)
            .and_then(|start| start.checked_add(left))
            .ok_or(VideoError::InvalidFrame)?;
        let row = unsafe { slice::from_raw_parts(data.add(start), stride) };
        bytes.extend_from_slice(row);
        #[cfg(test)]
        crate::capture_bench::record_copy(row);
    }
    Ok(Pixels {
        width: crop.w,
        height: crop.h,
        format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout { offset: 0, stride }],
        bytes: crate::pixels::share(bytes),
    })
}

#[cfg(any(test, feature = "capture-bench"))]
pub(crate) fn bench_bgra(input: &[u8], pitch: usize, crop: RectPx) -> Result<Pixels, VideoError> {
    let rows = crop.y.checked_add(crop.h).ok_or(VideoError::InvalidFrame)?;
    if pitch.checked_mul(rows as usize) != Some(input.len()) {
        return Err(VideoError::InvalidFrame);
    }
    // 安全性：持有完整的模拟映射，行内的起点和宽度由 copy_crop 校验。
    unsafe { copy_crop(input.as_ptr(), pitch, crop) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::tests::{LIMIT, MOMENTS, WAIT, interleave, source, watch_waits};

    #[test]
    fn spec06_window_change_during_download_never_replaces_the_last_valid_frame() {
        use crate::{FrameHub, RawFrame, VideoCapture, worker::tests::frame};
        use std::{num::NonZeroUsize, sync::mpsc, time::Instant};

        // X90 最小反例：取到时间戳后卡在映射下载，关闭事件到达后才允许下载返回。
        for stamp in [0, 1, 1234] {
            for change in ["关闭", "句柄复用", "最小化", "正常", "取消"] {
                let (started, blocked) = mpsc::channel();
                let (resume, gate) = mpsc::channel();
                let native =
                    NativeSource::open("下载回放", 3000, move |inbox, cancel, ready| {
                        let events = Arc::new(WindowEvents::new(cancel.clone()));
                        ready.send(Ok(())).unwrap();
                        inbox.publish(frame(1));
                        events.arrived(stamp);
                        let at = events.take_stamp(|| Ok(()))?.unwrap();
                        events.download_and_publish(
                            || {
                                started.send(events.clone()).unwrap();
                                gate.recv_timeout(LIMIT).unwrap();
                                let crop = RectPx {
                                    x: 0,
                                    y: 0,
                                    w: 1,
                                    h: 1,
                                };
                                bench_bgra(&[0; 4], 4, crop)
                            },
                            || match change {
                                "句柄复用" => Err(VideoError::WindowClosed),
                                "最小化" => Err(VideoError::WindowMinimized),
                                _ => Ok(()),
                            },
                            |pixels| {
                                inbox.publish(Arc::new(pixels.frame("回放", 2, 1, at)));
                                // 放行读线程，复现下一轮窗口检查尚未执行的交错。
                                assert!(cancel.wait(WAIT));
                            },
                        )
                    })
                    .unwrap();
                let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
                let hub = capture.hub();
                let generation = capture.start(native, 3000).unwrap();
                let events = blocked.recv_timeout(LIMIT).unwrap();
                // SPEC-06：先取版本再查快照，发布和故障都能唤醒被下载栅栏挡住的测试。
                let wait_until = |pending: &dyn Fn(&Result<Arc<RawFrame>, VideoError>) -> bool| {
                    let wake = hub.frame_wake().unwrap();
                    let start = Instant::now();
                    loop {
                        let version = wake.version();
                        let next = hub.latest(generation);
                        if !pending(&next) {
                            break next;
                        }
                        assert!(wake.wait(
                            version,
                            LIMIT.saturating_sub(start.elapsed()),
                            std::future::pending(),
                        ));
                    }
                };
                wait_until(&|next| matches!(next, Err(VideoError::NoFrames))).unwrap();
                assert_eq!(hub.latest(generation).unwrap().frame_seq, 1);
                match change {
                    "关闭" => events.close(),
                    "取消" => events.cancel.cancel(),
                    _ => {}
                }
                resume.send(()).unwrap();
                let next = wait_until(&|next| matches!(next, Ok(frame) if frame.frame_seq == 1));
                if change == "正常" {
                    let frame = next.unwrap();
                    assert_eq!((frame.frame_seq, frame.captured_at_ms), (2, stamp));
                    capture.stop(3000).unwrap();
                } else {
                    let expected = match change {
                        "最小化" => VideoError::WindowMinimized,
                        "取消" => VideoError::SourceLost,
                        _ => VideoError::WindowClosed,
                    };
                    assert_eq!(next.unwrap_err(), expected);
                    assert_eq!(hub.last_valid_frame(generation).unwrap().frame_seq, 1);
                    let stopped = if change == "取消" {
                        Ok(())
                    } else {
                        Err(expected)
                    };
                    assert_eq!(capture.stop(3000), stopped);
                }
            }
        }
    }

    #[test]
    fn shared_signal_rechecks_each_waiter_and_cancels_all() {
        use std::{collections::HashSet, sync::mpsc, thread, time::Instant};

        let mut native = source();
        let signal = native.cancellation().unwrap();
        let events = WindowEvents::new(signal.clone());
        let sleeps = watch_waits(&signal);
        let (frame, read) = mpsc::channel();
        let (window, ready) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| frame.send(native.next_frame(15_000)).unwrap());
            scope.spawn(|| {
                events.wait(WAIT);
                window.send(signal.is_cancelled()).unwrap();
            });
            // 同一线程的虚假唤醒不能替另一方作证，每次通知后两方都必须复查并继续等。
            let wait_both = |notifications| {
                let start = Instant::now();
                let mut waiting = HashSet::new();
                while waiting.len() < 2 {
                    let sleep = sleeps
                        .recv_timeout(LIMIT.saturating_sub(start.elapsed()))
                        .unwrap();
                    if sleep.notifications == notifications {
                        waiting.insert(sleep.thread);
                    }
                }
            };
            wait_both(0);
            signal.notify();
            wait_both(1);
            assert!(read.try_recv().is_err());
            assert!(ready.try_recv().is_err());
            signal.cancel();
            assert!(ready.recv_timeout(LIMIT).unwrap());
            assert_eq!(
                read.recv_timeout(LIMIT).unwrap().unwrap_err(),
                VideoError::SourceLost
            );
        });
        native.stop(3000).unwrap();
    }

    #[test]
    fn arrival_close_and_cancel_cover_every_wait_boundary() {
        for when in MOMENTS {
            for event in ["到帧", "关闭", "停止"] {
                let signal = CaptureCancellation::default();
                let events = WindowEvents::new(signal.clone());
                interleave(
                    &signal,
                    when,
                    || events.wait(WAIT),
                    || match event {
                        "到帧" => events.arrived(0),
                        "关闭" => events.close(),
                        _ => signal.cancel(),
                    },
                );
                assert_eq!(signal.is_cancelled(), event == "停止");
                if event == "关闭" {
                    assert_eq!(events.take_stamp(|| Ok(())), Err(VideoError::WindowClosed));
                } else {
                    let expected = (event == "到帧").then_some(0);
                    assert_eq!(events.take_stamp(|| Ok(())), Ok(expected));
                    assert_eq!(events.take_stamp(|| Ok(())), Ok(None));
                }
            }
        }
    }

    #[test]
    fn window_status_precedes_pending_stamp_and_latest_arrival_is_consumed_once() {
        let events = WindowEvents::new(CaptureCancellation::default());
        // 无到帧回调时仍回到窗口状态检查，最小化不能被等待吞掉。
        events.wait(Duration::ZERO);
        let minimized = || Err(VideoError::WindowMinimized);
        assert_eq!(
            events.take_stamp(minimized),
            Err(VideoError::WindowMinimized)
        );
        events.arrived(9);
        events.arrived(12);
        assert_eq!(events.take_stamp(|| Ok(())), Ok(Some(12)));
        assert_eq!(events.take_stamp(|| Ok(())), Ok(None));
        events.arrived(23);
        assert_eq!(
            events.take_stamp(minimized),
            Err(VideoError::WindowMinimized)
        );
        events.close();
        assert_eq!(events.take_stamp(minimized), Err(VideoError::WindowClosed));
    }

    #[test]
    #[ignore = "合成 WGC 映射行到共享帧，使用 release 运行"]
    fn bench_wgc_capture_1080p() {
        let crop = RectPx {
            x: 8,
            y: 2,
            w: 1920,
            h: 1080,
        };
        let pitch = 1920 * 4 + 64;
        let input = vec![91; pitch * (crop.y + crop.h) as usize];
        crate::capture_bench::measure("WGC/BGRA", || bench_bgra(&input, pitch, crop));
    }

    #[test]
    fn crops_client_bounds_using_mapped_row_pitch() {
        let crop = crop_rect(
            POINT { x: -9, y: 30 },
            POINT { x: -8, y: 32 },
            RECT {
                left: -10,
                top: 29,
                right: -7,
                bottom: 32,
            },
            SizeInt32 {
                Width: 3,
                Height: 3,
            },
        )
        .unwrap();
        assert_eq!(
            crop,
            RectPx {
                x: 1,
                y: 1,
                w: 1,
                h: 2
            }
        );
        let mut input = [0u8; 48];
        input[20..24].copy_from_slice(&[1, 2, 3, 4]);
        input[36..40].copy_from_slice(&[5, 6, 7, 8]);
        assert_eq!(
            &*unsafe { copy_crop(input.as_ptr(), 16, crop) }
                .unwrap()
                .bytes,
            &[1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn mapped_crop_copies_only_client_rows_once() {
        for pitch in [24, 28, 37] {
            for x in 0..6 {
                for w in 1..=6 - x {
                    let crop = RectPx { x, y: 2, w, h: 3 };
                    let input: Vec<_> = (0..pitch * 5).map(|i| (i * 23) as u8).collect();
                    let left = x as usize * 4;
                    let stride = w as usize * 4;
                    let expected = input
                        .chunks_exact(pitch)
                        .skip(2)
                        .flat_map(|row| &row[left..left + stride])
                        .copied()
                        .collect();
                    let frame = crate::capture_bench::check_capture(
                        || bench_bgra(&input, pitch, crop),
                        expected,
                        stride * 3,
                    );
                    assert_eq!((frame.width, frame.height), (w, 3));
                    assert_eq!(frame.pixel_format, PixelFormat::Bgra8);
                    assert_eq!(frame.planes, [PlaneLayout { offset: 0, stride }]);
                }
            }
            let crop = RectPx {
                x: 1,
                y: 0,
                w: (pitch / 4) as u32,
                h: 1,
            };
            assert!(matches!(
                bench_bgra(&vec![0; pitch], pitch, crop),
                Err(VideoError::InvalidFrame)
            ));
        }
    }
}
