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

/// 开启“命中后更新预校准”时，生成结果与原版 `write_configured_project` 读同一份记录后的输出相同。
#[test]
fn precalibration_matches_original_generator() {
    use frlg_automation::precalibration::{Context, Store};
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
    let cases: [Case; 4] = [
        (
            golbat(),
            RunOptions::default(),
            Entry::Formal,
            &[("seed_ns1", -2), ("frame_ns1", 15), ("seed_ns2", 9)],
            "48882d2e763030a7e73c16becebc301147c5cdd728e5b234c8dfc987ba595376",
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
            "c4da45568722766e8c7e7f6391a0df33498fcc249663e850e7d18c983aa46c70",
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
            "997be56498270f6a528e87d457dad9a0bc623729841d73ad2cd172888fa682cf",
        ),
        (
            golbat(),
            RunOptions::default(),
            Entry::Formal,
            &[],
            "c6f0996836681006f4019bb22c96e87b8901b464eecd91bfba72f45576423545",
        ),
    ];
    for (index, (req, mut options, entry, values, expected)) in cases.into_iter().enumerate() {
        options.update_precalibration = true;
        let plan = search_best_plan(&req, &|| false).unwrap();
        let summary = PlanSummary::from_plan(&plan).unwrap();
        let context = Context::for_run(&summary, &options, entry).unwrap();
        let store = Store::new(dir.join(format!("store-{index}.json")));
        if !values.is_empty() {
            store.update(&context, values).unwrap();
        }
        let loaded = store.read(&context).unwrap();
        let out = dir.join(index.to_string());
        let project = frlg_automation::project::write_project_with(
            &package,
            &out,
            entry,
            &summary,
            &options,
            json!({}),
            Some((&context, loaded.as_ref())),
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
