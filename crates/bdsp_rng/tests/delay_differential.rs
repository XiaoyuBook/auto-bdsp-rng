use bdsp_rng::delay::*;
use num_bigint::BigInt;
use num_rational::BigRational;
use std::collections::BTreeMap;
use std::time::Instant;

type R = BigRational;

// 3ef82ce 的独立数学对照，仅保留估算核心，避免生产代码维护第二套实现。
/// 从 `3ef82ce` 提取的独立估算算法。
///
/// 这段代码只存在于差分测试中，故意保留旧实现的控制流和数值宽度。
/// 生产实现发生变化时，测试仍能指出真实差异，不能复用生产函数或其内部辅助函数。
fn legacy_estimate(
    config: &DelayStrategyConfig,
    input: &[DelaySampleRound],
    reference: Option<u64>,
) -> Option<u64> {
    if config.window_size == 0 || !(config.ewma_alpha > 0.0 && config.ewma_alpha <= 1.0) {
        return None;
    }
    if config.strategy == DelayStrategy::Fixed {
        return Some(config.baseline_delay);
    }
    let allow_multi = config.strategy != DelayStrategy::Last
        && config.multi_candidate_policy == MultiCandidatePolicy::Weighted;
    let eligible: Vec<Vec<u64>> = input
        .iter()
        .filter_map(|round| {
            if round.excluded || round.candidates.is_empty() {
                return None;
            }
            let mut c = round.candidates.clone();
            c.sort_unstable();
            c.dedup();
            (allow_multi || c.len() == 1).then_some(c)
        })
        .collect();
    // 3ef82ce 在估算入口先处理空样本回退，再读取最近一轮。
    // 这里不能用 `eligible.last()?`，否则会把合法的基准回退错误地变成 None。
    if eligible.is_empty() {
        return Some(config.baseline_delay);
    }
    let last = eligible.last().expect("已确认存在有效轮次");
    if config.strategy == DelayStrategy::Last {
        return Some(last[0]);
    }
    let rounds = &eligible[eligible.len().saturating_sub(config.window_size)..];
    let mut points = BTreeMap::<u64, R>::new();
    for round in rounds {
        let weight = R::new(1.into(), round.len().into());
        for &value in round {
            *points.entry(value).or_default() += &weight;
        }
    }
    let mut points: Vec<_> = points.into_iter().collect();
    let reference = reference.unwrap_or(config.baseline_delay);
    let raw = match config.strategy {
        DelayStrategy::Fixed | DelayStrategy::Last => unreachable!(),
        DelayStrategy::Mode => R::from_integer(
            points
                .iter()
                .min_by(|(a, aw), (b, bw)| {
                    bw.cmp(aw)
                        .then_with(|| (a.abs_diff(reference), a).cmp(&(b.abs_diff(reference), b)))
                })?
                .0
                .into(),
        ),
        DelayStrategy::Median => legacy_median(&points),
        DelayStrategy::Rolling => legacy_mean(&points),
        DelayStrategy::Ema => {
            let alpha = legacy_decimal(config.ewma_alpha)?;
            let keep = R::from_integer(1.into()) - &alpha;
            rounds.iter().fold(
                R::from_integer(config.baseline_delay.into()),
                |value, round| {
                    let average = round
                        .iter()
                        .map(|v| R::from_integer((*v).into()))
                        .sum::<R>()
                        / BigInt::from(round.len());
                    &keep * value + &alpha * average
                },
            )
        }
        DelayStrategy::Trimmed => {
            if rounds.len() >= 5 {
                legacy_trim(points.iter_mut());
                legacy_trim(points.iter_mut().rev());
            }
            legacy_mean(&points)
        }
        DelayStrategy::Dense => {
            let mut best = None;
            let mut right = 0;
            let mut weight = R::from_integer(0.into());
            for (left, (start, start_weight)) in points.iter().enumerate() {
                while right < points.len() && points[right].0 - start <= config.dense_interval_width
                {
                    weight += &points[right].1;
                    right += 1;
                }
                // 3ef82ce 以 u128 计算区间中心和参考值的两倍，u64 极值不能窄化或饱和。
                let center = u128::from(*start) + u128::from(points[right - 1].0);
                let key = (
                    -weight.clone(),
                    center.abs_diff(2 * u128::from(reference)),
                    center,
                    left,
                    right,
                );
                if best.as_ref().is_none_or(|old| key < *old) {
                    best = Some(key);
                }
                weight -= start_weight;
            }
            let (_, _, _, left, right) = best?;
            legacy_median(&points[left..right])
        }
    };
    (raw + R::new(1.into(), 2.into()))
        .to_integer()
        .try_into()
        .ok()
}

fn legacy_decimal(value: f64) -> Option<R> {
    // 3ef82ce 的旧算法只接受普通十进制文本。极小系数在旧版会返回 None，
    // 这是历史行为，单独的回归用例验证当前实现对科学计数法的扩展。
    let text = value.to_string();
    if let Some((whole, fraction)) = text.split_once('.') {
        let numer = format!("{whole}{fraction}").parse::<BigInt>().ok()?;
        Some(R::new(numer, BigInt::from(10).pow(fraction.len() as u32)))
    } else {
        Some(R::from_integer(text.parse().ok()?))
    }
}
fn legacy_mean(points: &[(u64, R)]) -> R {
    let total: R = points.iter().map(|(_, w)| w).sum();
    points
        .iter()
        .map(|(v, w)| R::from_integer((*v).into()) * w)
        .sum::<R>()
        / total
}
fn legacy_median(points: &[(u64, R)]) -> R {
    let half: R = points.iter().map(|(_, w)| w).sum::<R>() / BigInt::from(2);
    let mut used = R::from_integer(0.into());
    for (i, (value, weight)) in points.iter().enumerate() {
        used += weight;
        if used > half {
            return R::from_integer((*value).into());
        }
        if used == half {
            return (R::from_integer((*value).into()) + R::from_integer(points[i + 1].0.into()))
                / BigInt::from(2);
        }
    }
    unreachable!()
}
fn legacy_trim<'a>(points: impl IntoIterator<Item = &'a mut (u64, R)>) {
    let mut rest = R::from_integer(1.into());
    for (_, weight) in points {
        let amount = weight.clone().min(rest.clone());
        *weight -= &amount;
        rest -= amount;
        if rest == R::from_integer(0.into()) {
            break;
        }
    }
}

fn rounds() -> Vec<DelaySampleRound> {
    vec![
        DelaySampleRound {
            candidates: vec![100],
            round_number: 1,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![],
            round_number: 2,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![101, 101, 103],
            round_number: 3,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![99],
            round_number: 4,
            excluded: true,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![102, 104],
            round_number: 5,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![98],
            round_number: 6,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![105],
            round_number: 7,
            ..Default::default()
        },
    ]
}

#[test]
fn all_eight_strategies_match_legacy_on_edge_cases() {
    for strategy in [
        DelayStrategy::Fixed,
        DelayStrategy::Last,
        DelayStrategy::Mode,
        DelayStrategy::Median,
        DelayStrategy::Rolling,
        DelayStrategy::Ema,
        DelayStrategy::Trimmed,
        DelayStrategy::Dense,
    ] {
        for policy in [MultiCandidatePolicy::Ignore, MultiCandidatePolicy::Weighted] {
            for window in 1..=7 {
                let config = DelayStrategyConfig {
                    strategy,
                    baseline_delay: 100,
                    multi_candidate_policy: policy,
                    window_size: window,
                    ewma_alpha: 0.5,
                    dense_interval_width: 2,
                };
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
            let candidates = match shape {
                0 => vec![],
                1 => vec![0],
                2 => vec![u64::MAX],
                3 => vec![98, 102],
                4 => vec![100, 100, 101],
                5 => vec![seed, seed.wrapping_add(1)],
                _ => vec![99 + (seed % 5)],
            };
            samples.push(DelaySampleRound {
                candidates,
                round_number: index + 1,
                excluded: shape == 6,
                ..Default::default()
            });
        }
        for strategy in [
            DelayStrategy::Fixed,
            DelayStrategy::Last,
            DelayStrategy::Mode,
            DelayStrategy::Median,
            DelayStrategy::Rolling,
            DelayStrategy::Ema,
            DelayStrategy::Trimmed,
            DelayStrategy::Dense,
        ] {
            let config = DelayStrategyConfig {
                strategy,
                baseline_delay: 100,
                multi_candidate_policy: MultiCandidatePolicy::Weighted,
                window_size: (seed as usize % 8) + 1,
                ewma_alpha: if seed % 2 == 0 { 0.5 } else { 1e-7 },
                dense_interval_width: (seed % 4) + 1,
            };
            assert_eq!(
                estimate_delay(&config, &samples, Some(seed)).map(|x| x.value),
                legacy_estimate(&config, &samples, Some(seed)),
                "seed={seed} {strategy:?}"
            );
        }
    }
}

#[test]
fn invalid_parameters_are_rejected_and_fixed_does_not_scan_samples() {
    let samples = rounds();
    for config in [
        DelayStrategyConfig {
            window_size: 0,
            ..Default::default()
        },
        DelayStrategyConfig {
            ewma_alpha: 0.0,
            ..Default::default()
        },
        DelayStrategyConfig {
            ewma_alpha: f64::NAN,
            ..Default::default()
        },
        DelayStrategyConfig {
            ewma_alpha: f64::INFINITY,
            ..Default::default()
        },
    ] {
        assert!(estimate_delay(&config, &samples, None).is_none());
    }
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Fixed,
        baseline_delay: 123,
        ..Default::default()
    };
    let result = estimate_delay(
        &config,
        &[DelaySampleRound {
            candidates: vec![u64::MAX],
            ..Default::default()
        }],
        None,
    )
    .unwrap();
    assert_eq!(result.value, 123);
}

#[test]
fn legacy_fallback_and_dense_u64_extremes_are_replayed_exactly() {
    // 属性：任何策略在样本全部为空、排除或多候选被 Ignore 时，都回退到基准值，
    // 且结果带有有效的 fallback 标记。这个最小反例曾被 `eligible.last()?` 错误吞掉。
    let empty = vec![
        DelaySampleRound {
            candidates: vec![],
            round_number: 1,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![1, 2],
            round_number: 2,
            ..Default::default()
        },
    ];
    for strategy in [
        DelayStrategy::Last,
        DelayStrategy::Mode,
        DelayStrategy::Median,
        DelayStrategy::Rolling,
        DelayStrategy::Ema,
        DelayStrategy::Trimmed,
        DelayStrategy::Dense,
    ] {
        let config = DelayStrategyConfig {
            strategy,
            baseline_delay: 100,
            multi_candidate_policy: MultiCandidatePolicy::Ignore,
            ..Default::default()
        };
        assert_eq!(legacy_estimate(&config, &empty, None), Some(100));
        let actual = estimate_delay(&config, &empty, None).expect("无样本必须回退到基准值");
        assert_eq!(actual.value, 100);
        assert_eq!(actual.effective_strategy, DelayStrategy::Fixed);
        assert!(actual.used_fallback);
    }

    // Dense 的区间中心使用 u128 精确相加。两端均接近 u64::MAX 时，
    // u64 饱和加法会改变同权候选的择近关系，甚至在旧参考实现中触发溢出。
    let extreme = vec![
        DelaySampleRound {
            candidates: vec![u64::MAX - 3],
            round_number: 1,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![u64::MAX - 1, u64::MAX],
            round_number: 2,
            ..Default::default()
        },
    ];
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Dense,
        baseline_delay: u64::MAX - 2,
        multi_candidate_policy: MultiCandidatePolicy::Weighted,
        window_size: 2,
        dense_interval_width: 4,
        ..Default::default()
    };
    let expected = legacy_estimate(&config, &extreme, Some(u64::MAX - 2));
    let actual = estimate_delay(&config, &extreme, Some(u64::MAX - 2)).map(|x| x.value);
    assert_eq!(actual, expected);
}

#[test]
fn scientific_ema_coefficients_are_exact_and_do_not_copy_observation_text() {
    // SPEC-09：极小 EMA 系数以十进制有理数参与计算，不能因浮点格式化
    // 表示而丢失精度。这里保留长时间戳文本，确认数学入口不会复制无关字段。
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Ema,
        baseline_delay: 100,
        window_size: 2,
        ewma_alpha: 1e-7,
        ..Default::default()
    };
    let rounds = vec![
        DelaySampleRound {
            candidates: vec![101],
            round_number: 1,
            observed_at: Some("large timestamp text".into()),
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![103],
            round_number: 2,
            observed_at: Some("another timestamp text".into()),
            ..Default::default()
        },
    ];
    let result = estimate_delay(&config, &rounds, None).expect("科学计数法 EMA 应可计算");
    assert_eq!(result.value, 100, "小系数下半帧取整仍应保持基准整数");
    assert_eq!(result.valid_round_count, 2);
    assert_eq!(result.candidate_count, 2);
    assert!(!result.used_fallback);

    assert_eq!(
        legacy_decimal(1e-7),
        Some(R::new(BigInt::from(1), BigInt::from(10).pow(7)))
    );
}

#[test]
fn sample_statuses_and_estimate_metadata_cover_window_and_exclusion_boundaries() {
    let rounds = vec![
        DelaySampleRound {
            candidates: vec![10],
            round_number: 1,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![20, 20, 21],
            round_number: 2,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![30],
            round_number: 3,
            excluded: true,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![],
            round_number: 4,
            ..Default::default()
        },
        DelaySampleRound {
            candidates: vec![40],
            round_number: 5,
            ..Default::default()
        },
    ];
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Rolling,
        multi_candidate_policy: MultiCandidatePolicy::Ignore,
        window_size: 1,
        ..Default::default()
    };
    let statuses = evaluate_delay_samples(&config, &rounds).expect("参数合法");
    assert_eq!(
        statuses,
        vec![
            DelaySampleStatus::OutsideWindow,
            DelaySampleStatus::Ambiguous,
            DelaySampleStatus::Excluded,
            DelaySampleStatus::Empty,
            DelaySampleStatus::Used,
        ]
    );
    let result = estimate_delay(&config, &rounds, None).expect("窗口内存在有效轮次");
    assert_eq!(result.value, 40);
    assert_eq!(result.effective_strategy, DelayStrategy::Rolling);
    assert_eq!(result.valid_round_count, 1);
    assert_eq!(result.candidate_count, 1);
    assert!(!result.used_fallback);
}

#[test]
#[ignore = "Release 性能对照，显式运行 delay_differential --release --ignored"]
fn release_benchmark_legacy_vs_windowed_estimator() {
    // 只测实际数学入口，输入同时包含无关的 observed_at 文本，确认估算不会复制它。
    // 旧算法会先复制和排序全部历史，当前实现只收集窗口尾部的有效轮次。
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Rolling,
        multi_candidate_policy: MultiCandidatePolicy::Ignore,
        window_size: 32,
        ..Default::default()
    };
    for length in [10usize, 1_000, 100_000] {
        let samples: Vec<_> = (0..length)
            .map(|index| DelaySampleRound {
                candidates: vec![90 + (index as u64 % 31)],
                round_number: index as u64,
                observed_at: Some(format!("2026-12-13T00:{index:06}Z")),
                ..Default::default()
            })
            .collect();
        let repetitions = if length == 100_000 { 3 } else { 30 };
        let legacy_start = Instant::now();
        let legacy_value = (0..repetitions)
            .map(|_| legacy_estimate(&config, &samples, Some(100)))
            .last();
        let legacy_elapsed = legacy_start.elapsed();
        let current_start = Instant::now();
        let current_value = (0..repetitions)
            .map(|_| estimate_delay(&config, &samples, Some(100)).map(|estimate| estimate.value))
            .last();
        let current_elapsed = current_start.elapsed();
        assert_eq!(current_value, legacy_value, "length={length}");
        eprintln!(
            "delay benchmark length={length} repetitions={repetitions} legacy={legacy_elapsed:?} current={current_elapsed:?}"
        );
    }
}
