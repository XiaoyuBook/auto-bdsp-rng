//! 需要用户安装的 2.0 脚本包（0.0.3）的整份文件对拍。脚本包不随仓库分发，
//! 设置环境变量 `FRLG_SCRIPT_PACKAGE` 指向包内 `files` 目录后才会执行，否则跳过。
//!
//! 期望值是原版 frlg-auto-rng 提交 `5a5383ff2260` 的 `write_configured_project`
//! 生成的 `main.ecs`（换行统一为 LF）的 SHA-256，由 [`configured_main`] 对拍。
//! 完整工程另与归档版 auto-poke-rng `8bf1096` 在同一份原版输出上套用
//! `add_summary_shiny_actions`、`configure_shiny_policy` 的结果逐文件对拍。

use std::path::PathBuf;

use frlg_automation::project::{
    Entry, PlanSummary, ReverseExpansion, RunOptions, configured_main, write_project,
};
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
        let text = configured_main(&package, entry, &summary, &options, None).unwrap();
        assert_eq!(sha(text.as_bytes()), expected, "第 {index} 项");
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// FR-14、FR-19：完整工程的入口与 17、18、20 号库，与归档版 `8bf1096` 在原版 `5a5383f` 输出上
/// 套用能力页出闪处理和野生闪光策略后的文件逐字节相同。定点路线只改入口；定点可抓捕目标
/// 另把 18、20 号库换成与野生相同的抓捕补丁（FR-26），其余库保持原样（CRLF）。
#[test]
fn generated_project_matches_archive_shiny_policy() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过闪光策略对拍");
        return;
    };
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
    const WILD_LIBS: [&str; 3] = [
        "ad07211c9d93854aa2b9036cdaaa67e71ffc29c855236608fb080f4ac1875e8a",
        "54f23a4f57bd57b1ab46b30d0d342ce1ddab3571f064a9a776b6656696a8ceb0",
        "89f59989dff2319f4d0e064ffb7b63e774e24e3230c6b2449bb9302e29dfe4c0",
    ];
    const PACKAGE_LIBS: [&str; 3] = [
        "12255947c499b75c78d5ac1622e4769267a1e3b4b88f5b292e3c51a7efdc2a93",
        "695119eff055742f371f7a2c4f4449a1c107b1a26d513dfc30ff531dc6ccb795",
        "0c16e5a4ffc39cb90769bdff2f537dea11d5fcba542490f7560fb9ba759ae22f",
    ];
    let cases = [
        (
            golbat(),
            RunOptions::default(),
            Entry::Formal,
            "69b33ffdbd80935d94c8dcde5bdf4219e007fa262481bcf34e6e18344880445e",
            WILD_LIBS,
        ),
        (
            golbat(),
            RunOptions::default(),
            Entry::Timeline,
            "002692e8771a96416600f77031ed79fbc27bccc5c7b4d6765a11d0d684a20028",
            WILD_LIBS,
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
            "284f724d566dbc8b527c0f42066fb2f3c006c4bad6adc0a81ae1cc15c42d1962",
            PACKAGE_LIBS,
        ),
        // FR-26：定点超梦经 18 号库投球，18、20 号库与野生补丁逐字节相同，17 号库与入口不变。
        (
            request(
                "fr_nx", "Static 1", "Legend", "", "Mewtwo", "7422", 25296, None,
            ),
            RunOptions {
                record_shiny_video: true,
                ..RunOptions::default()
            },
            Entry::Formal,
            "9789494cad6220677bfbf16f3b68c55954b7dcf57bc7c175d2a2873d486144b9",
            [PACKAGE_LIBS[0], WILD_LIBS[1], WILD_LIBS[2]],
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
            "47f3b48b415eb50bacaf5daa4f8dee4a78418c98f61eccb6c9a2f2df09ceffb3",
            WILD_LIBS,
        ),
    ];
    for (index, (req, options, entry, main, libs)) in cases.into_iter().enumerate() {
        let plan = search_best_plan(&req, &|| false).unwrap();
        let summary = PlanSummary::from_plan(&plan).unwrap();
        let out = std::env::temp_dir().join(format!(
            "frlg-shiny-policy-test-{}-{index}",
            std::process::id()
        ));
        let project = write_project(&package, &out, entry, &summary, &options, json!({})).unwrap();
        assert_eq!(
            sha(&std::fs::read(&project.main).unwrap()),
            main,
            "第 {index} 项入口"
        );
        for (name, expected) in frlg_automation::shiny_policy::LIB_FILES.iter().zip(libs) {
            assert_eq!(
                sha(&std::fs::read(out.join(name)).unwrap()),
                expected,
                "第 {index} 项 {name}"
            );
        }
        let overrides = &project.manifest["runtime_overrides"]["non_target_shiny"];
        if summary.is_wild() {
            assert_eq!(overrides["policy"], "GUI_NON_TARGET_SHINY_POLICY_V2");
            assert_eq!(overrides["routes"], "wild");
            assert_eq!(overrides["files"]["main.ecs"], main);
        } else if summary.species_id == 150 {
            assert_eq!(overrides["routes"], "static_capture");
            assert!(overrides["files"]["lib/17_获取_野生目标.ecs"].is_null());
        } else {
            assert!(overrides.is_null());
        }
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
        let text = configured_main(
            &package,
            entry,
            &summary,
            &options,
            Some((&context, &scope, loaded.as_ref())),
        )
        .unwrap();
        assert_eq!(sha(text.as_bytes()), expected, "预校准第 {index} 组");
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
        let text = configured_main(&package, entry, &summary, &options, None).unwrap();
        assert_eq!(sha(text.as_bytes()), expected, "第 {index} 项");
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
