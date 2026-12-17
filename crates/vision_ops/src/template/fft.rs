//! 基于 f64 实数两行打包 2D FFT 的精确整数互相关点积与模板频谱缓存。
//!
//! 真实像素点积必为非负整数；利用实数信号的共轭对称性，行阶段两两打包进复数的实部与虚部，
//! 列阶段仅计算前 `fw / 2 + 1` 列，工作缓冲在线程内复用。在浮点误差上界严格小于 0.25 时，
//! 将逆变换结果除以 `fw * fh` 并四舍五入，即可得到与逐项 `u64` 点积逐位一致的结果。
//! 任何尺寸或精度边界不满足时返回 `None`，由调用方退回直接整数点积。

use std::{
    cell::RefCell,
    sync::{Arc, LazyLock, Mutex},
};

use rustfft::{Fft, FftPlanner, num_complex::Complex64};

use super::RawImage;

/// 误差上界允许的最大绝对值，确保四舍五入不会跨过 0.5 半整数边界。
const MAX_ERROR_BOUND: f64 = 0.25;

/// 进程级 f64 FFT 规划器。取完所需计划后立即释放锁，避免执行期阻塞其他线程。
static PLANNER: LazyLock<Mutex<FftPlanner<f64>>> = LazyLock::new(|| Mutex::new(FftPlanner::new()));

#[derive(Default)]
struct FftScratch {
    row_buf: Vec<Complex64>,
    col_buf: Vec<Complex64>,
    acc: Vec<Complex64>,
    fft_scratch: Vec<Complex64>,
}

impl FftScratch {
    fn ensure(buf: &mut Vec<Complex64>, needed: usize) {
        if buf.len() < needed {
            buf.resize(needed, Complex64::ZERO);
        }
    }
}

// shortcut: 每线程常驻最多约 4×fw×fh×16 B，多 ROI 线程长期占用；内存敏感时改为按尺寸上限释放
thread_local! {
    static SCRATCH: RefCell<FftScratch> = RefCell::new(FftScratch::default());
}

fn with_scratch<R>(f: impl FnOnce(&mut FftScratch) -> R) -> R {
    SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut scratch) => f(&mut scratch),
        Err(_) => {
            let mut fallback = FftScratch::default();
            f(&mut fallback)
        }
    })
}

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

/// 缓存的模板二维半频谱，按 `(fw, fh, tw, th, channels)` 标识输入版本。
///
/// 模板置于左上角原点、零填充至 `fw × fh`，各通道频谱仅存储前 `fw / 2 + 1` 列（列优先）。
pub(super) struct Spectrum {
    fw: usize,
    fh: usize,
    tw: usize,
    th: usize,
    channels: usize,
    data: Vec<Vec<Complex64>>,
}

impl Spectrum {
    /// 按给定搜索 FFT 尺寸 `fw × fh` 构建模板半频谱。
    pub(super) fn new(template: RawImage<'_>, fw: usize, fh: usize) -> Self {
        let plans = Plans::get(fw, fh);
        Self::new_with_plans(template, fw, fh, &plans)
    }

    fn new_with_plans(template: RawImage<'_>, fw: usize, fh: usize, plans: &Plans) -> Self {
        let half_w = fw / 2 + 1;
        let half_total = half_w * fh;
        let packed_rows = template.height.div_ceil(2);
        let mut row_buf = vec![Complex64::ZERO; packed_rows * fw];
        let mut scratch = vec![Complex64::ZERO; plans.scratch_len()];
        let mut data = Vec::with_capacity(template.channels);
        for channel in 0..template.channels {
            let mut col_buf = vec![Complex64::ZERO; half_total];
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

/// 利用实数共轭对称性计算单通道二维半频谱：
/// 行阶段将相邻两行打包为 `a_r + i·a_{r+1}` 做一次长度 `fw` 的复数 FFT，解包并转置到前
/// `half_w = fw / 2 + 1` 列，再对这 `half_w` 列做长度 `fh` 的列 FFT。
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
    let half_w = fw / 2 + 1;
    let pairs = image.height / 2;
    let has_odd = !image.height.is_multiple_of(2);
    let packed_rows = pairs + usize::from(has_odd);

    for p in 0..pairs {
        let r0 = 2 * p;
        let r1 = r0 + 1;
        let dst = &mut row_buf[p * fw..(p + 1) * fw];
        if image.step == 1 {
            let src0 = &image.bytes[r0 * image.width..(r0 + 1) * image.width];
            let src1 = &image.bytes[r1 * image.width..(r1 + 1) * image.width];
            for ((d, &b0), &b1) in dst[..image.width].iter_mut().zip(src0).zip(src1) {
                *d = Complex64::new(f64::from(b0), f64::from(b1));
            }
        } else {
            let row_bytes = image.width * image.step;
            let src0 = &image.bytes[r0 * row_bytes..(r0 + 1) * row_bytes];
            let src1 = &image.bytes[r1 * row_bytes..(r1 + 1) * row_bytes];
            for ((d, p0), p1) in dst[..image.width]
                .iter_mut()
                .zip(src0.chunks_exact(image.step))
                .zip(src1.chunks_exact(image.step))
            {
                *d = Complex64::new(f64::from(p0[channel]), f64::from(p1[channel]));
            }
        }
        dst[image.width..fw].fill(Complex64::ZERO);
    }

    if has_odd {
        let r = 2 * pairs;
        let dst = &mut row_buf[pairs * fw..(pairs + 1) * fw];
        if image.step == 1 {
            let src = &image.bytes[r * image.width..(r + 1) * image.width];
            for (d, &b) in dst[..image.width].iter_mut().zip(src) {
                *d = Complex64::new(f64::from(b), 0.0);
            }
        } else {
            let row_bytes = image.width * image.step;
            let src = &image.bytes[r * row_bytes..(r + 1) * row_bytes];
            for (d, px) in dst[..image.width]
                .iter_mut()
                .zip(src.chunks_exact(image.step))
            {
                *d = Complex64::new(f64::from(px[channel]), 0.0);
            }
        }
        dst[image.width..fw].fill(Complex64::ZERO);
    }

    row_fwd.process_with_scratch(&mut row_buf[..packed_rows * fw], scratch);

    // 将两两打包的行频谱解包到列优先缓冲区（half_w 列 × fh）。
    let neg_half_i = Complex64::new(0.0, -0.5);
    for p in 0..pairs {
        let z = &row_buf[p * fw..(p + 1) * fw];
        let r0 = 2 * p;
        let r1 = r0 + 1;
        for k in 0..half_w {
            let neg_k = if k == 0 { 0 } else { fw - k };
            let zk = z[k];
            let zn = z[neg_k].conj();
            col_buf[k * fh + r0] = (zk + zn) * 0.5;
            col_buf[k * fh + r1] = (zk - zn) * neg_half_i;
        }
    }
    if has_odd {
        let z = &row_buf[pairs * fw..(pairs + 1) * fw];
        let r = 2 * pairs;
        for k in 0..half_w {
            col_buf[k * fh + r] = z[k];
        }
    }
    for k in 0..half_w {
        col_buf[k * fh + image.height..(k + 1) * fh].fill(Complex64::ZERO);
    }

    col_fwd.process_with_scratch(&mut col_buf[..half_w * fh], scratch);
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

#[inline]
fn round_dot(raw: f64, norm: f64) -> Option<u64> {
    // SPEC-15: 像素点积必为非负整数，f64 FFT 误差上界远小于 0.5，取整后与
    // 逐项整数累加逐位一致；若误差异常或为负则返回 None 退回直接计算。
    let value = raw / norm;
    let rounded = value.round();
    if !rounded.is_finite() || (value - rounded).abs() > MAX_ERROR_BOUND || rounded < 0.0 {
        return None;
    }
    Some(rounded as u64)
}

/// 计算所有有效窗口 `(0..=H-th, 0..=W-tw)` 的精确整数互相关点积（行优先）。
///
/// 若 `cached` 与当前 FFT 尺寸和模板匹配则直接复用，否则当场构建模板半频谱。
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

    let half_w = fw / 2 + 1;
    let half_total = half_w * fh;
    let out_w = search.width - template.width + 1;
    let out_h = search.height - template.height + 1;
    let packed_in = search.height.div_ceil(2);
    let out_pairs = out_h / 2;
    let out_odd = !out_h.is_multiple_of(2);
    let packed_out = out_pairs + usize::from(out_odd);
    let row_needed = packed_in.max(packed_out) * fw;
    let scratch_needed = plans.scratch_len();

    with_scratch(|bufs| {
        FftScratch::ensure(&mut bufs.row_buf, row_needed);
        FftScratch::ensure(&mut bufs.col_buf, half_total);
        FftScratch::ensure(&mut bufs.acc, half_total);
        FftScratch::ensure(&mut bufs.fft_scratch, scratch_needed);

        let row_buf = &mut bufs.row_buf[..row_needed];
        let col_buf = &mut bufs.col_buf[..half_total];
        let acc = &mut bufs.acc[..half_total];
        let scratch = &mut bufs.fft_scratch[..scratch_needed];

        for channel in 0..template.channels {
            forward_channel(
                search,
                channel,
                fw,
                fh,
                &*plans.row_fwd,
                &*plans.col_fwd,
                &mut row_buf[..packed_in * fw],
                col_buf,
                scratch,
            );
            let t_spec = &spec.data[channel];
            if channel == 0 {
                for ((dst, &s), &t) in acc.iter_mut().zip(col_buf.iter()).zip(t_spec) {
                    *dst = s * t.conj();
                }
            } else {
                for ((dst, &s), &t) in acc.iter_mut().zip(col_buf.iter()).zip(t_spec) {
                    *dst += s * t.conj();
                }
            }
        }

        plans.col_inv.process_with_scratch(acc, scratch);

        // 输出行两两打包为 Q_y + i·Q_{y+1}，一次行 IFFT 同步还原两行实数点积。
        let out_rows = &mut row_buf[..packed_out * fw];
        for p in 0..out_pairs {
            let y0 = 2 * p;
            let y1 = y0 + 1;
            let dst = &mut out_rows[p * fw..(p + 1) * fw];
            for k in 0..half_w {
                let q0 = acc[k * fh + y0];
                let q1 = acc[k * fh + y1];
                dst[k] = Complex64::new(q0.re - q1.im, q0.im + q1.re);
            }
            for (offset, slot) in dst[half_w..fw].iter_mut().enumerate() {
                let mk = fw - (half_w + offset);
                let q0 = acc[mk * fh + y0].conj();
                let q1 = acc[mk * fh + y1].conj();
                *slot = Complex64::new(q0.re - q1.im, q0.im + q1.re);
            }
        }
        if out_odd {
            let y = 2 * out_pairs;
            let dst = &mut out_rows[out_pairs * fw..(out_pairs + 1) * fw];
            for k in 0..half_w {
                dst[k] = acc[k * fh + y];
            }
            for (offset, slot) in dst[half_w..fw].iter_mut().enumerate() {
                *slot = acc[(fw - (half_w + offset)) * fh + y].conj();
            }
        }
        plans.row_inv.process_with_scratch(out_rows, scratch);

        let norm = total as f64;
        let mut dots = Vec::with_capacity(out_w * out_h);
        for p in 0..out_pairs {
            let row = &out_rows[p * fw..p * fw + out_w];
            for &c in row {
                dots.push(round_dot(c.re, norm)?);
            }
            for &c in row {
                dots.push(round_dot(c.im, norm)?);
            }
        }
        if out_odd {
            let row = &out_rows[out_pairs * fw..out_pairs * fw + out_w];
            for &c in row {
                dots.push(round_dot(c.re, norm)?);
            }
        }
        Some(dots)
    })
}
