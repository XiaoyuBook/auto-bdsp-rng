use arbiter::ReadinessCheckStatus;
use bdsp_automation::{
    preflight::{
        DeviceGeneration, HuntPreflight, PreflightDevices, PreflightRequest, hunt_preflight,
    },
    scripts::{FrozenScript, FrozenScripts},
};
use bdsp_config_store::configs::HuntConfig;
use bdsp_rng::species::{GameVersion, NATURES};
use ecs_runtime::ScriptBundle;
use serde_json::json;

#[test]
fn spec20_ignores_the_legacy_record_asset() {
    for (value, expected) in [
        (json!({}), true),
        (json!({"autoRecordOnShiny": false}), false),
    ] {
        for old in [json!(null), json!("missing.ecs"), json!(42)] {
            let mut input = value.clone();
            input["scripts"] = json!({"record": old, "shiny": "shiny.ecs"});
            let saved = serde_json::to_value(HuntConfig::normalize(input).unwrap()).unwrap();
            assert_eq!(saved["autoRecordOnShiny"], expected);
            assert!(saved["scripts"].get("record").is_none());
            assert_eq!(saved["scripts"]["shiny"], "shiny.ecs");
        }
    }
}

fn check(config: &HuntConfig, scripts: &FrozenScripts, id: &str) -> Option<ReadinessCheckStatus> {
    hunt_preflight(&HuntPreflight {
        request: &PreflightRequest::default(),
        devices: PreflightDevices {
            generation: DeviceGeneration {
                video: 1,
                controller: 2,
            },
            video_size: Some((16, 16)),
            controller_ready: true,
            ocr_ready: true,
        },
        config,
        version: GameVersion::Bd,
        template: None,
        transition_template: None,
        scripts,
        estimated_delay: Some(1),
        delay_update_issue: None,
        existing_seed: None,
    })
    .items
    .into_iter()
    .find(|item| item.id == id)
    .map(|item| item.status)
}

#[test]
fn spec02_zero_reserve_does_not_require_a_transition_template() {
    for reserve in [0, 1, 500, 100_000] {
        let config = HuntConfig::normalize(json!({
            "transitionReserve": reserve, "scripts": {"transition": "transition.ecs"}
        }))
        .unwrap();
        assert_eq!(
            check(&config, &FrozenScripts::new(), "transitionConfig").is_some(),
            reserve > 0
        );
        assert_eq!(
            check(&config, &FrozenScripts::new(), "transition").is_some(),
            reserve > 0
        );
    }
}

#[test]
fn spec09_six_slots_support_both_sync_start_modes() {
    for mode in ["sync", "noSync"] {
        for legacy in [false, true] {
            let mut input = json!({"syncMode": mode, "syncNature": NATURES[0], "target": {"species":481,"groups":[{}]}});
            if legacy {
                input["scripts"] = json!({"sync_switch":"旧队首.txt", "sync_shiny":"旧撞闪.txt"});
            }
            let config = HuntConfig::normalize(input).unwrap();
            let scripts = FrozenScripts::from([
                (
                    "seed".into(),
                    compile("BDSP测种.txt", include_str!("../../../script/BDSP测种.txt")),
                ),
                (
                    "advance".into(),
                    compile("bdsp过帧.txt", include_str!("../../../script/bdsp过帧.txt")),
                ),
                (
                    "shiny".into(),
                    compile("红圣菇测试.txt", "_瞬移精灵槽位 = 1\nA 1"),
                ),
            ]);
            assert_eq!(
                check(&config, &scripts, "advance"),
                Some(ReadinessCheckStatus::Ok)
            );
            assert_eq!(
                check(&config, &scripts, "shiny"),
                Some(ReadinessCheckStatus::Ok)
            );
            for slot in ["sync_switch", "sync_shiny"] {
                assert_eq!(check(&config, &scripts, slot), None);
            }
        }
    }
}

fn compile(name: &str, text: &str) -> FrozenScript {
    FrozenScript::compile(&ScriptBundle::standalone(name, text)).unwrap()
}

#[test]
fn spec09_preflight_checks_only_the_parameters_each_sync_mode_uses() {
    for (mode, enabled) in [("off", false), ("sync", true), ("noSync", true)] {
        for species in [481, 488, 483] {
            for (body, size_filter) in [
                (json!({}), false),
                (json!({"height": [0, 255]}), false),
                (json!({"weight": [0, 255]}), false),
                (json!({"height": [0, 254]}), true),
                (json!({"weight": [1, 255]}), true),
            ] {
                let config = HuntConfig::normalize(json!({
                    "target":{"species":species,"groups":[body]},
                    "syncMode":mode,"syncNature":NATURES[0]
                }))
                .unwrap();
                let scripts = FrozenScripts::from([
                    (
                        "advance".into(),
                        compile("过帧.ecs", "_目标帧数 = 0\nWAIT 1"),
                    ),
                    ("shiny".into(), compile("撞闪.ecs", "WAIT 1")),
                ]);
                for (slot, missing) in [
                    ("advance", enabled && size_filter),
                    ("shiny", enabled && species != 483),
                ] {
                    let expected = if missing {
                        ReadinessCheckStatus::Missing
                    } else {
                        ReadinessCheckStatus::Ok
                    };
                    assert_eq!(
                        check(&config, &scripts, slot),
                        Some(expected),
                        "{mode} {species} {size_filter} {slot}"
                    );
                }
            }
        }
    }
}

#[test]
fn spec09_full_size_range_never_enables_body_filter_or_lead_switch() {
    // SPEC-09: 预检仅在至少一组条件真正收窄身高或体重（非 0..=255 全范围）时才要求 `$精灵切换开关`。
    const SEED: u64 = 0x5EED_0909_2026_1210;
    fn next_u64(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    fn gen_range(state: &mut u64) -> Option<[u8; 2]> {
        match next_u64(state) % 6 {
            0 => None,
            1 => Some([0, 255]),
            2 => Some([0, 254]),
            3 => Some([1, 255]),
            4 => {
                let v = (next_u64(state) % 256) as u8;
                Some([v, v])
            }
            _ => {
                let a = (next_u64(state) % 256) as u8;
                let b = (next_u64(state) % 256) as u8;
                Some([a.min(b), a.max(b)])
            }
        }
    }
    let mut state = SEED;
    let group_json = |height: Option<[u8; 2]>, weight: Option<[u8; 2]>| {
        let mut obj = serde_json::Map::from_iter([("shiny".into(), json!("either"))]);
        if let Some([lo, hi]) = height {
            obj.insert("height".into(), json!([lo, hi]));
        }
        if let Some([lo, hi]) = weight {
            obj.insert("weight".into(), json!([lo, hi]));
        }
        serde_json::Value::Object(obj)
    };
    let narrows = |range: Option<[u8; 2]>| range.is_some_and(|[lo, hi]| lo > 0 || hi < u8::MAX);

    let mut cases: Vec<Vec<(Option<[u8; 2]>, Option<[u8; 2]>)>> = vec![
        // 实机复现反例：配置中残留全范围 [0, 255] 的身高/体重字段。
        vec![(Some([0, 255]), None)],
        vec![(None, Some([0, 255]))],
        vec![(Some([0, 255]), Some([0, 255]))],
        vec![(Some([0, 255]), None), (None, Some([0, 255]))],
        // 边界样本：恰好收窄 1 格或单点区间必须启用体型筛选。
        vec![(Some([0, 254]), None)],
        vec![(Some([1, 255]), None)],
        vec![(None, Some([0, 254]))],
        vec![(None, Some([1, 255]))],
        vec![(Some([0, 0]), None)],
        vec![(None, Some([255, 255]))],
        vec![(Some([0, 255]), None), (None, Some([0, 254]))],
    ];
    for _ in 0..80 {
        let len = 1 + (next_u64(&mut state) % 4) as usize;
        cases.push(
            (0..len)
                .map(|_| (gen_range(&mut state), gen_range(&mut state)))
                .collect(),
        );
    }

    let scripts = FrozenScripts::from([
        (
            "advance".into(),
            compile("过帧.ecs", "_目标帧数 = 0\nWAIT 1"),
        ),
        ("shiny".into(), compile("撞闪.ecs", "_瞬移精灵槽位 = 1\nWAIT 1")),
    ]);

    for (case_idx, groups) in cases.iter().enumerate() {
        let has_narrow_body = groups.iter().any(|&(h, w)| narrows(h) || narrows(w));
        let group_values = groups
            .iter()
            .map(|&(h, w)| group_json(h, w))
            .collect::<Vec<_>>();
        for (mode, sync_enabled) in [("off", false), ("sync", true), ("noSync", true)] {
            for species in [481, 488, 483] {
                let config = HuntConfig::normalize(json!({
                    "target": { "species": species, "groups": group_values },
                    "syncMode": mode,
                    "syncNature": NATURES[0]
                }))
                .unwrap();
                let expected = if sync_enabled && has_narrow_body {
                    ReadinessCheckStatus::Missing
                } else {
                    ReadinessCheckStatus::Ok
                };
                assert_eq!(
                    check(&config, &scripts, "advance"),
                    Some(expected),
                    "seed={SEED:#x} case={case_idx} mode={mode} species={species} groups={groups:?}"
                );
            }
        }
    }
}

#[test]
fn selected_advance_requires_a_compiled_target_parameter() {
    let config = HuntConfig::normalize(json!({"scripts":{"advance":"录屏.txt"}})).unwrap();
    for frozen in [
        None,
        Some(compile(
            "录屏.txt",
            include_str!("../../../script/录屏.txt"),
        )),
        Some(compile("仅注释.txt", "# _目标帧数 = 0\nWAIT 1")),
        Some(compile("仅引用.txt", "WAIT _目标帧数")),
    ] {
        let scripts = frozen
            .into_iter()
            .map(|script| ("advance".into(), script))
            .collect();
        assert_eq!(
            check(&config, &scripts, "advance"),
            Some(ReadinessCheckStatus::Missing)
        );
    }
    // SPEC-05/21：空白、空值和未选路径使用同一等待边界；已选坏脚本不能靠调大等待绕过预检。
    for range in [0u32, 1, 60, 100_000, 1_000_000_000] {
        for wait in [
            range.saturating_sub(1),
            range,
            (range + 1).min(1_000_000_000),
        ] {
            for path in [None, Some(""), Some("  "), Some("missing.ecs")] {
                let config = HuntConfig::normalize(json!({
                    "range":range, "maxWait":wait, "scripts":{"advance":path}
                }))
                .unwrap();
                let expected = if wait < range || path == Some("missing.ecs") {
                    ReadinessCheckStatus::Missing
                } else {
                    ReadinessCheckStatus::Warn
                };
                assert_eq!(
                    check(&config, &FrozenScripts::new(), "advance"),
                    Some(expected)
                );
            }
        }
    }
}

#[test]
fn template_must_fit_in_the_search_region_and_video() {
    use bdsp_actions::blink::{BlinkCaptureConfig, BlinkEntryMode, EyeTemplate};
    use bdsp_actions::vision_ops::pixel::{GrayImage, Rect};
    use bdsp_automation::preflight::{TemplateReadiness, TidPreflight, tid_preflight};
    use bdsp_config_store::{configs::TidConfig, seed_config::SeedKind};

    let pixels = (0..=255).collect();
    let template = EyeTemplate::new(GrayImage::new(16, 16, pixels).unwrap()).unwrap();
    let devices = PreflightDevices {
        generation: DeviceGeneration {
            video: 1,
            controller: 2,
        },
        video_size: Some((64, 64)),
        controller_ready: true,
        ocr_ready: true,
    };
    for (x, y, w, h, expected) in [
        (0, 0, 8, 8, ReadinessCheckStatus::Missing),
        (48, 48, 16, 16, ReadinessCheckStatus::Ok),
        (48, 48, 15, 16, ReadinessCheckStatus::Missing),
        (48, 48, 16, 15, ReadinessCheckStatus::Missing),
        (49, 48, 16, 16, ReadinessCheckStatus::Missing),
        (48, 49, 16, 16, ReadinessCheckStatus::Missing),
    ] {
        let seed = |kind| TemplateReadiness {
            kind,
            template: &template,
            capture: BlinkCaptureConfig {
                region: Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
                threshold: 0.9,
                entry: BlinkEntryMode::Automated,
                timeout_ms: 3000,
            },
        };
        for (kind, starter) in [(SeedKind::Normal, false), (SeedKind::Starter, true)] {
            let config = HuntConfig::normalize(json!({"starterAuto":starter,"starterShinyThresholdSec":5.5,"transitionReserve":1,"scripts":{"transition":"过场.txt"}})).unwrap();
            let result = hunt_preflight(&HuntPreflight {
                request: &PreflightRequest::default(),
                devices,
                config: &config,
                version: GameVersion::Bd,
                template: Some(seed(kind)),
                transition_template: Some(seed(SeedKind::Transition)),
                scripts: &FrozenScripts::new(),
                estimated_delay: Some(1),
                delay_update_issue: None,
                existing_seed: None,
            });
            assert_eq!(
                result
                    .items
                    .iter()
                    .find(|item| item.id == "seedConfig")
                    .unwrap()
                    .status,
                expected,
                "{kind:?} {x},{y} {w}x{h}"
            );
            if !starter {
                assert_eq!(
                    result
                        .items
                        .iter()
                        .find(|item| item.id == "transitionConfig")
                        .unwrap()
                        .status,
                    expected
                );
            }
        }
        let result = tid_preflight(&TidPreflight {
            request: &PreflightRequest::default(),
            devices,
            config: &TidConfig::default(),
            template: Some(seed(SeedKind::Tid)),
            scripts: &FrozenScripts::new(),
        });
        assert_eq!(
            result
                .items
                .iter()
                .find(|item| item.id == "seedConfig")
                .unwrap()
                .status,
            expected
        );
    }
}
