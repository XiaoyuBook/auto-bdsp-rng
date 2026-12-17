//! DirectShow 采集卡兼容源。图与设备过滤器始终在同一个 MTA 工作线程释放。

use std::{
    mem::{self, size_of},
    ptr::{self, NonNull},
    slice,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use windows::{
    Win32::{
        Foundation::S_OK,
        Graphics::Gdi::BITMAPINFOHEADER,
        Media::{DirectShow::*, MediaFoundation::*},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IBindCtx, IMoniker,
                StructuredStorage::IPropertyBag,
            },
            Variant::{VARIANT, VariantClear, VariantToStringAlloc},
        },
    },
    core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PWSTR, Ref, implement, w},
};
use windows_core::interface;

use crate::{
    CaptureCancellation, CaptureDevice, CaptureSource, DeviceMode, PixelFormat, PlaneLayout,
    VideoError, mode_rank, monotonic_ms,
    pixels::{CapturedPixels, Pixels, parse_mjpg},
    worker::{Apartment, Inbox, NativeSource, Ready, TICK, backend, enumerate},
};

use windows::Win32::Media::MediaFoundation::{
    FORMAT_VideoInfo as FORMAT_VIDEO_INFO, FORMAT_VideoInfo2 as FORMAT_VIDEO_INFO2,
};

const SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

// SDK 已移除 qedit.h。保留完整方法顺序，参数布局来自 Sample Grabber 的 COM 接口合同。
#[interface("6b652fff-11fe-4fce-92ad-0266b5d7c78f")]
unsafe trait ISampleGrabber: IUnknown {
    fn set_one_shot(&self, enabled: windows::core::BOOL) -> HRESULT;
    fn set_media_type(&self, media: *const AM_MEDIA_TYPE) -> HRESULT;
    fn get_connected_media_type(&self, media: *mut AM_MEDIA_TYPE) -> HRESULT;
    fn set_buffer_samples(&self, enabled: windows::core::BOOL) -> HRESULT;
    fn get_current_buffer(&self, size: *mut i32, buffer: *mut i32) -> HRESULT;
    fn get_current_sample(&self, sample: *mut *mut core::ffi::c_void) -> HRESULT;
    fn set_callback(&self, callback: *mut core::ffi::c_void, method: i32) -> HRESULT;
}

#[interface("0579154a-2b53-4994-b0d0-e773148eff85")]
unsafe trait ISampleGrabberCB: IUnknown {
    fn sample_cb(&self, time: f64, sample: Ref<IMediaSample>) -> HRESULT;
    fn buffer_cb(&self, time: f64, buffer: *mut u8, length: i32) -> HRESULT;
}

/// 在 `timeout_ms` 毫秒内枚举 DirectShow 视频输入。设备没有 `DevicePath` 时使用 moniker 显示名。
pub fn enumerate_devices(timeout_ms: u64) -> Result<Vec<CaptureDevice>, VideoError> {
    enumerate("video-dshow-enumerate", timeout_ms, || {
        let _apartment = Apartment::enter()?;
        Ok(monikers()?.into_iter().map(|(info, _)| info).collect())
    })
}

/// 以枚举返回的设备路径打开视频源。默认优先接近 1920×1080、30 FPS 的流畅模式，同档优先 MJPEG。
/// 指定模式则匹配宽高并请求给定帧率。打开最多等待 `timeout_ms` 毫秒。
pub fn open(
    device_id: String,
    mode: Option<DeviceMode>,
    generation: u64,
    timeout_ms: u64,
) -> Result<impl CaptureSource, VideoError> {
    if let Some(mode) = mode {
        mode.validate()?;
    }
    if device_id.is_empty() {
        return Err(backend("DirectShow 设备路径为空"));
    }
    NativeSource::open("video-dshow", timeout_ms, move |inbox, cancel, ready| {
        run(device_id, mode, generation, inbox, cancel, ready)
    })
}

fn property(moniker: &IMoniker, key: windows::core::PCWSTR) -> Option<String> {
    unsafe {
        let bag: IPropertyBag = moniker
            .BindToStorage(None::<&IBindCtx>, None::<&IMoniker>)
            .ok()?;
        let mut value = VARIANT::default();
        let result = bag
            .Read(key, &mut value, None)
            .and_then(|()| VariantToStringAlloc(&value));
        let _ = VariantClear(&mut value);
        result.ok().and_then(take_string)
    }
}

fn take_string(value: PWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    unsafe {
        let string = value.to_string().ok().filter(|value| !value.is_empty());
        CoTaskMemFree(Some(value.0.cast()));
        string
    }
}

fn monikers() -> Result<Vec<(CaptureDevice, IMoniker)>, VideoError> {
    unsafe {
        let factory: ICreateDevEnum =
            CoCreateInstance(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER)
                .map_err(backend)?;
        let mut list = None;
        factory
            .CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut list, 0)
            .map_err(backend)?;
        let mut devices = Vec::new();
        if let Some(list) = list {
            loop {
                let mut item = [None];
                let result = list.Next(&mut item, None);
                result.ok().map_err(backend)?;
                let Some(next) = item[0].take() else {
                    break;
                };
                let Some(id) = property(&next, w!("DevicePath")).or_else(|| {
                    let context = windows::Win32::System::Com::CreateBindCtx(0).ok()?;
                    next.GetDisplayName(&context, None::<&IMoniker>)
                        .ok()
                        .and_then(take_string)
                }) else {
                    continue;
                };
                let name = property(&next, w!("FriendlyName")).unwrap_or_else(|| id.clone());
                devices.push((CaptureDevice { id, name }, next));
            }
        }
        Ok(devices)
    }
}

struct DriverType(NonNull<AM_MEDIA_TYPE>);
impl DriverType {
    fn media(&self) -> &AM_MEDIA_TYPE {
        unsafe { self.0.as_ref() }
    }
    fn media_mut(&mut self) -> &mut AM_MEDIA_TYPE {
        unsafe { self.0.as_mut() }
    }
}
impl Drop for DriverType {
    fn drop(&mut self) {
        free_media(self.media_mut());
        unsafe {
            CoTaskMemFree(Some(self.0.as_ptr().cast()));
        }
    }
}

fn free_media(media: &mut AM_MEDIA_TYPE) {
    unsafe {
        CoTaskMemFree(Some(media.pbFormat.cast()));
        mem::ManuallyDrop::drop(&mut media.pUnk);
    }
}

#[derive(Clone, Copy)]
struct Format {
    subtype: GUID,
    width: u32,
    height: u32,
    bottom_up: bool,
    size_image: u32,
}

fn header_offsets(media: &AM_MEDIA_TYPE) -> Option<(usize, usize)> {
    match media.formattype {
        FORMAT_VIDEO_INFO if media.cbFormat as usize >= size_of::<VIDEOINFOHEADER>() => Some((
            mem::offset_of!(VIDEOINFOHEADER, bmiHeader),
            mem::offset_of!(VIDEOINFOHEADER, AvgTimePerFrame),
        )),
        FORMAT_VIDEO_INFO2 if media.cbFormat as usize >= size_of::<VIDEOINFOHEADER2>() => Some((
            mem::offset_of!(VIDEOINFOHEADER2, bmiHeader),
            mem::offset_of!(VIDEOINFOHEADER2, AvgTimePerFrame),
        )),
        _ => None,
    }
    .filter(|_| !media.pbFormat.is_null())
}

fn metadata(media: &AM_MEDIA_TYPE) -> Option<(Format, i64)> {
    let (bitmap, duration) = header_offsets(media)?;
    let (bitmap, duration) = unsafe {
        (
            media
                .pbFormat
                .add(bitmap)
                .cast::<BITMAPINFOHEADER>()
                .read_unaligned(),
            media.pbFormat.add(duration).cast::<i64>().read_unaligned(),
        )
    };
    let width = u32::try_from(bitmap.biWidth).ok().filter(|w| *w > 0)?;
    let height = bitmap.biHeight.unsigned_abs();
    if height == 0 {
        return None;
    }
    Some((
        Format {
            subtype: media.subtype,
            width,
            height,
            bottom_up: bitmap.biHeight > 0,
            size_image: bitmap.biSizeImage,
        },
        duration,
    ))
}

const TICKS_PER_SECOND: u32 = 10_000_000;

// DirectShow 的帧间隔以 100 ns 为单位。调用方已校验帧率分子、分母非零。
fn frame_period(fps_numerator: u32, fps_denominator: u32) -> i64 {
    let numerator = i64::from(fps_numerator);
    (i64::from(TICKS_PER_SECOND) * i64::from(fps_denominator) + numerator / 2) / numerator
}

fn candidate_periods(
    native: i64,
    bounds: Option<(i64, i64)>,
    requested: Option<i64>,
) -> [Option<i64>; 2] {
    if let Some(period) = requested {
        let supported =
            native == period || bounds.is_some_and(|(min, max)| (min..=max).contains(&period));
        return [Some(period).filter(|p| *p > 0 && supported), None];
    }
    // 有些驱动声明连续范围，实际只接受离散帧率。默认打开始终保留驱动原始间隔作为独立候选。
    let adjusted = bounds
        .filter(|(min, max)| *min > 0 && min <= max)
        .map(|(min, max)| frame_period(mode_rank::TARGET_FPS, 1).clamp(min, max))
        .filter(|period| *period != native);
    [Some(native), adjusted]
}

fn set_format(config: &IAMStreamConfig, mode: Option<DeviceMode>) -> Result<GUID, VideoError> {
    unsafe {
        let mut count = 0;
        let mut cap_size = 0;
        config
            .GetNumberOfCapabilities(&mut count, &mut cap_size)
            .map_err(backend)?;
        if !(1..=8192).contains(&cap_size) {
            return Err(backend("DirectShow 模式能力长度无效"));
        }
        let requested = mode.map(|m| frame_period(m.fps_numerator, m.fps_denominator));
        let mut media_types = Vec::new();
        let mut candidates = Vec::new();
        let subtypes = [
            MEDIASUBTYPE_MJPG,
            MEDIASUBTYPE_YUY2,
            MEDIASUBTYPE_NV12,
            MEDIASUBTYPE_RGB24,
        ];
        for index in 0..count {
            let mut address = ptr::null_mut();
            let mut capabilities = vec![0u8; cap_size as usize];
            let status = config.GetStreamCaps(index, &mut address, capabilities.as_mut_ptr());
            let Some(native) = NonNull::new(address).map(DriverType) else {
                continue;
            };
            if status.is_err() {
                continue;
            }
            let Some((native_format, native_period)) = metadata(native.media()) else {
                continue;
            };
            let Some(priority) = subtypes
                .iter()
                .position(|subtype| *subtype == native_format.subtype)
            else {
                continue;
            };
            let Format { width, height, .. } = native_format;
            if mode.is_some_and(|m| (width, height) != (m.width, m.height)) {
                continue;
            }
            let bounds = (capabilities.len() >= size_of::<VIDEO_STREAM_CONFIG_CAPS>()).then(|| {
                let caps = capabilities
                    .as_ptr()
                    .cast::<VIDEO_STREAM_CONFIG_CAPS>()
                    .read_unaligned();
                (caps.MinFrameInterval, caps.MaxFrameInterval)
            });
            let media_index = media_types.len();
            for period in candidate_periods(native_period, bounds, requested)
                .into_iter()
                .flatten()
            {
                let rank = mode_rank::rank(
                    width,
                    height,
                    TICKS_PER_SECOND,
                    u64::try_from(period).unwrap_or(0),
                    priority,
                );
                candidates.push((rank, media_index, period));
            }
            media_types.push(native);
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, media_index, period) in candidates {
            let media = media_types[media_index].media();
            // 只改这个原生格式块的帧间隔。尝试下一个候选时也要写回对应间隔。
            let (_, offset) = header_offsets(media).unwrap();
            media
                .pbFormat
                .add(offset)
                .cast::<i64>()
                .write_unaligned(period);
            if config.SetFormat(media).is_ok() {
                return Ok(media.subtype);
            }
        }
    }
    Err(backend("设备没有匹配的 DirectShow 视频模式"))
}

#[implement(ISampleGrabberCB)]
struct GrabberCallback {
    inbox: Arc<Inbox>,
    cancel: CaptureCancellation,
    id: String,
    generation: u64,
    sequence: AtomicU64,
    format: Mutex<Format>,
}

#[allow(non_snake_case)]
impl ISampleGrabberCB_Impl for GrabberCallback_Impl {
    unsafe fn sample_cb(&self, _time: f64, sample: Ref<IMediaSample>) -> HRESULT {
        let captured_at = monotonic_ms();
        if !self.cancel.is_cancelled()
            && let Some(sample) = sample.as_ref()
        {
            unsafe {
                let dynamic = sample
                    .GetMediaType()
                    .ok()
                    .and_then(NonNull::new)
                    .map(DriverType);
                let format = {
                    let mut current = self.format.lock().unwrap();
                    if let Some(media) = &dynamic {
                        let Some((updated, _)) = metadata(media.media()) else {
                            return S_OK;
                        };
                        // 动态类型仅附在转换帧上，后续样本继续沿用它。
                        *current = updated;
                    }
                    *current
                };
                let length = sample.GetActualDataLength();
                if let Ok(data) = sample.GetPointer()
                    && !data.is_null()
                    && length > 0
                    && let Ok(captured) =
                        unpack_captured(format, slice::from_raw_parts(data, length as usize))
                    && !self.cancel.is_cancelled()
                {
                    let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
                    self.inbox.publish_captured(captured.into_captured(
                        &self.id,
                        sequence,
                        self.generation,
                        captured_at,
                    ));
                }
            }
        }
        S_OK
    }

    unsafe fn buffer_cb(&self, _time: f64, _buffer: *mut u8, _length: i32) -> HRESULT {
        S_OK
    }
}

fn run(
    id: String,
    mode: Option<DeviceMode>,
    generation: u64,
    inbox: Arc<Inbox>,
    cancel: CaptureCancellation,
    ready: Ready,
) -> Result<(), VideoError> {
    let _apartment = Apartment::enter()?;
    unsafe {
        let (_, moniker) = monikers()?
            .into_iter()
            .find(|(device, _)| device.id.eq_ignore_ascii_case(&id))
            .ok_or(VideoError::SourceLost)?;
        let source: IBaseFilter = moniker
            .BindToObject(None::<&IBindCtx>, None::<&IMoniker>)
            .map_err(backend)?;
        let graph: IGraphBuilder =
            CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER).map_err(backend)?;
        let builder: ICaptureGraphBuilder2 =
            CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER)
                .map_err(backend)?;
        builder.SetFiltergraph(&graph).map_err(backend)?;
        graph
            .AddFilter(&source, w!("Video Input"))
            .map_err(backend)?;
        let mut raw = ptr::null_mut();
        builder
            .FindInterface(
                Some(&PIN_CATEGORY_CAPTURE),
                Some(&MEDIATYPE_Video),
                &source,
                &IAMStreamConfig::IID,
                &mut raw,
            )
            .map_err(backend)?;
        if raw.is_null() {
            return Err(backend("设备没有采集模式接口"));
        }
        let config = IAMStreamConfig::from_raw(raw);
        let subtype = set_format(&config, mode)?;
        let grabber_filter: IBaseFilter =
            CoCreateInstance(&SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER).map_err(backend)?;
        let renderer: IBaseFilter =
            CoCreateInstance(&NULL_RENDERER, None, CLSCTX_INPROC_SERVER).map_err(backend)?;
        let grabber: ISampleGrabber = grabber_filter.cast().map_err(backend)?;
        graph
            .AddFilter(&grabber_filter, w!("Sample Grabber"))
            .map_err(backend)?;
        graph
            .AddFilter(&renderer, w!("Null Renderer"))
            .map_err(backend)?;
        let constraint = AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype,
            ..Default::default()
        };
        grabber.set_media_type(&constraint).ok().map_err(backend)?;
        grabber.set_one_shot(false.into()).ok().map_err(backend)?;
        grabber
            .set_buffer_samples(false.into())
            .ok()
            .map_err(backend)?;
        builder
            .RenderStream(
                Some(&PIN_CATEGORY_CAPTURE),
                &MEDIATYPE_Video,
                &source,
                &grabber_filter,
                &renderer,
            )
            .map_err(backend)?;
        let mut connected = AM_MEDIA_TYPE::default();
        let result = grabber
            .get_connected_media_type(&mut connected)
            .ok()
            .map_err(backend);
        let format = metadata(&connected).map(|(format, _)| format);
        free_media(&mut connected);
        result?;
        let format = format.ok_or(VideoError::InvalidFrame)?;
        let callback: ISampleGrabberCB = GrabberCallback {
            inbox: inbox.clone(),
            cancel: cancel.clone(),
            id,
            generation,
            sequence: AtomicU64::new(0),
            format: Mutex::new(format),
        }
        .into();
        let control: IMediaControl = graph.cast().map_err(backend)?;
        let events: IMediaEvent = graph.cast().map_err(backend)?;
        grabber
            .set_callback(callback.as_raw(), 0)
            .ok()
            .map_err(backend)?;
        let result = control.Run().map_err(backend);
        if result.is_ok() && ready.send(Ok(())).is_ok() {
            'capture: while !cancel.wait(TICK) {
                let (mut code, mut a, mut b) = (0, 0, 0);
                while events.GetEvent(&mut code, &mut a, &mut b, 0).is_ok() {
                    let _ = events.FreeEventParams(code, a, b);
                    match code as u32 {
                        EC_DEVICE_LOST | EC_ERRORABORT | EC_STREAM_ERROR_STOPPED | EC_COMPLETE => {
                            inbox.fail(VideoError::SourceLost);
                            break 'capture;
                        }
                        _ => {}
                    }
                }
            }
        }
        let release = control.Stop().map_err(backend);
        let unregister = grabber
            .set_callback(ptr::null_mut(), 0)
            .ok()
            .map_err(backend);
        result.and(release).and(unregister)
    }
}

/// 生产采集回调入口：MJPG 只解帧头获取宽高并复制压缩字节，其余格式与 `unpack` 一致。
fn unpack_captured(format: Format, bytes: &[u8]) -> Result<CapturedPixels, VideoError> {
    if format.subtype == MEDIASUBTYPE_MJPG {
        return parse_mjpg(bytes);
    }
    unpack(format, bytes).map(CapturedPixels::Raw)
}

fn unpack(format: Format, bytes: &[u8]) -> Result<Pixels, VideoError> {
    let w = format.width as usize;
    let h = format.height as usize;
    if format.subtype == MEDIASUBTYPE_MJPG {
        return Pixels::from_image(bytes, Some(image::ImageFormat::Jpeg));
    }
    if format.subtype == MEDIASUBTYPE_RGB24 {
        let width_bytes = w.checked_mul(3).ok_or(VideoError::InvalidFrame)?;
        let padded = width_bytes.checked_add(3).ok_or(VideoError::InvalidFrame)? & !3;
        let stride = padded.max(format.size_image as usize / h);
        let needed = (h - 1)
            .checked_mul(stride)
            .and_then(|offset| offset.checked_add(width_bytes))
            .ok_or(VideoError::InvalidFrame)?;
        if needed > bytes.len() {
            return Err(VideoError::InvalidFrame);
        }
        let out_stride = w.checked_mul(4).ok_or(VideoError::InvalidFrame)?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(out_stride.checked_mul(h).ok_or(VideoError::InvalidFrame)?)
            .map_err(backend)?;
        // BI_RGB 正高是从底行起存，负高已为从顶部起存。每行独立跳过 DWORD 尾部对齐。
        for row in 0..h {
            let first = stride * if format.bottom_up { h - row - 1 } else { row };
            for bgr in bytes[first..first + width_bytes].chunks_exact(3) {
                output.extend_from_slice(&[bgr[0], bgr[1], bgr[2], 255]);
            }
        }
        return Ok(Pixels {
            width: format.width,
            height: format.height,
            format: PixelFormat::Bgra8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: out_stride,
            }],
            bytes: crate::pixels::share(output),
        });
    }
    if !w.is_multiple_of(2) {
        return Err(VideoError::InvalidFrame);
    }
    let (pixel_format, row_width, rows) = match format.subtype {
        MEDIASUBTYPE_YUY2 => (
            PixelFormat::Yuy2,
            w.checked_mul(2).ok_or(VideoError::InvalidFrame)?,
            h,
        ),
        MEDIASUBTYPE_NV12 if h.is_multiple_of(2) => (PixelFormat::Nv12, w, h + h / 2),
        _ => return Err(VideoError::InvalidFrame),
    };
    let stride = row_width.max(format.size_image as usize / rows);
    let mut planes = vec![PlaneLayout { offset: 0, stride }];
    if pixel_format == PixelFormat::Nv12 {
        planes.push(PlaneLayout {
            offset: stride.checked_mul(h).ok_or(VideoError::InvalidFrame)?,
            stride,
        });
    }
    let pixels = Pixels {
        width: format.width,
        height: format.height,
        format: pixel_format,
        planes,
        // 回调返回后驱动可复用此样本，整块保留含行尾填充的 YUV 字节。
        bytes: crate::pixels::share(bytes.to_vec()),
    };
    #[cfg(test)]
    crate::capture_bench::record_copy(bytes);
    pixels.frame("", 0, 0, 0).validate_layout()?;
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "合成 DirectShow 样本到共享帧，使用 release 运行"]
    fn bench_dshow_capture_1080p() {
        use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};

        // MJPG 与 MF 共用解码入口。压缩在计时外完成，RGB24 按正高位图从底向上读。
        let pixels = 1920 * 1080;
        let rgb: Vec<u8> = (0..pixels * 3).map(|i| (i / 23 + i / 5760) as u8).collect();
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
            .unwrap();
        for (name, subtype, input) in [
            ("DS/NV12", MEDIASUBTYPE_NV12, vec![91; pixels * 3 / 2]),
            ("DS/YUY2", MEDIASUBTYPE_YUY2, vec![91; pixels * 2]),
            ("DS/RGB24", MEDIASUBTYPE_RGB24, rgb),
            ("DS/MJPG", MEDIASUBTYPE_MJPG, jpeg),
        ] {
            let format = Format {
                subtype,
                width: 1920,
                height: 1080,
                bottom_up: true,
                size_image: input.len() as u32,
            };
            crate::capture_bench::measure(name, || unpack(format, &input));
        }
    }

    #[test]
    fn ranks_range_adjusted_period_and_retains_driver_default() {
        let slow = frame_period(5, 1);
        let target = frame_period(30, 1);
        assert_eq!(
            candidate_periods(slow, Some((target, slow)), None),
            [Some(slow), Some(target)]
        );
        let ntsc = frame_period(30_000, 1001);
        assert_eq!(
            candidate_periods(slow, Some((ntsc, slow)), None),
            [Some(slow), Some(ntsc)]
        );
        for bounds in [
            None,
            Some((0, slow)),
            Some((slow, target)),
            Some((slow, slow)),
        ] {
            assert_eq!(candidate_periods(slow, bounds, None), [Some(slow), None]);
        }
    }

    #[test]
    fn explicit_period_requires_native_match_or_advertised_range() {
        let slow = frame_period(5, 1);
        let target = frame_period(30, 1);
        assert_eq!(target, 333_333);
        assert_eq!(
            candidate_periods(slow, None, Some(slow)),
            [Some(slow), None]
        );
        assert_eq!(
            candidate_periods(slow, Some((target, slow)), Some(target)),
            [Some(target), None]
        );
        assert_eq!(candidate_periods(slow, None, Some(target)), [None, None]);
        assert_eq!(
            candidate_periods(slow, Some((target + 1, slow)), Some(target)),
            [None, None]
        );
        assert_eq!(candidate_periods(0, None, Some(0)), [None, None]);
    }

    #[test]
    fn flips_bottom_up_rgb24_with_row_padding() {
        let format = Format {
            subtype: MEDIASUBTYPE_RGB24,
            width: 1,
            height: 2,
            bottom_up: true,
            size_image: 8,
        };
        assert_eq!(
            &*unpack(format, &[1, 2, 3, 0, 4, 5, 6, 0]).unwrap().bytes,
            &[4, 5, 6, 255, 1, 2, 3, 255]
        );
    }

    #[test]
    fn rgb24_expands_both_directions_without_copying_the_output() {
        for w in 1..=8 {
            let active = w * 3;
            let stride = (active + 3) & !3;
            for bottom_up in [false, true] {
                let format = Format {
                    subtype: MEDIASUBTYPE_RGB24,
                    width: w as u32,
                    height: 3,
                    bottom_up,
                    size_image: (stride * 3) as u32,
                };
                let input: Vec<_> = (0..2 * stride + active).map(|i| i as u8).collect();
                let mut expected = Vec::new();
                for y in 0..3 {
                    let row = if bottom_up { 2 - y } else { y };
                    for x in 0..w {
                        let i = row * stride + x * 3;
                        expected.extend_from_slice(&input[i..i + 3]);
                        expected.push(255);
                    }
                }
                let frame =
                    crate::capture_bench::check_capture(|| unpack(format, &input), expected, 0);
                assert_eq!(frame.pixel_format, PixelFormat::Bgra8);
                assert_eq!(frame.planes[0].stride, w * 4);
                assert!(matches!(
                    unpack(format, &input[..input.len() - 1]),
                    Err(VideoError::InvalidFrame)
                ));
            }
        }
    }

    #[test]
    fn yuv_copies_the_borrowed_sample_once_including_padding() {
        for (subtype, pixel_format, active, rows) in [
            (MEDIASUBTYPE_NV12, PixelFormat::Nv12, 4, 6),
            (MEDIASUBTYPE_YUY2, PixelFormat::Yuy2, 8, 4),
        ] {
            for padding in 0..=4 {
                let stride = active + padding;
                let format = Format {
                    subtype,
                    width: 4,
                    height: 4,
                    bottom_up: false,
                    size_image: (stride * rows) as u32,
                };
                let input: Vec<_> = (0..stride * rows).map(|i| (i * 19) as u8).collect();
                let required = input.len() - padding;
                for len in required..=input.len() {
                    let sample = &input[..len];
                    let frame = crate::capture_bench::check_capture(
                        || unpack(format, sample),
                        sample.to_vec(),
                        len,
                    );
                    assert_ne!(frame.bytes.as_ptr(), sample.as_ptr());
                    assert_eq!(frame.pixel_format, pixel_format);
                    assert_eq!(frame.planes[0], PlaneLayout { offset: 0, stride });
                    if pixel_format == PixelFormat::Nv12 {
                        assert_eq!(
                            frame.planes[1],
                            PlaneLayout {
                                offset: 4 * stride,
                                stride
                            }
                        );
                    }
                }
                assert!(matches!(
                    unpack(format, &input[..required - 1]),
                    Err(VideoError::InvalidFrame)
                ));
            }
        }
    }

    #[test]
    fn mjpg_preserves_decoded_bytes_and_errors() {
        crate::capture_bench::check_mjpg(|input| {
            let format = Format {
                subtype: MEDIASUBTYPE_MJPG,
                width: 1,
                height: 1,
                bottom_up: false,
                size_image: input.len() as u32,
            };
            unpack(format, input)
        });
    }

    #[test]
    fn mjpg_deferred_capture_preserves_decoded_bytes_and_errors() {
        crate::capture_bench::check_mjpg(|input| {
            let format = Format {
                subtype: MEDIASUBTYPE_MJPG,
                width: 1,
                height: 1,
                bottom_up: false,
                size_image: input.len() as u32,
            };
            match unpack_captured(format, input)? {
                CapturedPixels::Raw(pixels) => Ok(pixels),
                CapturedPixels::Jpeg {
                    width,
                    height,
                    data,
                } => {
                    let pending =
                        crate::pixels::PendingJpeg::new("test", 1, 2, 3, width, height, data);
                    let frame = pending.materialize().ok_or(VideoError::InvalidFrame)?;
                    Ok(Pixels {
                        width: frame.width,
                        height: frame.height,
                        format: frame.pixel_format,
                        planes: frame.planes.clone(),
                        bytes: frame.bytes.clone(),
                    })
                }
            }
        });
    }
}
