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
            for body in [
                json!({}),
                json!({"height": [0, 255]}),
                json!({"weight": [0, 255]}),
            ] {
                let size_filter = body != json!({});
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
    let config = HuntConfig::normalize(json!({"scripts":{"advance":""}})).unwrap();
    assert_ne!(
        check(&config, &FrozenScripts::new(), "advance"),
        Some(ReadinessCheckStatus::Missing)
    );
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
            let config = HuntConfig::normalize(json!({"starterAuto":starter,"transitionReserve":1,"scripts":{"transition":"过场.txt"}})).unwrap();
            let result = hunt_preflight(&HuntPreflight {
                request: &PreflightRequest::default(),
                devices,
                config: &config,
                version: GameVersion::Bd,
                template: Some(seed(kind)),
                transition_template: Some(seed(SeedKind::Transition)),
                scripts: &FrozenScripts::new(),
                estimated_delay: Some(1),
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
