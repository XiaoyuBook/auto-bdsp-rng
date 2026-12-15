//! 仅用于逐位差分和交替计时的完整三通道积分图、逐行 u64 点积参照。

use super::{Match, Method, Precision, RawImage, Stats, TemplateError};

pub(super) struct Integral {
    width: usize,
    pub(super) entries: Vec<Stats>,
}

impl Integral {
    pub(super) fn new(image: RawImage<'_>) -> Result<Self, TemplateError> {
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
            let mut row_sum = Stats::<3>::default();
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

    pub(super) fn rect(&self, x: usize, y: usize, w: usize, h: usize) -> Stats {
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
