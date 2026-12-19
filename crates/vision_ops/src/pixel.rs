//! 无采集端依赖的像素视图、转换、编解码与掩码算子。

use std::{borrow::Cow, collections::VecDeque, sync::LazyLock};

pub use yuv::{YuvRange, YuvStandardMatrix};

/// 图像操作错误。布局错误覆盖短缓冲、无效尺寸、步长及平面数量。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PixelError {
    InvalidLayout,
    InvalidRegion,
    InvalidHsvRange,
    Conversion(String),
    Codec(String),
}

impl std::fmt::Display for PixelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLayout => f.write_str("图像尺寸、步长或缓冲区无效"),
            Self::InvalidRegion => f.write_str("裁剪区域为空或超出图像"),
            Self::InvalidHsvRange => f.write_str("HSV 阈值区间无效"),
            Self::Conversion(message) | Self::Codec(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for PixelError {}

/// 左上角为原点的半开矩形，位置和大小均以像素为单位。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// 创建原点为 `(0, 0)` 的整图区域。运算时会检查大小非零。
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// 判断区域是否非空且完全位于指定大小的图像内。
    pub fn fits(self, width: u32, height: u32) -> bool {
        self.width != 0
            && self.height != 0
            && self
                .x
                .checked_add(self.width)
                .is_some_and(|end| end <= width)
            && self
                .y
                .checked_add(self.height)
                .is_some_and(|end| end <= height)
    }
}

/// 图像各平面使用同一缓冲区。步长与平面起点都以字节为单位。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Plane {
    pub offset: usize,
    pub stride: usize,
}

/// 源像素排列。YUY2 为 `Y0 U Y1 V`，NV12 的第二平面为交错 `U V`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
    Gray8,
    Yuy2,
    Nv12,
}

/// 已验证布局的只读帧视图。绑定原始缓冲区，创建和裁剪均不修改输入。
#[derive(Clone, Copy, Debug)]
pub struct ImageView<'a> {
    bytes: &'a [u8],
    width: u32,
    height: u32,
    format: PixelFormat,
    first: Plane,
    uv: Option<Plane>,
    range: YuvRange,
    matrix: YuvStandardMatrix,
}

impl<'a> ImageView<'a> {
    /// 按实际行步长和缓冲区偏移绑定帧。最后一行只需包含有效像素。
    /// NV12 要求独立 UV 布局，奇数宽高的尾端仍须提供完整色度采样对。
    /// 其他格式要求 `uv = None`。无效尺寸、溢出或缺失字节返回 `InvalidLayout`。
    /// YUV 默认采用 BT.601 limited range，可用 [`Self::with_yuv_color`] 修改。
    pub fn new(
        bytes: &'a [u8],
        width: u32,
        height: u32,
        format: PixelFormat,
        first: Plane,
        uv: Option<Plane>,
    ) -> Result<Self, PixelError> {
        let row_size = match format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => image_len(width, 1, 4)?,
            PixelFormat::Gray8 | PixelFormat::Nv12 => image_len(width, 1, 1)?,
            PixelFormat::Yuy2 => image_len(width.div_ceil(2), 1, 4)?,
        };
        validate_plane(bytes.len(), first, row_size, height)?;
        match (format, uv) {
            (PixelFormat::Nv12, Some(plane)) => validate_plane(
                bytes.len(),
                plane,
                image_len(width.div_ceil(2), 1, 2)?,
                height.div_ceil(2),
            )?,
            (PixelFormat::Nv12, None) | (_, Some(_)) => return Err(PixelError::InvalidLayout),
            (_, None) => {}
        }
        Ok(Self {
            bytes,
            width,
            height,
            format,
            first,
            uv,
            range: YuvRange::Limited,
            matrix: YuvStandardMatrix::Bt601,
        })
    }

    /// 设置 YUV 量化范围与颜色矩阵。非 YUV 格式的转换结果不受此设置影响。
    pub fn with_yuv_color(mut self, range: YuvRange, matrix: YuvStandardMatrix) -> Self {
        self.range = range;
        self.matrix = matrix;
        self
    }

    /// 帧的宽、高，单位为像素。
    pub const fn dimensions(self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 裁剪为紧密 RGBA8，保留 BGRA/RGBA 的 alpha。灰度与 YUV 的 alpha 为 255。
    /// 奇坐标 YUV 裁剪使用原帧中的色度采样，无效区域返回 `InvalidRegion`。
    pub fn crop_rgba(self, rect: Rect) -> Result<RgbaImage, PixelError> {
        if !rect.fits(self.width, self.height) {
            return Err(PixelError::InvalidRegion);
        }
        if matches!(self.format, PixelFormat::Yuy2 | PixelFormat::Nv12) {
            return self.crop_yuv(rect);
        }
        let channels = if self.format == PixelFormat::Gray8 {
            1
        } else {
            4
        };
        let mut bytes = Vec::with_capacity(image_len(rect.width, rect.height, 4)?);
        for row in rect.y..rect.y + rect.height {
            let start =
                self.first.offset + row as usize * self.first.stride + rect.x as usize * channels;
            let line = &self.bytes[start..start + rect.width as usize * channels];
            match self.format {
                PixelFormat::Rgba8 => bytes.extend_from_slice(line),
                PixelFormat::Bgra8 => line
                    .chunks_exact(4)
                    .for_each(|p| bytes.extend_from_slice(&[p[2], p[1], p[0], p[3]])),
                PixelFormat::Gray8 => line
                    .iter()
                    .for_each(|&p| bytes.extend_from_slice(&[p, p, p, 255])),
                _ => unreachable!("YUV 已转换"),
            }
        }
        RgbaImage::new(rect.width, rect.height, bytes)
    }

    /// 裁剪为紧密 Gray8。YUV 先按设定的矩阵转 RGB，再使用统一定点灰度公式。
    /// 无效区域返回 `InvalidRegion`。
    pub fn crop_gray(self, rect: Rect) -> Result<GrayImage, PixelError> {
        if !rect.fits(self.width, self.height) {
            return Err(PixelError::InvalidRegion);
        }
        if matches!(self.format, PixelFormat::Yuy2 | PixelFormat::Nv12) {
            return Ok(self.crop_yuv(rect)?.to_gray());
        }
        let channels = if self.format == PixelFormat::Gray8 {
            1
        } else {
            4
        };
        let mut bytes = Vec::with_capacity(image_len(rect.width, rect.height, 1)?);
        for row in rect.y..rect.y + rect.height {
            let start =
                self.first.offset + row as usize * self.first.stride + rect.x as usize * channels;
            let line = &self.bytes[start..start + rect.width as usize * channels];
            match self.format {
                PixelFormat::Gray8 => bytes.extend_from_slice(line),
                PixelFormat::Rgba8 => {
                    bytes.extend(line.chunks_exact(4).map(|p| rgb_to_gray(p[0], p[1], p[2])))
                }
                PixelFormat::Bgra8 => {
                    bytes.extend(line.chunks_exact(4).map(|p| rgb_to_gray(p[2], p[1], p[0])))
                }
                _ => unreachable!("YUV 已转换"),
            }
        }
        GrayImage::new(rect.width, rect.height, bytes)
    }

    fn crop_yuv(self, rect: Rect) -> Result<RgbaImage, PixelError> {
        // 向左上方扩大到色度网格边界。转换后再丢弃为对齐读取的像素。
        let x = rect.x & !1;
        let y = if self.uv.is_some() {
            rect.y & !1
        } else {
            rect.y
        };
        let width = rect.width + (rect.x - x);
        let height = rect.height + (rect.y - y);
        let out_stride = width.checked_mul(4).ok_or(PixelError::InvalidLayout)?;
        let mut rgba = vec![0; image_len(width, height, 4)?];
        let result = if let Some(uv) = self.uv {
            let luma_start = self.first.offset + y as usize * self.first.stride + x as usize;
            let uv_start = uv.offset + (y / 2) as usize * uv.stride + x as usize;
            let (luma, luma_stride) =
                converter_plane(&self.bytes[luma_start..], self.first.stride, width, height)?;
            let (chroma, chroma_stride) = converter_plane(
                &self.bytes[uv_start..],
                uv.stride,
                width.div_ceil(2) * 2,
                height.div_ceil(2),
            )?;
            yuv::yuv_nv12_to_rgba(
                &yuv::YuvBiPlanarImage {
                    y_plane: &luma,
                    y_stride: luma_stride,
                    uv_plane: &chroma,
                    uv_stride: chroma_stride,
                    width,
                    height,
                },
                &mut rgba,
                out_stride,
                self.range,
                self.matrix,
                yuv::YuvConversionMode::Balanced,
            )
        } else {
            let start = self.first.offset + y as usize * self.first.stride + x as usize * 2;
            let (packed, packed_stride) = converter_plane(
                &self.bytes[start..],
                self.first.stride,
                width.div_ceil(2) * 4,
                height,
            )?;
            yuv::yuyv422_to_rgba(
                &yuv::YuvPackedImage {
                    yuy: &packed,
                    yuy_stride: packed_stride,
                    width,
                    height,
                },
                &mut rgba,
                out_stride,
                self.range,
                self.matrix,
            )
        };
        result.map_err(|error| PixelError::Conversion(error.to_string()))?;
        if x == rect.x && y == rect.y {
            return RgbaImage::new(width, height, rgba);
        }
        ImageView::new(
            &rgba,
            width,
            height,
            PixelFormat::Rgba8,
            Plane {
                offset: 0,
                stride: out_stride as usize,
            },
            None,
        )?
        .crop_rgba(Rect {
            x: rect.x - x,
            y: rect.y - y,
            ..rect
        })
    }
}

fn converter_plane(
    bytes: &[u8],
    stride: usize,
    row_bytes: u32,
    rows: u32,
) -> Result<(Cow<'_, [u8]>, u32), PixelError> {
    if let (Ok(stride_u32), Some(len)) = (u32::try_from(stride), stride.checked_mul(rows as usize))
        && let Some(full_rows) = bytes.get(..len)
    {
        return Ok((Cow::Borrowed(full_rows), stride_u32));
    }
    // 转换器按完整步长迭代，最后一行无填充时用紧密像素行补足契约。
    let mut packed = Vec::with_capacity(image_len(row_bytes, rows, 1)?);
    for row in 0..rows as usize {
        let start = row * stride;
        packed.extend_from_slice(&bytes[start..start + row_bytes as usize]);
    }
    Ok((Cow::Owned(packed), row_bytes))
}

fn validate_plane(len: usize, plane: Plane, row_size: usize, rows: u32) -> Result<(), PixelError> {
    let end = (rows as usize)
        .checked_sub(1)
        .and_then(|n| n.checked_mul(plane.stride))
        .and_then(|n| n.checked_add(plane.offset))
        .and_then(|n| n.checked_add(row_size));
    if plane.stride >= row_size && end.is_some_and(|end| end <= len) {
        Ok(())
    } else {
        Err(PixelError::InvalidLayout)
    }
}

pub(crate) fn image_len(width: u32, height: u32, channels: usize) -> Result<usize, PixelError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(channels))
        .filter(|&n| n != 0 && n <= isize::MAX as usize)
        .ok_or(PixelError::InvalidLayout)
}

/// 每行紧密排列的自有 8 位图像。`CHANNELS` 是每像素字节数，从左上角逐行存储。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Image<const CHANNELS: usize> {
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}

/// 紧密排列的单通道灰度或掩码图像。
pub type GrayImage = Image<1>;
/// 紧密排列的 RGBA 字节，每像素四字节。
pub type RgbaImage = Image<4>;
/// H/S/V 顺序，每像素三字节。H 为 `0..=179`，S/V 为 `0..=255`。
pub type HsvImage = Image<3>;

impl<const CHANNELS: usize> Image<CHANNELS> {
    /// 验证像素尺寸与缓冲区长度是否完全相符。尺寸为零或长度不符返回 `InvalidLayout`。
    pub fn new(width: u32, height: u32, bytes: Vec<u8>) -> Result<Self, PixelError> {
        if bytes.len() != image_len(width, height, CHANNELS)? {
            return Err(PixelError::InvalidLayout);
        }
        Ok(Self {
            width,
            height,
            bytes,
        })
    }
    /// 读取图像宽度，单位为像素。
    pub const fn width(&self) -> u32 {
        self.width
    }
    /// 读取图像高度，单位为像素。
    pub const fn height(&self) -> u32 {
        self.height
    }
    /// 读取紧密排列的像素字节。
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    /// 取出像素缓冲区并转移所有权。
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl RgbaImage {
    /// 按 OpenCV 的 8 位定点公式生成单通道灰度，忽略 alpha。
    pub fn to_gray(&self) -> GrayImage {
        GrayImage {
            width: self.width,
            height: self.height,
            bytes: self
                .bytes
                .chunks_exact(4)
                .map(|p| rgb_to_gray(p[0], p[1], p[2]))
                .collect(),
        }
    }

    /// 转换为 OpenCV `COLOR_RGB2HSV` 的 8 位非 FULL 表示，忽略 alpha。
    pub fn to_hsv(&self) -> HsvImage {
        HsvImage {
            width: self.width,
            height: self.height,
            bytes: self
                .bytes
                .chunks_exact(4)
                .flat_map(|p| rgb_to_hsv(p[0], p[1], p[2]))
                .collect(),
        }
    }

    /// 用 SIMD 盒式滤波缩放至指定像素尺寸。各颜色通道独立滤波，适用于不透明帧。
    /// 零尺寸、整数溢出或缩放库错误以 `PixelError` 返回。
    pub fn resize_box(&self, width: u32, height: u32) -> Result<Self, PixelError> {
        use fast_image_resize::{
            FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
            images::{Image as ResizeImage, ImageRef},
        };
        let src = ImageRef::new(self.width, self.height, &self.bytes, PixelType::U8x4)
            .map_err(|error| PixelError::Conversion(error.to_string()))?;
        let mut dst = ResizeImage::from_vec_u8(
            width,
            height,
            vec![0; image_len(width, height, 4)?],
            PixelType::U8x4,
        )
        .map_err(|error| PixelError::Conversion(error.to_string()))?;
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Box));
        Resizer::new()
            .resize(&src, &mut dst, &options)
            .map_err(|error| PixelError::Conversion(error.to_string()))?;
        Self::new(width, height, dst.into_vec())
    }
}

/// OpenCV 8 位 RGB 转灰度的定点运算，输入输出单位均为 `0..=255`。
pub fn rgb_to_gray(r: u8, g: u8, b: u8) -> u8 {
    ((u32::from(r) * 9798 + u32::from(g) * 19235 + u32::from(b) * 3735 + 16384) >> 15) as u8
}

const HSV_SHIFT: i32 = 12;
static HSV_TABLES: LazyLock<([i32; 256], [i32; 256])> = LazyLock::new(|| {
    let mut saturation = [0; 256];
    let mut hue = [0; 256];
    for i in 1..256 {
        saturation[i] = ((255 << HSV_SHIFT) as f64 / i as f64).round_ties_even() as i32;
        hue[i] = ((180 << HSV_SHIFT) as f64 / (6 * i) as f64).round_ties_even() as i32;
    }
    (saturation, hue)
});

/// 转换一个 8 位 RGB 像素。H 的一个单位为 2 度，无色像素返回 `H=0, S=0`。
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> [u8; 3] {
    let [r, g, b] = [r, g, b].map(i32::from);
    let value = r.max(g).max(b);
    let delta = value - r.min(g).min(b);
    let (saturation, hue) = &*HSV_TABLES;
    let round = 1 << (HSV_SHIFT - 1);
    let s = (delta * saturation[value as usize] + round) >> HSV_SHIFT;
    let sector = if value == r {
        g - b
    } else if value == g {
        b - r + 2 * delta
    } else {
        r - g + 4 * delta
    };
    let h = (sector * hue[delta as usize] + round) >> HSV_SHIFT;
    [h.rem_euclid(180) as u8, s as u8, value as u8]
}

/// HSV 掩码的闭区间上下界。`low[0] > high[0]` 表示跨越色相 179/0 接点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HsvRange {
    pub low: [u8; 3],
    pub high: [u8; 3],
}

impl HsvImage {
    /// 生成匹配像素为 255、其余为 0 的掩码。H 超界或 S/V 上下界颠倒返回错误。
    pub fn mask(&self, range: HsvRange) -> Result<GrayImage, PixelError> {
        let [h1, s1, v1] = range.low;
        let [h2, s2, v2] = range.high;
        if h1 >= 180 || h2 >= 180 || s1 > s2 || v1 > v2 {
            return Err(PixelError::InvalidHsvRange);
        }
        let bytes = self
            .bytes
            .chunks_exact(3)
            .map(|p| {
                let hue_ok = if h1 <= h2 {
                    (h1..=h2).contains(&p[0])
                } else {
                    p[0] < 180 && (p[0] >= h1 || p[0] <= h2)
                };
                if hue_ok && (s1..=s2).contains(&p[1]) && (v1..=v2).contains(&p[2]) {
                    255
                } else {
                    0
                }
            })
            .collect();
        Ok(GrayImage {
            width: self.width,
            height: self.height,
            bytes,
        })
    }
}

/// 连通域中允许相连的像素邻域。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Connectivity {
    Four,
    Eight,
}

/// 掩码中非零像素的连通域。矩形为像素坐标，`area` 是实际像素数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Component {
    pub bounds: Rect,
    pub area: usize,
}

/// 按首次访问顺序返回连通域。值为 0 的像素是背景，`min_area` 以像素数计。
pub fn connected_components(
    mask: &GrayImage,
    connectivity: Connectivity,
    min_area: usize,
) -> Vec<Component> {
    let width = mask.width as usize;
    let height = mask.height as usize;
    let mut seen = vec![false; mask.bytes.len()];
    let mut queue = VecDeque::new();
    let mut components = Vec::new();
    for (start, &value) in mask.bytes.iter().enumerate() {
        if value == 0 || seen[start] {
            continue;
        }
        seen[start] = true;
        queue.push_back(start);
        let (mut min_x, mut min_y, mut max_x, mut max_y) =
            (start % width, start / width, start % width, start / width);
        let mut area = 0;
        while let Some(index) = queue.pop_front() {
            let (x, y) = (index % width, index / width);
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            area += 1;
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    if connectivity == Connectivity::Four && nx != x && ny != y {
                        continue;
                    }
                    let neighbor = ny * width + nx;
                    if mask.bytes[neighbor] != 0 && !seen[neighbor] {
                        seen[neighbor] = true;
                        queue.push_back(neighbor);
                    }
                }
            }
        }
        if area >= min_area {
            components.push(Component {
                bounds: Rect {
                    x: min_x as u32,
                    y: min_y as u32,
                    width: (max_x - min_x + 1) as u32,
                    height: (max_y - min_y + 1) as u32,
                },
                area,
            });
        }
    }
    components
}

/// 按文件头自动解码 PNG/JPEG/BMP，返回紧密 RGBA 像素。其他格式和坏数据返回 `Codec`。
pub fn decode_image(bytes: &[u8]) -> Result<RgbaImage, PixelError> {
    decode_image_with_alpha(bytes).map(|(image, _)| image)
}

/// 解码一次，同时给出原文件是否自带透明通道（PNG 的 RGBA、灰度透明或调色板透明为真，JPEG 与无透明的 BMP 为假）。
/// 需要按透明通道校验的调用方用它代替先 [`image_has_alpha`] 再 [`decode_image`] 的两次解码。
pub fn decode_image_with_alpha(bytes: &[u8]) -> Result<(RgbaImage, bool), PixelError> {
    let error = |message: String| PixelError::Codec(message);
    match image::guess_format(bytes).map_err(|err| error(err.to_string()))? {
        image::ImageFormat::Jpeg => {
            use zune_jpeg::{
                JpegDecoder,
                zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
            };
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
            let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
            let mut data = decoder.decode().map_err(|err| error(err.to_string()))?;
            let info = decoder
                .info()
                .ok_or_else(|| error("JPEG 缺少尺寸".into()))?;
            let (width, height) = (u32::from(info.width), u32::from(info.height));
            // 灰度 JPEG 可由解码器直接提供单通道输出。
            if data.len() == image_len(width, height, 1)? {
                data = data.into_iter().flat_map(|v| [v, v, v, 255]).collect();
            }
            Ok((RgbaImage::new(width, height, data)?, false))
        }
        format @ (image::ImageFormat::Png | image::ImageFormat::Bmp) => {
            let img = image::load_from_memory_with_format(bytes, format)
                .map_err(|err| error(err.to_string()))?;
            let alpha = img.color().has_alpha();
            let img = img.into_rgba8();
            Ok((
                RgbaImage::new(img.width(), img.height(), img.into_raw())?,
                alpha,
            ))
        }
        _ => Err(error("仅支持 PNG、JPEG 或 BMP".into())),
    }
}

/// 编码后的图像是否自带透明通道（PNG 的 RGBA、灰度透明或调色板透明）。JPEG 与无透明的 BMP 为假。
/// 无法识别的数据返回 `Codec`。
pub fn image_has_alpha(bytes: &[u8]) -> Result<bool, PixelError> {
    // 完整解码：截断或损坏的 JPEG 也报 `Codec`，不只看文件头。
    decode_image_with_alpha(bytes).map(|(_, alpha)| alpha)
}

/// 将 RGBA 图像无损编码成 PNG，保留透明度。编码失败返回 `Codec`。
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, PixelError> {
    use image::ImageEncoder;
    let mut output = Vec::new();
    image::codecs::png::PngEncoder::new(&mut output)
        .write_image(
            &img.bytes,
            img.width,
            img.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|err| PixelError::Codec(err.to_string()))?;
    Ok(output)
}

/// 编码有损 JPEG。质量为 `1..=100`，丢弃 alpha，质量超界或编码失败返回 `Codec`。
pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> Result<Vec<u8>, PixelError> {
    if !(1..=100).contains(&quality) {
        return Err(PixelError::Codec("JPEG 质量必须在 1..=100".into()));
    }
    let rgb: Vec<u8> = img
        .bytes
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let mut output = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality)
        .encode(&rgb, img.width, img.height, image::ExtendedColorType::Rgb8)
        .map_err(|err| PixelError::Codec(err.to_string()))?;
    Ok(output)
}
