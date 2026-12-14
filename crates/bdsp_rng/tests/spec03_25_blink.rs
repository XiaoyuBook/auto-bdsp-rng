use bdsp_rng::{
    blink::{AdvAnchor, AdvanceMode, BlinkObservation, ReidentifyMode, project_adv, reidentify},
    prng::{SeedState32, Xorshift128},
};

const SEED: SeedState32 = SeedState32([0x12345678, 0x9abcdef0, 0x11111111, 0x22222223]);

// 从指定推进帧开始收集无噪声观测，保留末次调用后的预期绝对 Adv。
fn observation_at(start: u64, count: usize) -> (BlinkObservation, u64) {
    let mut rng = Xorshift128::new(SEED).advanced(start);
    let mut obs = BlinkObservation {
        blinks: Vec::new(),
        intervals: Vec::new(),
        offset_time: 456.5,
    };
    let mut previous = start;
    for frame in start.. {
        let kind = (rng.next_u32() & 15) as u8;
        if kind <= 1 {
            obs.blinks.push(kind);
            obs.intervals.push(frame - previous);
            previous = frame;
            if obs.blinks.len() == count {
                return (obs, frame + 1);
            }
        }
    }
    unreachable!()
}

#[test]
fn regular_seven_blinks_with_one_fixed_npc_match_the_archived_state() {
    // SPEC-03/25：原版固定 NPC=1 时，低四位为 0 或 1 的主角调用位置为 10、18、26、30、36、44、52。
    // 观测间隔按两次调用一拍计，末眨取调用前状态。固定输入和期望均独立于生产 Xorshift 与投影函数。
    let seed = SeedState32([0xe7f46499, 0x9a68b157, 0x862f9759, 0xb46507fe]);
    let observation = BlinkObservation {
        blinks: vec![1, 1, 0, 1, 1, 1, 0],
        intervals: vec![0, 4, 4, 2, 3, 4, 4],
        offset_time: 123.75,
    };
    let detect = |bounds| bdsp_rng::blink::reidentify_regular(seed, &observation, 1, bounds);
    for bounds in [0..100, 52..53] {
        let hit = detect(bounds).unwrap();
        assert_eq!(hit.advances, 52);
        assert_eq!(
            hit.state,
            SeedState32([0x64c1042a, 0x9b4cdb20, 0xbdf999b7, 0xb0a162da])
        );
        assert_eq!(hit.measured_at_sec, 123.75);
    }
    assert!(detect(0..52).is_none());
}

#[test]
fn noisy_hint_miss_reuses_observation_in_full_search() {
    // SPEC-03: 过场消耗不在提示窗口时，同一份记录必须能在全域内定位。
    for start in [130_000, 151_000, 230_000, 283_101] {
        let (obs, expected) = observation_at(start, 20);
        let mode = ReidentifyMode::OnePokemonNpc;
        assert!(bdsp_rng::blink::reidentify_noisy(SEED, &obs, 0, 20_000).is_none());
        let found = reidentify(SEED, &obs, Some(0), mode);
        assert_eq!(found.map(|hit| hit.advances), Some(expected));
    }
}

#[test]
fn linear_ticks_use_tracking_period_at_every_npc_stride() {
    // SPEC-25: 首拍 1.017 秒尚未推进，之后也不能积累量化周期的误差。
    for npc in [0, 1, 5, 255] {
        let anchor = AdvAnchor {
            state: SEED,
            advances: 7,
            measured_at_sec: 13.0,
            mode: AdvanceMode::Player { npc },
        };
        let stride = 1 + u64::from(npc);
        for tick in [1, 2, 1_000] {
            let at = anchor.measured_at_sec + tick as f64 * 1.018;
            assert_eq!(
                project_adv(&anchor, at - 0.001),
                Some(7 + (tick - 1) * stride)
            );
            assert_eq!(project_adv(&anchor, at), Some(7 + tick * stride));
        }
    }
}

#[test]
fn bounded_reidentification_accepts_last_frame_at_and_above_default_limit() {
    use bdsp_rng::blink::reidentify_with_limit;

    for start in [130_000, 999_999, 1_001_000] {
        for (mode, count) in [
            (ReidentifyMode::Regular { npc: 0 }, 7),
            (ReidentifyMode::OnePokemonNpc, 20),
        ] {
            let (obs, after) = observation_at(start, count);
            let expected = after - u64::from(matches!(mode, ReidentifyMode::Regular { .. }));
            let hint = Some(20_000);
            assert_eq!(
                reidentify_with_limit(SEED, &obs, hint, mode, expected, expected)
                    .map(|hit| hit.advances),
                Some(expected)
            );
            assert!(
                reidentify_with_limit(SEED, &obs, hint, mode, expected + 1, expected).is_none()
            );
        }
    }
}

#[test]
fn timeline_agrees_with_archived_counter_at_compensation_and_wild_blinks() {
    use bdsp_rng::blink::{TimelineConfig, time_to_adv_sec};

    // SPEC-03: 向量取自归档 ProjectXsTimelineAdvanceCounter，覆盖白屏、同拍 NPC 和两次补偿。
    for ((npc, pokemon_npc, white_delay_sec, advance_delay, advance_delay_2), expected) in [
        (
            (0, 1, 2.25, 7, 19),
            &[
                (102.25, 19),
                (103.267, 20),
                (112.42, 29),
                (113.437, 49),
                (114.454, 51),
                (117.505, 54),
            ][..],
        ),
        (
            (2, 2, 0.375, 4, 9),
            &[
                (100.375, 16),
                (101.392, 19),
                (104.443, 37),
                (107.914871279582, 48),
                (108.511, 51),
                (113.596, 67),
            ][..],
        ),
        (
            (4, 0, 1.0, 0, 40),
            &[(102.017, 17), (104.051, 67), (109.136, 92), (117.272, 132)][..],
        ),
    ] {
        let anchor = AdvAnchor {
            state: SEED,
            advances: 12,
            measured_at_sec: 100.0,
            mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                npc,
                pokemon_npc,
                white_delay_sec,
                advance_delay,
                advance_delay_2,
            }),
        };
        assert_eq!(project_adv(&anchor, 100.0), Some(12));
        for &(at, adv) in expected {
            assert_eq!(project_adv(&anchor, at), Some(adv));
            assert!((time_to_adv_sec(&anchor, adv).unwrap() - at).abs() < 1e-9);
        }
        // 达到每个绝对帧的时间单调，批量推进跨过的帧共享一拍。
        let mut previous = anchor.measured_at_sec;
        for target in 13..200 {
            let at = time_to_adv_sec(&anchor, target).unwrap();
            assert!(at >= previous);
            assert!(project_adv(&anchor, at).unwrap() >= target);
            assert!(project_adv(&anchor, at - 1e-6).unwrap() < target);
            previous = at;
        }
    }
}

#[test]
fn timeline_cursor_matches_individual_due_times_and_repeated_queries() {
    use bdsp_rng::blink::{TimelineClock, TimelineConfig, time_to_adv_sec};

    // SPEC-03/07：与单独从锚点求时并正推的旧判据逐帧对照，同 Adv 可同时来自两个队首。
    for npc in [0, 1, 2, 10] {
        for pokemon_npc in 0..=2 {
            for (white_delay_sec, advance_delay, advance_delay_2) in
                [(0.0, 0, 0), (0.375, 4, 9), (3.2, 0, 7)]
            {
                let anchor = AdvAnchor {
                    state: SEED,
                    advances: 12,
                    measured_at_sec: 100.0,
                    mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                        npc,
                        pokemon_npc,
                        white_delay_sec,
                        advance_delay,
                        advance_delay_2,
                    }),
                };
                let mut queries = TimelineClock::new(&anchor).unwrap();
                let mut clock = TimelineClock::new(&anchor).unwrap();
                for target in 13..=256 {
                    let at = time_to_adv_sec(&anchor, target).unwrap();
                    let projected = project_adv(&anchor, at);
                    for _ in 0..2 {
                        let result = queries.seek(target, || Ok::<_, ()>(())).unwrap().unwrap();
                        assert_eq!(
                            result,
                            (at, projected == Some(target)),
                            "{anchor:?} {target}"
                        );
                    }
                    assert_eq!(clock.project(at), projected);
                }
            }
        }
    }
}

#[test]
fn is_blink_score_matches_project_xs_bounds_and_tracker() {
    use bdsp_rng::blink::{BlinkMode, BlinkTracker, is_blink_score};

    // SPEC-15: Project_Xs 闭眼判定为严格开区间 (low, threshold)，主角下界 0.01，小卡比兽下界 0.40；
    // 边界值、空区间与非有限输入均不得误判，并与 BlinkTracker 状态转换完全一致。
    let thresholds = [
        -0.5,
        0.0,
        0.01,
        0.2,
        0.35,
        0.4,
        0.75,
        0.85,
        0.9,
        1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for (mode, low) in [(BlinkMode::Player, 0.01), (BlinkMode::Pokemon, 0.4)] {
        for &threshold in &thresholds {
            let mut scores = vec![
                -1.0,
                0.0,
                0.005,
                0.01,
                0.01 + 1e-6,
                0.2,
                0.399_999,
                0.4,
                0.4 + 1e-6,
                0.75,
                0.9,
                1.0,
                1.2,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ];
            if threshold.is_finite() {
                scores.extend([threshold - 1e-6, threshold, threshold + 1e-6]);
            }
            for score in scores {
                let expected =
                    score.is_finite() && threshold.is_finite() && score > low && score < threshold;
                assert_eq!(
                    is_blink_score(mode, score, threshold),
                    expected,
                    "mode={mode:?}, score={score}, threshold={threshold}"
                );
                if threshold.is_finite() {
                    let mut tracker = BlinkTracker::new(mode, threshold, 1, 0.0, None);
                    // 首帧保持睁眼状态（1.0），次帧输入待测分数，验证仅在闭眼区间触发计数。
                    assert!(tracker.push(0.0, 1.0).is_none());
                    assert_eq!(
                        tracker.push(2.0, score).is_some(),
                        expected,
                        "tracker mismatch: mode={mode:?}, score={score}, threshold={threshold}"
                    );
                }
            }
        }
    }
}
