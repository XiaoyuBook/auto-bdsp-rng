//! 需要用户安装的 2.0 脚本包（0.0.3）的整份文件对拍。脚本包不随仓库分发，
//! 设置环境变量 `FRLG_SCRIPT_PACKAGE` 指向包内 `files` 目录后才会执行，否则跳过。
//!
//! 期望值是原版 frlg-auto-rng 提交 `5a5383ff2260` 的 `write_configured_project`
//! 生成的 `main.ecs`（换行统一为 LF）的 SHA-256。

use std::path::PathBuf;

use frlg_automation::project::{Entry, PlanSummary, ReverseExpansion, RunOptions, write_project};
use frlg_rng::planner::{PlanRequest, search_best_plan};
use serde_json::json;
use sha2::{Digest, Sha256};

fn package() -> Option<PathBuf> {
    std::env::var_os("FRLG_SCRIPT_PACKAGE").map(PathBuf::from)
}

#[allow(clippy::too_many_arguments)]
fn request(
    game: &str,
    method: &str,
    category: &str,
    location: &str,
    pokemon: &str,
    seed: &str,
    advances: i64,
    mode: Option<i64>,
) -> PlanRequest {
    PlanRequest {
        game: game.into(),
        sid: 38448,
        method: method.into(),
        category: category.into(),
        location: location.into(),
        pokemon: pokemon.into(),
        min_advances: 3000,
        direct_mode: true,
        direct_seed: Some(seed.into()),
        direct_advances: Some(advances),
        seed_mode: mode,
        ..PlanRequest::default()
    }
}

#[test]
fn generated_main_matches_original_generator() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过整份文件对拍");
        return;
    };
    let cases = [
        (
            request(
                "fr_nx",
                "All Wild Methods",
                "Grass",
                "Cerulean Cave 1F",
                "Golbat",
                "7422",
                25296,
                None,
            ),
            RunOptions::default(),
            Entry::Formal,
            "a27385208696cf5ac2aa4794a8d3e8e265590dec62a94f80326c09488d951169",
        ),
        (
            request(
                "lg_nx2",
                "Static 1",
                "Starter",
                "",
                "Charmander",
                "F493",
                5000,
                Some(0),
            ),
            RunOptions {
                paralysis: true,
                record_shiny_video: true,
                debug_log_output: 0,
                ..RunOptions::default()
            },
            Entry::Timeline,
            "49fb4c1815ffe145304f3ebc2d7d656e02c6b4f97f3188d20f8cd9807394a609",
        ),
        (
            request(
                "fr_nx",
                "All Wild Methods",
                "SuperRod",
                "Safari Zone Center",
                "Dratini",
                "7422",
                20000,
                None,
            ),
            RunOptions {
                item_rng_mode: true,
                party_empty_slots: 2,
                reverse_expansion: Some(ReverseExpansion {
                    layers: 2,
                    seed_tolerances: [1, 2, 3],
                    frame_half_widths: [10, 20, 30],
                }),
                ..RunOptions::default()
            },
            Entry::Formal,
            "f21826cd876e692bd929d701870be8ca9d8f20267489204d67fa9ae2ac609eef",
        ),
    ];
    for (index, (req, options, entry, expected)) in cases.into_iter().enumerate() {
        let plan = search_best_plan(&req, &|| false).unwrap();
        let summary = PlanSummary::from_plan(&plan).unwrap();
        let out =
            std::env::temp_dir().join(format!("frlg-project-test-{}-{index}", std::process::id()));
        let project = write_project(&package, &out, entry, &summary, &options, json!({})).unwrap();
        let text = std::fs::read_to_string(&project.main).unwrap();
        let digest: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(digest, expected, "第 {index} 项");
        let _ = std::fs::remove_dir_all(&out);
    }
}

/// 开启“命中后更新预校准”时，生成结果与原版 `5a5383f` 的 `write_configured_project` 读同一份记录后的
/// 输出相同，只是完整命中标记换成 `c99cba4` 的 V=2 标记头（带 `PARITY`、`GIFT`，见 FR-05）。
/// 记录都由方案 1 的运行写入；方案 0 的运行只沿用 Seed，不读方案 1 的帧值。
#[test]
fn precalibration_matches_original_generator() {
    use frlg_automation::precalibration::{Context, FrameScope, Store};
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过预校准对拍");
        return;
    };
    let dir = std::env::temp_dir().join(format!("frlg-precal-ref-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let golbat = || {
        request(
            "fr_nx",
            "All Wild Methods",
            "Grass",
            "Cerulean Cave 1F",
            "Golbat",
            "7422",
            25296,
            None,
        )
    };
    type Case = (
        PlanRequest,
        RunOptions,
        Entry,
        &'static [(&'static str, i64)],
        &'static str,
    );
    let cases: [Case; 5] = [
        (
            golbat(),
            RunOptions::default(),
            Entry::Formal,
            &[("seed_ns1", -2), ("frame_ns1", 15), ("seed_ns2", 9)],
            "94a9e0210dfd2515b4eb37900a5fb0a261c0ac5bce9fe9ec6af37d08f4a29f7b",
        ),
        (
            request(
                "lg_nx2",
                "Static 1",
                "Starter",
                "",
                "Charmander",
                "F493",
                5000,
                Some(0),
            ),
            RunOptions::default(),
            Entry::Timeline,
            &[("seed_ns2", 3), ("frame_ns2", -7)],
            "f177ef8231a14d0cd35bd1c558976fced43ef61d3f412f5a73f7dca1e07701ab",
        ),
        (
            request(
                "fr_nx", "Static 1", "Legend", "", "Mewtwo", "7422", 20000, None,
            ),
            RunOptions {
                seed_startup_scheme: 1,
                ..RunOptions::default()
            },
            Entry::Formal,
            // 正式版普通定点不沿用帧修正，只写 Seed。
            &[("seed_ns1", 5), ("frame_ns1", 99)],
            "ef5c918d203142aacc289e1a5c438cdf81669582091533cbc1c903e5632b7f09",
        ),
        (
            golbat(),
            RunOptions::default(),
            Entry::Formal,
            &[],
            "0e5ff10cd98f3c4295ab548136cdde4c5a67aa5a4ff3034d01ab641fb2daeed5",
        ),
        (
            golbat(),
            RunOptions {
                frame_parity_scheme: 0,
                ..RunOptions::default()
            },
            Entry::Formal,
            &[("seed_ns1", -2), ("frame_ns1", 15)],
            "8193d22f6e1a80aa47e8319eedaf24c56ebffd4f9442ed6e70f016613d3a4956",
        ),
    ];
    let written_by = FrameScope {
        effective_parity_scheme: 1,
        mystery_gift_enabled: false,
    };
    for (index, (req, mut options, entry, values, expected)) in cases.into_iter().enumerate() {
        options.update_precalibration = true;
        let plan = search_best_plan(&req, &|| false).unwrap();
        let summary = PlanSummary::from_plan(&plan).unwrap();
        let context = Context::for_run(&summary, &options, entry).unwrap();
        let scope = FrameScope::for_run(&options).unwrap();
        let store = Store::new(dir.join(format!("store-{index}.json")));
        if !values.is_empty() {
            store.update(&context, Some(&written_by), values).unwrap();
        }
        let loaded = store.read(&context, &scope).unwrap();
        let out = dir.join(index.to_string());
        let project = frlg_automation::project::write_project_with(
            &package,
            &out,
            entry,
            &summary,
            &options,
            json!({}),
            Some((&context, &scope, loaded.as_ref())),
        )
        .unwrap();
        let text = std::fs::read_to_string(&project.main).unwrap();
        let digest: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(digest, expected, "预校准第 {index} 组");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// FR-08：两个入口 × HOME_BUFFER 稳定低分自适应开关，与原版生成结果逐字节相同。
/// 原版对母本开关为 1 的变体给出同样的四个摘要，开关值只取决于选项。
#[test]
fn home_buffer_adaptive_switch_matches_original_generator() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过整份文件对拍");
        return;
    };
    let plan = search_best_plan(
        &request(
            "fr_nx",
            "All Wild Methods",
            "Grass",
            "Cerulean Cave 1F",
            "Golbat",
            "7422",
            25296,
            None,
        ),
        &|| false,
    )
    .unwrap();
    let summary = PlanSummary::from_plan(&plan).unwrap();
    let cases = [
        (
            Entry::Formal,
            false,
            "a27385208696cf5ac2aa4794a8d3e8e265590dec62a94f80326c09488d951169",
        ),
        (
            Entry::Formal,
            true,
            "10aef4c2a309c43604b4a2b10c505d96e913f0d2a0eccbb66cee02598a8f61d5",
        ),
        (
            Entry::Timeline,
            false,
            "18e8b99e1c9a7154ed8bf262e5d0ddf2cf0da88f8580d1628ba4f72e7b44f335",
        ),
        (
            Entry::Timeline,
            true,
            "543a7b26ac6f886becfd61b08998fcc92d1a042e6f7fd3f378adb013fbe8afd5",
        ),
    ];
    for (index, (entry, enabled, expected)) in cases.into_iter().enumerate() {
        let options = RunOptions {
            home_buffer_adaptive_threshold: enabled,
            ..RunOptions::default()
        };
        let out = std::env::temp_dir().join(format!(
            "frlg-home-buffer-test-{}-{index}",
            std::process::id()
        ));
        let project = write_project(&package, &out, entry, &summary, &options, json!({})).unwrap();
        let text = std::fs::read_to_string(&project.main).unwrap();
        let digest: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(digest, expected, "第 {index} 项");
        let _ = std::fs::remove_dir_all(&out);
    }
}

/// 指纹与原版 `inspect_script_corpus` 相同：0.0.3 包为 33 个文件、已登记。
#[test]
fn script_corpus_matches_original_fingerprint() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过指纹对拍");
        return;
    };
    let corpus = frlg_automation::package::script_corpus(&package).unwrap();
    assert_eq!(
        corpus.count,
        frlg_automation::package::EXPECTED_SCRIPT_FILE_COUNT
    );
    assert_eq!(
        corpus.sha256,
        "b4bef3a3fe178bb37eb6b66adada6bd1113a8f81d4efb8248143b1a62062f2e7"
    );
    assert_eq!(corpus.version, Some("0.0.3"));
}
