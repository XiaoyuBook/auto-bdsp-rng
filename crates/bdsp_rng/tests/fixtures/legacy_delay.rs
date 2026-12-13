//! 由 `git archive 3ef82ce crates/bdsp_rng/src/delay.rs` 提取 `fn evaluate` 至文件末尾。
//! 仅导入公开数据类型并开放 decimal 给测试。函数体冻结，独立验证分类、数学与回退元数据。

use bdsp_rng::delay::{
    DelayEstimate, DelaySampleRound, DelaySampleStatus, DelayStrategy, DelayStrategyConfig,
    MultiCandidatePolicy,
};
use num_bigint::BigInt;
use num_rational::BigRational;
use std::collections::BTreeMap;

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

pub(super) fn decimal(value: f64) -> Option<Rational> {
    let s = value.to_string();
    if let Some((whole, fraction)) = s.split_once('.') {
        let numer = format!("{whole}{fraction}").parse::<BigInt>().ok()?;
        let denominator = BigInt::from(10).pow(fraction.len() as u32);
        Some(Rational::new(numer, denominator))
    } else {
        Some(Rational::from_integer(s.parse().ok()?))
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
            twice_center.abs_diff(2 * u128::from(reference)),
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
    let (used, _) = evaluate(config, rounds);
    if used.is_empty() {
        result.effective_strategy = Fixed;
        result.used_fallback = true;
        return Some(result);
    }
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
