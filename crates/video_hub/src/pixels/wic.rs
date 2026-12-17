//! Windows Imaging Component 负责实时预览的缩放、颜色转换与 JPEG 编码。

use crate::{
    PixelFormat, RawFrame, VideoError,
    worker::{Apartment, backend},
};
use std::{ptr, sync::Arc};
use windows::{
    Win32::{
        Foundation::HGLOBAL,
        Graphics::Imaging::*,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_END,
                StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream, PROPBAG2},
            },
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Variant::{VARIANT, VT_R4},
        },
    },
    core::{Interface, PWSTR, w},
};

/// 编码线程持有的可复用 WIC 上下文。
/// 字段按声明顺序释放，确保 `IWICImagingFactory` 先于 `Apartment` 释放，避免在 `CoUninitialize` 之后释放 COM 对象。
pub(super) struct WicContext {
    factory: IWICImagingFactory,
    _apartment: Apartment,
}

impl WicContext {
    fn new() -> Result<Self, VideoError> {
        let apartment = Apartment::enter()?;
        // 安全性：当前线程已进入 MTA，仅在同线程内使用并释放工厂。
        let factory: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(backend)?
        };
        Ok(Self {
            factory,
            _apartment: apartment,
        })
    }
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // 安全性：`self.0` 由当前 `IStream` 持有且已通过 `GlobalLock` 锁定。
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

pub(super) fn encode<Bgr: AsRef<[u8]>>(
    context: &mut Option<WicContext>,
    frame: &RawFrame,
    width: u32,
    height: u32,
    quality: u8,
    sample_bgr: impl FnOnce() -> Result<Bgr, VideoError>,
) -> Result<Arc<[u8]>, VideoError> {
    let ctx = match context {
        Some(ctx) => ctx,
        None => context.insert(WicContext::new()?),
    };
    let factory = &ctx.factory;
    unsafe {
        let source: IWICBitmapSource = match frame.pixel_format {
            PixelFormat::Bgra8 | PixelFormat::Gray8 => {
                let (format, channels) = match frame.pixel_format {
                    // 采集侧可能填入任意 alpha；JPEG 忽略该字节，避免缩放时混合成黑色。
                    PixelFormat::Bgra8 => (GUID_WICPixelFormat32bppBGR, 4),
                    _ => (GUID_WICPixelFormat8bppGray, 1),
                };
                let plane = frame.planes[0];
                let size =
                    (frame.height as usize - 1) * plane.stride + frame.width as usize * channels;
                // windows 绑定将样本长度转为 UINT。超出 WIC 上限时交给软件后备路径。
                u32::try_from(size).map_err(backend)?;
                let bitmap = factory
                    .CreateBitmapFromMemory(
                        frame.width,
                        frame.height,
                        &format,
                        u32::try_from(plane.stride).map_err(backend)?,
                        &frame.bytes[plane.offset..plane.offset + size],
                    )
                    .map_err(backend)?;
                if (frame.width, frame.height) == (width, height) {
                    bitmap.cast().map_err(backend)?
                } else {
                    let scaler = factory.CreateBitmapScaler().map_err(backend)?;
                    scaler
                        .Initialize(&bitmap, width, height, WICBitmapInterpolationModeLinear)
                        .map_err(backend)?;
                    scaler.cast().map_err(backend)?
                }
            }
            // NV12/YUY2 按目标像素中心直接输出 BGR24，Rgba8 经定点双线性直接输出 BGR24，
            // 省去 WIC 的 24bppRGB/32bppRGB -> 24bppBGR 转换。
            PixelFormat::Yuy2 | PixelFormat::Nv12 | PixelFormat::Rgba8 => {
                let bgr = sample_bgr()?;
                factory
                    .CreateBitmapFromMemory(
                        width,
                        height,
                        &GUID_WICPixelFormat24bppBGR,
                        width * 3,
                        bgr.as_ref(),
                    )
                    .map_err(backend)?
                    .cast()
                    .map_err(backend)?
            }
        };
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(backend)?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())
            .map_err(backend)?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(backend)?;
        let (mut target, mut options) = (None, None);
        encoder
            .CreateNewFrame(&mut target, &mut options)
            .map_err(backend)?;
        let options = options.ok_or(VideoError::InvalidFrame)?;
        let property = PROPBAG2 {
            pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
            vt: VT_R4,
            ..Default::default()
        };
        options
            .Write(1, &property, &VARIANT::from(f32::from(quality) / 100.0))
            .map_err(backend)?;
        let target = target.ok_or(VideoError::InvalidFrame)?;
        target.Initialize(&options).map_err(backend)?;
        target.SetSize(width, height).map_err(backend)?;
        let mut format = if frame.pixel_format == PixelFormat::Gray8 {
            GUID_WICPixelFormat8bppGray
        } else {
            GUID_WICPixelFormat24bppBGR
        };
        target.SetPixelFormat(&mut format).map_err(backend)?;
        // YUV 路径已直接输出 24bppBGR、Gray8 已是 8bppGray，格式一致时省去额外转换包装。
        let source_format = source.GetPixelFormat().map_err(backend)?;
        if source_format == format {
            target.WriteSource(&source, ptr::null()).map_err(backend)?;
        } else {
            let converted = WICConvertBitmapSource(&format, &source).map_err(backend)?;
            target
                .WriteSource(&converted, ptr::null())
                .map_err(backend)?;
        }
        target.Commit().map_err(backend)?;
        encoder.Commit().map_err(backend)?;
        let mut size = 0;
        stream
            .Seek(0, STREAM_SEEK_END, Some(&mut size))
            .map_err(backend)?;
        let size = usize::try_from(size).map_err(backend)?;
        if size == 0 {
            return Err(VideoError::InvalidFrame);
        }
        // 直接锁定 HGLOBAL 底层内存并一次性拷贝到 Arc<[u8]>，省去中间零填充 Vec 和二次复制。
        let hglobal = GetHGlobalFromStream(&stream).map_err(backend)?;
        if GlobalSize(hglobal) < size {
            return Err(VideoError::InvalidFrame);
        }
        let locked = GlobalLock(hglobal);
        if locked.is_null() {
            return Err(VideoError::InvalidFrame);
        }
        let _guard = GlobalLockGuard(hglobal);
        let slice = std::slice::from_raw_parts(locked.cast::<u8>(), size);
        Ok(Arc::from(slice))
    }
}

/// 测试对照用：沿用旧实现（每次新建 COM 工厂 + `IStream::Read`），用于验证逐字节一致。
#[cfg(test)]
pub(super) fn encode_uncached_via_read<Rgb: AsRef<[u8]>>(
    frame: &RawFrame,
    width: u32,
    height: u32,
    quality: u8,
    sample_rgb: impl FnOnce() -> Result<Rgb, VideoError>,
) -> Result<Arc<[u8]>, VideoError> {
    use windows::Win32::System::Com::STREAM_SEEK_SET;

    let _apartment = Apartment::enter()?;
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(backend)?;
        let source: IWICBitmapSource = match frame.pixel_format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 | PixelFormat::Gray8 => {
                let (format, channels) = match frame.pixel_format {
                    PixelFormat::Bgra8 => (GUID_WICPixelFormat32bppBGR, 4),
                    PixelFormat::Rgba8 => (GUID_WICPixelFormat32bppRGB, 4),
                    _ => (GUID_WICPixelFormat8bppGray, 1),
                };
                let plane = frame.planes[0];
                let size =
                    (frame.height as usize - 1) * plane.stride + frame.width as usize * channels;
                u32::try_from(size).map_err(backend)?;
                let bitmap = factory
                    .CreateBitmapFromMemory(
                        frame.width,
                        frame.height,
                        &format,
                        u32::try_from(plane.stride).map_err(backend)?,
                        &frame.bytes[plane.offset..plane.offset + size],
                    )
                    .map_err(backend)?;
                if (frame.width, frame.height) == (width, height) {
                    bitmap.cast().map_err(backend)?
                } else {
                    let scaler = factory.CreateBitmapScaler().map_err(backend)?;
                    scaler
                        .Initialize(&bitmap, width, height, WICBitmapInterpolationModeLinear)
                        .map_err(backend)?;
                    scaler.cast().map_err(backend)?
                }
            }
            PixelFormat::Yuy2 | PixelFormat::Nv12 => {
                let rgb = sample_rgb()?;
                factory
                    .CreateBitmapFromMemory(
                        width,
                        height,
                        &GUID_WICPixelFormat24bppRGB,
                        width * 3,
                        rgb.as_ref(),
                    )
                    .map_err(backend)?
                    .cast()
                    .map_err(backend)?
            }
        };
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(backend)?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())
            .map_err(backend)?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(backend)?;
        let (mut target, mut options) = (None, None);
        encoder
            .CreateNewFrame(&mut target, &mut options)
            .map_err(backend)?;
        let options = options.ok_or(VideoError::InvalidFrame)?;
        let property = PROPBAG2 {
            pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
            vt: VT_R4,
            ..Default::default()
        };
        options
            .Write(1, &property, &VARIANT::from(f32::from(quality) / 100.0))
            .map_err(backend)?;
        let target = target.ok_or(VideoError::InvalidFrame)?;
        target.Initialize(&options).map_err(backend)?;
        target.SetSize(width, height).map_err(backend)?;
        let mut format = if frame.pixel_format == PixelFormat::Gray8 {
            GUID_WICPixelFormat8bppGray
        } else {
            GUID_WICPixelFormat24bppBGR
        };
        target.SetPixelFormat(&mut format).map_err(backend)?;
        let converted = WICConvertBitmapSource(&format, &source).map_err(backend)?;
        target
            .WriteSource(&converted, ptr::null())
            .map_err(backend)?;
        target.Commit().map_err(backend)?;
        encoder.Commit().map_err(backend)?;
        let mut size = 0;
        stream
            .Seek(0, STREAM_SEEK_END, Some(&mut size))
            .map_err(backend)?;
        stream.Seek(0, STREAM_SEEK_SET, None).map_err(backend)?;
        let size = u32::try_from(size).map_err(backend)?;
        let mut bytes = vec![0; size as usize];
        let mut read = 0;
        stream
            .Read(bytes.as_mut_ptr().cast(), size, Some(&mut read))
            .ok()
            .map_err(backend)?;
        if read != size || size == 0 {
            return Err(VideoError::InvalidFrame);
        }
        Ok(bytes.into())
    }
}
