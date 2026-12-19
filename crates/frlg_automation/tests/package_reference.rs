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
