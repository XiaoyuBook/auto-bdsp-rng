//! 零均值归一化互相关与重复帧判定。

use crate::pixel::GrayImage;

/// 模板匹配失败。方差为灰度级的平方，最小纹理方差为 1。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TemplateError {
    LowTexture { variance: f64 },
    TemplateTooLarge,
    ImageTooLarge,
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LowTexture { variance } => write!(f, "模板纹理不足，灰度方差为 {variance}"),
            Self::TemplateTooLarge => f.write_str("模板大于搜索区域"),
            Self::ImageTooLarge => f.write_str("积分图尺寸超出可表示范围"),
        }
    }
}
impl std::error::Error for TemplateError {}

/// 最佳匹配。坐标为输入搜索图原点起算的像素位置，NCC 分数范围为 `[-1, 1]`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    pub x: u32,
    pub y: u32,
    pub score: f64,
}

/// 当前裁剪帧的处理结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FrameMatch {
    /// 尺寸和全部灰度字节均与上一帧相同，未运行模板匹配。
    DuplicateFrame,
    /// 当前帧已经匹配，调用方可将其存为下一次比较的上一帧。
    Matched(Match),
}

/// 已通过纹理校验的灰度模板，可以为同一组连续帧重复使用。
#[derive(Clone, Debug)]
pub struct NccTemplate {
    image: GrayImage,
    stats: Stats,
}

impl NccTemplate {
    /// 校验灰度总体方差。方差小于 1 个灰度级平方时返回 `LowTexture`。
    pub fn new(image: GrayImage) -> Result<Self, TemplateError> {
        let template = RawImage::gray(&image);
        let stats = template.statistics();
        let variance = stats.variance(template.count()) / template.count();
        if variance < 1.0 {
            return Err(TemplateError::LowTexture { variance });
        }
        Ok(Self { image, stats })
    }

    /// 搜索整张灰度图。并列时取逐行扫描最先出现的位置。恒定窗口得分为 0。
    /// 搜索区域小于模板时返回 `TemplateTooLarge`。
    pub fn find(&self, search: &GrayImage) -> Result<Match, TemplateError> {
        find(
            RawImage::gray(search),
            RawImage::gray(&self.image),
            self.stats,
            Method::CcoeffNormed,
            Precision::Full,
        )
    }

    /// 先检查上一帧尺寸和灰度字节是否完全相等，重复时跳过积分图和滑窗扫描。
    /// 上一帧由调用者管理，本方法无可变状态。尺寸不足时返回 `TemplateTooLarge`。
    pub fn find_frame(
        &self,
        roi: &GrayImage,
        previous_roi: Option<&GrayImage>,
    ) -> Result<FrameMatch, TemplateError> {
        if roi.width() < self.image.width() || roi.height() < self.image.height() {
            return Err(TemplateError::TemplateTooLarge);
        }
        if previous_roi == Some(roi) {
            return Ok(FrameMatch::DuplicateFrame);
        }
        self.find(roi).map(FrameMatch::Matched)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Method {
    SqDiff,
    SqDiffNormed,
    Ccorr,
    CcorrNormed,
    Ccoeff,
    CcoeffNormed,
}

#[derive(Clone, Copy)]
pub(crate) struct RawImage<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) step: usize,
    pub(crate) channels: usize,
}

impl<'a> RawImage<'a> {
    pub(crate) fn gray(image: &'a GrayImage) -> Self {
        Self {
            bytes: image.bytes(),
            width: image.width() as usize,
            height: image.height() as usize,
            step: 1,
            channels: 1,
        }
    }

    pub(crate) fn count(self) -> f64 {
        (self.width * self.height) as f64
    }

    pub(crate) fn statistics(self) -> Stats {
        let mut stats = Stats::default();
        for pixel in self.bytes.chunks_exact(self.step) {
            stats.add(&pixel[..self.channels]);
        }
        stats
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    sum: [u64; 3],
    square: u64,
}

impl Stats {
    fn add(&mut self, pixel: &[u8]) {
        for (sum, &v) in self.sum.iter_mut().zip(pixel) {
            let v = u64::from(v);
            *sum += v;
            self.square += v * v;
        }
    }

    fn variance(self, count: f64) -> f64 {
        (self.square as f64 - self.mean_term(self, count)).max(0.0)
    }

    fn mean_term(self, other: Self, count: f64) -> f64 {
        self.sum
            .into_iter()
            .zip(other.sum)
            .map(|(a, b)| (a as f64 * b as f64) / count)
            .sum()
    }
}

struct Integral {
    width: usize,
    entries: Vec<Stats>,
}

impl Integral {
    fn new(image: RawImage<'_>) -> Result<Self, TemplateError> {
        let width = image
            .width
            .checked_add(1)
            .ok_or(TemplateError::ImageTooLarge)?;
        let len = image
            .height
            .checked_add(1)
            .and_then(|h| width.checked_mul(h))
            .ok_or(TemplateError::ImageTooLarge)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(len)
            .map_err(|_| TemplateError::ImageTooLarge)?;
        entries.resize(len, Stats::default());
        for (y, row) in image
            .bytes
            .chunks_exact(image.width * image.step)
            .enumerate()
        {
            let mut row_sum = Stats::default();
            for (x, pixel) in row.chunks_exact(image.step).enumerate() {
                row_sum.add(&pixel[..image.channels]);
                let above = entries[y * width + x + 1];
                entries[(y + 1) * width + x + 1] = Stats {
                    sum: std::array::from_fn(|channel| above.sum[channel] + row_sum.sum[channel]),
                    square: above.square + row_sum.square,
                };
            }
        }
        Ok(Self { width, entries })
    }

    fn rect(&self, x: usize, y: usize, w: usize, h: usize) -> Stats {
        let left_top = self.entries[y * self.width + x];
        let right_top = self.entries[y * self.width + x + w];
        let left_bottom = self.entries[(y + h) * self.width + x];
        let right_bottom = self.entries[(y + h) * self.width + x + w];
        // 先做纵向差，再做横向差，避免 u64 中间值下溢。
        Stats {
            sum: std::array::from_fn(|ch| {
                (right_bottom.sum[ch] - right_top.sum[ch])
                    - (left_bottom.sum[ch] - left_top.sum[ch])
            }),
            square: (right_bottom.square - right_top.square)
                - (left_bottom.square - left_top.square),
        }
    }
}

/// `.IL` 的旧结果矩阵为 CV_32F。独立 NCC API 保留 f64，避免阈值附近丢失精度。
#[derive(Clone, Copy)]
pub(crate) enum Precision {
    Full,
    OpenCv32,
}

impl Precision {
    fn apply(self, value: f64) -> f64 {
        match self {
            Self::Full => value,
            Self::OpenCv32 => f64::from(value as f32),
        }
    }
}

pub(crate) fn find(
    search: RawImage<'_>,
    template: RawImage<'_>,
    template_stats: Stats,
    method: Method,
    precision: Precision,
) -> Result<Match, TemplateError> {
    if template.width > search.width || template.height > search.height {
        return Err(TemplateError::TemplateTooLarge);
    }
    // 保证色彩平方和、积分图及点积都不会溢出。
    if search.bytes.len() as u64 > u64::MAX / 65_025 {
        return Err(TemplateError::ImageTooLarge);
    }
    let count = template.count();
    let template_variance = template_stats.variance(count);
    if matches!(method, Method::CcoeffNormed) && template_variance == 0.0 {
        // 仅兼容入口允许纯色模板。OpenCV 对该特殊分支填满 1。
        return Ok(Match {
            x: 0,
            y: 0,
            score: 1.0,
        });
    }
    let integral = Integral::new(search)?;
    let minimize = matches!(method, Method::SqDiff | Method::SqDiffNormed);
    let mut best = Match {
        x: 0,
        y: 0,
        score: if minimize {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        },
    };
    for y in 0..=search.height - template.height {
        for x in 0..=search.width - template.width {
            let window = integral.rect(x, y, template.width, template.height);
            let mut dot = 0u64;
            for (j, row) in template
                .bytes
                .chunks_exact(template.width * template.step)
                .enumerate()
            {
                let start = ((y + j) * search.width + x) * search.step;
                let image_row = &search.bytes[start..start + template.width * search.step];
                if template.channels == template.step {
                    dot += row
                        .iter()
                        .zip(image_row)
                        .map(|(&a, &b)| u64::from(a) * u64::from(b))
                        .sum::<u64>();
                } else {
                    dot += row
                        .chunks_exact(template.step)
                        .zip(image_row.chunks_exact(search.step))
                        .flat_map(|(a, b)| a[..template.channels].iter().zip(b))
                        .map(|(&a, &b)| u64::from(a) * u64::from(b))
                        .sum::<u64>();
                }
            }
            // 精确累加原始点积，再用 f64 去均值。代数上等价于逐元素中心化。
            let dot = precision.apply(dot as f64);
            let centered = || dot - template_stats.mean_term(window, count);
            let difference =
                || (window.square as f64 + template_stats.square as f64 - 2.0 * dot).max(0.0);
            let energy = || (window.square as f64 * template_stats.square as f64).sqrt();
            let score = match method {
                Method::SqDiff => difference(),
                Method::SqDiffNormed => normalized(difference(), energy(), 1.0),
                Method::Ccorr => dot,
                Method::CcorrNormed => normalized(dot, energy(), 0.0),
                Method::Ccoeff => centered(),
                Method::CcoeffNormed => {
                    let variance = window.variance(count);
                    let zero_cutoff =
                        0.5_f64.min(10.0 * f64::from(f32::EPSILON) * window.square as f64);
                    if variance <= zero_cutoff {
                        0.0
                    } else {
                        normalized(centered(), (variance * template_variance).sqrt(), 0.0)
                    }
                }
            };
            let score = precision.apply(score);
            if (minimize && score < best.score) || (!minimize && score > best.score) {
                best = Match {
                    x: x as u32,
                    y: y as u32,
                    score,
                };
            }
        }
    }
    Ok(best)
}

fn normalized(numerator: f64, denominator: f64, fallback: f64) -> f64 {
    // 对齐 OpenCV 按 1.125 倍分母判断饱和与异常值的分支。
    if numerator.abs() < denominator {
        numerator / denominator
    } else if numerator.abs() < denominator * 1.125 {
        numerator.signum()
    } else {
        fallback
    }
}
