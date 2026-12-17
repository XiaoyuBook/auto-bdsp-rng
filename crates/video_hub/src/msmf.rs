//! Windows Media Foundation 原生采集，按设备符号链接打开异步读取器。

use std::{
    ptr, slice,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::CoTaskMemFree},
    core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, implement},
};

use crate::{
    CaptureCancellation, CaptureDevice, CaptureSource, DeviceMode, PixelFormat, PlaneLayout,
    VideoError, mode_rank, monotonic_ms,
    pixels::{CapturedPixels, Pixels, parse_mjpg},
    worker::{Apartment, Inbox, NativeSource, Ready, TICK, backend, enumerate},
};

use windows::Win32::Media::MediaFoundation::{
    MFVideoFormat_NV12 as MF_VIDEO_FORMAT_NV12, MFVideoFormat_RGB32 as MF_VIDEO_FORMAT_RGB32,
    MFVideoFormat_YUY2 as MF_VIDEO_FORMAT_YUY2,
};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

fn startup() -> Result<(), VideoError> {
    // 保留进程级引用，避免释放某一路时干扰其它读取器及系统工作队列。
    static START: OnceLock<Result<(), VideoError>> = OnceLock::new();
    START
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(backend) })
        .clone()
}

fn attributes(count: u32) -> Result<IMFAttributes, VideoError> {
    let mut attrs = None;
    unsafe {
        MFCreateAttributes(&mut attrs, count).map_err(backend)?;
    }
    attrs.ok_or_else(|| backend("无法创建 Media Foundation 属性"))
}

fn device_attributes() -> Result<IMFAttributes, VideoError> {
    let attrs = attributes(2)?;
    unsafe {
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(backend)?;
    }
    Ok(attrs)
}

fn text(attrs: &IMFAttributes, key: &GUID) -> Result<String, VideoError> {
    let mut value = PWSTR::null();
    let mut len = 0;
    unsafe {
        attrs
            .GetAllocatedString(key, &mut value, &mut len)
            .map_err(backend)?;
        let decoded = if value.is_null() {
            String::new()
        } else {
            String::from_utf16_lossy(slice::from_raw_parts(value.0, len as usize))
        };
        CoTaskMemFree(Some(value.0.cast()));
        Ok(decoded)
    }
}

/// 在 `timeout_ms` 毫秒内枚举采集设备及稳定符号链接。空列表表示没有可用设备。
pub fn enumerate_devices(timeout_ms: u64) -> Result<Vec<CaptureDevice>, VideoError> {
    enumerate("video-mf-enumerate", timeout_ms, || {
        let _apartment = Apartment::enter()?;
        startup()?;
        let attrs = device_attributes()?;
        let mut array: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0;
        unsafe {
            MFEnumDeviceSources(&attrs, &mut array, &mut count).map_err(backend)?;
            let mut devices = Vec::new();
            for i in 0..count as usize {
                if let Some(item) = array.add(i).read()
                    && let Ok(id) = text(
                        &item,
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                    )
                    && !id.is_empty()
                {
                    let name = text(&item, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                        .unwrap_or_else(|_| id.clone());
                    devices.push(CaptureDevice { id, name });
                }
            }
            CoTaskMemFree(Some(array.cast()));
            Ok(devices)
        }
    })
}

/// 在 `timeout_ms` 毫秒内按稳定符号链接打开设备。默认优先接近 1920×1080、30 FPS 的流畅模式，
/// 同档依次优先原生 NV12、YUY2、MJPEG、RGB32。
/// 指定模式则精确匹配宽高与帧率。`generation` 写入帧头，管理会话可重新绑定代数。
pub fn open(
    device_id: String,
    mode: Option<DeviceMode>,
    generation: u64,
    timeout_ms: u64,
) -> Result<impl CaptureSource, VideoError> {
    if let Some(mode) = mode {
        mode.validate()?;
    }
    if device_id.is_empty() || device_id.contains('\0') {
        return Err(backend("设备符号链接无效"));
    }
    NativeSource::open("video-mf", timeout_ms, move |inbox, cancel, ready| {
        run(device_id, mode, generation, inbox, cancel, ready)
    })
}

#[derive(Clone, Copy)]
struct Format {
    subtype: GUID,
    width: u32,
    height: u32,
    pitch: i32,
}

fn priority(id: GUID) -> Option<usize> {
    [
        MF_VIDEO_FORMAT_NV12,
        MF_VIDEO_FORMAT_YUY2,
        MFVideoFormat_MJPG,
        MF_VIDEO_FORMAT_RGB32,
    ]
    .iter()
    .position(|format| *format == id)
}

fn split(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

fn format(media_type: &IMFMediaType) -> Result<Format, VideoError> {
    unsafe {
        let subtype = media_type.GetGUID(&MF_MT_SUBTYPE).map_err(backend)?;
        let (width, height) = split(media_type.GetUINT64(&MF_MT_FRAME_SIZE).map_err(backend)?);
        if width == 0 || height == 0 || priority(subtype).is_none() {
            return Err(VideoError::InvalidFrame);
        }
        let pitch = media_type
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|stride| stride as i32)
            .unwrap_or(0);
        Ok(Format {
            subtype,
            width,
            height,
            pitch,
        })
    }
}

fn select_format(reader: &IMFSourceReader, mode: Option<DeviceMode>) -> Result<Format, VideoError> {
    let mut candidates = Vec::new();
    unsafe {
        for index in 0.. {
            let media = match reader.GetNativeMediaType(VIDEO, index) {
                Ok(media) => media,
                Err(error) if error.code() == MF_E_NO_MORE_TYPES => break,
                Err(error) => return Err(backend(error)),
            };
            let Ok(spec) = format(&media) else {
                continue;
            };
            let (n, d) = media
                .GetUINT64(&MF_MT_FRAME_RATE)
                .map(split)
                .unwrap_or_default();
            if let Some(mode) = mode
                && ((spec.width, spec.height) != (mode.width, mode.height)
                    || d == 0
                    || u64::from(n) * u64::from(mode.fps_denominator)
                        != u64::from(d) * u64::from(mode.fps_numerator))
            {
                continue;
            }
            let rank = mode_rank::rank(
                spec.width,
                spec.height,
                n,
                d.into(),
                priority(spec.subtype).unwrap(),
            );
            candidates.push((rank, media));
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, media) in candidates {
            if reader.SetCurrentMediaType(VIDEO, None, &media).is_ok() {
                return format(&reader.GetCurrentMediaType(VIDEO).map_err(backend)?);
            }
        }
    }
    Err(backend("设备没有兼容的原生视频模式"))
}

struct MediaSource(IMFMediaSource);
impl Drop for MediaSource {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Shutdown() };
    }
}

#[derive(Default)]
struct CallbackState {
    format: RwLock<Option<Format>>,
    read_complete: AtomicBool,
    format_changed: AtomicBool,
    flushed: AtomicBool,
    sequence: AtomicU64,
}

#[implement(IMFSourceReaderCallback)]
struct ReaderCallback {
    inbox: Arc<Inbox>,
    cancel: CaptureCancellation,
    state: Arc<CallbackState>,
    id: String,
    generation: u64,
    reader_thread: std::thread::Thread,
}

#[allow(non_snake_case)]
impl IMFSourceReaderCallback_Impl for ReaderCallback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _stream: u32,
        flags: u32,
        _device_timestamp: i64,
        sample: Ref<IMFSample>,
    ) -> windows::core::Result<()> {
        let received = monotonic_ms();
        if !self.cancel.is_cancelled() {
            let ended = MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0;
            let changed = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0;
            if status.is_err() || flags & (ended as u32) != 0 {
                self.inbox.fail(VideoError::SourceLost);
            } else if flags & (changed as u32) != 0 {
                // 格式更新由拥有读取器的线程处理，丢弃过渡帧以免用旧尺寸解释它。
                self.state.format_changed.store(true, Ordering::Release);
            } else if let Some(sample) = sample.as_ref()
                && let Some(format) = *self.state.format.read().unwrap()
                && let Ok(captured) = sample_captured(sample, format)
                && !self.cancel.is_cancelled()
            {
                let sequence = self.state.sequence.fetch_add(1, Ordering::Relaxed) + 1;
                self.inbox.publish_captured(captured.into_captured(
                    &self.id,
                    sequence,
                    self.generation,
                    received,
                ));
            }
        }
        self.state.read_complete.store(true, Ordering::Release);
        self.reader_thread.unpark();
        Ok(())
    }

    fn OnFlush(&self, _stream: u32) -> windows::core::Result<()> {
        self.state.flushed.store(true, Ordering::Release);
        self.reader_thread.unpark();
        Ok(())
    }

    fn OnEvent(&self, _stream: u32, _event: Ref<IMFMediaEvent>) -> windows::core::Result<()> {
        Ok(())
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
    startup()?;
    let dev = device_attributes()?;
    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
    let options = attributes(3)?;
    let state = Arc::new(CallbackState::default());
    let callback: IMFSourceReaderCallback = ReaderCallback {
        inbox: inbox.clone(),
        cancel: cancel.clone(),
        state: state.clone(),
        id,
        generation,
        reader_thread: std::thread::current(),
    }
    .into();
    unsafe {
        dev.SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            PCWSTR(wide.as_ptr()),
        )
        .map_err(backend)?;
        let source = MediaSource(MFCreateDeviceSource(&dev).map_err(backend)?);
        options
            .SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)
            .map_err(backend)?;
        options
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 0)
            .map_err(backend)?;
        options
            .SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)
            .map_err(backend)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source.0, &options).map_err(backend)?;
        reader.SetStreamSelection(ALL, false).map_err(backend)?;
        reader.SetStreamSelection(VIDEO, true).map_err(backend)?;
        *state.format.write().unwrap() = Some(select_format(&reader, mode)?);
        if ready.send(Ok(())).is_err() {
            return Ok(());
        }
        while !cancel.is_cancelled() && !inbox.failed() {
            state.read_complete.store(false, Ordering::Release);
            if reader.ReadSample(VIDEO, 0, None, None, None, None).is_err() {
                inbox.fail(VideoError::SourceLost);
                break;
            }
            while !state.read_complete.load(Ordering::Acquire) && !cancel.is_cancelled() {
                std::thread::park_timeout(TICK);
            }
            if !cancel.is_cancelled() && state.format_changed.swap(false, Ordering::AcqRel) {
                *state.format.write().unwrap() = Some(format(
                    &reader.GetCurrentMediaType(VIDEO).map_err(backend)?,
                )?);
            }
        }
        // 只让工作线程调用驱动的 Flush/Shutdown。若调用自身卡住，宿主按截止时间分离工作线程。
        reader.Flush(VIDEO).map_err(backend)?;
        let started = Instant::now();
        while !state.flushed.load(Ordering::Acquire) {
            if started.elapsed() >= Duration::from_millis(1000) {
                return Err(VideoError::StopTimedOut);
            }
            std::thread::park_timeout(TICK);
        }
    }
    Ok(())
}

fn sample_captured(sample: &IMFSample, format: Format) -> Result<CapturedPixels, VideoError> {
    unsafe {
        let buffer = if sample.GetBufferCount().map_err(backend)? == 1 {
            sample.GetBufferByIndex(0).map_err(backend)?
        } else {
            sample.ConvertToContiguousBuffer().map_err(backend)?
        };
        let mut top = ptr::null_mut();
        let mut pitch = 0;
        if format.subtype != MFVideoFormat_MJPG {
            if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
                let mut base = ptr::null_mut();
                let mut size = 0;
                if two
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut top,
                        &mut pitch,
                        &mut base,
                        &mut size,
                    )
                    .is_ok()
                {
                    let result = copy_pixels(format, top, pitch, Some((base, size as usize)))
                        .map(CapturedPixels::Raw);
                    let unlocked = two.Unlock2D().map_err(backend);
                    unlocked?;
                    return result;
                }
            }
            if let Ok(two) = buffer.cast::<IMF2DBuffer>()
                && two.Lock2D(&mut top, &mut pitch).is_ok()
            {
                // 旧接口只承诺按 pitch 读取每行的有效像素，不提供物理区间。
                let result = copy_pixels(format, top, pitch, None).map(CapturedPixels::Raw);
                two.Unlock2D().map_err(backend)?;
                return result;
            }
        }
        let mut length = 0;
        buffer
            .Lock(&mut top, None, Some(&mut length))
            .map_err(backend)?;
        let result = locked_captured(format, top, length as usize);
        buffer.Unlock().map_err(backend)?;
        result
    }
}

/// 生产采集回调入口：MJPG 只解帧头获取宽高并复制压缩字节，其余格式与 `locked_pixels` 一致。
fn locked_captured(
    format: Format,
    base: *mut u8,
    length: usize,
) -> Result<CapturedPixels, VideoError> {
    if base.is_null() || length == 0 {
        return Err(VideoError::InvalidFrame);
    }
    if format.subtype == MFVideoFormat_MJPG {
        return parse_mjpg(unsafe { slice::from_raw_parts(base, length) });
    }
    locked_pixels(format, base, length).map(CapturedPixels::Raw)
}

fn locked_pixels(format: Format, base: *mut u8, length: usize) -> Result<Pixels, VideoError> {
    if base.is_null() || length == 0 {
        return Err(VideoError::InvalidFrame);
    }
    if format.subtype == MFVideoFormat_MJPG {
        return Pixels::from_image(
            unsafe { slice::from_raw_parts(base, length) },
            Some(image::ImageFormat::Jpeg),
        );
    }
    let bpp = if format.subtype == MF_VIDEO_FORMAT_NV12 {
        1
    } else if format.subtype == MF_VIDEO_FORMAT_YUY2 {
        2
    } else {
        4
    };
    let compact = format
        .width
        .checked_mul(bpp)
        .and_then(|stride| i32::try_from(stride).ok())
        .ok_or(VideoError::InvalidFrame)?;
    let pitch = if format.pitch == 0 {
        compact
    } else {
        format.pitch
    };
    let top = if pitch < 0 {
        base.wrapping_add(
            (format.height as usize - 1)
                .checked_mul(pitch.unsigned_abs() as usize)
                .ok_or(VideoError::InvalidFrame)?,
        )
    } else {
        base
    };
    unsafe { copy_pixels(format, top, pitch, Some((base, length))) }
}

// 调用方持有有效的 MF 锁。旧 Lock2D 的有效地址由接口合同保证；有物理范围时逐行校验。
unsafe fn copy_pixels(
    format: Format,
    top: *mut u8,
    pitch: i32,
    bounds: Option<(*mut u8, usize)>,
) -> Result<Pixels, VideoError> {
    let w = format.width as usize;
    let h = format.height as usize;
    let (pixel_format, active) = match format.subtype {
        MF_VIDEO_FORMAT_NV12 if w.is_multiple_of(2) && h.is_multiple_of(2) => {
            (PixelFormat::Nv12, w)
        }
        MF_VIDEO_FORMAT_YUY2 if w.is_multiple_of(2) => (
            PixelFormat::Yuy2,
            w.checked_mul(2).ok_or(VideoError::InvalidFrame)?,
        ),
        MF_VIDEO_FORMAT_RGB32 => (
            PixelFormat::Bgra8,
            w.checked_mul(4).ok_or(VideoError::InvalidFrame)?,
        ),
        _ => return Err(VideoError::InvalidFrame),
    };
    let stride = pitch.unsigned_abs() as usize;
    if top.is_null() || stride < active {
        return Err(VideoError::InvalidFrame);
    }
    let offset_uv = stride.checked_mul(h).ok_or(VideoError::InvalidFrame)?;
    let uv_rows = if pixel_format == PixelFormat::Nv12 {
        h / 2
    } else {
        0
    };
    let size = stride
        .checked_mul(h + uv_rows)
        .ok_or(VideoError::InvalidFrame)?;
    if size > isize::MAX as usize {
        return Err(VideoError::InvalidFrame);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(backend)?;
    bytes.resize(size, 0);
    let mut copy_row = |output: usize, input: *mut u8| -> Result<(), VideoError> {
        if let Some((base, length)) = bounds {
            let index = (input as usize)
                .checked_sub(base as usize)
                .ok_or(VideoError::InvalidFrame)?;
            if index > length || active > length - index {
                return Err(VideoError::InvalidFrame);
            }
        }
        let row = unsafe { slice::from_raw_parts(input, active) };
        bytes[output..output + active].copy_from_slice(row);
        #[cfg(test)]
        crate::capture_bench::record_copy(row);
        Ok(())
    };
    for row in 0..h {
        copy_row(
            row * stride,
            top.wrapping_offset(row as isize * pitch as isize),
        )?;
    }
    let mut planes = vec![PlaneLayout { offset: 0, stride }];
    if uv_rows > 0 {
        let physical = if pitch < 0 {
            top.wrapping_sub((h - 1) * stride)
        } else {
            top
        };
        let uv =
            physical.wrapping_add(offset_uv + if pitch < 0 { (uv_rows - 1) * stride } else { 0 });
        for row in 0..uv_rows {
            copy_row(
                offset_uv + row * stride,
                uv.wrapping_offset(row as isize * pitch as isize),
            )?;
        }
        planes.push(PlaneLayout {
            offset: offset_uv,
            stride,
        });
    }
    Ok(Pixels {
        width: format.width,
        height: format.height,
        format: pixel_format,
        planes,
        bytes: crate::pixels::share(bytes),
    })
}

#[cfg(any(test, feature = "capture-bench"))]
pub(crate) fn bench_nv12(input: &mut [u8]) -> Result<Pixels, VideoError> {
    let format = Format {
        subtype: MF_VIDEO_FORMAT_NV12,
        width: 1920,
        height: 1080,
        pitch: 1920 + 16,
    };
    locked_pixels(format, input.as_mut_ptr(), input.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "合成 MF 锁定缓冲到共享帧，使用 release 运行"]
    fn bench_msmf_capture_1080p() {
        for (name, subtype, bpp, rows) in [
            ("MF/NV12", MF_VIDEO_FORMAT_NV12, 1, 1080 + 540),
            ("MF/YUY2", MF_VIDEO_FORMAT_YUY2, 2, 1080),
            ("MF/RGB32", MF_VIDEO_FORMAT_RGB32, 4, 1080),
        ] {
            // 每行多 64 字节，覆盖有效行复制和保留步长的零填充。
            let active = 1920 * bpp;
            let stride = active + 64;
            let format = Format {
                subtype,
                width: 1920,
                height: 1080,
                pitch: stride as i32,
            };
            let mut input = vec![91; stride * rows];
            crate::capture_bench::measure(name, || {
                locked_pixels(format, input.as_mut_ptr(), input.len())
            });
        }
    }

    #[test]
    fn normalizes_negative_pitch_and_preserves_stride() {
        let mut input = [5, 6, 7, 8, 90, 91, 1, 2, 3, 4, 92, 93];
        let base = input.as_mut_ptr();
        let format = Format {
            subtype: MF_VIDEO_FORMAT_YUY2,
            width: 2,
            height: 2,
            pitch: -6,
        };
        let pixels = locked_pixels(format, base, input.len()).unwrap();
        assert_eq!(pixels.planes[0].stride, 6);
        assert_eq!(&*pixels.bytes, &[1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0]);
        assert!(matches!(
            locked_pixels(format, base, 9),
            Err(VideoError::InvalidFrame)
        ));
    }

    fn check_locked_rows(format: Format, pixel_format: PixelFormat, active: usize) {
        let h = format.height as usize;
        let nv12 = pixel_format == PixelFormat::Nv12;
        let rows = if nv12 { h + h / 2 } else { h };
        let stride = active.max(format.pitch.unsigned_abs() as usize);
        // 末行恰好只剩有效字节。其余填充含非零值，输出应逐行清零。
        let len = (rows - 1) * stride + active;
        let mut input: Vec<_> = (0..len).map(|i| (i * 37 + 1) as u8).collect();
        let base = input.as_mut_ptr();
        assert!(matches!(
            locked_pixels(format, base, len - 1),
            Err(VideoError::InvalidFrame)
        ));
        if (pixel_format != PixelFormat::Bgra8 && !format.width.is_multiple_of(2))
            || (nv12 && !h.is_multiple_of(2))
        {
            assert!(matches!(
                locked_pixels(format, base, len),
                Err(VideoError::InvalidFrame)
            ));
            return;
        }
        // 负步长时，各平面分别反转行序，UV 仍排在 Y 之后。
        let mut planes = vec![PlaneLayout { offset: 0, stride }];
        if nv12 {
            planes.push(PlaneLayout {
                offset: h * stride,
                stride,
            });
        }
        let mut ordered: Vec<_> = input.chunks(stride).collect();
        if format.pitch < 0 {
            ordered[..h].reverse();
            ordered[h..].reverse();
        }
        let mut expected = vec![0; rows * stride];
        for (dst, src) in expected.chunks_exact_mut(stride).zip(ordered) {
            dst[..active].copy_from_slice(&src[..active]);
        }
        let frame = crate::capture_bench::check_capture(
            || locked_pixels(format, base, len),
            expected,
            active * rows,
        );
        assert_eq!((frame.width, frame.height), (format.width, format.height));
        assert_eq!(frame.pixel_format, pixel_format);
        assert_eq!(frame.planes, planes);
    }

    #[test]
    fn locked_planes_keep_active_bytes_and_zero_padding_in_both_directions() {
        for (subtype, pixel_format, bpp) in [
            (MF_VIDEO_FORMAT_NV12, PixelFormat::Nv12, 1),
            (MF_VIDEO_FORMAT_YUY2, PixelFormat::Yuy2, 2),
            (MF_VIDEO_FORMAT_RGB32, PixelFormat::Bgra8, 4),
        ] {
            for width in 1..=6 {
                let active = width as usize * bpp;
                for height in 1..=6 {
                    for pitch in [0, active as i32 + 3, -(active as i32 + 3)] {
                        let format = Format {
                            subtype,
                            width,
                            height,
                            pitch,
                        };
                        check_locked_rows(format, pixel_format, active);
                    }
                }
            }
        }
    }

    #[test]
    fn locked_mjpg_preserves_decoded_bytes_and_errors() {
        let format = Format {
            subtype: MFVideoFormat_MJPG,
            width: 1,
            height: 1,
            pitch: 0,
        };
        crate::capture_bench::check_mjpg(|input| {
            locked_pixels(format, input.as_mut_ptr(), input.len())
        });
    }

    #[test]
    fn locked_mjpg_deferred_capture_preserves_decoded_bytes_and_errors() {
        let format = Format {
            subtype: MFVideoFormat_MJPG,
            width: 1,
            height: 1,
            pitch: 0,
        };
        crate::capture_bench::check_mjpg(|input| {
            match locked_captured(format, input.as_mut_ptr(), input.len())? {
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
