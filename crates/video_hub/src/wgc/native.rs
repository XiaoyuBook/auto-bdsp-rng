use std::{
    mem::size_of,
    path::Path,
    slice,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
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
    let stamp = Arc::new(AtomicU64::new(0));
    let on_arrived = stamp.clone();
    let arrive_handler =
        TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
            on_arrived.store(monotonic_ms().saturating_add(1), Ordering::Release);
            Ok(())
        });
    let closed = Arc::new(AtomicBool::new(false));
    let on_closed = closed.clone();
    let closed_handler =
        TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            on_closed.store(true, Ordering::Release);
            Ok(())
        });
    let arrival_registration = pool.FrameArrived(&arrive_handler).map_err(backend)?;
    let closed_registration = item.Closed(&closed_handler).map_err(backend)?;
    let result = (|| {
        session.StartCapture().map_err(backend)?;
        if ready.send(Ok(())).is_err() {
            return Ok(());
        }
        let name = format!("wgc:{}:{}", window.process_id, window.hwnd);
        let mut staging = None;
        let mut sequence = 0;
        while !cancel.is_cancelled() {
            if closed.load(Ordering::Acquire) {
                return Err(VideoError::WindowClosed);
            }
            ensure_window(hwnd, window.process_id)?;
            let captured = stamp.swap(0, Ordering::AcqRel);
            if captured != 0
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
                    let pixels = download(&device, &context, &texture, crop, &mut staging)?;
                    if !cancel.is_cancelled() {
                        sequence += 1;
                        inbox.frame.store(Some(Arc::new(pixels.frame(
                            &name,
                            sequence,
                            generation,
                            captured - 1,
                        ))));
                    }
                }
            }
            cancel.wait(TICK);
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
        bytes.extend_from_slice(unsafe { slice::from_raw_parts(data.add(start), stride) });
    }
    Ok(Pixels {
        width: crop.w,
        height: crop.h,
        format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout { offset: 0, stride }],
        bytes: bytes.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let active = crop.w as usize * crop.h as usize * 4;
        // 安全性：持有完整的模拟映射，左右各留 32 字节，末行也在缓冲内。
        crate::capture_bench::measure("WGC/BGRA", active, || unsafe {
            copy_crop(input.as_ptr(), pitch, crop)
        });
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
}
