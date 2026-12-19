//! `.IL` 兼容分数与显式启用的图像扩展方法。标签文件解析由调用方处理。

use std::collections::VecDeque;

use crate::{
    LabelScore,
    pixel::{GrayImage, ImageView, PixelError, Rect, RgbaImage},
    template::{self, Method, RawImage, TemplateError},
};

/// `.IL` 的方法编号。编号 10 未分配；未知编号不能作为默认方法执行。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum SearchMethod {
    SqDiff = 0,
    SqDiffNormed = 1,
    Ccorr = 2,
    CcorrNormed = 3,
    Ccoeff = 4,
    CcoeffNormed = 5,
    StrictMatch = 6,
    StrictMatchRandom = 7,
    OpacityDiff = 8,
    SimilarMatch = 9,
    EdgeDetectXy = 11,
    EdgeDetectLaplacian = 12,
    EdgeDetectCanny = 13,
    /// 经典伊机控没有此编号的算子，返回零分；伊机控 1.6.4a 为按透明通道遮罩的归一化平方差，
    /// 见 [`LabelDialect::EasyCon164a`]。
    Reserved14 = 14,
    TesserDetect = 107,
}

impl TryFrom<u16> for SearchMethod {
    type Error = LabelError;

    /// 将资产方法编号映射到算子。未知值返回 `UnknownMethod`。
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        use SearchMethod::*;
        Ok(match value {
            0 => SqDiff,
            1 => SqDiffNormed,
            2 => Ccorr,
            3 => CcorrNormed,
            4 => Ccoeff,
            5 => CcoeffNormed,
            6 => StrictMatch,
            7 => StrictMatchRandom,
            8 => OpacityDiff,
            9 => SimilarMatch,
            11 => EdgeDetectXy,
            12 => EdgeDetectLaplacian,
            13 => EdgeDetectCanny,
            14 => Reserved14,
            107 => TesserDetect,
            _ => return Err(LabelError::UnknownMethod(value)),
        })
    }
}

/// 图像标签执行模式。默认兼容模式为尚未开放的方法返回零分和 `(-1, -1)`。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExtendedMode {
    #[default]
    Compatible,
    /// 开启 6–9 和 13。调用方给方法 7 提供 64 位随机种子，相同输入和种子可重放。
    Enabled { random_seed: u64 },
}

/// 标签方法编号的解释版本。同一编号在不同伊机控版本中含义不同，由脚本所属的运行器决定。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LabelDialect {
    /// 本应用既有脚本使用的经典编号：方法 14 没有算子，返回零分。
    #[default]
    Classic,
    /// 伊机控 1.6.4a：方法 14 以模板透明通道（非零即参与）为遮罩，三通道归一化平方差，
    /// 分数为 `(1 - 最小值) * 100`，不截断；无法计算的位置按最差值 1 处理。
    /// 调用方须确认模板文件自带透明通道，见 [`crate::pixel::image_has_alpha`]。
    EasyCon164a,
}

/// 图像标签结果。位置以搜索范围左上角为原点，单位为像素；未命中为 `(-1, -1)`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageLabelMatch {
    pub location: (i64, i64),
    /// 原始评分点。为兼容非归一化方法，分值可小于 0 或大于 100。
    pub score: f64,
}

impl ImageLabelMatch {
    /// 图像标签脚本整数值按 EasyCon 原生适配器向上取整；超过 i64 范围时饱和。
    pub fn script_value(self) -> i64 {
        self.score.ceil() as i64
    }

    /// ECS 有符号整数分数。非归一化方法 2 和 4 向零取整，溢出时返回错误。
    pub fn ecs_value(self, method: SearchMethod) -> Result<i32, std::num::TryFromIntError> {
        let value = match method {
            SearchMethod::Ccorr | SearchMethod::Ccoeff => self.score as i64,
            _ => self.script_value(),
        };
        i32::try_from(value)
    }
}

/// 标签计算失败。方法 107 需调用文字评分接口。
#[derive(Clone, Debug, PartialEq)]
pub enum LabelError {
    UnknownMethod(u16),
    TextMethod,
    InvalidConfidence,
    Pixel(PixelError),
    Template(TemplateError),
}

impl std::fmt::Display for LabelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownMethod(method) => write!(f, "未知标签方法 {method}"),
            Self::TextMethod => f.write_str("文字标签需要 OCR 文本和置信度"),
            Self::InvalidConfidence => f.write_str("OCR 置信度必须在 0..=1 范围内"),
            Self::Pixel(err) => err.fmt(f),
            Self::Template(err) => err.fmt(f),
        }
    }
}
impl std::error::Error for LabelError {}
impl From<PixelError> for LabelError {
    fn from(value: PixelError) -> Self {
        Self::Pixel(value)
    }
}
impl From<TemplateError> for LabelError {
    fn from(value: TemplateError) -> Self {
        Self::Template(value)
    }
}

const NO_MATCH: ImageLabelMatch = ImageLabelMatch {
    location: (-1, -1),
    score: 0.0,
};

/// 从帧的 `range` 像素矩形裁剪后计算标签。模板使用已解码图像，输出坐标相对 `range`。
/// 无效范围、已开启的算子模板超出范围或错用文字方法时返回错误。
/// 方法 0–5 分别采用 OpenCV 三通道匹配，其中方法 0/1 用 `1-min`，2/3 用 `max`，
/// 4/5 用 `(max+1)/2`。方法 11/12 对搜索图和模板分别提取灰度边缘后用方法 5。
/// 扩展模式中 6 取 RGB 全等的首个位置；7 在 RGB 全等的位置中均匀选取；
/// 8 以模板 alpha 为权重，对比加权平均绝对 RGB 差；9 计算 RGB 平均绝对差相似度；
/// 13 先提取 Canny 边缘再做方法 5。扩展方法返回 `0..=100` 个评分点。
pub fn match_image_label(
    frame: ImageView<'_>,
    range: Rect,
    template: &RgbaImage,
    method: SearchMethod,
    mode: ExtendedMode,
) -> Result<ImageLabelMatch, LabelError> {
    match_image_label_in(frame, range, template, method, mode, LabelDialect::Classic)
}

/// 该编号在给定扩展模式与运行器版本下是否有算子。没有算子时 [`match_image_label_in`] 恒给零分，
/// 调用方可据此在运行前拒绝（FR-23）。方法 107 是文字标签，算子由 OCR 提供，这里视为可执行。
pub fn method_executable(method: SearchMethod, mode: ExtendedMode, dialect: LabelDialect) -> bool {
    use SearchMethod::*;
    match method {
        Reserved14 => dialect == LabelDialect::EasyCon164a,
        StrictMatch | StrictMatchRandom | OpacityDiff | SimilarMatch | EdgeDetectCanny => {
            mode != ExtendedMode::Compatible
        }
        _ => true,
    }
}

/// 按指定运行器版本计算标签。除方法 14 外与 [`match_image_label`] 相同。
pub fn match_image_label_in(
    frame: ImageView<'_>,
    range: Rect,
    template: &RgbaImage,
    method: SearchMethod,
    mode: ExtendedMode,
    dialect: LabelDialect,
) -> Result<ImageLabelMatch, LabelError> {
    use SearchMethod::*;
    if method == TesserDetect {
        return Err(LabelError::TextMethod);
    }
    let (width, height) = frame.dimensions();
    if !range.fits(width, height) {
        return Err(PixelError::InvalidRegion.into());
    }
    let extended = matches!(
        method,
        StrictMatch | StrictMatchRandom | OpacityDiff | SimilarMatch | EdgeDetectCanny
    );
    if method == Reserved14 && dialect == LabelDialect::EasyCon164a {
        if template.width() > range.width || template.height() > range.height {
            return Err(TemplateError::TemplateTooLarge.into());
        }
        return Ok(masked_sqdiff_normed(&frame.crop_rgba(range)?, template));
    }
    if !method_executable(method, mode, dialect) {
        return Ok(NO_MATCH);
    }
    if template.width() > range.width || template.height() > range.height {
        return Err(TemplateError::TemplateTooLarge.into());
    }

    if matches!(method, EdgeDetectXy | EdgeDetectLaplacian | EdgeDetectCanny) {
        let search = edge(&frame.crop_gray(range)?, method)?;
        let target = edge(&template.to_gray(), method)?;
        return cv_match(
            RawImage::gray(&search),
            RawImage::gray(&target),
            Method::CcoeffNormed,
        );
    }
    let search = frame.crop_rgba(range)?;
    if let ExtendedMode::Enabled { random_seed } = mode
        && extended
    {
        return Ok(extended_match(&search, template, method, random_seed));
    }
    let cv_method = match method {
        SqDiff => Method::SqDiff,
        SqDiffNormed => Method::SqDiffNormed,
        Ccorr => Method::Ccorr,
        CcorrNormed => Method::CcorrNormed,
        Ccoeff => Method::Ccoeff,
        CcoeffNormed => Method::CcoeffNormed,
        _ => unreachable!("扩展与文字分支已处理"),
    };
    cv_match(rgb(&search), rgb(template), cv_method)
}

/// 伊机控 1.6.4a 方法 14（OpenCV `TM_SQDIFF_NORMED` 带遮罩）。8 位遮罩按 OpenCV 约定二值化：
/// 透明度非零的像素以权重 1 参与，三通道合计 `Σ(I-T)² / sqrt(ΣT²·ΣI²)`。整数累加精确求值，
/// 分母为零时该位置按最差值 1 处理；取最小值的首个位置（逐行扫描）。
///
/// shortcut: 逐位置暴力滑窗，代价为（搜索窗位置数 × 不透明像素数）。现有标签的搜索窗只比模板大几像素，
/// 用不到 FFT 或积分图；公共接口若接到很大的搜索窗，需要改成分块或频域实现。
fn masked_sqdiff_normed(search: &RgbaImage, template: &RgbaImage) -> ImageLabelMatch {
    let (sw, tw, th) = (
        search.width() as usize,
        template.width() as usize,
        template.height() as usize,
    );
    let sh = search.height() as usize;
    let mut points = Vec::new();
    let mut templ2 = 0u64;
    for (i, pixel) in template.bytes().chunks_exact(4).enumerate() {
        if pixel[3] != 0 {
            points.push((i % tw, i / tw, [pixel[0], pixel[1], pixel[2]]));
            templ2 += pixel[..3]
                .iter()
                .map(|&v| u64::from(v) * u64::from(v))
                .sum::<u64>();
        }
    }
    // 全透明模板没有参与比较的像素，每个位置都按最差值处理，结果固定为左上角、0 分，不必扫描。
    if points.is_empty() {
        return ImageLabelMatch {
            location: (0, 0),
            score: 0.0,
        };
    }
    let bytes = search.bytes();
    let mut best = (f64::INFINITY, (0i64, 0i64));
    for y in 0..=sh - th {
        for x in 0..=sw - tw {
            let (mut img2, mut cross) = (0u64, 0u64);
            for &(dx, dy, t) in &points {
                let at = ((y + dy) * sw + x + dx) * 4;
                for c in 0..3 {
                    let v = u64::from(bytes[at + c]);
                    img2 += v * v;
                    cross += v * u64::from(t[c]);
                }
            }
            let numerator = (img2 + templ2) as f64 - 2.0 * cross as f64;
            let value = numerator / (templ2 as f64 * img2 as f64).sqrt();
            let value = if value.is_finite() { value } else { 1.0 };
            if value < best.0 {
                best = (value, (x as i64, y as i64));
            }
        }
    }
    ImageLabelMatch {
        location: best.1,
        score: (1.0 - best.0) * 100.0,
    }
}

// 共享四字节步长、前三通道参与匹配的布局，供算子差分覆盖真实标签输入。
pub(crate) fn rgb(image: &RgbaImage) -> RawImage<'_> {
    RawImage {
        bytes: image.bytes(),
        width: image.width() as usize,
        height: image.height() as usize,
        step: 4,
        channels: 3,
    }
}

fn cv_match(
    search: RawImage<'_>,
    target: RawImage<'_>,
    method: Method,
) -> Result<ImageLabelMatch, LabelError> {
    let result = template::find(
        search,
        target,
        target.statistics(),
        method,
        template::Precision::OpenCv32,
    )?;
    let fraction = match method {
        Method::SqDiff | Method::SqDiffNormed => 1.0 - result.score,
        Method::Ccorr | Method::CcorrNormed => result.score,
        Method::Ccoeff | Method::CcoeffNormed => (result.score + 1.0) / 2.0,
    };
    Ok(ImageLabelMatch {
        location: (i64::from(result.x), i64::from(result.y)),
        score: fraction * 100.0,
    })
}

fn extended_match(
    search: &RgbaImage,
    template: &RgbaImage,
    method: SearchMethod,
    mut seed: u64,
) -> ImageLabelMatch {
    use SearchMethod::*;
    let search = rgb(search);
    let template = rgb(template);
    let weighted = method == OpacityDiff;
    let strict = matches!(method, StrictMatch | StrictMatchRandom);
    let weights: u64 = if weighted {
        template
            .bytes
            .chunks_exact(4)
            .map(|p| u64::from(p[3]))
            .sum()
    } else {
        template.count() as u64
    };
    if weights == 0 {
        return NO_MATCH;
    }
    let mut best = NO_MATCH;
    let mut hits = 0;
    for y in 0..=search.height - template.height {
        for x in 0..=search.width - template.width {
            let mut difference = 0u64;
            for (dy, row) in template.bytes.chunks_exact(template.width * 4).enumerate() {
                let offset = ((y + dy) * search.width + x) * 4;
                for (expected, actual) in row
                    .chunks_exact(4)
                    .zip(search.bytes[offset..].chunks_exact(4))
                {
                    let delta: u64 = expected[..3]
                        .iter()
                        .zip(actual)
                        .map(|(a, b)| u64::from(a.abs_diff(*b)))
                        .sum();
                    difference += if weighted {
                        delta * u64::from(expected[3])
                    } else {
                        delta
                    };
                }
                if strict && difference != 0 {
                    break;
                }
            }
            let location = (x as i64, y as i64);
            if strict {
                if difference != 0 {
                    continue;
                }
                let exact = ImageLabelMatch {
                    location,
                    score: 100.0,
                };
                if method == StrictMatch {
                    return exact;
                }
                hits += 1;
                if select_hit(&mut seed, hits) {
                    best = exact;
                }
            } else {
                let score = (1.0 - difference as f64 / (weights as f64 * 765.0)) * 100.0;
                if best.location == NO_MATCH.location || score > best.score {
                    best = ImageLabelMatch { location, score };
                }
            }
        }
    }
    best
}

fn select_hit(seed: &mut u64, hits: u64) -> bool {
    let threshold = hits.wrapping_neg() % hits;
    loop {
        // SplitMix64 与拒绝采样避免取模偏差，使用蓄水池保留唯一命中位置。
        *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = *seed;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^= value >> 31;
        if value >= threshold {
            return value.is_multiple_of(hits);
        }
    }
}

/// 按 Unicode 码点计算 `1 - 编辑距离 / 较长字符串长度`，输出 `0..=1`。
/// 两侧均空时返回 1，仅一侧为空时返回 0；本函数不修改输入空白。
pub fn normalized_levenshtein(left: &str, right: &str) -> f64 {
    if left == right {
        return 1.0;
    }
    let right: Vec<char> = right.chars().collect();
    let mut costs: Vec<usize> = (0..=right.len()).collect();
    let mut left_len = 0;
    for c in left.chars() {
        let mut diagonal = left_len;
        left_len += 1;
        costs[0] = left_len;
        for (j, &other) in right.iter().enumerate() {
            let above = costs[j + 1];
            costs[j + 1] = (costs[j] + 1)
                .min(above + 1)
                .min(diagonal + usize::from(c != other));
            diagonal = above;
        }
    }
    1.0 - costs[right.len()] as f64 / left_len.max(right.len()) as f64
}

/// 方法 107 的脚本分数。仅对识别文字去除首尾 Unicode 空白，置信度为 `0..=1`。
/// 将相似度乘置信度及 100 后向零截断。非有限值和超范围置信度返回错误。
pub fn score_text_label(
    expected: &str,
    recognized: &str,
    confidence: f64,
) -> Result<LabelScore, LabelError> {
    if !(0.0..=1.0).contains(&confidence) {
        return Err(LabelError::InvalidConfidence);
    }
    let score =
        (normalized_levenshtein(expected, recognized.trim()) * confidence * 100.0).trunc() as u8;
    LabelScore::new(score).ok_or(LabelError::InvalidConfidence)
}

fn reflected(index: i64, limit: u32) -> usize {
    if limit <= 1 {
        return 0;
    }
    let last = i64::from(limit) - 1;
    let index = index.rem_euclid(last * 2);
    index.min(last * 2 - index) as usize
}

fn sample(image: &GrayImage, x: i64, y: i64) -> i32 {
    i32::from(
        image.bytes()
            [reflected(y, image.height()) * image.width() as usize + reflected(x, image.width())],
    )
}

fn sobel(at: impl Fn(i64, i64) -> i32, [a, b, c]: [i32; 3]) -> (i32, i32) {
    let dx = a * (at(1, -1) - at(-1, -1)) + b * (at(1, 0) - at(-1, 0)) + c * (at(1, 1) - at(-1, 1));
    let dy = a * (at(-1, 1) - at(-1, -1)) + b * (at(0, 1) - at(0, -1)) + c * (at(1, 1) - at(1, -1));
    (dx, dy)
}

fn map_gray(image: &GrayImage, op: impl Fn(i64, i64) -> u8) -> Result<GrayImage, PixelError> {
    let operation = &op;
    let bytes = (0..i64::from(image.height()))
        .flat_map(|y| (0..i64::from(image.width())).map(move |x| operation(x, y)))
        .collect();
    GrayImage::new(image.width(), image.height(), bytes)
}

fn edge(image: &GrayImage, method: SearchMethod) -> Result<GrayImage, PixelError> {
    match method {
        SearchMethod::EdgeDetectXy => map_gray(image, |x, y| {
            // ksize=-1 为 Scharr。先对有符号 16 位梯度平均，再饱和转换到 8 位。
            let (dx, dy) = sobel(|i, j| sample(image, x + i, y + j), [3, 10, 3]);
            (f64::from(dx + dy) * 0.5)
                .round_ties_even()
                .clamp(0.0, 255.0) as u8
        }),
        SearchMethod::EdgeDetectLaplacian => {
            // OpenCV 8 位 GaussianBlur (5,5), sigma=1.5 的 Q8 核，两个方向只在最后取整。
            const KERNEL: [i32; 5] = [31, 60, 74, 60, 31];
            let blurred = map_gray(image, |x, y| {
                let mut sum = 0;
                for (dy, ky) in KERNEL.into_iter().enumerate() {
                    for (dx, kx) in KERNEL.into_iter().enumerate() {
                        sum += sample(image, x + dx as i64 - 2, y + dy as i64 - 2) * kx * ky;
                    }
                }
                ((sum + 32_768) >> 16) as u8
            })?;
            map_gray(&blurred, |x, y| {
                let diag = sample(&blurred, x - 1, y - 1)
                    + sample(&blurred, x + 1, y - 1)
                    + sample(&blurred, x - 1, y + 1)
                    + sample(&blurred, x + 1, y + 1);
                if (2 * diag - 8 * sample(&blurred, x, y)).abs() > 30 {
                    255
                } else {
                    0
                }
            })
        }
        SearchMethod::EdgeDetectCanny => canny(image),
        _ => unreachable!("仅对边缘方法预处理"),
    }
}

fn canny(image: &GrayImage) -> Result<GrayImage, PixelError> {
    let w = i64::from(image.width());
    let h = i64::from(image.height());
    let grad: Vec<_> = (0..h)
        .flat_map(|y| {
            (0..w).map(move |x| {
                let clamp_sample = |i: i64, j: i64| {
                    let index = (y + j).clamp(0, h - 1) * w + (x + i).clamp(0, w - 1);
                    i32::from(image.bytes()[index as usize])
                };
                let (dx, dy) = sobel(clamp_sample, [1, 2, 1]);
                (dx, dy, dx.abs() + dy.abs())
            })
        })
        .collect();
    let magnitude = |x: i64, y: i64| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            grad[(y * w + x) as usize].2
        } else {
            0
        }
    };
    let mut edges = vec![0; grad.len()];
    let mut strong = VecDeque::new();
    for (i, &(dx, dy, mag)) in grad.iter().enumerate() {
        if mag <= 50 {
            continue;
        }
        let (x, y) = (i as i64 % w, i as i64 / w);
        let abs_x = dx.abs();
        let abs_y = dy.abs() << 15;
        let t22 = abs_x * 13_573;
        let peak = if abs_y < t22 {
            mag > magnitude(x - 1, y) && mag >= magnitude(x + 1, y)
        } else if abs_y > t22 + (abs_x << 16) {
            mag > magnitude(x, y - 1) && mag >= magnitude(x, y + 1)
        } else {
            let direction = if (dx ^ dy) < 0 { -1 } else { 1 };
            mag > magnitude(x - direction, y - 1) && mag > magnitude(x + direction, y + 1)
        };
        if !peak {
            continue;
        }
        edges[i] = if mag > 200 {
            strong.push_back((x, y));
            255
        } else {
            1
        };
    }
    while let Some((x, y)) = strong.pop_front() {
        for ny in (y - 1).max(0)..=(y + 1).min(h - 1) {
            for nx in (x - 1).max(0)..=(x + 1).min(w - 1) {
                let i = (ny * w + nx) as usize;
                if edges[i] == 1 {
                    edges[i] = 255;
                    strong.push_back((nx, ny));
                }
            }
        }
    }
    edges.iter_mut().filter(|v| **v == 1).for_each(|v| *v = 0);
    GrayImage::new(image.width(), image.height(), edges)
}
