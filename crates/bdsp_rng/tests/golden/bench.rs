//! 末眨后的纯计算基准。黄金语料解码、预热、结果比对和释放均在计时区间外。

use super::*;
use std::{hint::black_box, time::Instant};

fn measure<T: PartialEq + std::fmt::Debug>(
    name: &str,
    count: usize,
    mut run: impl FnMut() -> T,
) -> T {
    let expected = run();
    let mut times = Vec::with_capacity(count);
    for _ in 0..count {
        let start = Instant::now();
        let result = black_box(run());
        times.push(start.elapsed());
        assert_eq!(result, expected);
    }
    times.sort_unstable();
    println!(
        "{name} median={:?} max={:?} n={count}",
        times[count / 2],
        times[count - 1]
    );
    expected
}

#[test]
#[ignore = "Release 末眨求解与走表基准"]
fn bench_recover_and_project() {
    let player = parse(include_str!("../../../test_corpus/rng/blink_40_seed.json"));
    let obs = read(&player["observation"]);
    let state = measure("recover_player_seed 40", 101, || {
        recover_player_seed(black_box(&obs), 0).unwrap()
    });
    assert_eq!(state, seed_state(&player["recoveredState"]));

    let pokemon = parse(include_str!(
        "../../../test_corpus/rng/blink_64_munchlax.json"
    ));
    let obs = PokemonBlinkObservation {
        intervals: read(&pokemon["observation"]["intervals"]),
        offset_time: float(&list(&pokemon["progress"]).last().unwrap()[0]),
    };
    let state = measure("recover_munchlax_seed 64", 101, || {
        recover_munchlax_seed(black_box(&obs)).unwrap()
    });
    assert_eq!(state, seed_state(&pokemon["recoveredState"]));

    // SPEC-03：首键复核从测量锚点重放，计入白屏补偿和一只独立推进的宝可梦。
    let anchor = AdvAnchor {
        state,
        advances: 12,
        measured_at_sec: 100.0,
        mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
            npc: 0,
            pokemon_npc: 1,
            white_delay_sec: 2.25,
            advance_delay: 7,
            advance_delay_2: 19,
        }),
    };
    measure("project_adv timeline 500s", 101, || {
        project_adv(black_box(&anchor), 600.0).unwrap()
    });
}

#[test]
#[ignore = "Release 百万帧校正基准"]
fn bench_reidentify_full_window() {
    let fixture = parse(include_str!(
        "../../../test_corpus/rng/blink_reidentify.json"
    ));
    let case = |name: &str| {
        list(&fixture["cases"])
            .iter()
            .find(|case| case["name"] == name)
            .unwrap()
    };
    let noisy = case("one_pokemon_noise_20");
    let obs = read(&noisy["observation"]);
    // SPEC-03：首过场无提示，保留黄金输入的噪声间隔。回退 Seed 使同一命中靠近全域末端。
    for shift in [0, 900_000] {
        let mut rng = Xorshift128::new(seed_state(&noisy["seed"]));
        rng.rewind(shift);
        let hit = measure(&format!("noisy 20 shift={shift}"), 9, || {
            reidentify(rng.state(), &obs, None, ReidentifyMode::OnePokemonNpc).unwrap()
        });
        let expected = &noisy["attempts"][0];
        assert_eq!(hit.advances, uint(&expected["advances"]) + shift);
        assert_eq!(hit.state, seed_state(&expected["state"]));
    }

    let regular = case("hint_miss_at_inclusive_limit");
    let seed = seed_state(&regular["seed"]);
    // 两颗黄金 Seed 只相差 58 帧，同一份 20 眨在两者中都会命中同一状态。
    let mode = ReidentifyMode::OnePokemonNpc;
    let hit = reidentify(seed, &obs, None, mode).unwrap();
    assert_eq!(hit.advances + 58, uint(&noisy["attempts"][0]["advances"]));
    assert_eq!(hit.state, seed_state(&noisy["attempts"][0]["state"]));
    // SPEC-03：用独立的 TID 回放 Seed 搜到全域末端，覆盖校正失败后的重试成本。
    let other = SeedPair64(0x1111111122222222, 0x3333333344444444);
    let miss = measure("noisy 20 miss", 9, || {
        reidentify(other.into(), &obs, None, mode)
    });
    assert!(miss.is_none());

    // SPEC-03：提示窗落空，直到闭区间最后一帧才有解。
    let obs = read(&regular["observation"]);
    let hint = regular["hint"].as_u64().unwrap();
    let hit = measure("regular 7 fallback", 9, || {
        reidentify(seed, &obs, Some(hint), ReidentifyMode::Regular { npc: 0 }).unwrap()
    });
    assert_eq!(hit.advances, REGULAR_LAST_ADVANCE);
    assert_eq!(hit.state, seed_state(&regular["attempts"][1]["state"]));
}

#[test]
#[ignore = "Release 定点筛选基准"]
fn bench_generate_static() {
    let filters = [TargetFilter {
        shiny: ShinyFilter::Either,
        ..Default::default()
    }];
    // SPEC-21：输入帧数含第 0 帧，用普通队首和定点默认的任意闪光条件。
    for frames in [100_000, 1_000_000, 10_000_000] {
        let request = StaticRequest {
            seed: SeedPair64(0x123456789abcdef0, 0x1111111122222222),
            range: ScanRange {
                extra_adv: frames - 1,
                ..Default::default()
            },
            encounter: *encounter(493, GameVersion::Bdsp).unwrap(),
            profile: TrainerProfile::default(),
            lead: Lead::None,
        };
        let rows = measure(&format!("generate_static shiny {frames}"), 9, || {
            generate_static(&request, &filters, None).unwrap()
        });
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|row| row.shiny != 0 && row.matched_groups == [0])
        );
    }
}
