use bdsp_rng::delay::*;
use num_bigint::BigInt;
use num_rational::BigRational;
use std::collections::BTreeMap;

type R = BigRational;

// 3ef82ce 的独立数学对照，仅保留估算核心，避免生产代码维护第二套实现。
fn legacy_estimate(config: &DelayStrategyConfig, input: &[DelaySampleRound], reference: Option<u64>) -> Option<u64> {
    if config.window_size == 0 || !(config.ewma_alpha > 0.0 && config.ewma_alpha <= 1.0) { return None; }
    if config.strategy == DelayStrategy::Fixed { return Some(config.baseline_delay); }
    let allow_multi = config.strategy != DelayStrategy::Last && config.multi_candidate_policy == MultiCandidatePolicy::Weighted;
    let eligible: Vec<Vec<u64>> = input.iter().filter_map(|round| {
        if round.excluded || round.candidates.is_empty() { return None; }
        let mut c = round.candidates.clone(); c.sort_unstable(); c.dedup();
        (allow_multi || c.len() == 1).then_some(c)
    }).collect();
    let last = eligible.last()?;
    if config.strategy == DelayStrategy::Last { return Some(last[0]); }
    let rounds = &eligible[eligible.len().saturating_sub(config.window_size)..];
    let mut points = BTreeMap::<u64, R>::new();
    for round in rounds {
        let weight = R::new(1.into(), round.len().into());
        for &value in round { *points.entry(value).or_default() += &weight; }
    }
    let mut points: Vec<_> = points.into_iter().collect();
    let reference = reference.unwrap_or(config.baseline_delay);
    let raw = match config.strategy {
        DelayStrategy::Fixed | DelayStrategy::Last => unreachable!(),
        DelayStrategy::Mode => R::from_integer(points.iter().min_by(|(a, aw), (b, bw)| bw.cmp(aw).then_with(|| (a.abs_diff(reference), a).cmp(&(b.abs_diff(reference), b))))?.0.into()),
        DelayStrategy::Median => legacy_median(&points),
        DelayStrategy::Rolling => legacy_mean(&points),
        DelayStrategy::Ema => {
            let alpha = legacy_decimal(config.ewma_alpha)?;
            let keep = R::from_integer(1.into()) - &alpha;
            rounds.iter().fold(R::from_integer(config.baseline_delay.into()), |value, round| {
                let average = round.iter().map(|v| R::from_integer((*v).into())).sum::<R>() / BigInt::from(round.len());
                &keep * value + &alpha * average
            })
        }
        DelayStrategy::Trimmed => {
            if rounds.len() >= 5 { legacy_trim(points.iter_mut()); legacy_trim(points.iter_mut().rev()); }
            legacy_mean(&points)
        }
        DelayStrategy::Dense => {
            let mut best = None;
            let mut right = 0;
            let mut weight = R::from_integer(0.into());
            for (left, (start, start_weight)) in points.iter().enumerate() {
                while right < points.len() && points[right].0 - start <= config.dense_interval_width { weight += &points[right].1; right += 1; }
                let center = (*start).saturating_add(points[right - 1].0);
                let key = (-weight.clone(), center.abs_diff(reference.saturating_mul(2)), center, left, right);
                if best.as_ref().is_none_or(|old| key < *old) { best = Some(key); }
                weight -= start_weight;
            }
            let (_, _, _, left, right) = best?;
            legacy_median(&points[left..right])
        }
    };
    (raw + R::new(1.into(), 2.into())).to_integer().try_into().ok()
}

fn legacy_decimal(value: f64) -> Option<R> {
    let text = value.to_string();
    let (digits, exponent) = if let Some((digits, exponent)) = text.split_once('e').or_else(|| text.split_once('E')) {
        (digits, exponent.parse::<i32>().ok()?)
    } else {
        (text.as_str(), 0)
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let integer = R::from_integer(format!("{whole}{fraction}").parse::<BigInt>().ok()?);
    Some(integer * R::from_integer(10.into()).pow(exponent - fraction.len() as i32))
}
fn legacy_mean(points: &[(u64, R)]) -> R { let total: R = points.iter().map(|(_, w)| w).sum(); points.iter().map(|(v, w)| R::from_integer((*v).into()) * w).sum::<R>() / total }
fn legacy_median(points: &[(u64, R)]) -> R {
    let half: R = points.iter().map(|(_, w)| w).sum::<R>() / BigInt::from(2);
    let mut used = R::from_integer(0.into());
    for (i, (value, weight)) in points.iter().enumerate() { used += weight; if used > half { return R::from_integer((*value).into()); } if used == half { return (R::from_integer((*value).into()) + R::from_integer(points[i + 1].0.into())) / BigInt::from(2); } }
    unreachable!()
}
fn legacy_trim<'a>(points: impl IntoIterator<Item = &'a mut (u64, R)>) { let mut rest = R::from_integer(1.into()); for (_, weight) in points { let amount = weight.clone().min(rest.clone()); *weight -= &amount; rest -= amount; if rest == R::from_integer(0.into()) { break; } } }

fn rounds() -> Vec<DelaySampleRound> {
    vec![
        DelaySampleRound { candidates: vec![100], round_number: 1, ..Default::default() },
        DelaySampleRound { candidates: vec![], round_number: 2, ..Default::default() },
        DelaySampleRound { candidates: vec![101, 101, 103], round_number: 3, ..Default::default() },
        DelaySampleRound { candidates: vec![99], round_number: 4, excluded: true, ..Default::default() },
        DelaySampleRound { candidates: vec![102, 104], round_number: 5, ..Default::default() },
        DelaySampleRound { candidates: vec![98], round_number: 6, ..Default::default() },
        DelaySampleRound { candidates: vec![105], round_number: 7, ..Default::default() },
    ]
}

#[test]
fn all_eight_strategies_match_legacy_on_edge_cases() {
    for strategy in [DelayStrategy::Fixed, DelayStrategy::Last, DelayStrategy::Mode, DelayStrategy::Median, DelayStrategy::Rolling, DelayStrategy::Ema, DelayStrategy::Trimmed, DelayStrategy::Dense] {
        for policy in [MultiCandidatePolicy::Ignore, MultiCandidatePolicy::Weighted] {
            for window in 1..=7 {
                let config = DelayStrategyConfig { strategy, baseline_delay: 100, multi_candidate_policy: policy, window_size: window, ewma_alpha: 0.5, dense_interval_width: 2 };
                let expected = legacy_estimate(&config, &rounds(), Some(100));
                let actual = estimate_delay(&config, &rounds(), Some(100)).map(|x| x.value);
                assert_eq!(actual, expected, "{strategy:?} {policy:?} window={window}");
            }
        }
    }
}

#[test]
fn delay_estimate_property_holds_for_generated_round_sequences() {
    // 属性：任意有限样本序列和有效配置下，统一实现与旧版都产生相同整数 Delay。
    for seed in 0u64..256 {
        let mut samples = Vec::new();
        for index in 0..8u64 {
            let shape = (seed.wrapping_mul(17) + index * 13) % 7;
            let candidates = match shape { 0 => vec![], 1 => vec![0], 2 => vec![u64::MAX], 3 => vec![98, 102], 4 => vec![100, 100, 101], 5 => vec![seed, seed.wrapping_add(1)], _ => vec![99 + (seed % 5)], };
            samples.push(DelaySampleRound { candidates, round_number: index + 1, excluded: shape == 6, ..Default::default() });
        }
        for strategy in [DelayStrategy::Fixed, DelayStrategy::Last, DelayStrategy::Mode, DelayStrategy::Median, DelayStrategy::Rolling, DelayStrategy::Ema, DelayStrategy::Trimmed, DelayStrategy::Dense] {
            let config = DelayStrategyConfig { strategy, baseline_delay: 100, multi_candidate_policy: MultiCandidatePolicy::Weighted, window_size: (seed as usize % 8) + 1, ewma_alpha: if seed % 2 == 0 { 0.5 } else { 1e-7 }, dense_interval_width: (seed % 4) + 1 };
            assert_eq!(estimate_delay(&config, &samples, Some(seed)).map(|x| x.value), legacy_estimate(&config, &samples, Some(seed)), "seed={seed} {strategy:?}");
        }
    }
}

#[test]
fn invalid_parameters_are_rejected_and_fixed_does_not_scan_samples() {
    let samples = rounds();
    for config in [DelayStrategyConfig { window_size: 0, ..Default::default() }, DelayStrategyConfig { ewma_alpha: 0.0, ..Default::default() }, DelayStrategyConfig { ewma_alpha: f64::NAN, ..Default::default() }, DelayStrategyConfig { ewma_alpha: f64::INFINITY, ..Default::default() }] {
        assert!(estimate_delay(&config, &samples, None).is_none());
    }
    let config = DelayStrategyConfig { strategy: DelayStrategy::Fixed, baseline_delay: 123, ..Default::default() };
    let result = estimate_delay(&config, &[DelaySampleRound { candidates: vec![u64::MAX], ..Default::default() }], None).unwrap();
    assert_eq!(result.value, 123);
}
