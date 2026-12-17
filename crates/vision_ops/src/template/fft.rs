//! 基于 f64 2D FFT 的精确整数互相关点积与模板频谱缓存。
//!
//! 真实像素点积必为非负整数；在浮点误差上界严格小于 0.25 时，将逆变换实部除以
//! `fw * fh` 并四舍五入，即可得到与逐项 `u64` 点积逐位一致的结果。任何尺寸或精度
//! 边界不满足时返回 `None`，由调用方退回直接整数点积。

use std::sync::{Arc, LazyLock, Mutex};

use rustfft::{Fft, FftPlanner, num_complex::Complex64};

use super::RawImage;

/// 误差上界允许的最大绝对值，确保四舍五入不会跨过 0.5 半整数边界。
const MAX_ERROR_BOUND: f64 = 0.25;

/// 进程级 f64 FFT 规划器。取完所需计划后立即释放锁，避免执行期阻塞其他线程。
static PLANNER: LazyLock<Mutex<FftPlanner<f64>>> = LazyLock::new(|| Mutex::new(FftPlanner::new()));

struct Plans {
    row_fwd: Arc<dyn Fft<f64>>,
    row_inv: Arc<dyn Fft<f64>>,
    col_fwd: Arc<dyn Fft<f64>>,
    col_inv: Arc<dyn Fft<f64>>,
}

impl Plans {
    fn get(fw: usize, fh: usize) -> Self {
        let mut planner = PLANNER.lock().unwrap_or_else(|err| err.into_inner());
        Self {
            row_fwd: planner.plan_fft_forward(fw),
            row_inv: planner.plan_fft_inverse(fw),
            col_fwd: planner.plan_fft_forward(fh),
            col_inv: planner.plan_fft_inverse(fh),
        }
    }

    fn scratch_len(&self) -> usize {
        self.row_fwd
            .get_inplace_scratch_len()
            .max(self.row_inv.get_inplace_scratch_len())
            .max(self.col_fwd.get_inplace_scratch_len())
            .max(self.col_inv.get_inplace_scratch_len())
    }
}

/// 返回不小于 `n`、且质因子仅含 `{2, 3, 5}` 的最小正整数长度。
pub(super) fn fft_len(n: usize) -> usize {
    let mut len = n.max(1);
    loop {
        let mut x = len;
        while x.is_multiple_of(2) {
            x /= 2;
        }
        while x.is_multiple_of(3) {
            x /= 3;
        }
        while x.is_multiple_of(5) {
            x /= 5;
        }
        if x == 1 {
            return len;
        }
        let Some(next) = len.checked_add(1) else {
            return n;
        };
        len = next;
    }
}

/// 缓存的模板二维频谱，按 `(fw, fh, tw, th, channels)` 标识输入版本。
///
/// 模板置于左上角原点、零填充至 `fw × fh`，各通道频谱均以列优先（`fw` 列 × `fh`）存储。
pub(super) struct Spectrum {
    fw: usize,
    fh: usize,
    tw: usize,
    th: usize,
    channels: usize,
    data: Vec<Vec<Complex64>>,
}

impl Spectrum {
    /// 按给定搜索 FFT 尺寸 `fw × fh` 构建模板频谱。
    pub(super) fn new(template: RawImage<'_>, fw: usize, fh: usize) -> Self {
        let plans = Plans::get(fw, fh);
        Self::new_with_plans(template, fw, fh, &plans)
    }

    fn new_with_plans(template: RawImage<'_>, fw: usize, fh: usize, plans: &Plans) -> Self {
        let total = fw * fh;
        let mut row_buf = vec![Complex64::ZERO; template.height * fw];
        let mut scratch = vec![Complex64::ZERO; plans.scratch_len()];
        let mut data = Vec::with_capacity(template.channels);
        for channel in 0..template.channels {
            let mut col_buf = vec![Complex64::ZERO; total];
            forward_channel(
                template,
                channel,
                fw,
                fh,
                &*plans.row_fwd,
                &*plans.col_fwd,
                &mut row_buf,
                &mut col_buf,
                &mut scratch,
            );
            data.push(col_buf);
        }
        Self {
            fw,
            fh,
            tw: template.width,
            th: template.height,
            channels: template.channels,
            data,
        }
    }

    /// 检查已缓存频谱是否与当前 FFT 尺寸和模板几何、通道数完全匹配。
    pub(super) fn matches(&self, fw: usize, fh: usize, template: RawImage<'_>) -> bool {
        self.fw == fw
            && self.fh == fh
            && self.tw == template.width
            && self.th == template.height
            && self.channels == template.channels
    }
}

/// 计算单通道二维正 FFT：先对前 `image.height` 行做长度 `fw` 的行 FFT，
/// 再转置为列优先（`fw` 列 × `fh`）并对各列做长度 `fh` 的列 FFT。
#[allow(clippy::too_many_arguments)]
fn forward_channel(
    image: RawImage<'_>,
    channel: usize,
    fw: usize,
    fh: usize,
    row_fwd: &dyn Fft<f64>,
    col_fwd: &dyn Fft<f64>,
    row_buf: &mut [Complex64],
    col_buf: &mut [Complex64],
    scratch: &mut [Complex64],
) {
    for y in 0..image.height {
        let dst = &mut row_buf[y * fw..(y + 1) * fw];
        if image.step == 1 {
            let src = &image.bytes[y * image.width..(y + 1) * image.width];
            for (d, &b) in dst[..image.width].iter_mut().zip(src) {
                *d = Complex64::new(f64::from(b), 0.0);
            }
        } else {
            let row_start = y * image.width * image.step;
            let src = &image.bytes[row_start..row_start + image.width * image.step];
            for (d, pixel) in dst[..image.width]
                .iter_mut()
                .zip(src.chunks_exact(image.step))
            {
                *d = Complex64::new(f64::from(pixel[channel]), 0.0);
            }
        }
        dst[image.width..fw].fill(Complex64::ZERO);
    }
    row_fwd.process_with_scratch(row_buf, scratch);

    for col in 0..fw {
        let dst = &mut col_buf[col * fh..(col + 1) * fh];
        for y in 0..image.height {
            dst[y] = row_buf[y * fw + col];
        }
        dst[image.height..fh].fill(Complex64::ZERO);
    }
    col_fwd.process_with_scratch(col_buf, scratch);
}

/// 计算参与匹配的前 `channels` 个通道全部字节的平方和。
fn norm_sq(image: RawImage<'_>, channels: usize) -> u64 {
    if image.step == channels {
        image
            .bytes
            .iter()
            .map(|&b| {
                let v = u64::from(b);
                v * v
            })
            .sum()
    } else {
        image
            .bytes
            .chunks_exact(image.step)
            .map(|pixel| {
                pixel[..channels]
                    .iter()
                    .map(|&b| {
                        let v = u64::from(b);
                        v * v
                    })
                    .sum::<u64>()
            })
            .sum()
    }
}

/// 计算所有有效窗口 `(0..=H-th, 0..=W-tw)` 的精确整数互相关点积（行优先）。
///
/// 若 `cached` 与当前 FFT 尺寸和模板匹配则直接复用，否则当场构建模板频谱。
/// 浮点误差上界不小于 0.25 或取整残差超限时返回 `None`，调用方应退回直接点积。
pub(super) fn correlate(
    search: RawImage<'_>,
    template: RawImage<'_>,
    cached: Option<&Spectrum>,
) -> Option<Vec<u64>> {
    correlate_with_bound(search, template, cached, MAX_ERROR_BOUND)
}

pub(super) fn correlate_with_bound(
    search: RawImage<'_>,
    template: RawImage<'_>,
    cached: Option<&Spectrum>,
    max_bound: f64,
) -> Option<Vec<u64>> {
    if search.width == 0
        || search.height == 0
        || template.width == 0
        || template.height == 0
        || template.width > search.width
        || template.height > search.height
        || template.channels == 0
        || template.channels > search.step
        || template.channels > template.step
    {
        return None;
    }

    let fw = fft_len(search.width);
    let fh = fft_len(search.height);
    let total = fw.checked_mul(fh)?;

    let s_norm = (norm_sq(search, template.channels) as f64).sqrt();
    let t_norm = (norm_sq(template, template.channels) as f64).sqrt();
    let log2_n = (total as f64).log2().ceil().max(1.0);
    let bound = 32.0 * log2_n * f64::EPSILON * s_norm * t_norm;
    if !bound.is_finite() || bound >= max_bound {
        return None;
    }

    let plans = Plans::get(fw, fh);
    let owned_spec;
    let spec = match cached {
        Some(spec) if spec.matches(fw, fh, template) => spec,
        _ => {
            owned_spec = Spectrum::new_with_plans(template, fw, fh, &plans);
            &owned_spec
        }
    };

    let mut row_buf = vec![Complex64::ZERO; search.height * fw];
    let mut col_buf = vec![Complex64::ZERO; total];
    let mut acc = vec![Complex64::ZERO; total];
    let mut scratch = vec![Complex64::ZERO; plans.scratch_len()];

    for channel in 0..template.channels {
        forward_channel(
            search,
            channel,
            fw,
            fh,
            &*plans.row_fwd,
            &*plans.col_fwd,
            &mut row_buf,
            &mut col_buf,
            &mut scratch,
        );
        let t_spec = &spec.data[channel];
        if channel == 0 {
            for ((dst, &s), &t) in acc.iter_mut().zip(&col_buf).zip(t_spec) {
                *dst = s * t.conj();
            }
        } else {
            for ((dst, &s), &t) in acc.iter_mut().zip(&col_buf).zip(t_spec) {
                *dst += s * t.conj();
            }
        }
    }

    plans.col_inv.process_with_scratch(&mut acc, &mut scratch);

    let out_w = search.width - template.width + 1;
    let out_h = search.height - template.height + 1;
    let out_rows = &mut row_buf[..out_h * fw];
    for y in 0..out_h {
        let dst = &mut out_rows[y * fw..(y + 1) * fw];
        for col in 0..fw {
            dst[col] = acc[col * fh + y];
        }
    }
    plans.row_inv.process_with_scratch(out_rows, &mut scratch);

    let norm = total as f64;
    let mut dots = Vec::with_capacity(out_w * out_h);
    for y in 0..out_h {
        let row = &out_rows[y * fw..y * fw + out_w];
        for &c in row {
            // SPEC-15: 像素点积必为非负整数，f64 FFT 误差上界远小于 0.5，取整后与
            // 逐项整数累加逐位一致；若误差异常或为负则返回 None 退回直接计算。
            let value = c.re / norm;
            let rounded = value.round();
            if !rounded.is_finite() || (value - rounded).abs() > MAX_ERROR_BOUND || rounded < 0.0 {
                return None;
            }
            dots.push(rounded as u64);
        }
    }
    Some(dots)
}
