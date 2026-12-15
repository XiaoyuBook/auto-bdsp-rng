use bdsp_rng::blink::*;
use bdsp_rng::delay::*;
use bdsp_rng::filter::*;
use bdsp_rng::generator::*;
use bdsp_rng::iv_calc::*;
use bdsp_rng::munchlax::*;
use bdsp_rng::species::*;
use bdsp_rng::{SeedPair64, SeedState32, Xorshift128};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

fn read<T: DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}
fn parse(json: &str) -> Value {
    serde_json::from_str(json).unwrap()
}
fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}
fn uint(value: &Value) -> u64 {
    value.as_u64().unwrap()
}
fn float(value: &Value) -> f64 {
    value.as_f64().unwrap()
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}
fn seed_state(value: &Value) -> SeedState32 {
    let words: [String; 4] = read(value);
    SeedState32(words.map(|word| u32::from_str_radix(&word, 16).unwrap()))
}
fn seed_pair(value: &Value) -> SeedPair64 {
    let [first, second]: [String; 2] = read(value);
    SeedPair64(
        u64::from_str_radix(&first, 16).unwrap(),
        u64::from_str_radix(&second, 16).unwrap(),
    )
}
fn assert_sec(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-10,
        "秒数 {actual} != {expected}"
    );
}
fn assert_opt_sec(actual: Option<f64>, expected: Option<f64>) {
    match (actual, expected) {
        (Some(a), Some(b)) => assert_sec(a, b),
        pair => assert_eq!(pair, (None, None)),
    }
}
fn feed(tracker: &mut BlinkTracker, samples: &Value, expected: &Value) {
    let mut progress = Vec::new();
    for sample in list(samples) {
        let [time, score]: [f64; 2] = read(sample);
        if let Some(event) = tracker.push(time, score) {
            progress.push(event);
        }
    }
    assert_eq!(progress.len(), list(expected).len());
    for (event, expected) in progress.into_iter().zip(list(expected)) {
        assert_sec(event.timestamp_sec, float(&expected[0]));
        assert_eq!(event.done as u64, uint(&expected[1]));
        assert_eq!(event.total as u64, uint(&expected[2]));
    }
    assert!(tracker.is_finished());
}

#[test]
fn golden_player_seed() {
    let fixture = parse(include_str!("../../test_corpus/rng/blink_40_seed.json"));
    let mut tracker = BlinkTracker::new(
        BlinkMode::Player,
        float(&fixture["threshold"]),
        read(&fixture["count"]),
        float(&fixture["clockStartSec"]),
        None,
    );
    feed(&mut tracker, &fixture["frameScores"], &fixture["progress"]);
    let actual = tracker.player_observation().unwrap();
    let expected: BlinkObservation = read(&fixture["observation"]);
    assert_eq!(actual.blinks, expected.blinks);
    assert_eq!(actual.intervals, expected.intervals);
    assert_sec(actual.offset_time, expected.offset_time);
    let state = recover_player_seed(&actual, 0).unwrap();
    assert_eq!(state, seed_state(&fixture["recoveredState"]));
    let anchor = AdvAnchor {
        state,
        advances: 0,
        measured_at_sec: actual.offset_time,
        mode: AdvanceMode::Tracking { npc: 2 },
    };
    assert_eq!(project_adv(&anchor, actual.offset_time - 1.0), Some(0));
    assert_eq!(
        project_adv(&anchor, actual.offset_time + 1.018 - 0.000_001),
        Some(0)
    );
    assert_eq!(project_adv(&anchor, actual.offset_time + 1.018), Some(3));
}

#[test]
fn blink_eye_score_bounds_are_strict_for_both_templates() {
    for (mode, lower) in [(BlinkMode::Player, 0.01), (BlinkMode::Pokemon, 0.40)] {
        for threshold in [0.0, 0.01, 0.35, 0.40, 1.0] {
            for score in [0.0, 0.01, 0.20, 0.35, 0.40, 0.41, 0.70, 1.0, threshold] {
                // SPEC-15: 在可接收新眨眼时喂一帧。空区间与边界分数都不会增加眨眼计数。
                let mut tracker = BlinkTracker::new(mode, threshold, 2, 0.0, None);
                tracker.push(1.0, 1.0);
                let expected = usize::from(lower < score && score < threshold);
                assert_eq!(
                    usize::from(tracker.push(2.0, score).is_some()),
                    expected,
                    "{mode:?}, threshold={threshold}, score={score}"
                );
                assert_eq!(tracker.done(), expected);
            }
        }
    }
}

#[test]
fn player_40_double_blink_has_an_open_frame_between_closures() {
    // 同归档 Project_Xs recov 对拍：第 390 次推进是第 40 眨，且是双眨。
    let mut game = Xorshift128::new(SeedState32([
        0x12345678, 0x9ABCDEF0, 0x11111111, 0x22222223,
    ]));
    let mut tracker = BlinkTracker::new(BlinkMode::Player, 0.9, 40, 0.0, None);
    for advance in 1..=390 {
        let bits = game.next_u32() & 15;
        if bits > 1 {
            continue;
        }
        let at = 2.0 + f64::from(advance) * PLAYER_PERIOD_SEC;
        tracker.push(at, 0.7).unwrap();
        tracker.push(at + 0.1, 0.99);
        if bits == 1 {
            tracker.push(at + 0.35, 0.7);
        }
        tracker.push(at + 0.72, 0.99);
    }
    let observation = tracker.player_observation().unwrap();
    assert_eq!(observation.blinks.len(), 40);
    assert_sec(observation.offset_time, 398.630);
    let expected = SeedState32([0xB85F203D, 0xF2FF3FAE, 0xF397CFB4, 0xA6EC8E99]);
    assert_eq!(recover_player_seed(&observation, 0), Ok(expected));
    assert_eq!(observation.blinks[39], 1);
}

#[test]
fn golden_munchlax_seed_and_clock() {
    let fixture = parse(include_str!("../../test_corpus/rng/blink_64_munchlax.json"));
    let mut tracker = BlinkTracker::new(
        BlinkMode::Pokemon,
        float(&fixture["threshold"]),
        read(&fixture["count"]),
        float(&fixture["clockStartSec"]),
        Some(1.0),
    );
    feed(&mut tracker, &fixture["frameScores"], &fixture["progress"]);
    let actual = tracker.pokemon_observation().unwrap();
    let expected: Vec<f64> = read(&fixture["observation"]["intervals"]);
    assert_eq!(actual.intervals.len(), expected.len());
    for (&actual, expected) in actual.intervals.iter().zip(expected) {
        assert_sec(actual, expected);
    }
    assert_sec(
        actual.offset_time,
        float(&list(&fixture["progress"]).last().unwrap()[0]),
    );
    let state = recover_munchlax_seed(&actual).unwrap();
    assert_eq!(state, seed_state(&fixture["recoveredState"]));
    let counter = &fixture["counter"];
    let start = float(&counter["startSec"]);
    let advances = uint(&counter["startAdvances"]);
    let anchor = AdvAnchor {
        state,
        advances,
        measured_at_sec: start,
        mode: AdvanceMode::Munchlax,
    };
    let mut clock = MunchlaxAdvanceCounter::new(state, advances, start).unwrap();
    let original = clock;
    for estimate in list(&counter["estimates"]) {
        assert_opt_sec(
            clock.estimate_target_at(uint(&estimate[0])),
            estimate[1].as_f64(),
        );
    }
    assert_eq!(clock, original);
    assert!(clock.estimate_target_at(advances + 100_000).is_some());
    for tick in list(&counter["ticks"]) {
        let now = float(&tick["nowSec"]);
        assert_eq!(clock.advance_to(now), Some(uint(&tick["advanced"])));
        assert_eq!(clock.current_advances(), uint(&tick["currentAdvances"]));
        assert_eq!(project_adv(&anchor, now), Some(clock.current_advances()));
        assert_sec(clock.next_tick_at(), float(&tick["nextTickAtSec"]));
        assert_opt_sec(clock.last_tick_at(), tick["lastTickAtSec"].as_f64());
        assert_sec(clock.last_tick_lag(), float(&tick["lastTickLagSec"]));
        assert_sec(clock.max_tick_lag(), float(&tick["maxTickLagSec"]));
    }
}

#[test]
fn golden_reidentify_windows() {
    let fixture = parse(include_str!("../../test_corpus/rng/blink_reidentify.json"));
    for case in list(&fixture["cases"]) {
        let seed = seed_state(&case["seed"]);
        let observation: BlinkObservation = read(&case["observation"]);
        for attempt in list(&case["attempts"]) {
            let [first, upper] = read::<[u64; 2]>(&attempt["bounds"]);
            let result = match text(&case["searchMaxMeaning"]) {
                "window_length" => reidentify_noisy(seed, &observation, first, upper),
                "exclusive_upper_bound" => reidentify_regular(seed, &observation, 0, first..upper),
                other => panic!("未知窗口语义 {other}"),
            };
            if attempt["outcome"] == "match" {
                let result = result.unwrap_or_else(|| panic!("校正失败 {}", case["name"]));
                assert_eq!(result.seed, seed);
                assert_eq!(result.advances, uint(&attempt["advances"]));
                assert_eq!(result.state, seed_state(&attempt["state"]));
                assert_sec(result.measured_at_sec, observation.offset_time);
            } else {
                assert!(result.is_none());
            }
        }
        if let Some(hint) = case["hint"].as_u64() {
            assert!(reidentify_regular(seed, &observation, 0, 0..REGULAR_LAST_ADVANCE).is_none());
            let result = reidentify(
                seed,
                &observation,
                Some(hint),
                ReidentifyMode::Regular { npc: 0 },
            )
            .unwrap();
            assert_eq!(result.advances, REGULAR_LAST_ADVANCE);
            assert_eq!(result.state, seed_state(&case["attempts"][1]["state"]));
        }
    }
}

#[test]
fn archived_first_blink_player_entry_policy() {
    let fixture = parse(include_str!(
        "../../test_corpus/actions/first_blink_entry_diff.json"
    ));
    for case in list(&fixture["cases"]) {
        for (entry, expected) in case["observations"].as_object().unwrap() {
            let discard = (!matches!(entry.as_str(), "manual_seed" | "configuration_test"))
                .then(|| float(&fixture["warmupDiscardSeconds"]));
            let mode = if entry == "auto_tid" {
                BlinkMode::Pokemon
            } else {
                BlinkMode::Player
            };
            let mut tracker = BlinkTracker::new(
                mode,
                float(&fixture["threshold"]),
                read(&fixture["count"]),
                0.0,
                discard,
            );
            feed(&mut tracker, &case["frameScores"], &expected["progress"]);
            if let Some(observation) = tracker.player_observation() {
                assert_eq!(json!(observation.blinks), expected["blinks"]);
                assert_eq!(json!(observation.intervals), expected["intervals"]);
                assert_sec(observation.offset_time, float(&expected["offsetTimeSec"]));
            } else {
                let values = tracker.pokemon_observation().unwrap().intervals;
                assert_eq!(values.len(), list(&expected["intervals"]).len());
                for (actual, expected) in values.into_iter().zip(list(&expected["intervals"])) {
                    assert_sec(actual, float(expected));
                }
            }
        }
    }
}

fn math() -> Value {
    parse(include_str!(
        "../../test_corpus/rng/pokefinder_vectors.json"
    ))
}
fn legacy_range(value: &Value) -> ScanRange {
    ScanRange {
        initial_adv: uint(&value["initialAdvances"]),
        extra_adv: uint(&value["maxAdvances"]),
        offset: value["offset"].as_u64().unwrap_or_default(),
    }
}
fn projected_row(row: &StaticRow) -> Value {
    json!({"advances":row.advances,"ec":row.ec,"sidtid":row.sidtid,"pid":row.pid,
        "ivs":row.ivs,"ability":row.ability,"gender":row.gender,"level":row.level,
        "nature":row.nature,"shiny":row.shiny,"height":row.height,"weight":row.weight})
}

#[test]
fn golden_static_starter_roamer_and_id() {
    let fixture = math();
    let profile: TrainerProfile = read(&fixture["profile"]);
    for case in list(&fixture["static"]) {
        let t = &case["template"];
        let species: u16 = read(&t["species"]);
        let entry = Encounter {
            key: "",
            species,
            form: read(&t["form"]),
            version: read(&t["version"]),
            level: read(&t["level"]),
            ability: read(&t["ability"]),
            shiny: read(&t["shiny"]),
            gender: read(&t["gender"]),
            iv_count: read(&t["iv_count"]),
            fateful: read(&t["fateful"]),
            roamer: read(&t["roamer"]),
        };
        let personal = personal(species, entry.form).unwrap();
        assert_eq!(
            u64::from(personal.gender_ratio),
            uint(&t["info"]["gender_ratio"])
        );
        let request = StaticRequest {
            seed: seed_pair(&case["seed"]),
            range: legacy_range(case),
            encounter: entry,
            profile,
            lead: Lead::None,
        };
        let filters = case["shinyFilter"].as_u64().map(|value| TargetFilter {
            shiny: match value {
                0 => ShinyFilter::None,
                1 => ShinyFilter::Star,
                2 => ShinyFilter::Square,
                _ => panic!("未定义的闪光条件"),
            },
            ..TargetFilter::default()
        });
        let rows = generate_static(&request, filters.as_slice(), None).unwrap();
        let actual: Vec<_> = rows
            .iter()
            .take(case["take"].as_u64().unwrap_or(u64::MAX) as usize)
            .map(projected_row)
            .collect();
        assert_eq!(&actual, list(&case["rows"]), "{}", case["name"]);
        assert!(rows.windows(2).all(|w| w[0].advances < w[1].advances));
    }
    let id = &fixture["id"];
    let mut range = legacy_range(id);
    // 归档 ID 接口输入的是排他帧数，本接口输入的是首帧以外的额外帧数。
    range.extra_adv -= 1;
    let rows = generate_ids(seed_pair(&id["seed"]), range, IdFilter::default(), None).unwrap();
    assert_eq!(json!(rows), id["rows"]);
    assert_eq!(rows[13].display_tid_text, "065781");
}

#[test]
fn golden_groups_and_real_zero_ev_stats() {
    let fixture = math();
    let multi = &fixture["multiFilter"];
    let groups: Vec<TargetFilter> = read(&multi["groups"]);
    let request = &multi["result"]["requests"][0];
    assert_eq!(list(&multi["result"]["requests"]).len(), 1);
    let profile = TrainerProfile {
        version: read(&request["profile"]["version"]),
        ..read::<TrainerProfile>(&fixture["profile"])
    };
    let encounter = *encounter_by_key(text(&request["target"]), profile.version).unwrap();
    let seed = seed_pair(&json!([request["seed0"], request["seed1"]]));
    let request = StaticRequest {
        seed,
        range: legacy_range(request),
        encounter,
        profile,
        lead: Lead::None,
    };
    let rows = generate_static(&request, &[], None).unwrap();
    let input = list(&multi["rows"]);
    assert_eq!(rows.len(), input.len());
    let mut filtered = Vec::new();
    for (mut actual, expected) in rows.into_iter().zip(input) {
        let mut row = projected_row(&actual);
        let stats = actual.stats;
        // 第一行草苗龟为自大性格，六维实际能力兼有性格修正和等级取整。
        if actual.advances == 0 {
            assert_eq!(stats, [20, 12, 12, 11, 12, 8]);
        }
        actual.stats = read(&expected["stats"]);
        row["stats"] = json!(actual.stats);
        assert_eq!(&row, expected);
        let matched = matching_groups(&actual, &groups);
        if !matched.is_empty() {
            row["matchedGroups"] = json!(matched);
            filtered.push(row);
        }
    }
    assert_eq!(json!(filtered), multi["result"]["filtered"]["rows"]);
    assert!(multi["result"]["filtered"]["next"].is_null());
    let extra = TargetFilter {
        stat_min: [Some(20), None, None, None, None, None],
        stat_max: [Some(20), None, None, None, None, None],
        ..TargetFilter::default()
    };
    let real = generate_static(&request, &[extra.clone(), extra], None).unwrap();
    assert_eq!(real[0].matched_groups, vec![0, 1]);
    assert!(real.iter().all(|row| row.stats[0] == 20));
}

#[test]
fn golden_iv_reversal_and_ramanas_fallback() {
    let fixture = math();
    const POWERS: [&str; 16] = [
        "格斗",
        "飞行",
        "毒",
        "地面",
        "岩石",
        "虫",
        "幽灵",
        "钢",
        "火",
        "水",
        "草",
        "电",
        "超能力",
        "冰",
        "龙",
        "恶",
    ];
    for case in list(&fixture["ivReverse"]) {
        let input = &case["input"];
        let species: u16 = read(&input["species"]);
        let lookup = |table: &[&str], value: &Value| {
            value
                .as_str()
                .map(|value| table.iter().position(|&name| name == value).unwrap() as u8)
        };
        let nature = lookup(&NATURES, &input["nature"]);
        let characteristic = lookup(&CHARACTERISTICS, &input["characteristic"]);
        let power = lookup(&POWERS, &input["hiddenPower"]);
        let observations: Vec<StatObservation> = input
            .get("observations")
            .map_or_else(|| vec![read(input)], read);
        let extended =
            input.get("observations").is_some() || characteristic.is_some() || power.is_some();
        let rows = calculate_ivs(species, 0, &observations, nature, characteristic, power).unwrap();
        let actual: Vec<_> = rows
            .into_iter()
            .map(|row| {
                let mut value =
                    json!({"nature":NATURES[usize::from(row.nature)],"ranges":row.ranges});
                if extended {
                    value["values"] = json!(row.values);
                    value["nextLevels"] = json!(row.next_levels);
                }
                value
            })
            .collect();
        assert_eq!(json!(actual), case["rows"]);
        let entries: Vec<_> = observations
            .iter()
            .map(|row| json!({"level":row.level,"stats":row.stats}))
            .collect();
        assert_eq!(
            json!([["iv.calculate", {"species":species,"nature":nature.unwrap_or(255),"entries":entries}]]),
            case["calls"]
        );
    }
    let expected = list(&fixture["ramanasReverseRequests"]);
    let first = &expected[0];
    let version = read(&first["profile"]["version"]);
    let species = encounter_by_key(text(&first["target"]), version)
        .unwrap()
        .species;
    let encounters = reverse_encounters(species, version);
    assert_eq!(encounters.len(), expected.len());
    let seed = seed_pair(&json!([first["seed0"], first["seed1"]]));
    let range = legacy_range(first);
    let requests: Vec<_> = encounters.iter().map(|entry| json!({
        "seed0":format!("{:016X}",seed.0), "seed1":format!("{:016X}",seed.1), "target":entry.key,
        "profile":{"version":version}, "lead":255, "filter":{}, "offset":range.offset,
        "initialAdvances":range.initial_adv,"maxAdvances":range.extra_adv
    })).collect();
    assert_eq!(&requests, expected);
    let profile = TrainerProfile {
        version,
        ..TrainerProfile::default()
    };
    let mut request = StaticRequest {
        seed,
        range,
        encounter: *encounters[1],
        profile,
        lead: Lead::None,
    };
    let row = generate_static(&request, &[], None).unwrap().remove(1);
    let panel = ObservedPanel {
        observation: StatObservation {
            level: row.level,
            stats: row.stats,
            evs: [0; 6],
        },
        nature: Some(row.nature),
        characteristic: Some(row.characteristic),
        shiny: Some(row.shiny),
    };
    request.encounter = *encounters[0];
    let rows = reverse_lookup(&request, &panel, None).unwrap();
    assert!(rows.contains(&row));
    assert!(
        !rows
            .iter()
            .any(|row| row.species == request.encounter.species)
    );
    assert!(rows.windows(2).all(|w| w[0].advances <= w[1].advances));
}

#[test]
fn golden_all_delay_strategies_and_policies() {
    let fixture = math();
    let delay = &fixture["delay"];
    let rounds = read::<Vec<DelaySampleRound>>(&delay["samples"]);
    for case in list(&delay["algorithms"]) {
        let config = read(&case["config"]);
        assert_eq!(
            json!(estimate_delay(&config, &rounds, None).unwrap()),
            case["output"],
            "{}",
            case["name"]
        );
        assert_eq!(
            json!(evaluate_delay_samples(&config, &rounds).unwrap()),
            case["statuses"]
        );
    }
    assert_eq!(list(&delay["algorithms"]).len(), 16);
}

#[test]
fn parallel_chunks_match_single_thread_and_cancel_atomically() {
    let fixture = math();
    let case = &fixture["static"][0];
    let seed = seed_pair(&case["seed"]);
    let range = ScanRange {
        initial_adv: 37,
        extra_adv: 12_000,
        offset: 19,
    };
    let request = StaticRequest {
        seed,
        range,
        encounter: *encounter(387, GameVersion::Bdsp).unwrap(),
        profile: TrainerProfile::default(),
        lead: Lead::None,
    };
    let serial = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let parallel = rayon::ThreadPoolBuilder::new()
        .num_threads(3)
        .build()
        .unwrap();
    let scan = || generate_static(&request, &[], None).unwrap();
    let rows = parallel.install(scan);
    assert_eq!(rows, serial.install(scan));
    assert_eq!(rows.len(), 12_001);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.advances, range.initial_adv + index as u64);
    }
    let scan_ids = || generate_ids(seed, range, IdFilter::default(), None).unwrap();
    let ids = parallel.install(scan_ids);
    assert_eq!(ids, serial.install(scan_ids));
    assert_eq!(ids.len(), rows.len());
    let no_offset = ScanRange {
        initial_adv: range.initial_adv + range.offset,
        extra_adv: 0,
        offset: 0,
    };
    let offset = ScanRange {
        extra_adv: 0,
        ..range
    };
    let baseline = generate_ids(seed, no_offset, IdFilter::default(), None).unwrap();
    let mut shifted = generate_ids(seed, offset, IdFilter::default(), None).unwrap();
    assert_eq!(shifted[0].advances, range.initial_adv);
    shifted[0].advances += range.offset;
    assert_eq!(shifted, baseline);
    let cancel = AtomicBool::new(true);
    assert_eq!(
        generate_static(&request, &[], Some(&cancel)),
        Err(ScanError::Cancelled)
    );
    assert_eq!(
        generate_ids(seed, range, IdFilter::default(), Some(&cancel)),
        Err(ScanError::Cancelled)
    );
}

#[test]
fn xorshift_jump_rewind_and_seed_word_order() {
    let seed = SeedState32([0x1234_5678, 0x9abc_def0, 0x1111_1111, 0x2222_2222]);
    let pair = SeedPair64::from(seed);
    assert_eq!(
        pair,
        SeedPair64(0x1234_5678_9abc_def0, 0x1111_1111_2222_2222)
    );
    assert_eq!(SeedState32::from(pair), seed);
    let mut slow = Xorshift128::new(seed);
    let first = slow.next_u32();
    assert_eq!(slow.previous_u32(), first);
    assert_eq!(slow.state(), seed);
    for _ in 0..5_123 {
        slow.next_u32();
    }
    let mut fast = Xorshift128::new(seed).advanced(5_123);
    assert_eq!(fast, slow);
    fast.rewind(5_123);
    assert_eq!(fast.state(), seed);
    fast.advance(u64::MAX);
    fast.rewind(u64::MAX);
    assert_eq!(fast.state(), seed);
}

#[test]
fn project_adv_respects_tracking_cadence_and_pokemon_timeline() {
    let state = SeedState32([0xad26_7f19, 0x76b0_dd5c, 0xea53_ac97, 0x3c3f_1356]);
    let mut anchor = AdvAnchor {
        state,
        advances: 12,
        measured_at_sec: 100.0,
        mode: AdvanceMode::Tracking { npc: 0 },
    };
    assert_eq!(project_adv(&anchor, 101.017), Some(12));
    assert_eq!(project_adv(&anchor, 101.018), Some(13));
    anchor.mode = AdvanceMode::Timeline {
        npc: 0,
        pokemon_npc: 1,
    };
    assert_eq!(project_adv(&anchor, 101.017), Some(13));
    assert_eq!(project_adv(&anchor, 103.31), Some(15));
    // 小卡比兽单独时间表的首个种子间隔也用于 Timeline，随后采样与主角共享 RNG。
    assert_eq!(project_adv(&anchor, 103.32084289978062), Some(16));
    assert_eq!(project_adv(&anchor, 104.068), Some(17));
}

#[path = "golden/bench.rs"]
mod bench;
