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
fn spec09_both_sync_start_modes_check_switch_and_hit_slots() {
    for mode in ["sync", "noSync"] {
        let config =
            HuntConfig::normalize(json!({"syncMode": mode, "syncNature": NATURES[0]})).unwrap();
        for slot in ["sync_switch", "sync_shiny"] {
            assert_eq!(
                check(&config, &FrozenScripts::new(), slot),
                Some(ReadinessCheckStatus::Missing)
            );
            let script =
                FrozenScript::compile(&ScriptBundle::standalone("同步.ecs", "WAIT 1")).unwrap();
            let scripts = FrozenScripts::from([(slot.into(), script)]);
            assert_ne!(
                check(&config, &scripts, slot),
                Some(ReadinessCheckStatus::Missing)
            );
        }
    }
}
