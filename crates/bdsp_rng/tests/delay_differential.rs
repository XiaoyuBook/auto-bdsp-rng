use bdsp_rng::delay::*;
use num_bigint::BigInt;
use num_rational::BigRational as R;
use std::{hint::black_box, time::Instant};

#[path = "fixtures/legacy_delay.rs"]
mod original;

const STRATEGIES: [DelayStrategy; 8] = [
    DelayStrategy::Fixed,
    DelayStrategy::Last,
    DelayStrategy::Mode,
    DelayStrategy::Median,
    DelayStrategy::Rolling,
    DelayStrategy::Ema,
    DelayStrategy::Trimmed,
    DelayStrategy::Dense,
];

// SPEC-09：除整数帧外，样本页显示的分类必须和本次真正参与估算的轮次、候选数一致。
fn compare(config: &DelayStrategyConfig, samples: &[DelaySampleRound], reference: Option<u64>) {
    let observed = estimate_delay(config, samples, reference);
    let statuses = evaluate_delay_samples(config, samples);
    assert_eq!(
        observed,
        original::estimate_delay(config, samples, reference),
        "估算 {config:?}, {samples:?}, {reference:?}"
    );
    assert_eq!(
        statuses,
        original::evaluate_delay_samples(config, samples),
        "样本页 {config:?}, {samples:?}"
    );
    if let Some(result) = observed {
        let used: Vec<_> = samples
            .iter()
            .zip(statuses.unwrap())
            .filter(|(_, status)| *status == DelaySampleStatus::Used)
            .map(|(sample, _)| {
                sample
                    .candidates
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            })
            .collect();
        assert_eq!(result.valid_round_count, used.len());
        assert_eq!(result.candidate_count, used.iter().sum::<usize>());
    }
}

fn legacy_estimate(
    config: &DelayStrategyConfig,
    input: &[DelaySampleRound],
    reference: Option<u64>,
) -> Option<u64> {
    original::estimate_delay(config, input, reference).map(|result| result.value)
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
    for strategy in STRATEGIES {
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
                compare(&config, &rounds(), Some(100));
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
        for strategy in STRATEGIES {
            let config = DelayStrategyConfig {
                strategy,
                baseline_delay: 100,
                multi_candidate_policy: MultiCandidatePolicy::Weighted,
                window_size: (seed as usize % 8) + 1,
                ewma_alpha: if seed % 2 == 0 { 0.5 } else { 1e-7 },
                dense_interval_width: (seed % 4) + 1,
            };
            compare(&config, &samples, Some(seed));
        }
    }
}

fn sequence(values: &[&[u64]]) -> Vec<DelaySampleRound> {
    values
        .iter()
        .enumerate()
        .map(|(index, candidates)| DelaySampleRound {
            candidates: candidates.to_vec(),
            round_number: index as u64 + 1,
            ..Default::default()
        })
        .collect()
}

#[test]
fn boundary_matrix_matches_3ef82ce_for_estimate_and_all_sample_statuses() {
    // 8 种策略 × 2 种多候选规则 × 4 个窗口 × 3 个参考值 × 12 种历史 = 2,304 组。
    let max32 = u64::from(u32::MAX);
    let max = u64::MAX;
    let mut excluded = rounds();
    for sample in &mut excluded {
        sample.excluded = true;
    }
    let histories = [
        vec![],
        excluded,
        sequence(&[&[], &[]]),
        sequence(&[&[70, 70], &[75, 75]]),
        sequence(&[&[80, 90], &[90, 100, 110, 90]]),
        sequence(&[&[100], &[101]]),
        sequence(&[&[0], &[4], &[6], &[100]]),
        sequence(&[&[0], &[4], &[6], &[8], &[100]]),
        sequence(&[&[max32 - 1], &[max32], &[max32 + 1]]),
        sequence(&[&[max - 2], &[max]]),
        sequence(&[&[0, max], &[max - 1, max], &[0]]),
        rounds(),
    ];
    let mut cases = 0;
    for strategy in STRATEGIES {
        for multi_candidate_policy in [MultiCandidatePolicy::Ignore, MultiCandidatePolicy::Weighted]
        {
            for window_size in [1, 4, 5, usize::MAX] {
                for reference in [None, Some(0), Some(max)] {
                    let config = DelayStrategyConfig {
                        strategy,
                        multi_candidate_policy,
                        window_size,
                        ewma_alpha: if window_size == 4 { 0.125 } else { 0.5 },
                        dense_interval_width: if window_size == 5 { u64::MAX } else { 0 },
                        ..Default::default()
                    };
                    for input in &histories {
                        compare(&config, input, reference);
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, 2304);
}

#[test]
fn half_frame_rounding_trimmed_and_decimal_ema_have_fixed_answers() {
    // 固定答案独立于历史实现，用于检查参考和被测代码都做了正确的边界处理。
    let input = sequence(&[&[0], &[4], &[6], &[8], &[100]]);
    for (window_size, effective, value, fallback) in [
        (4, DelayStrategy::Rolling, 30, true), // (4+6+8+100)/4 = 29.5
        (5, DelayStrategy::Trimmed, 6, false),
    ] {
        let config = DelayStrategyConfig {
            strategy: DelayStrategy::Trimmed,
            window_size,
            ..Default::default()
        };
        compare(&config, &input, None);
        let result = estimate_delay(&config, &input, None).unwrap();
        assert_eq!(
            (
                result.effective_strategy,
                result.value,
                result.used_fallback
            ),
            (effective, value, fallback)
        );
    }
    for (ewma_alpha, value, expected) in [
        (0.125, 4, 1),
        (1e-7, 5_000_000, 1),
        (f64::MIN_POSITIVE, u64::MAX, 0),
        (f64::from_bits(1), u64::MAX, 0),
    ] {
        let config = DelayStrategyConfig {
            strategy: DelayStrategy::Ema,
            baseline_delay: 0,
            ewma_alpha,
            ..Default::default()
        };
        let input = sequence(&[&[value]]);
        compare(&config, &input, None);
        assert_eq!(
            estimate_delay(&config, &input, None).unwrap().value,
            expected
        );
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
            ewma_alpha: -1.0,
            ..Default::default()
        },
        DelayStrategyConfig {
            ewma_alpha: 1.0 + f64::EPSILON,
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
        for strategy in STRATEGIES {
            let config = DelayStrategyConfig { strategy, ..config };
            assert!(estimate_delay(&config, &samples, None).is_none());
            assert!(evaluate_delay_samples(&config, &samples).is_none());
            compare(&config, &samples, None);
        }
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
fn borrowed_history_reads_only_until_window_is_full() {
    // SPEC-09：Fixed 无样本依赖，Last 跳过排除、空轮和多候选，窗口只扣有效轮次。
    let input = [
        (false, &[1u32][..]),
        (false, &[68][..]),
        (false, &[70, 70][..]),
        (false, &[71, 72][..]),
        (false, &[][..]),
        (true, &[99][..]),
    ];
    for (strategy, weighted, expected_reads, expected_value) in [
        (DelayStrategy::Fixed, false, 0, 100),
        (DelayStrategy::Last, true, 4, 70),
        (DelayStrategy::Rolling, false, 5, 69),
        (DelayStrategy::Rolling, true, 4, 71),
    ] {
        let config = DelayStrategyConfig {
            strategy,
            window_size: 2,
            multi_candidate_policy: if weighted {
                MultiCandidatePolicy::Weighted
            } else {
                MultiCandidatePolicy::Ignore
            },
            ..Default::default()
        };
        let mut reads = 0;
        let result =
            estimate_borrowed(&config, input.into_iter().inspect(|_| reads += 1), None).unwrap();
        assert_eq!(
            (reads, result.value),
            (expected_reads, expected_value),
            "{config:?}"
        );
    }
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
        original::decimal(1e-7),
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
        let mut legacy_value = None;
        for _ in 0..repetitions {
            legacy_value = black_box(legacy_estimate(&config, black_box(&samples), Some(100)));
        }
        let legacy_elapsed = legacy_start.elapsed();
        let current_start = Instant::now();
        let mut current_value = None;
        for _ in 0..repetitions {
            current_value = black_box(
                estimate_delay(&config, black_box(&samples), Some(100))
                    .map(|estimate| estimate.value),
            );
        }
        let current_elapsed = current_start.elapsed();
        assert_eq!(current_value, legacy_value, "length={length}");
        eprintln!(
            "delay benchmark length={length} repetitions={repetitions} legacy={legacy_elapsed:?} current={current_elapsed:?}"
        );
    }
}

// 直接给出边界期望值，防止差分参照自身出错时产生虚假通过。
#[test]
fn oracle_last_empty() {
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Last,
        ..Default::default()
    };
    assert_eq!(legacy_estimate(&config, &[], None), Some(100));
    compare(&config, &[], None);
}

#[test]
fn oracle_rolling_excluded() {
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Rolling,
        ..Default::default()
    };
    let sample = DelaySampleRound {
        candidates: vec![72],
        excluded: true,
        ..Default::default()
    };
    compare(&config, std::slice::from_ref(&sample), None);
    assert_eq!(legacy_estimate(&config, &[sample], None), Some(100));
}

#[test]
fn oracle_dense_tie() {
    // 两个点的双倍中心都超过 u64，饱和计算会抹掉距参考帧的区别，错误地选择小值。
    let config = DelayStrategyConfig {
        strategy: DelayStrategy::Dense,
        dense_interval_width: 0,
        ..Default::default()
    };
    let input = [u64::MAX - 2, u64::MAX].map(|v| DelaySampleRound {
        candidates: vec![v],
        ..Default::default()
    });
    assert_eq!(
        legacy_estimate(&config, &input, Some(u64::MAX)),
        Some(u64::MAX)
    );
    compare(&config, &input, Some(u64::MAX));
}
