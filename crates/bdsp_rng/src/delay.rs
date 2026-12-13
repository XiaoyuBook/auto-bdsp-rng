//! 整数帧 Delay 估计。各有效轮次的总权重为一。

use num_bigint::BigInt;
use num_rational::BigRational;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Delay 策略，序列化键与 TimeShift 归档配置兼容。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayStrategy {
    /// 使用基准 Delay。
    #[default]
    Fixed,
    /// 最近一轮唯一候选。
    Last,
    /// 加权众数，同权时取靠近参考值的候选，再取较小帧号。
    Mode,
    /// 加权中位数。
    Median,
    /// 对最近有效轮次求加权平均。
    #[serde(rename = "mean", alias = "rolling", alias = "rolling_mean")]
    Rolling,
    /// 从基准开始，按轮次更新指数移动平均。
    #[serde(alias = "ewma")]
    Ema,
    /// 满五轮时在两端各去除一轮的权重后求平均。
    #[serde(rename = "trimmed_mean", alias = "trimmed")]
    Trimmed,
    /// 取权重最大的密集区间内的加权中位数。
    #[serde(rename = "dense_interval", alias = "dense")]
    Dense,
}

/// 一轮返回多个 Delay 时的处理策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiCandidatePolicy {
    /// 该轮不参加估计。
    #[default]
    Ignore,
    /// 去重后在各候选之间均分该轮权重。
    Weighted,
}

/// 一轮反查采样。样本顺序应按实际观测从旧到新排列。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DelaySampleRound {
    /// 非负 Delay 候选，单位为整数 RNG 帧。估计前会排序去重。
    pub candidates: Vec<u64>,
    /// 供业务端显示的轮次号，估计按输入顺序进行。
    pub round_number: u64,
    /// 可选采样时刻的原始显示文本。
    pub observed_at: Option<String>,
    /// 是否明确排除此轮。
    pub excluded: bool,
}

/// Delay 估计配置。数值单位为整数 RNG 帧，`ewma_alpha` 是无量纲系数。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DelayStrategyConfig {
    /// 请求的估计策略。
    pub strategy: DelayStrategy,
    /// 固定模式及无可用样本时使用的 Delay。
    pub baseline_delay: u64,
    /// 多候选轮次处理方式。
    pub multi_candidate_policy: MultiCandidatePolicy,
    /// 参与估计的最近有效轮次数，至少为 1。
    pub window_size: usize,
    /// 指数更新系数，须在 `(0, 1]`。
    pub ewma_alpha: f64,
    /// 密集区间两端允许相差的最大帧数。
    pub dense_interval_width: u64,
}
impl Default for DelayStrategyConfig {
    fn default() -> Self {
        Self {
            strategy: DelayStrategy::Fixed,
            baseline_delay: 100,
            multi_candidate_policy: MultiCandidatePolicy::Ignore,
            window_size: 5,
            ewma_alpha: 0.5,
            dense_interval_width: 2,
        }
    }
}

/// 对一轮采样的分类，按原输入顺序返回。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelaySampleStatus {
    /// 人工排除。
    Excluded,
    /// 没有候选。
    Empty,
    /// 固定策略不消耗样本。
    FixedStrategy,
    /// 多候选轮次按所选策略不参与。
    Ambiguous,
    /// 有效但早于窗口。
    OutsideWindow,
    /// 纳入当前估计。
    Used,
}

/// 当前估计及实际参与计算的样本数量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelayEstimate {
    /// 推算的整数 RNG 帧数，半帧向上舍入。
    pub value: u64,
    /// 配置请求的策略。
    pub strategy: DelayStrategy,
    /// 本次实际使用的策略。
    pub effective_strategy: DelayStrategy,
    /// 当前窗口参与的轮次总数。
    pub valid_round_count: usize,
    /// 当前窗口去重后的候选总数，逐轮累计。
    pub candidate_count: usize,
    /// 是否因可用样本不足而发生回退。
    pub used_fallback: bool,
}

fn evaluate(
    config: &DelayStrategyConfig,
    rounds: &[DelaySampleRound],
) -> (Vec<Vec<u64>>, Vec<DelaySampleStatus>) {
    use DelaySampleStatus::{Ambiguous, Empty, Excluded, FixedStrategy, OutsideWindow, Used};
    let mut effective = Vec::new();
    let allow_multi = config.strategy != DelayStrategy::Last
        && config.multi_candidate_policy == MultiCandidatePolicy::Weighted;
    let window = if config.strategy == DelayStrategy::Last {
        1
    } else {
        config.window_size
    };
    let mut statuses = Vec::with_capacity(rounds.len());
    for round in rounds.iter().rev() {
        let mut values = round.candidates.clone();
        values.sort_unstable();
        values.dedup();
        let status = if round.excluded {
            Excluded
        } else if values.is_empty() {
            Empty
        } else if config.strategy == DelayStrategy::Fixed {
            FixedStrategy
        } else if values.len() > 1 && !allow_multi {
            Ambiguous
        } else if effective.len() == window {
            OutsideWindow
        } else {
            effective.push(values);
            Used
        };
        statuses.push(status);
    }
    statuses.reverse();
    effective.reverse();
    (effective, statuses)
}

/// 返回每轮样本状态。输入应按观测时间升序排列，窗口从最后一轮向前计算。
/// 配置窗口不能为零，指数系数必须有限且在 `(0, 1]`，否则返回 `None`。
pub fn evaluate_delay_samples(
    config: &DelayStrategyConfig,
    rounds: &[DelaySampleRound],
) -> Option<Vec<DelaySampleStatus>> {
    valid(config).then(|| evaluate(config, rounds).1)
}

fn valid(config: &DelayStrategyConfig) -> bool {
    config.window_size >= 1 && config.ewma_alpha > 0.0 && config.ewma_alpha <= 1.0
}

type Rational = BigRational;
type Points = BTreeMap<u64, Rational>;

fn integer(value: u64) -> Rational {
    Rational::from_integer(value.into())
}

/// 返回一轮去重后的唯一候选。
///
/// `Last` 只需要知道该轮是否所有候选都相同，不需要为排序和去重复制整轮
/// 历史数据。SPEC-09 要求最近有效唯一候选，重复上报同一帧仍属于唯一候选。
fn unique_candidate(candidates: &[u64]) -> Option<u64> {
    let (&first, rest) = candidates.split_first()?;
    rest.iter().all(|&value| value == first).then_some(first)
}

fn decimal(value: f64) -> Option<Rational> {
    // SPEC-09：采用 Rust 最短十进制表示解析 EMA 系数，兼容 `1e-7` 等极小系数，
    // 避免浮点近似让半帧取整或边界权重发生变化。
    let text = value.to_string();
    let (digits, exponent) =
        if let Some((digits, exponent)) = text.split_once('e').or_else(|| text.split_once('E')) {
            (digits, exponent.parse::<i32>().ok()?)
        } else {
            (text.as_str(), 0)
        };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let numer = format!("{whole}{fraction}").parse::<BigInt>().ok()?;
    let scale = exponent - fraction.len() as i32;
    if scale >= 0 {
        Some(Rational::from_integer(
            numer * BigInt::from(10).pow(scale as u32),
        ))
    } else {
        Some(Rational::new(numer, BigInt::from(10).pow((-scale) as u32)))
    }
}

fn weighted_points(rounds: &[Vec<u64>]) -> Points {
    let mut points = BTreeMap::<u64, Rational>::new();
    for round in rounds {
        let weight = Rational::new(1.into(), round.len().into());
        for &value in round {
            *points.entry(value).or_default() += &weight;
        }
    }
    points
}

fn mean(points: &Points) -> Rational {
    let total: Rational = points.values().cloned().sum();
    let weighted_sum: Rational = points
        .iter()
        .map(|(&value, weight)| integer(value) * weight)
        .sum();
    weighted_sum / total
}

fn median(points: &[(u64, Rational)]) -> Rational {
    let half = points
        .iter()
        .map(|(_, weight)| weight.clone())
        .sum::<Rational>()
        / BigInt::from(2);
    let mut used = integer(0);
    for (i, (value, weight)) in points.iter().enumerate() {
        used += weight;
        if used > half {
            return integer(*value);
        }
        if used == half {
            let next = points.get(i + 1).map_or(*value, |p| p.0);
            return (integer(*value) + integer(next)) / BigInt::from(2);
        }
    }
    unreachable!("中位数输入至少一个正权点")
}

fn trimmed(mut points: Points) -> Rational {
    for reverse in [false, true] {
        let mut weight_left = integer(1);
        let mut iter = points.values_mut();
        while weight_left > integer(0) {
            let Some(weight) = (if reverse {
                iter.next_back()
            } else {
                iter.next()
            }) else {
                break;
            };
            let remove = (*weight).clone().min(weight_left.clone());
            *weight -= &remove;
            weight_left -= remove;
        }
    }
    mean(&points)
}

fn dense(points: Vec<(u64, Rational)>, width: u64, reference: u64) -> Rational {
    let mut best = None;
    let mut bounds = 0..1;
    let mut right = 0;
    let mut weight = integer(0);
    for (left, (start, left_weight)) in points.iter().enumerate() {
        while right < points.len() && points[right].0 - start <= width {
            weight += &points[right].1;
            right += 1;
        }
        let twice_center = u128::from(*start) + u128::from(points[right - 1].0);
        let key = (
            -weight.clone(),
            twice_center.abs_diff(u128::from(reference).saturating_mul(2)),
            twice_center,
            *start,
        );
        if best.as_ref().is_none_or(|old| key < *old) {
            best = Some(key);
            bounds = left..right;
        }
        weight -= left_weight;
    }
    median(&points[bounds])
}

/// 估计下一轮 Delay。`reference_delay`（整数帧）用于同权候选择近，缺省为基准值。
/// 精确有理数累计后以半帧向上舍入。配置无效返回 `None`。
/// 无可用样本则回退到固定基准，截尾平均少于五轮时回退到滚动平均。
pub fn estimate_delay(
    config: &DelayStrategyConfig,
    rounds: &[DelaySampleRound],
    reference_delay: Option<u64>,
) -> Option<DelayEstimate> {
    use DelayStrategy::{Dense, Ema, Fixed, Last, Median, Mode, Rolling, Trimmed};
    if !valid(config) {
        return None;
    }
    let strategy = config.strategy;
    let mut result = DelayEstimate {
        value: config.baseline_delay,
        strategy,
        effective_strategy: strategy,
        valid_round_count: 0,
        candidate_count: 0,
        used_fallback: false,
    };
    if strategy == Fixed {
        return Some(result);
    }
    // SPEC-09：Last 只需逆序查找一条唯一候选，避免复制和排序整段历史样本。
    if strategy == Last {
        for round in rounds.iter().rev() {
            if round.excluded || round.candidates.is_empty() {
                continue;
            }
            if let Some(value) = unique_candidate(&round.candidates) {
                result.valid_round_count = 1;
                result.candidate_count = 1;
                result.value = value;
                return Some(result);
            }
        }
        result.effective_strategy = Fixed;
        result.used_fallback = true;
        return Some(result);
    }
    // SPEC-09：只收集窗口尾部的有效轮次，避免无意义地遍历并分配早于窗口的样本。
    let allow_multi = config.multi_candidate_policy == MultiCandidatePolicy::Weighted;
    let mut used = Vec::with_capacity(config.window_size.min(rounds.len()));
    for round in rounds.iter().rev() {
        if round.excluded || round.candidates.is_empty() {
            continue;
        }
        let mut values = round.candidates.clone();
        values.sort_unstable();
        values.dedup();
        if values.len() > 1 && !allow_multi {
            continue;
        }
        used.push(values);
        if used.len() == config.window_size {
            break;
        }
    }
    if used.is_empty() {
        result.effective_strategy = Fixed;
        result.used_fallback = true;
        return Some(result);
    }
    used.reverse();
    result.valid_round_count = used.len();
    result.candidate_count = used.iter().map(Vec::len).sum();
    let points = weighted_points(&used);
    let reference = reference_delay.unwrap_or(config.baseline_delay);
    let raw = match strategy {
        Fixed => unreachable!(),
        Last => integer(used[0][0]),
        Mode => {
            let (&value, _) = points.iter().min_by(|(a, aw), (b, bw)| {
                bw.cmp(aw)
                    .then_with(|| (a.abs_diff(reference), a).cmp(&(b.abs_diff(reference), b)))
            })?;
            integer(value)
        }
        Median => median(&points.into_iter().collect::<Vec<_>>()),
        Rolling => mean(&points),
        Ema => {
            let alpha = decimal(config.ewma_alpha)?;
            let remain = integer(1) - &alpha;
            used.iter()
                .fold(integer(config.baseline_delay), |previous, sample| {
                    let avg = sample.iter().map(|&value| integer(value)).sum::<Rational>()
                        / BigInt::from(sample.len());
                    previous * &remain + &alpha * avg
                })
        }
        Trimmed if used.len() < 5 => {
            result.effective_strategy = Rolling;
            result.used_fallback = true;
            mean(&points)
        }
        Trimmed => trimmed(points),
        Dense => dense(
            points.into_iter().collect(),
            config.dense_interval_width,
            reference,
        ),
    };
    result.value = (raw + Rational::new(1.into(), 2.into()))
        .to_integer()
        .try_into()
        .ok()?;
    Some(result)
}
