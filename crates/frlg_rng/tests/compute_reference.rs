//! 与冻结参考实现逐项对拍。
//!
//! - `fixtures/frlg-compute-reference.json`：原版 `frlg-auto-rng` 提交 `5a5383ff2260` 的
//!   Ten Lines Python 搜索结果摘要（结果数与按键排序 JSON 的 SHA-256，保留列表顺序），
//!   复制自 auto-poke-rng-archive 的 `tests/fixtures/`，用例构造见其 `tests/frlg-compute-cases.py`。
//!   本测试覆盖其中的反推、定点、野生、游走、觉醒力量、初始 Seed 距离表和个体值分层；
//!   依赖规划层显示格式的 `initial/*`、`exact-seed/*` 留给规划模块。
//! - `fixtures/iv-samples-731.json`：上述用例用 `random.Random(731)` 抽取的 512 组个体值。
//! - `fixtures/initial-seed-routes-reference.json`：auto-poke-rng-archive `runtime/python/frlg_planner`
//!   中 `tenlines.frlg_seeds` 对四份内置 Seed 表的输出摘要。
//!
//! 摘要按 Python `json.dumps(sort_keys=True, separators=(',', ':'))` 计算，因此结果重新排序也会失败。

use std::{collections::HashSet, ops::ControlFlow};

use frlg_rng::{
    EncounterSlot, Method, SearchState, SearcherFilter,
    initial_seed::{InitialSeedError, frlg_seeds, sorted_initial_seeds},
    ivs::{Ivs, count_iv_combinations, each_iv},
    pokemon::{EncounterType, hidden_power},
    reverse::recover_iv_seeds,
    search::{IvRange, search_roamer, search_static, search_wild},
    seed_table::SeedTable,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Python 规范 JSON：对象键排序、无空白、整数原样输出。
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap());
                out.push(':');
                canonical(&map[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn digest(value: &Value) -> String {
    let mut text = String::new();
    canonical(value, &mut text);
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Reference {
    cases: serde_json::Map<String, Value>,
    checked: usize,
    failures: Vec<String>,
}

impl Reference {
    fn load(name: &str) -> Self {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let Value::Object(cases) =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        else {
            panic!("参考文件必须是对象");
        };
        Self {
            cases,
            checked: 0,
            failures: Vec::new(),
        }
    }

    fn check(&mut self, name: &str, value: Value) {
        let expected = self
            .cases
            .get(name)
            .unwrap_or_else(|| panic!("参考数据缺少 {name}"));
        let count = match &value {
            Value::Array(items) => json!(items.len()),
            _ => Value::Null,
        };
        let actual = json!({ "count": count, "sha256": digest(&value) });
        if &actual != expected {
            self.failures
                .push(format!("{name}: 期望 {expected} 实际 {actual}"));
        }
        self.checked += 1;
    }

    fn finish(self, expected_checks: usize) {
        assert!(
            self.failures.is_empty(),
            "{} 项不一致：\n{}",
            self.failures.len(),
            self.failures.join("\n")
        );
        assert_eq!(self.checked, expected_checks);
    }
}

fn state_json(state: &SearchState) -> Value {
    let mut value = json!({
        "seed": state.seed, "pid": state.pid, "ivs": state.ivs, "ability": state.ability,
        "gender": state.gender, "nature": state.nature, "shiny": state.shiny,
        "hidden_type": state.hidden_type, "hidden_power": state.hidden_power,
    });
    if let Some(wild) = state.wild {
        let map = value.as_object_mut().unwrap();
        map.insert("level".into(), json!(wild.level));
        map.insert("encounter_slot".into(), json!(wild.encounter_slot));
        map.insert("species".into(), json!(wild.species));
        map.insert("form".into(), json!(wild.form));
    }
    value
}

const NEVER: &dyn Fn() -> bool = &|| false;
const HIGH: IvRange = IvRange::new([30; 6], [31; 6]);
const METHODS: [Method; 3] = [Method::One, Method::Two, Method::Four];

fn static_all(
    method: Method,
    tsv: u16,
    ratio: u8,
    bugged: bool,
    filter: &SearcherFilter,
) -> Vec<SearchState> {
    let mut out = Vec::new();
    search_static(HIGH, method, tsv, ratio, bugged, filter, NEVER, |s| {
        out.push(s);
        ControlFlow::Continue(())
    })
    .unwrap();
    out
}

fn wild_all(
    method: Method,
    tsv: u16,
    slots: &[EncounterSlot],
    encounter: EncounterType,
    filter: &SearcherFilter,
) -> Vec<SearchState> {
    let mut out = Vec::new();
    search_wild(HIGH, method, tsv, slots, encounter, filter, NEVER, |s| {
        out.push(s);
        ControlFlow::Continue(())
    })
    .unwrap();
    out
}

fn as_json(states: &[SearchState]) -> Value {
    Value::Array(states.iter().map(state_json).collect())
}

/// 参考用例的七种筛选：无、显式“不限”、四种闪光、以及按首个结果的性格／特性／性别／觉醒力量（野生另加槽位）。
fn filters(target: &SearchState, wild: bool) -> Vec<SearcherFilter> {
    let mut list = vec![
        SearcherFilter::default(),
        SearcherFilter {
            shiny: Some(255),
            gender: Some(255),
            ..Default::default()
        },
    ];
    list.extend((0..4).map(|s| SearcherFilter {
        shiny: Some(s),
        ..Default::default()
    }));
    list.push(SearcherFilter {
        natures: Some(vec![target.nature]),
        ability: Some(target.ability),
        gender: Some(target.gender),
        hp_type: Some(target.hidden_type),
        slots: wild.then(|| vec![target.wild.unwrap().encounter_slot]),
        ..Default::default()
    });
    list
}

fn tsv_of(state: &SearchState) -> u16 {
    ((state.pid >> 16) ^ (state.pid & 0xFFFF)) as u16
}

#[test]
fn search_results_match_frozen_ten_lines_reference() {
    let mut reference = Reference::load("frlg-compute-reference.json");
    let samples: Vec<Ivs> = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/fixtures/iv-samples-731.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let slots: Vec<EncounterSlot> = (0..12u8)
        .map(|i| EncounterSlot {
            species: 1 + u16::from(i),
            form: i % 2,
            gender_ratio: [0, 254, 255, 127][usize::from(i % 4)],
            min_level: 5 + i,
            max_level: 9 + i,
        })
        .collect();
    let encounters = [
        EncounterType::Grass,
        EncounterType::Surfing,
        EncounterType::OldRod,
        EncounterType::GoodRod,
        EncounterType::SuperRod,
        EncounterType::RockSmash,
    ];

    for method in METHODS {
        let code = method.code();
        let recovered: Vec<_> = samples
            .iter()
            .map(|ivs| recover_iv_seeds(ivs, method))
            .collect();
        reference.check(&format!("recover/{code}"), json!(recovered));
        for ratio in [0u8, 31, 127, 254, 255] {
            let baseline = static_all(method, 38448, ratio, false, &SearcherFilter::default());
            let tsv = tsv_of(&baseline[0]);
            for (index, filter) in filters(&baseline[0], false).iter().enumerate() {
                let states = static_all(method, tsv, ratio, false, filter);
                reference.check(&format!("static/{code}/{ratio}/{index}"), as_json(&states));
            }
        }
        for (encounter_index, encounter) in encounters.iter().enumerate() {
            let baseline = wild_all(
                method,
                38448,
                &slots,
                *encounter,
                &SearcherFilter::default(),
            );
            let tsv = tsv_of(&baseline[0]);
            for (index, filter) in filters(&baseline[0], true).iter().enumerate() {
                let states = wild_all(method, tsv, &slots, *encounter, filter);
                reference.check(
                    &format!("wild/{code}/{encounter_index}/{index}"),
                    as_json(&states),
                );
            }
        }
        let bugged = static_all(method, 38448, 127, true, &SearcherFilter::default());
        reference.check(&format!("static-bugged/{code}"), as_json(&bugged));
    }

    for method in [Method::One, Method::Four] {
        let mut out = Vec::new();
        let filter = SearcherFilter {
            shiny: Some(2),
            ..Default::default()
        };
        search_roamer(
            IvRange::new([28, 6, 0, 0, 0, 0], [31, 7, 0, 0, 0, 0]),
            method,
            38448,
            127,
            &filter,
            NEVER,
            |s| {
                out.push(s);
                ControlFlow::Continue(())
            },
        )
        .unwrap();
        reference.check(&format!("roamer/{}", method.code()), as_json(&out));
    }

    let mut powers = Vec::new();
    let _ = each_iv([0; 6], [3; 6], None, |ivs| {
        powers.push(hidden_power(&ivs));
        ControlFlow::Continue(())
    });
    reference.check("hidden-power/all-low-bits", json!(powers));
    reference.check("initial-index/all-65536", json!(sorted_initial_seeds()));

    let tiers: Vec<Vec<Ivs>> = (0..14)
        .map(|total| {
            let mut tier = Vec::new();
            let _ = each_iv([0, 1, 0, 1, 0, 1], [2; 6], Some(total), |ivs| {
                tier.push(ivs);
                ControlFlow::Continue(())
            });
            tier
        })
        .collect();
    reference.check("iv-tiers/enumeration", json!(tiers));
    let counts: Vec<u64> = (0..187)
        .map(|total| count_iv_combinations([0; 6], [31; 6], total))
        .collect();
    reference.check("iv-tiers/counts", json!(counts));

    // 3 种方法 ×（1 反推 + 35 定点 + 42 野生 + 1 游走缺陷），加 2 游走与 4 项公共数据；
    // 其余 224 项（initial/*、exact-seed/*）属于规划层。
    reference.finish(3 * (1 + 35 + 42 + 1) + 2 + 4);
}

#[test]
fn initial_seed_routes_match_ten_lines_reference() {
    let mut reference = Reference::load("initial-seed-routes-reference.json");
    let games = [
        "fr_nx",
        "lg_nx",
        "fr_nx2",
        "lg_nx2",
        "fr_jpn_nx",
        "lg_jpn_nx",
        "fr_jpn_nx2",
        "lg_jpn_nx2",
    ];
    let route_json = |routes: Vec<frlg_rng::initial_seed::InitialSeedRoute>| {
        Value::Array(
            routes
                .into_iter()
                .map(|r| json!({"advances": r.advances, "seed_time": r.seed_time, "key": r.key, "initial_seed": r.initial_seed}))
                .collect(),
        )
    };
    for game in games {
        let table = SeedTable::bundled(game).unwrap();
        let contiguous: Vec<Value> = table
            .contiguous()
            .iter()
            .map(|(key, entries)| {
                let entries: Vec<Value> = entries
                    .iter()
                    .map(|e| json!({"key": e.key, "button_mode": e.button_mode, "seed_time": e.seed_time, "initial_seed": e.initial_seed}))
                    .collect();
                json!([key, entries])
            })
            .collect();
        reference.check(&format!("table/{game}"), Value::Array(contiguous));
        for target in [0x9559_4272u32, 0, u32::MAX, 0x1234_5678] {
            for offset in [0i64, 37, -8192] {
                for count in [1usize, 8, 50] {
                    for filter in [
                        None,
                        Some("mono_h_a_none"),
                        Some("stereo_h_a_blackout_r"),
                        Some("mono_h_start_none"),
                        Some("mono_a_a_none"),
                    ] {
                        let set: Option<HashSet<String>> =
                            filter.map(|f| HashSet::from([f.to_owned()]));
                        let value = match frlg_seeds(
                            target,
                            count,
                            offset,
                            game,
                            0,
                            table,
                            set.as_ref(),
                            NEVER,
                        ) {
                            Ok(routes) => route_json(routes),
                            Err(InitialSeedError::NoReachableSeed { .. }) => {
                                json!({"error": "NoReachableSeed"})
                            }
                            Err(other) => panic!("{other}"),
                        };
                        let filter_name = filter.unwrap_or("None");
                        reference.check(
                            &format!("routes/{game}/{target:08X}/{offset}/{count}/{filter_name}"),
                            value,
                        );
                    }
                }
            }
        }
        for min_advances in [1000u32, 100_000] {
            let routes =
                frlg_seeds(0x9559_4272, 8, 0, game, min_advances, table, None, NEVER).unwrap();
            reference.check(
                &format!("routes-min/{game}/{min_advances}"),
                route_json(routes),
            );
        }
    }
    reference.finish(8 * (1 + 4 * 3 * 3 * 5 + 2));
}

#[test]
fn cancellation_stops_before_any_result() {
    let error = search_static(
        HIGH,
        Method::One,
        0,
        127,
        false,
        &SearcherFilter::default(),
        &|| true,
        |_| panic!("取消后不应产生结果"),
    );
    assert_eq!(error, Err(frlg_rng::SearchError::Cancelled));
}
