use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

use crate::{PixelFormat, PlaneLayout, RawFrame, VideoError, worker::backend};

#[cfg(test)]
mod reference;
#[cfg(windows)]
mod wic;

/// 待按需解码的 MJPG 帧。采集端仅校验帧头宽高并保存压缩字节，读者真正需要像素或存活判定到期时才物化。
/// 延迟解码失败的帧会被丢弃而不进入当前帧，因此可见帧的诊断序号 `frame_seq` 可能出现空洞。
pub(crate) struct PendingJpeg {
    pub(crate) source_id: String,
    pub(crate) frame_id: u64,
    pub(crate) frame_seq: u64,
    pub(crate) video_generation: u64,
    pub(crate) captured_at_ms: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) data: Arc<[u8]>,
    pub(crate) received: OnceLock<Instant>,
    pub(crate) decoded: OnceLock<Option<Arc<RawFrame>>>,
    pub(crate) decode_counter: Option<Arc<AtomicU64>>,
}

impl PendingJpeg {
    pub(crate) fn new(
        source_id: &str,
        seq: u64,
        generation: u64,
        at_ms: u64,
        width: u32,
        height: u32,
        data: Arc<[u8]>,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            frame_id: seq,
            frame_seq: seq,
            video_generation: generation,
            captured_at_ms: at_ms,
            width,
            height,
            data,
            received: OnceLock::new(),
            decoded: OnceLock::new(),
            decode_counter: None,
        }
    }

    /// 复用同一份压缩字节重新绑定连接代数，供会话接入源时对齐代数。
    pub(crate) fn with_generation(&self, generation: u64) -> Self {
        Self {
            source_id: self.source_id.clone(),
            frame_id: self.frame_id,
            frame_seq: self.frame_seq,
            video_generation: generation,
            captured_at_ms: self.captured_at_ms,
            width: self.width,
            height: self.height,
            data: self.data.clone(),
            received: OnceLock::new(),
            decoded: OnceLock::new(),
            decode_counter: self.decode_counter.clone(),
        }
    }

    /// 按需解码为 `RawFrame` 并校验布局。`OnceLock` 保证并发读者对同一帧只解码一次。
    pub(crate) fn materialize(&self) -> Option<Arc<RawFrame>> {
        self.materialize_with_reuse(|| None)
    }

    /// 按需解码为 `RawFrame`，仅在当前调用首次触发解码时向调用方申请可复用的像素缓冲。
    pub(crate) fn materialize_with_reuse(
        &self,
        take_buf: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<Arc<RawFrame>> {
        self.decoded
            .get_or_init(|| {
                if let Some(counter) = &self.decode_counter {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                let pixels =
                    Pixels::from_image_with_buf(&self.data, Some(ImageFormat::Jpeg), take_buf())
                        .ok()?;
                let mut frame = pixels.frame(
                    &self.source_id,
                    self.frame_seq,
                    self.video_generation,
                    self.captured_at_ms,
                );
                frame.frame_id = self.frame_id;
                frame.validate_layout().ok()?;
                Some(Arc::new(frame))
            })
            .clone()
    }
}

/// 内部采集单槽与发布链路承载的帧形态：已解码的原始帧，或待按需解码的 MJPG 帧。
#[derive(Clone)]
pub(crate) enum Captured {
    Raw(Arc<RawFrame>),
    Jpeg(Arc<PendingJpeg>),
}

impl Captured {
    #[cfg(windows)]
    pub(crate) fn frame_seq(&self) -> u64 {
        match self {
            Self::Raw(frame) => frame.frame_seq,
            Self::Jpeg(pending) => pending.frame_seq,
        }
    }
}

/// 采集回调解包后的像素形态。非 MJPG 直接得到像素，MJPG 默认仅保存帧头尺寸与压缩字节。
#[cfg(any(windows, test))]
pub(crate) enum CapturedPixels {
    Raw(Pixels),
    Jpeg {
        width: u32,
        height: u32,
        data: Arc<[u8]>,
    },
}

#[cfg(any(windows, test))]
impl CapturedPixels {
    pub(crate) fn into_captured(
        self,
        source_id: &str,
        seq: u64,
        generation: u64,
        at_ms: u64,
    ) -> Captured {
        match self {
            Self::Raw(pixels) => {
                Captured::Raw(Arc::new(pixels.frame(source_id, seq, generation, at_ms)))
            }
            Self::Jpeg {
                width,
                height,
                data,
            } => Captured::Jpeg(Arc::new(PendingJpeg::new(
                source_id, seq, generation, at_ms, width, height, data,
            ))),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Pixels {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: PixelFormat,
    pub(crate) planes: Vec<PlaneLayout>,
    pub(crate) bytes: Arc<Vec<u8>>,
}

/// 共享 Vec 的所有权，保留采集端已成功分配的像素缓冲。
pub(crate) fn share(bytes: Vec<u8>) -> Arc<Vec<u8>> {
    #[cfg(all(test, windows))]
    let source = bytes.as_ptr();
    let shared = Arc::new(bytes);
    #[cfg(all(test, windows))]
    if shared.as_ptr() != source {
        crate::capture_bench::record_copy(&shared);
    }
    shared
}

impl Pixels {
    pub(crate) fn frame(&self, source_id: &str, seq: u64, generation: u64, at_ms: u64) -> RawFrame {
        RawFrame {
            source_id: source_id.into(),
            frame_id: seq,
            frame_seq: seq,
            video_generation: generation,
            captured_at_ms: at_ms,
            width: self.width,
            height: self.height,
            pixel_format: self.format,
            planes: self.planes.clone(),
            bytes: self.bytes.clone(),
        }
    }

    pub(crate) fn from_image(data: &[u8], format: Option<ImageFormat>) -> Result<Self, VideoError> {
        Self::from_image_with_buf(data, format, None)
    }

    pub(crate) fn from_image_with_buf(
        data: &[u8],
        format: Option<ImageFormat>,
        reuse: Option<Vec<u8>>,
    ) -> Result<Self, VideoError> {
        if format == Some(ImageFormat::Jpeg)
            && let Some(pixels) = decode_jpeg_rgba_with_buf(data, reuse)
        {
            return Ok(pixels);
        }
        let rgba = match format {
            Some(format) => image::load_from_memory_with_format(data, format),
            None => image::load_from_memory(data),
        }
        .map_err(backend)?
        .into_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Self {
            width,
            height,
            format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: width as usize * 4,
            }],
            bytes: share(rgba.into_raw()),
        })
    }
}

fn jpeg_decoder_options() -> DecoderOptions {
    DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX)
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
}

/// 采集回调路径处理 MJPG：先用 `zune-jpeg` 只解析帧头获取宽高并复制压缩字节，避免无人读像素时每帧解码。
/// 帧头解析失败时调用原 `Pixels::from_image` 路径，保留完全一致的容错行为与错误值。
#[cfg(any(windows, test))]
pub(crate) fn parse_mjpg(bytes: &[u8]) -> Result<CapturedPixels, VideoError> {
    let mut decoder =
        zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), jpeg_decoder_options());
    if decoder.decode_headers().is_ok()
        && let Some((width, height)) = decoder.dimensions()
        && let Ok(width) = u32::try_from(width)
        && let Ok(height) = u32::try_from(height)
        && width > 0
        && height > 0
    {
        return Ok(CapturedPixels::Jpeg {
            width,
            height,
            data: Arc::from(bytes),
        });
    }
    Pixels::from_image(bytes, Some(ImageFormat::Jpeg)).map(CapturedPixels::Raw)
}

/// `image 0.25.10` 内部使用同一版 `zune-jpeg`，标准完整的 YCbCr 流直接解出 RGBA 与先解 RGB
/// 再补 `alpha=255` 逐字节一致；非严格/截断流、其余色彩空间或任何解码失败均返回 `None`，
/// 退回 `image` 路径以保留完全一致的容错填充与原错误。
#[cfg(test)]
fn decode_jpeg_rgba(data: &[u8]) -> Option<Pixels> {
    decode_jpeg_rgba_with_buf(data, None)
}

fn decode_jpeg_rgba_with_buf(data: &[u8], reuse: Option<Vec<u8>>) -> Option<Pixels> {
    let mut decoder =
        zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), jpeg_decoder_options());
    decoder.decode_headers().ok()?;
    if decoder.input_colorspace()? != ColorSpace::YCbCr {
        return None;
    }
    let (width, height) = decoder.dimensions()?;
    let width_u32 = u32::try_from(width).ok()?;
    let height_u32 = u32::try_from(height).ok()?;
    let stride = width.checked_mul(4)?;
    let total = stride.checked_mul(height)?;
    let mut buf = match reuse {
        // 复用等长缓冲时跳过重新分配与零填充，zune-jpeg 严格模式解码成功后会全量覆写目标像素。
        Some(buf) if buf.len() == total => buf,
        Some(mut buf) if buf.capacity() >= total => {
            buf.resize(total, 0);
            buf
        }
        _ => {
            let mut buf = Vec::new();
            buf.try_reserve_exact(total).ok()?;
            buf.resize(total, 0);
            buf
        }
    };
    decoder.decode_into(&mut buf).ok()?;
    Some(Pixels {
        width: width_u32,
        height: height_u32,
        format: PixelFormat::Rgba8,
        planes: vec![PlaneLayout { offset: 0, stride }],
        bytes: share(buf),
    })
}

fn yuv<const BGR: bool>(y: u8, u: u8, v: u8) -> [u8; 3] {
    // 视频范围 BT.601。精度与一阶取整足以用于预览，原始帧字节保持原样。
    let y = (i32::from(y) - 16) * 298;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    let clamp = |c: i32| ((c + 128) >> 8).clamp(0, 255) as u8;
    let r = clamp(y + 409 * v);
    let g = clamp(y - 100 * u - 208 * v);
    let b = clamp(y + 516 * u);
    if BGR { [b, g, r] } else { [r, g, b] }
}

/// 编码线程独占。缓存目标尺寸的采样列偏移与像素缓冲，以及 Windows 下的可复用 WIC 上下文。
#[derive(Default)]
pub(crate) struct PreviewBuffer {
    sampler: SampleBuffer,
    #[cfg(windows)]
    wic: Option<wic::WicContext>,
}

#[derive(Default)]
struct SampleBuffer {
    layout: Option<(PixelFormat, u32, u32, u32, u32)>,
    columns: Vec<(usize, usize)>,
    #[cfg(windows)]
    bilinear_layout: Option<(u32, u32, u32, u32)>,
    #[cfg(windows)]
    bilinear_cols: Vec<(usize, usize, u64)>,
    pixels: Vec<[u8; 3]>,
}

impl PreviewBuffer {
    fn rgb_at_size(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        self.sampler.rgb_at_size(frame, out_width, out_height)
    }
}

impl SampleBuffer {
    fn rgb_at_size(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        self.sample_at_size::<false>(frame, out_width, out_height)
    }

    #[cfg(windows)]
    fn bgr_for_wic(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        if frame.pixel_format == PixelFormat::Rgba8 {
            self.bgr_bilinear_at_size(frame, out_width, out_height)
        } else {
            self.bgr_at_size(frame, out_width, out_height)
        }
    }

    #[cfg(windows)]
    fn bgr_at_size(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        self.sample_at_size::<true>(frame, out_width, out_height)
    }

    /// 精确 2x2 定点双线性插值输出 BGR24（6 位小数权重 + u64 SWAR 三通道并行，与 WIC Linear 口径一致）。
    #[cfg(windows)]
    fn bgr_bilinear_at_size(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        frame.validate_layout()?;
        if frame.width == out_width && frame.height == out_height {
            return self.bgr_at_size(frame, out_width, out_height);
        }
        let width = out_width as usize;
        let height = out_height as usize;
        let len = width.checked_mul(height).ok_or(VideoError::InvalidFrame)?;
        len.checked_mul(3).ok_or(VideoError::InvalidFrame)?;
        let src_w = frame.width as usize;
        let src_h = frame.height as usize;

        // 将目标像素中心映射到源像素坐标（6 位小数定点，范围 [0, src - 1]）。
        let coord = |i: usize, src: usize, dst: usize| -> (usize, usize, u64) {
            let num = (2 * i as u64 + 1) * src as u64 * 64;
            let den = 2 * dst as u64;
            let fixed = (num + den / 2) / den;
            if fixed <= 32 {
                return (0, 0, 0);
            }
            let pos = fixed - 32;
            let x0 = (pos >> 6) as usize;
            if x0 >= src - 1 {
                (src - 1, src - 1, 0)
            } else {
                (x0, x0 + 1, pos & 0x3f)
            }
        };

        let key = (frame.width, frame.height, out_width, out_height);
        if self.bilinear_layout != Some(key) {
            self.pixels
                .try_reserve_exact(len.saturating_sub(self.pixels.len()))
                .map_err(backend)?;
            self.bilinear_cols
                .try_reserve_exact(width.saturating_sub(self.bilinear_cols.len()))
                .map_err(backend)?;
            self.pixels.resize(len, [0; 3]);
            self.bilinear_cols.clear();
            self.bilinear_cols.extend((0..width).map(|i| {
                let (x0, x1, wx) = coord(i, src_w, width);
                (x0 * 4, x1 * 4, wx)
            }));
            self.bilinear_layout = Some(key);
        } else if self.pixels.len() != len {
            self.pixels
                .try_reserve_exact(len.saturating_sub(self.pixels.len()))
                .map_err(backend)?;
            self.pixels.resize(len, [0; 3]);
        }

        #[inline(always)]
        fn pack<const IS_BGRA: bool>(row: &[u8], x: usize) -> u64 {
            let p = &row[x..x + 3];
            let (b, r) = if IS_BGRA { (p[0], p[2]) } else { (p[2], p[0]) };
            u64::from(b) | (u64::from(p[1]) << 21) | (u64::from(r) << 42)
        }

        fn run<const IS_BGRA: bool>(
            pixels: &mut [[u8; 3]],
            frame: &RawFrame,
            out_size: (usize, usize),
            cols: &[(usize, usize, u64)],
            coord: impl Fn(usize, usize, usize) -> (usize, usize, u64),
        ) {
            // 每通道占 21 位：最大 255 * 4096 + 2048 = 1,046,528 < 2^20，绝不跨通道进位。
            const ROUND_2D: u64 = 2048 | (2048 << 21) | (2048 << 42);
            const ROUND_1D: u64 = 32 | (32 << 21) | (32 << 42);
            let plane = frame.planes[0];
            let (width, height) = out_size;
            let row_bytes = frame.width as usize * 4;
            let src_h = frame.height as usize;
            for (i, output) in pixels.chunks_exact_mut(width).enumerate() {
                let (y0, y1, wy) = coord(i, src_h, height);
                let r0 = &frame.bytes[plane.offset + y0 * plane.stride..][..row_bytes];
                if wy == 0 {
                    for (pixel, &(x0, x1, wx)) in output.iter_mut().zip(cols) {
                        let acc = pack::<IS_BGRA>(r0, x0) * (64 - wx)
                            + pack::<IS_BGRA>(r0, x1) * wx
                            + ROUND_1D;
                        *pixel = [(acc >> 6) as u8, (acc >> 27) as u8, (acc >> 48) as u8];
                    }
                    continue;
                }
                let r1 = &frame.bytes[plane.offset + y1 * plane.stride..][..row_bytes];
                let wy0 = 64 - wy;
                for (pixel, &(x0, x1, wx)) in output.iter_mut().zip(cols) {
                    let wx0 = 64 - wx;
                    let acc = pack::<IS_BGRA>(r0, x0) * (wx0 * wy0)
                        + pack::<IS_BGRA>(r0, x1) * (wx * wy0)
                        + pack::<IS_BGRA>(r1, x0) * (wx0 * wy)
                        + pack::<IS_BGRA>(r1, x1) * (wx * wy)
                        + ROUND_2D;
                    *pixel = [(acc >> 12) as u8, (acc >> 33) as u8, (acc >> 54) as u8];
                }
            }
        }

        if frame.pixel_format == PixelFormat::Bgra8 {
            run::<true>(
                &mut self.pixels,
                frame,
                (width, height),
                &self.bilinear_cols,
                coord,
            );
        } else {
            run::<false>(
                &mut self.pixels,
                frame,
                (width, height),
                &self.bilinear_cols,
                coord,
            );
        }
        Ok(self.pixels.as_flattened())
    }

    fn sample_at_size<const BGR: bool>(
        &mut self,
        frame: &RawFrame,
        out_width: u32,
        out_height: u32,
    ) -> Result<&[u8], VideoError> {
        frame.validate_layout()?;
        let width = out_width as usize;
        let height = out_height as usize;
        let len = width.checked_mul(height).ok_or(VideoError::InvalidFrame)?;
        len.checked_mul(3).ok_or(VideoError::InvalidFrame)?;
        // 采样目标像素中心，原尺寸时坐标恒等。色度以原图的偶数列为起点。
        let sample = |i: usize, src: u32, dst: u32| {
            ((2 * i as u64 + 1) * u64::from(src) / (2 * u64::from(dst))) as usize
        };
        let format = frame.pixel_format;
        let layout = (format, frame.width, frame.height, out_width, out_height);
        if self.layout != Some(layout) {
            self.pixels
                .try_reserve_exact(len.saturating_sub(self.pixels.len()))
                .map_err(backend)?;
            self.columns
                .try_reserve_exact(width.saturating_sub(self.columns.len()))
                .map_err(backend)?;
            self.pixels.resize(len, [0; 3]);
            self.columns.clear();
            self.columns.extend((0..width).map(|i| {
                let x = sample(i, frame.width, out_width);
                match format {
                    PixelFormat::Yuy2 => (x * 2, x / 2 * 4 + 1),
                    PixelFormat::Nv12 => (x, x / 2 * 2),
                    PixelFormat::Bgra8 | PixelFormat::Rgba8 => (x * 4, 0),
                    PixelFormat::Gray8 => (x, 0),
                }
            }));
            self.layout = Some(layout);
        }
        let row = |index: usize, y: usize| {
            let plane = frame.planes[index];
            &frame.bytes[plane.offset + y * plane.stride..]
        };
        for (i, output) in self.pixels.chunks_exact_mut(width).enumerate() {
            let y = sample(i, frame.height, out_height);
            let data = row(0, y);
            let pixels = output.iter_mut().zip(&self.columns);
            match format {
                PixelFormat::Nv12 => {
                    let chroma = row(1, y / 2);
                    for (pixel, &(x, uv)) in pixels {
                        *pixel = yuv::<BGR>(data[x], chroma[uv], chroma[uv + 1]);
                    }
                }
                PixelFormat::Yuy2 => {
                    for (pixel, &(x, uv)) in pixels {
                        *pixel = yuv::<BGR>(data[x], data[uv], data[uv + 2]);
                    }
                }
                PixelFormat::Bgra8 => {
                    for (pixel, &(x, _)) in pixels {
                        *pixel = if BGR {
                            [data[x], data[x + 1], data[x + 2]]
                        } else {
                            [data[x + 2], data[x + 1], data[x]]
                        };
                    }
                }
                PixelFormat::Rgba8 => {
                    for (pixel, &(x, _)) in pixels {
                        *pixel = if BGR {
                            [data[x + 2], data[x + 1], data[x]]
                        } else {
                            [data[x], data[x + 1], data[x + 2]]
                        };
                    }
                }
                PixelFormat::Gray8 => {
                    for (pixel, &(x, _)) in pixels {
                        *pixel = [data[x]; 3];
                    }
                }
            }
        }
        Ok(self.pixels.as_flattened())
    }
}

/// 实时预览 JPEG 支持的最长边像素档位（升序）。
pub const PREVIEW_MAX_EDGE_TIERS: [u32; 5] = [480, 640, 800, 960, 1280];

/// 实时预览 JPEG 默认最长边像素档位。
pub const DEFAULT_PREVIEW_MAX_EDGE: u32 = 1280;

/// 校验预览最长边档位。仅接受 `PREVIEW_MAX_EDGE_TIERS` 中的值，其余返回 `None`。
pub const fn parse_preview_max_edge(value: u32) -> Option<u32> {
    match value {
        480 | 640 | 800 | 960 | 1280 => Some(value),
        _ => None,
    }
}

/// 将请求的最长边映射到档位索引。`0` 或超过默认上限按默认档位，其余向上取到最近档位。
pub(crate) fn preview_tier_index(max_edge: u32) -> usize {
    if max_edge == 0 || max_edge > DEFAULT_PREVIEW_MAX_EDGE {
        return PREVIEW_MAX_EDGE_TIERS.len() - 1;
    }
    PREVIEW_MAX_EDGE_TIERS
        .iter()
        .position(|&tier| max_edge <= tier)
        .unwrap_or(PREVIEW_MAX_EDGE_TIERS.len() - 1)
}

/// 仅在 Windows 下尝试对尚未物化的 MJPG 帧直接进行 WIC 缩小解码并编码预览 JPEG。
/// 失败或非 Windows 平台返回 `Err`，由调用方回退到全尺寸 `materialize()` + `preview_jpeg_sized`。
pub(crate) fn preview_jpeg_from_pending(
    pending: &PendingJpeg,
    max_edge: u32,
    quality: u8,
    buffer: &mut PreviewBuffer,
) -> Result<(Arc<[u8]>, u32, u32), VideoError> {
    if pending.width == 0 || pending.height == 0 {
        return Err(VideoError::InvalidFrame);
    }
    let (width, height) = preview_size_for(pending.width, pending.height, max_edge);
    #[cfg(windows)]
    {
        let bytes =
            wic::transcode_jpeg_scaled(&mut buffer.wic, &pending.data, width, height, quality)?;
        Ok((bytes, width, height))
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height, quality, buffer);
        Err(VideoError::Backend("WIC 仅在 Windows 可用".into()))
    }
}

/// 按指定最长边像素上限返回实时 JPEG 的像素尺寸。原图以等比例缩至最长边 `max_edge`，小图保持源尺寸。
pub(crate) fn preview_size_for(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let max_edge = max_edge.max(1);
    let longest = width.max(height);
    if longest <= max_edge {
        return (width, height);
    }
    let scale = |side| {
        ((u64::from(side) * u64::from(max_edge) + u64::from(longest / 2)) / u64::from(longest))
            .max(1) as u32
    };
    (scale(width), scale(height))
}

/// 返回默认 1280 档位下实时 JPEG 的像素尺寸。原图以等比例缩至最长边 1280，小图保持源尺寸。
#[cfg(test)]
pub(crate) fn preview_size(width: u32, height: u32) -> (u32, u32) {
    preview_size_for(width, height, DEFAULT_PREVIEW_MAX_EDGE)
}

/// 按指定最长边档位编码共享帧，返回 `(bytes, width, height)`。`quality` 为 1–100；布局错误或编码失败时丢弃本次预览。
pub(crate) fn preview_jpeg_sized(
    frame: &RawFrame,
    max_edge: u32,
    quality: u8,
    buffer: &mut PreviewBuffer,
) -> Result<(Arc<[u8]>, u32, u32), VideoError> {
    frame.validate_layout()?;
    let (width, height) = preview_size_for(frame.width, frame.height, max_edge);
    #[cfg(windows)]
    if let Ok(bytes) = wic::encode(&mut buffer.wic, frame, width, height, quality, || {
        buffer.sampler.bgr_for_wic(frame, width, height)
    }) {
        return Ok((bytes, width, height));
    }
    // 未安装 Windows 编码组件的环境沿用跨平台实现，仍满足预览尺寸约定。
    let bytes = portable_jpeg(
        buffer.rgb_at_size(frame, width, height)?,
        width,
        height,
        quality,
    )?;
    Ok((bytes, width, height))
}

/// 按默认 1280 档位编码共享帧。`quality` 为 1–100；布局错误或编码失败时丢弃本次预览。
#[cfg(test)]
pub(crate) fn preview_jpeg(
    frame: &RawFrame,
    quality: u8,
    buffer: &mut PreviewBuffer,
) -> Result<Arc<[u8]>, VideoError> {
    preview_jpeg_sized(frame, DEFAULT_PREVIEW_MAX_EDGE, quality, buffer).map(|(bytes, _, _)| bytes)
}

fn portable_jpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Arc<[u8]>, VideoError> {
    let mut output = Vec::new();
    JpegEncoder::new_with_quality(&mut output, quality)
        .encode(rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(backend)?;
    Ok(output.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    mod jpeg;
    mod sampling;

    /// 带非零偏移、行填充和缺省末行填充的测试帧；图案含渐变及清晰边界。
    fn sample_frame(format: PixelFormat, w: usize, h: usize) -> RawFrame {
        let channels = match format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => 4,
            PixelFormat::Yuy2 => 2,
            _ => 1,
        };
        let stride = w * channels + 16;
        let mut planes = vec![PlaneLayout { offset: 4, stride }];
        let mut bytes = vec![0; 4 + h * stride - 16];
        for y in 0..h {
            for x in 0..w {
                let i = 4 + y * stride + x * channels;
                let r = (x / 7 + y / 3) as u8;
                let g = (x / 9 + y / 2) as u8;
                let b = if (x / 41 + y / 19) % 2 == 0 { 219 } else { 28 };
                match format {
                    PixelFormat::Bgra8 => bytes[i..i + 4].copy_from_slice(&[b, g, r, 0]),
                    PixelFormat::Rgba8 => bytes[i..i + 4].copy_from_slice(&[r, g, b, 0]),
                    PixelFormat::Gray8 | PixelFormat::Nv12 => bytes[i] = r,
                    PixelFormat::Yuy2 => {
                        bytes[i] = r;
                        bytes[i + 1] = if x % 2 == 0 { 112 } else { 160 };
                    }
                }
            }
        }
        if format == PixelFormat::Nv12 {
            let offset = bytes.len() + 5;
            let stride = w + 8;
            bytes.resize(offset + (h / 2) * stride - 8, 0);
            for y in 0..h / 2 {
                for x in (0..w).step_by(2) {
                    let i = offset + y * stride + x;
                    bytes[i..i + 2].copy_from_slice(&[112, 160]);
                }
            }
            planes.push(PlaneLayout { offset, stride });
        }
        Pixels {
            width: w as u32,
            height: h as u32,
            format,
            planes,
            bytes: bytes.into(),
        }
        .frame("bench", 1, 1, 0)
    }

    #[test]
    fn preview_dimensions_and_colors_follow_padded_sources() {
        assert_eq!(preview_size(1920, 1080), (1280, 720));
        assert_eq!(preview_size(1080, 1920), (720, 1280));
        assert_eq!(preview_size(2, 8000), (1, 1280));
        assert_eq!(preview_size(41, 81), (41, 81));
        for format in [
            PixelFormat::Bgra8,
            PixelFormat::Rgba8,
            PixelFormat::Gray8,
            PixelFormat::Yuy2,
            PixelFormat::Nv12,
        ] {
            let frame = sample_frame(format, 1440, 90);
            let (w, h) = preview_size(frame.width, frame.height);
            let reference = reference::rgb_at_size(&frame, w, h).unwrap();
            let check = |bytes: Arc<[u8]>| {
                let preview = image::load_from_memory(&bytes).unwrap().to_rgb8();
                assert_eq!(preview.dimensions(), (w, h));
                for (x, y) in [(3, 3), (27, 6), (85, 47), (780, 20)] {
                    let i = ((y * w + x) * 3) as usize;
                    let expected = &reference[i..i + 3];
                    let values = preview.get_pixel(x, y).0;
                    assert!(
                        values
                            .iter()
                            .zip(expected)
                            .all(|(a, b)| a.abs_diff(*b) < 16),
                        "{format:?} ({x},{y}): {values:?} != {expected:?}"
                    );
                }
            };
            let mut buffer = PreviewBuffer::default();
            let rgb = buffer.rgb_at_size(&frame, w, h).unwrap().to_vec();
            check(portable_jpeg(&rgb, w, h, 85).unwrap());
            #[cfg(windows)]
            {
                let bgr = buffer.sampler.bgr_for_wic(&frame, w, h).unwrap().to_vec();
                check(wic::encode(&mut buffer.wic, &frame, w, h, 85, || Ok(&bgr)).unwrap());
            }
        }
    }

    #[test]
    fn rejects_invalid_plane_before_calling_native_encoder() {
        let mut frame = sample_frame(PixelFormat::Nv12, 16, 8);
        frame.planes[1].offset -= 16;
        assert_eq!(
            preview_jpeg(&frame, 80, &mut PreviewBuffer::default()),
            Err(VideoError::InvalidFrame)
        );
    }

    #[test]
    #[ignore = "本机 1080p 合成预览 30/60 FPS 五轮测试，请以 --release --ignored --nocapture 运行"]
    fn benchmark_preview_1080p_30_60_fps_five_rounds() {
        use std::time::{Duration, Instant};

        #[cfg(windows)]
        use crate::capture_bench::process_metrics;

        #[cfg(not(windows))]
        fn process_metrics() -> (u64, usize, usize) {
            (0, 0, 0)
        }

        let frame = sample_frame(PixelFormat::Bgra8, 1920, 1080);
        let mut buffer = PreviewBuffer::default();
        for fps in [30_u32, 60] {
            let mut deliveries = Vec::new();
            let mut cpu_ms = Vec::new();
            let mut peak_mb = Vec::new();
            for round in 0..5 {
                let (cpu_before, _, _) = process_metrics();
                let started = Instant::now();
                let duration = Duration::from_secs(2);
                let period = Duration::from_secs_f64(1.0 / f64::from(fps));
                let mut count = 0_u64;
                let mut next = started;
                while started.elapsed() < duration {
                    if let Some(wait) = next.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                        continue;
                    }
                    let _ = std::hint::black_box(preview_jpeg(&frame, 80, &mut buffer).unwrap());
                    count += 1;
                    next += period;
                }
                let elapsed = started.elapsed().as_secs_f64();
                let (cpu_after, _, peak) = process_metrics();
                deliveries.push(count as f64 / elapsed);
                cpu_ms.push((cpu_after.saturating_sub(cpu_before)) as f64 / 10_000.0);
                peak_mb.push(peak as f64 / (1024.0 * 1024.0));
                println!(
                    "preview fps={fps} round={} delivered_fps={:.2} cpu_ms={:.1} peak_working_set_mb={:.1}",
                    round + 1,
                    deliveries[round],
                    cpu_ms[round],
                    peak_mb[round]
                );
            }
            let mut sorted = deliveries.clone();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[2];
            let min = sorted[0];
            let max = sorted[4];
            println!("preview fps={fps} n=5 median={median:.2} min={min:.2} max={max:.2}");
            println!("preview fps={fps} cpu_ms rounds={cpu_ms:?}");
            println!("preview fps={fps} peak_mb rounds={peak_mb:?}");
        }
    }

    #[test]
    #[ignore = "本机 1080p JPEG 编码耗时测试，请以 --release --ignored --nocapture 运行"]
    fn benchmark_preview_1080p() {
        use std::time::Instant;
        fn measure(
            format: PixelFormat,
            name: &str,
            mut encode: impl FnMut() -> Result<usize, VideoError>,
        ) {
            let bytes = encode().unwrap();
            #[cfg(windows)]
            let heap = {
                let (_, calls, size) = crate::capture_bench::allocations(|| encode().unwrap());
                format!(" allocs={calls} alloc_B={size}")
            };
            #[cfg(not(windows))]
            let heap = "";
            let mut times = [0.0; 15];
            for sample in &mut times {
                let begin = Instant::now();
                std::hint::black_box(encode().unwrap());
                *sample = begin.elapsed().as_secs_f64() * 1000.0;
            }
            times.sort_by(f64::total_cmp);
            println!(
                "{format:?} {name} q=80 n={} median={:.3}ms max={:.3}ms bytes={bytes}{heap}",
                times.len(),
                times[7],
                times[14]
            );
        }
        for format in [
            PixelFormat::Bgra8,
            PixelFormat::Nv12,
            PixelFormat::Yuy2,
            PixelFormat::Rgba8,
            PixelFormat::Gray8,
        ] {
            let frame = sample_frame(format, 1920, 1080);
            let (w, h) = preview_size(frame.width, frame.height);
            let mut buffer = PreviewBuffer::default();
            // 单测 YUV 目标尺寸采样，区分像素转换和整条编码路径的成本。
            if matches!(format, PixelFormat::Nv12 | PixelFormat::Yuy2) {
                measure(format, "RGB preview", || {
                    Ok(std::hint::black_box(buffer.rgb_at_size(&frame, w, h)?).len())
                });
            }
            measure(format, "image 1080p", || {
                let rgb = buffer.rgb_at_size(&frame, frame.width, frame.height)?;
                Ok(portable_jpeg(rgb, frame.width, frame.height, 80)?.len())
            });
            measure(format, "image preview", || {
                Ok(portable_jpeg(buffer.rgb_at_size(&frame, w, h)?, w, h, 80)?.len())
            });
            #[cfg(windows)]
            measure(format, "WIC preview", || {
                Ok(wic::encode(&mut buffer.wic, &frame, w, h, 80, || {
                    buffer.sampler.bgr_for_wic(&frame, w, h)
                })?
                .len())
            });
            for max_edge in [960_u32, 800] {
                let (tw, th) = preview_size_for(frame.width, frame.height, max_edge);
                let img_label = format!("image preview {max_edge}");
                measure(format, &img_label, || {
                    Ok(portable_jpeg(buffer.rgb_at_size(&frame, tw, th)?, tw, th, 80)?.len())
                });
                #[cfg(windows)]
                {
                    let wic_label = format!("WIC preview {max_edge}");
                    measure(format, &wic_label, || {
                        Ok(wic::encode(&mut buffer.wic, &frame, tw, th, 80, || {
                            buffer.sampler.bgr_for_wic(&frame, tw, th)
                        })?
                        .len())
                    });
                }
            }
        }
    }

    fn rgb(frame: &RawFrame) -> Result<Vec<u8>, VideoError> {
        PreviewBuffer::default()
            .rgb_at_size(frame, frame.width, frame.height)
            .map(<[u8]>::to_vec)
    }

    #[test]
    fn padded_bgra_yuy2_and_nv12() {
        let make = |format, planes, bytes: &[u8]| {
            Pixels {
                width: 2,
                height: 2,
                format,
                planes,
                bytes: Arc::new(bytes.to_vec()),
            }
            .frame("test", 1, 1, 0)
        };
        let bgra = make(
            PixelFormat::Bgra8,
            vec![PlaneLayout {
                offset: 0,
                stride: 10,
            }],
            &[1, 2, 3, 0, 4, 5, 6, 0, 99, 99, 7, 8, 9, 0, 10, 11, 12, 0],
        );
        assert_eq!(rgb(&bgra).unwrap(), [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
        let yuy2 = make(
            PixelFormat::Yuy2,
            vec![PlaneLayout {
                offset: 0,
                stride: 6,
            }],
            &[16, 128, 235, 128, 5, 4, 235, 128, 16, 128],
        );
        assert_eq!(
            rgb(&yuy2).unwrap(),
            [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0]
        );
        let nv12 = make(
            PixelFormat::Nv12,
            vec![
                PlaneLayout {
                    offset: 0,
                    stride: 4,
                },
                PlaneLayout {
                    offset: 8,
                    stride: 4,
                },
            ],
            &[81, 81, 8, 9, 81, 81, 4, 5, 90, 240],
        );
        assert_eq!(rgb(&nv12).unwrap(), [255, 0, 0].repeat(4));
    }
}
