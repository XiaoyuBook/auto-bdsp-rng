//! SPEC-03/25：逐起点贪心参照。将布尔流匹配部分单独调用以穷举截断窗口。

use super::*;
use crate::SeedPair64;

fn reference_window(
    seed: SeedState32,
    observation: &BlinkObservation,
    start: u64,
    window_len: u64,
    min_adv: Option<u64>,
) -> Option<ReidentifyResult> {
    let gaps = observation_gaps(observation, 20)?;
    let pattern_len = usize::try_from(gaps.iter().sum::<u64>() + 1).ok()?;
    let possible_len = pattern_len * 4 / 3;
    let window = usize::try_from(window_len).ok()?;
    let starts = if min_adv.is_some() {
        window.checked_sub(pattern_len)? + 1
    } else {
        window.checked_sub(possible_len)?
    };
    let mut pattern = Vec::with_capacity(pattern_len);
    pattern.push(true);
    for &gap in gaps {
        pattern.extend(std::iter::repeat_n(false, gap as usize - 1));
        pattern.push(true);
    }
    let mut rng = Xorshift128::new(seed).advanced(start);
    let mut stream = Vec::new();
    stream.try_reserve_exact(window).ok()?;
    stream.extend((0..window).map(|_| is_blink(rng.next_u32())));
    let best = reference_match(&stream, &pattern, starts, start, min_adv)?;
    let advances = start.checked_add(best.1 as u64)?;
    Some(located(seed, advances, observation))
}

fn reference_match(
    stream: &[bool],
    pattern: &[bool],
    starts: usize,
    start: u64,
    min_adv: Option<u64>,
) -> Option<(usize, usize)> {
    let window = stream.len();
    let pattern_len = pattern.len();
    let possible_len = pattern_len * 4 / 3;
    let mut best: Option<(usize, usize)> = None;
    for i in 0..starts {
        let mut consumed = 0;
        let mut matched = 0;
        for &next in &stream[i..][..possible_len.min(window - i)] {
            consumed += 1;
            if next == pattern[matched] {
                matched += 1;
                if matched == pattern_len {
                    let skipped = consumed - pattern_len;
                    if start.checked_add((i + consumed) as u64)? >= min_adv.unwrap_or(start)
                        && best.is_none_or(|(old, _)| skipped < old)
                    {
                        best = Some((skipped, i + consumed));
                    }
                    break;
                }
            }
            if best.is_some_and(|(old, _)| consumed - matched >= old) {
                break;
            }
        }
        if best.is_some_and(|(skipped, _)| skipped == 0) {
            break;
        }
    }
    best
}

#[test]
fn spec03_noisy_exhausts_short_streams_and_start_limits() {
    let bits = |mask: usize, len| (0..len).map(|i| mask & (1 << i) != 0).collect::<Vec<_>>();
    for len in 1..=8 {
        for mask in 0..1 << len {
            let stream = bits(mask, len);
            for width in 1..=len.min(5) {
                for pattern in (1..1 << width).step_by(2) {
                    let pattern = bits(pattern, width);
                    // SPEC-03：包括只剩未闭眼起点、最大跨度受限、同分、多解与末位越界。
                    for starts in 0..=len - width + 1 {
                        for (start, lower) in [
                            (0, None),
                            (0, Some((len / 2) as u64)),
                            (0, Some(len as u64)),
                            (u64::MAX - len as u64 + 1, None),
                        ] {
                            assert_eq!(
                                noisy_match(&stream, &pattern, starts, start, lower),
                                reference_match(&stream, &pattern, starts, start, lower),
                                "{stream:?} {pattern:?} {starts} {start} {lower:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn golden() -> (SeedState32, BlinkObservation) {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../test_corpus/rng/blink_reidentify.json"
    ))
    .unwrap();
    let case = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "one_pokemon_noise_20")
        .unwrap();
    let seed = SeedState32(std::array::from_fn(|i| {
        u32::from_str_radix(case["seed"][i].as_str().unwrap(), 16).unwrap()
    }));
    (
        seed,
        serde_json::from_value(case["observation"].clone()).unwrap(),
    )
}

#[test]
fn spec03_noisy_windows_match_every_state_bit() {
    let (seed, mut obs) = golden();
    let mut random = Xorshift128::new(seed);
    for case in 0..128 {
        obs.offset_time = if case % 2 == 0 { -0.0 } else { 123.456 };
        let seed = Xorshift128::new(seed)
            .advanced(u64::from(random.next_u32() % 1000))
            .state();
        let start = u64::from(random.next_u32() % 128);
        for (start, len, min) in [
            (start, 1500, None),
            (start, 1500, Some(start + 800)),
            (start, 1500, Some(start + 1501)),
            (u64::MAX - 90, 1500, None),
            (start, 0, Some(0)),
            (start, u64::MAX, None),
        ] {
            let expected = reference_window(seed, &obs, start, len, min);
            let actual = reidentify_noisy_window(seed, &obs, start, len, min);
            assert_eq!(
                actual, expected,
                "case={case} {seed:?} {start} {len} {min:?}"
            );
            assert_eq!(
                actual.map(|r| r.measured_at_sec.to_bits()),
                expected.map(|r| r.measured_at_sec.to_bits())
            );
        }
    }
    // SPEC-03：提示窗空解时回退，绝对上限包含最后一眨调用后的帧。
    let mode = ReidentifyMode::OnePokemonNpc;
    let mut rng = Xorshift128::new(seed);
    rng.rewind(40_000);
    let expected = reference_window(rng.state(), &obs, 0, 41_314, Some(0));
    assert_eq!(expected.unwrap().advances, 41_314);
    assert_eq!(
        reidentify_with_limit(rng.state(), &obs, Some(0), mode, 0, 41_314),
        expected
    );
    for gap in [0, REGULAR_LAST_ADVANCE, u64::MAX] {
        obs.intervals[1] = gap;
        assert_eq!(
            reidentify_noisy(seed, &obs, 0, 1500),
            reference_window(seed, &obs, 0, 1500, None)
        );
    }
}

#[test]
fn spec03_and_25_parallel_noisy_match_matches_serial_property() {
    // 固定种子生成 256 组随机与边界构造用例，覆盖小于块大小、块大小整数倍、多块、
    // 跨块平局、跨块零跳过与 min_adv / 溢出边界。
    let mut rng = Xorshift128::new(SeedState32([
        0x1234_5678,
        0x9abc_def0,
        0x2468_ace0,
        0x1357_9bdf,
    ]));
    let chunk = NOISY_MATCH_CHUNK;
    let start_counts = [
        0usize,
        1,
        chunk - 1,
        chunk,
        chunk + 1,
        chunk * 2,
        chunk * 2 + 137,
        chunk * 3,
        chunk * 3 + 521,
    ];

    for case in 0..256usize {
        let pattern_len = 6 + (rng.next_u32() as usize % 19);
        let mut pattern = vec![false; pattern_len];
        pattern[0] = true;
        pattern[pattern_len - 1] = true;
        for slot in &mut pattern[1..pattern_len - 1] {
            *slot = rng.next_u32() % 5 == 0;
        }
        let possible_len = pattern_len * 4 / 3;
        let starts = start_counts[case % start_counts.len()];
        let extra = possible_len + (rng.next_u32() as usize % 32);
        let window = starts.saturating_add(extra).max(pattern_len);

        let mut stream = Vec::with_capacity(window);
        // 低密度眨眼，避免随机流里到处都是零跳过，从而有效覆盖跨块平局与非零最优。
        for _ in 0..window {
            stream.push(rng.next_u32() % 16 == 0);
        }

        // 在多块场景下定向注入跨块平局（非零跳过）或跨块零跳过，检验归约字典序 (skipped, i)。
        if starts > chunk + possible_len {
            let mode = case % 4;
            if mode == 0 || mode == 1 {
                // 在第 0 块与第 1 块注入完全相同的匹配（mode 0 零跳过，mode 1 插入 1 个噪声帧）。
                let noise = mode;
                let pos0 = 17 + (rng.next_u32() as usize % (chunk / 2));
                let pos1 =
                    chunk + 23 + (rng.next_u32() as usize % (starts - chunk - possible_len).max(1));
                for pos in [pos0, pos1] {
                    if pos + pattern_len + noise <= window {
                        stream[pos] = pattern[0];
                        for n in 0..noise {
                            stream[pos + 1 + n] = !pattern[1];
                        }
                        stream[pos + 1 + noise..pos + pattern_len + noise]
                            .copy_from_slice(&pattern[1..]);
                    }
                }
            } else if mode == 2 && starts > chunk * 2 + possible_len {
                // 仅在靠后块注入零跳过，检验原子早停不误伤更早块。
                let pos2 = chunk * 2 + 11;
                if pos2 + pattern_len <= window {
                    stream[pos2..pos2 + pattern_len].copy_from_slice(&pattern);
                }
            }
        }

        let start = match case % 8 {
            7 => u64::MAX - window as u64 + 1,
            _ => u64::from(rng.next_u32() % 10_000),
        };
        let min_adv = match case % 5 {
            0 => None,
            1 => Some(start),
            2 => Some(start.saturating_add((chunk / 2) as u64)),
            3 => Some(start.saturating_add((starts / 2) as u64)),
            _ => Some(start.saturating_add(window as u64)),
        };

        let expected = reference_match(&stream, &pattern, starts, start, min_adv);
        let actual = noisy_match(&stream, &pattern, starts, start, min_adv);
        assert_eq!(
            actual, expected,
            "case={case} starts={starts} window={window} pattern_len={pattern_len} start={start} min_adv={min_adv:?}"
        );
    }

    // 端到端检验 20 眨观测在多块窗口、不同提示与 min_adv 下与串行参照逐字段一致。
    let (golden_seed, golden_obs) = golden();
    for (case, &(window_len, shift, hint_offset, min_offset)) in [
        (chunk as u64 - 17, 120u64, Some(500u64), Some(0u64)),
        (chunk as u64, 5_000, None, Some(100)),
        (chunk as u64 * 2, 12_000, Some(12_000), Some(0)),
        (chunk as u64 * 3 + 333, 20_000, Some(1_000), Some(5_000)),
        (chunk as u64 * 3 + 777, 0, Some(22_000), None),
    ]
    .iter()
    .enumerate()
    {
        let mut s = Xorshift128::new(golden_seed);
        s.rewind(shift);
        let seed = s.state();
        let start = u64::from((case as u32) * 37);
        let min_adv = min_offset.map(|off| start + off);
        let expected = reference_window(seed, &golden_obs, start, window_len, min_adv);
        let actual = reidentify_noisy_window(seed, &golden_obs, start, window_len, min_adv);
        assert_eq!(actual, expected, "e2e case={case}");
        assert_eq!(
            actual.map(|r| r.measured_at_sec.to_bits()),
            expected.map(|r| r.measured_at_sec.to_bits())
        );

        let max_adv = start + window_len;
        let actual_limit = reidentify_with_limit(
            seed,
            &golden_obs,
            hint_offset.map(|h| start + h),
            ReidentifyMode::OnePokemonNpc,
            start,
            max_adv,
        );
        let gaps = observation_gaps(&golden_obs, 20).unwrap();
        let span = (gaps.iter().sum::<u64>() + 1) * 4 / 3;
        let full_start = start.saturating_sub(span);
        let expected_full = reference_window(
            seed,
            &golden_obs,
            full_start,
            max_adv - full_start,
            Some(start),
        );
        if let Some(hint) = hint_offset.map(|h| start + h) {
            let h_start = hint.saturating_sub(10_000).max(start);
            let h_end = hint.saturating_add(20_000).min(max_adv + 1);
            let w_start = h_start.saturating_sub(span);
            let expected_hint = if h_start < h_end && (h_start..h_end) != (start..max_adv + 1) {
                reference_window(
                    seed,
                    &golden_obs,
                    w_start,
                    h_end - 1 - w_start,
                    Some(h_start),
                )
            } else {
                None
            };
            assert_eq!(
                actual_limit,
                expected_hint.or(expected_full),
                "reidentify_with_limit case={case}"
            );
        } else {
            assert_eq!(
                actual_limit, expected_full,
                "reidentify_with_limit case={case}"
            );
        }
    }
}

#[test]
#[ignore = "Release 噪声校正配对基准"]
fn bench_noisy_windows() {
    let (seed, obs) = golden();
    let mut late = Xorshift128::new(seed);
    late.rewind(900_000);
    let miss = SeedPair64(0x1111111122222222, 0x3333333344444444);
    for (name, seed) in [
        ("early", seed),
        ("late", late.state()),
        ("miss", miss.into()),
    ] {
        crate::bench_pair(
            &format!("noisy 20 {name}"),
            || reference_window(seed, &obs, 0, REGULAR_LAST_ADVANCE, Some(0)),
            || reidentify_noisy_window(seed, &obs, 0, REGULAR_LAST_ADVANCE, Some(0)),
        );
    }
}
