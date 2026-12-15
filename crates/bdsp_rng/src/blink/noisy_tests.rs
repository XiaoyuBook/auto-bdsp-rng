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
