//! 用户参数与原版生成器逐项对拍。
//!
//! `fixtures/user-values-reference.json` 由原版 frlg-auto-rng 提交 `5a5383ff2260`
//! （与脚本包 0.0.3 同源）的 `plan_to_user_values`、`reverse_expansion_to_ecs_values`
//! 和出闪策略参数生成：13 个方案 × 5 组选项，含 15 个校验错误。

use frlg_automation::project::{
    PlanSummary, ReverseExpansion, RunOptions, advanced_values, configure_template, user_values,
};
use serde_json::{Map, Value, json};

fn summary(plan: &Value) -> PlanSummary {
    let request = &plan["request"];
    PlanSummary {
        game: request["game"].as_str().unwrap().into(),
        method: request["method"].as_str().unwrap().into(),
        category: request["category"].as_str().unwrap().into(),
        location: request["location"].as_str().unwrap().into(),
        species_id: frlg_rng::data::species_id(request["pokemon"].as_str().unwrap()).unwrap()
            as u16,
        seed: plan["initial_seed"]["seed"].as_str().unwrap().into(),
        advances: plan["initial_seed"]["advances"].as_u64().unwrap(),
        seed_mode: plan["execution"]["seed_mode"].as_u64().unwrap() as u8,
        can_start: plan["route_support"]["can_start"].as_bool().unwrap(),
        route_summary: plan["route_support"]["summary"].as_str().unwrap().into(),
    }
}

fn options(raw: &Value) -> RunOptions {
    let flag = |k: &str| raw[k].as_bool().unwrap_or(false);
    let num = |k: &str, d: i64| raw[k].as_i64().unwrap_or(d);
    let three = |k: &str| -> [i64; 3] { std::array::from_fn(|i| raw[k][i].as_i64().unwrap()) };
    RunOptions {
        nx_model: raw["nx_model"].as_i64(),
        paralysis: flag("paralysis"),
        false_swipe: flag("false_swipe"),
        continue_capture_after_shiny: flag("continue_capture_after_shiny"),
        seed_startup_scheme: num("seed_startup_scheme", 0),
        japanese_starter: flag("japanese_starter"),
        seed_calibration_scheme: num("seed_calibration_scheme", 0),
        item_rng_mode: flag("item_rng_mode"),
        party_empty_slots: num("party_empty_slots", 1),
        debug_log_output: num("debug_log_output", 1),
        frame_parity_scheme: num("frame_parity_scheme", 1),
        reverse_expansion: raw
            .get("reverse_expansion_layers")
            .map(|layers| ReverseExpansion {
                layers: layers.as_i64().unwrap(),
                seed_tolerances: three("reverse_expansion_seed_tolerances"),
                frame_half_widths: three("reverse_expansion_frame_half_widths"),
            }),
        togepi_seed_reverse_frame_half_width: raw["togepi_seed_reverse_frame_half_width"].as_i64(),
        record_shiny_video: flag("record_shiny_video"),
        stop_on_non_target_shiny: raw["stop_on_non_target_shiny"].as_bool().unwrap_or(true),
        ..RunOptions::default()
    }
}

fn as_map(values: Vec<(&'static str, frlg_automation::project::EcsLiteral)>) -> Value {
    Value::Object(
        values
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_json()))
            .collect::<Map<_, _>>(),
    )
}

#[test]
fn user_values_match_original_generator() {
    let path = format!(
        "{}/tests/fixtures/user-values-reference.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let rows: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(rows.len(), 65);
    for row in &rows {
        let plan = summary(&row["plan"]);
        let opts = options(&row["options"]);
        let actual = match (user_values(&plan, &opts), advanced_values(&plan, &opts)) {
            (Ok(user), Ok(advanced)) => {
                json!({ "user": as_map(user), "advanced": as_map(advanced) })
            }
            (Err(error), _) | (_, Err(error)) => json!({ "error": error }),
        };
        let expected = match row.get("error") {
            Some(error) => json!({ "error": error }),
            None => json!({ "user": row["user"], "advanced": row["advanced"] }),
        };
        assert_eq!(actual, expected, "{}", row["id"]);
    }
}

#[test]
fn configure_replaces_only_declared_assignments_like_the_original() {
    let template = "\
# 头部
$游戏版本文本 = \"叶绿\"
$Seed模式 = 3
$NX机型 = 2
$Seed启动方案 = 1


    $目标Seed = \"0000\"
$目标消耗帧 = 1
$目标宝可梦名称 = \"哈克龙\"
$目标全国图鉴编号 = 1
$静态或野生 = \"野生\"
$宝可梦遭遇方法 = \"冲浪\"
$宝可梦遭遇地点 = \"x\"
$麻痹 = 1
$点到为止 = 1
$出闪后继续抓捕 = 1
$道具乱数模式 = 1
$队伍空位数量 = 3
# ============================进阶设置
$出闪录像 = 1
$非目标闪光停止 = 0
$目标消耗帧 = 99

$HOME_BUFFER稳定低分自适应 = 1
";
    let plan = PlanSummary {
        game: "fr_nx".into(),
        method: "Static 1".into(),
        category: "Starter".into(),
        location: String::new(),
        species_id: 4,
        seed: "7422".into(),
        advances: 25296,
        seed_mode: 0,
        can_start: true,
        route_summary: String::new(),
    };
    let configured = configure_template(template, &plan, &RunOptions::default()).unwrap();
    // 原版正则的 `^\s*` 会吞掉目标 Seed 之前的空行与缩进；进阶区的同名变量不改。
    assert!(configured.contains("$Seed启动方案 = 0\n$目标Seed = \"7422\"\n$目标消耗帧 = 25296\n"));
    assert!(configured.contains("$游戏版本文本 = \"火红\""));
    assert!(configured.contains("$出闪录像 = 0\n$非目标闪光停止 = 0\n$目标消耗帧 = 99\n"));
    let blocked = PlanSummary {
        can_start: false,
        route_summary: "原因".into(),
        ..plan
    };
    assert!(
        configure_template(template, &blocked, &RunOptions::default())
            .unwrap_err()
            .ends_with("原因")
    );
}

/// FR-08：HOME_BUFFER 稳定低分自适应开关总是按选项写入唯一一处赋值，与母本原值无关；
/// 缺失或重复时拒绝生成。
#[test]
fn home_buffer_adaptive_switch_is_written_from_the_option() {
    let base = "\
$游戏版本文本 = \"火红\"
$Seed模式 = 0
$NX机型 = 1
$Seed启动方案 = 0
$目标Seed = \"0000\"
$目标消耗帧 = 1
$目标宝可梦名称 = \"\"
$目标全国图鉴编号 = 1
$静态或野生 = \"静态\"
$宝可梦遭遇方法 = \"草丛\"
$宝可梦遭遇地点 = \"\"
$麻痹 = 0
$点到为止 = 0
$出闪后继续抓捕 = 0
$道具乱数模式 = 0
$队伍空位数量 = 1
# ============================进阶设置
$出闪录像 = 0
$非目标闪光停止 = 0
";
    let plan = PlanSummary {
        game: "fr_nx".into(),
        method: "Static 1".into(),
        category: "Starter".into(),
        location: String::new(),
        species_id: 4,
        seed: "7422".into(),
        advances: 25296,
        seed_mode: 0,
        can_start: true,
        route_summary: String::new(),
    };
    for mother in [0, 1] {
        for enabled in [false, true] {
            let template = format!("{base}\n$HOME_BUFFER稳定低分自适应 = {mother}\n# 尾\n");
            let options = RunOptions {
                home_buffer_adaptive_threshold: enabled,
                ..RunOptions::default()
            };
            let configured = configure_template(&template, &plan, &options).unwrap();
            // 只改这一行，前面的空行保留。
            assert!(
                configured.ends_with(&format!(
                    "\n\n$HOME_BUFFER稳定低分自适应 = {}\n# 尾\n",
                    u8::from(enabled)
                )),
                "母本 {mother} 开关 {enabled}"
            );
        }
    }
    let missing = configure_template(base, &plan, &RunOptions::default()).unwrap_err();
    assert!(missing.contains("实际为 0 次"), "{missing}");
    let twice = format!("{base}$HOME_BUFFER稳定低分自适应 = 0\n$HOME_BUFFER稳定低分自适应 = 0\n");
    let duplicated = configure_template(&twice, &plan, &RunOptions::default()).unwrap_err();
    assert!(duplicated.contains("实际为 2 次"), "{duplicated}");
}

/// FR-04：按脚本自己的“目标帧 − N”下界判断能否执行。0.0.3 的 N 为 100：0 与 99 拒绝，100 通过；
/// 超过 TV 阈值时改看 TV 下界。
#[test]
fn search_window_follows_the_package_lower_bound() {
    use frlg_automation::project::check_search_window;
    let script = "$最小消耗帧 = $目标消耗帧 - 100\n$最小TV消耗帧 = $目标消耗帧 - 1000\n$TV进入阈值 = 14400\n";
    for advances in [0, 1, 50, 99] {
        let error = check_search_window(script, advances).unwrap_err();
        assert!(error.contains("小于 100"), "{error}");
    }
    for advances in [100, 101, 3000, 14400, 14401, 100_000] {
        check_search_window(script, advances).unwrap();
    }
    // 属性：下界 N 任取，恰好在 N 处由拒绝变为通过。
    for margin in [1u64, 7, 100, 500, 999] {
        let script = format!("$最小消耗帧 = $目标消耗帧 - {margin}\n");
        assert!(check_search_window(&script, margin - 1).is_err());
        check_search_window(&script, margin).unwrap();
    }
    // TV 阈值较低时，超过阈值的目标按 TV 下界判断。
    let tv =
        "$最小消耗帧 = $目标消耗帧 - 100\n$最小TV消耗帧 = $目标消耗帧 - 1000\n$TV进入阈值 = 500\n";
    assert!(
        check_search_window(tv, 900)
            .unwrap_err()
            .contains("TV 路线")
    );
    check_search_window(tv, 1000).unwrap();
    // 其他写法不检查。
    check_search_window("$最小消耗帧 = 0\n", 0).unwrap();
}

/// FR-11：按目标决定哪些运行选项有效，无效的旧值在生成前清掉；日版只开放搜索。
#[test]
fn run_support_follows_the_target_and_clears_hidden_options() {
    use frlg_automation::project::{CAPTURE_REQUIREMENT_SPECIES, run_support};
    let base = PlanSummary {
        game: "fr_nx".into(),
        method: "All Wild Methods".into(),
        category: "Grass".into(),
        location: "Cerulean Cave 1F".into(),
        species_id: 42,
        seed: "7422".into(),
        advances: 25296,
        seed_mode: 0,
        can_start: true,
        route_summary: String::new(),
    };
    let stale = RunOptions {
        paralysis: true,
        false_swipe: true,
        item_rng_mode: true,
        party_empty_slots: 3,
        ..RunOptions::default()
    };
    let wild = run_support(&base);
    assert!(wild.can_run && wild.capture_options && wild.item_rng_mode);
    assert_eq!(stale.applicable(&wild), stale);
    for species in 1..=386u16 {
        let plan = PlanSummary {
            method: "Static 1".into(),
            category: "Legend".into(),
            location: String::new(),
            species_id: species,
            ..base.clone()
        };
        let support = run_support(&plan);
        let capture = CAPTURE_REQUIREMENT_SPECIES.contains(&species);
        assert_eq!(support.capture_options, capture, "{species}");
        assert!(!support.item_rng_mode);
        let options = stale.applicable(&support);
        assert_eq!((options.paralysis, options.false_swipe), (capture, capture));
        assert_eq!(
            (options.item_rng_mode, options.party_empty_slots),
            (false, 1)
        );
        // 清理后的选项对定点目标总能通过生成器的检查。
        frlg_automation::project::user_values(&plan, &options).unwrap();
    }
    // 野生 → 定点 → 野生：清掉的只是本次生成用的副本，原选项不变。
    assert!(stale.item_rng_mode);
    for game in ["fr_jpn_nx", "lg_jpn_nx2"] {
        let support = run_support(&PlanSummary {
            game: game.into(),
            ..base.clone()
        });
        assert!(!support.can_run);
        assert!(support.reason.unwrap().contains("日版目前只支持搜索"));
    }
    let blocked = run_support(&PlanSummary {
        can_start: false,
        route_summary: "路线说明".into(),
        ..base
    });
    assert_eq!(
        (blocked.can_run, blocked.reason.as_deref()),
        (false, Some("路线说明"))
    );
}

fn golbat_summary() -> PlanSummary {
    PlanSummary {
        game: "fr_nx".into(),
        method: "All Wild Methods".into(),
        category: "Grass".into(),
        location: "Cerulean Cave 1F".into(),
        species_id: 42,
        seed: "7422".into(),
        advances: 25296,
        seed_mode: 0,
        can_start: true,
        route_summary: String::new(),
    }
}

/// FR-36：写进脚本的整数不能超出 32 位有符号范围（脚本按该范围解析，更大的值回绕成负数），
/// 文字不能含换行等控制字符（否则会断开赋值、注入新语句）。用户参数与进阶参数共用这一检查。
#[test]
fn ecs_values_reject_wrapping_integers_and_control_characters() {
    use frlg_automation::project::{EcsLiteral, ReverseExpansion};
    // 属性：整数恰在 ±i32::MAX 处由接受变为拒绝。
    for (n, ok) in [
        (0i64, true),
        (i64::from(i32::MAX), true),
        (-i64::from(i32::MAX), true),
        (i64::from(i32::MAX) + 1, false),
        (3_000_000_000, false),
        (5_000_000_000, false),
        (i64::MIN, false),
    ] {
        assert_eq!(EcsLiteral::Int(n).check("x").is_ok(), ok, "{n}");
    }
    // 属性：任一控制字符都拒绝，普通文字（含引号与反斜杠，渲染时转义）接受。
    for ch in ['\n', '\r', '\t', '\0', '\u{7f}', '\u{85}'] {
        let text = format!("x{ch}$出闪录像 = 1");
        assert!(EcsLiteral::Text(text).check("x").is_err(), "{ch:?}");
    }
    assert!(EcsLiteral::Text("尼比\"道馆\\".into()).check("x").is_ok());

    // 评审反例 1：直接指定的野生地点带换行。
    let mut summary = golbat_summary();
    summary.location = "x\n$出闪录像 = 1".into();
    let error = user_values(&summary, &RunOptions::default()).unwrap_err();
    assert!(error.contains("控制字符"), "{error}");
    // 评审反例 2：目标帧数与扩窗参数超过 i32::MAX，eligibility 与 run 都在这里拒绝。
    let mut summary = golbat_summary();
    summary.advances = 3_000_000_000;
    assert!(
        user_values(&summary, &RunOptions::default())
            .unwrap_err()
            .contains("整数范围")
    );
    let options = RunOptions {
        reverse_expansion: Some(ReverseExpansion {
            layers: 1,
            seed_tolerances: [5_000_000_000, 1, 1],
            frame_half_widths: [1, 1, 1],
        }),
        ..RunOptions::default()
    };
    assert!(
        advanced_values(&golbat_summary(), &options)
            .unwrap_err()
            .contains("整数范围")
    );
    let options = RunOptions {
        togepi_seed_reverse_frame_half_width: Some(i64::from(i32::MAX) + 1),
        ..RunOptions::default()
    };
    assert!(advanced_values(&golbat_summary(), &options).is_err());
}
