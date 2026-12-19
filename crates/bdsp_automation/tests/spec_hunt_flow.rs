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
fn spec05_readonly_inputs_have_one_entry_declaration() {
    // SPEC-05/09/30：只读名跨入口与库共享。物理写入次数与位置决定准入，互斥分支也会占用同名参数。
    let config = HuntConfig::normalize(json!({
        "target":{"species":481,"groups":[{}]}, "syncMode":"sync","syncNature":NATURES[0]
    }))
    .unwrap();
    for (slot, name) in [("advance", "_目标帧数"), ("shiny", "_瞬移精灵槽位")] {
        let check_entry = |body: &str, library: &str, accepted: bool| {
            let text = format!("IMPORT '库.ecs'\n$局部=1\n{body}\nA 1");
            let mut bundle = ScriptBundle::standalone("入口.ecs", &text);
            bundle.libraries.push((
                "lib/库.ecs".into(),
                ScriptBundle::standalone("库.ecs", library).main,
            ));
            let script = FrozenScript::compile_for_slot(&bundle, slot).unwrap();
            let scripts = FrozenScripts::from([(slot.into(), script)]);
            let expected = if accepted {
                ReadinessCheckStatus::Ok
            } else {
                ReadinessCheckStatus::Missing
            };
            assert_eq!(
                check(&config, &scripts, slot),
                Some(expected),
                "{text} {library}"
            );
        };
        for count in 0..=3 {
            let body = format!("  {name}=+ 001 # 默认值\n").repeat(count);
            check_entry(&body, "FUNC 空\nENDFUNC", count == 1);
            check_entry(&body, &format!("FUNC 库内\n{name}=1\nENDFUNC"), false);
        }
        for rhs in ["- 2147483648", "0", "+ 001", "+2147483647"] {
            check_entry(&format!("{name}={rhs}"), "FUNC 空\nENDFUNC", true);
        }
        for guard in ["0", "1", "1 OR 0", "$局部"] {
            check_entry(
                &format!("IF {guard}\n{name}=1\nELSE\n{name}=2\nENDIF"),
                "FUNC 空\nENDFUNC",
                false,
            );
            check_entry(
                &format!("{name}=1\nIF {guard}\n{name}=2\nENDIF"),
                "FUNC 空\nENDFUNC",
                false,
            );
        }
    }
}

#[test]
fn spec09_inactive_inputs_do_not_block_unrelated_modes() {
    // SPEC-05/09：关闭同步、全范围体型和过场预留为零时，对应开关可作为普通 ECS 表达式执行。
    let shiny = compile(
        "撞闪.ecs",
        "FUNC 槽位: INT\nB 1\nRETURN 1\nENDFUNC\n_瞬移精灵槽位=槽位()",
    );
    for (suffix, bad_switch, bad_underground) in [
        ("$精灵切换开关=0+2", true, false),
        ("FUNC 补帧\n$地下过帧=-1+5\nENDFUNC", false, true),
        ("$精灵切换开关=+ 0\n$地下过帧=+ 001", false, false),
    ] {
        let text = format!("_目标帧数=10\n$精灵切换开关=0\n{suffix}");
        let bundle = ScriptBundle::standalone("过帧.ecs", text);
        let scripts = FrozenScripts::from([
            (
                "advance".into(),
                FrozenScript::compile_for_slot(&bundle, "advance").unwrap(),
            ),
            ("shiny".into(), shiny.clone()),
        ]);
        for mode in ["off", "sync", "noSync"] {
            for species in [481, 488, 483] {
                for height in [254, 255] {
                    for reserve in [0, 10] {
                        let config = HuntConfig::normalize(json!({
                            "target":{"species":species,"groups":[{"height":[0,height]}]},
                            "syncMode":mode,"syncNature":NATURES[0],
                            "transitionReserve":reserve,"scripts":{"transition":"过场.ecs"}
                        }))
                        .unwrap();
                        let switch = mode != "off" && height < 255;
                        for (slot, blocked) in [
                            (
                                "advance",
                                bad_switch && switch || bad_underground && reserve > 0,
                            ),
                            ("shiny", mode != "off" && species != 483),
                        ] {
                            let expected = if blocked {
                                ReadinessCheckStatus::Missing
                            } else {
                                ReadinessCheckStatus::Ok
                            };
                            assert_eq!(
                                check(&config, &scripts, slot),
                                Some(expected),
                                "{mode} {species} {height} {reserve}: {suffix} {slot}"
                            );
                        }
                    }
                }
            }
        }
    }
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

    // SPEC-09：每组分别给出身高、体重的可选闭区间。
    type SizePair = (Option<[u8; 2]>, Option<[u8; 2]>);
    let mut cases: Vec<Vec<SizePair>> = vec![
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
        (
            "shiny".into(),
            compile("撞闪.ecs", "_瞬移精灵槽位 = 1\nWAIT 1"),
        ),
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

// SPEC-01/SPEC-LOOP：按实际执行的脚本、校正次数和首键时刻核对组合。
mod hunt_combinations {
    use super::*;
    use arbiter::{AutomationRunSlot, Clock, RunPermit, StopPlan, VirtualClock};
    use bdsp_actions::{
        blink::{BlinkCaptureConfig, BlinkEntryMode, EyeTemplate},
        controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
        video_hub::{FrameHub, PixelFormat, PlaneLayout, RawFrame, VideoError},
        vision_ops::pixel::{GrayImage, Rect},
    };
    use bdsp_automation::{
        hunt::{
            HuntOcrRegions, HuntPreparation, HuntRunFrozen, HuntRunner, HuntSeedTemplate,
            RoundConfigProvider, StoreRoundConfigProvider,
        },
        ports::{
            AutomationContext, AutomationSink, CaptureWireMode, WorkflowEvent, WorkflowFailure,
        },
        preflight::{TemplateReadiness, prepare_hunt},
    };
    use bdsp_config_store::{
        configs::{ConfigStore, LoopMode, StartPoint},
        delay_store::DelayStore,
        seed_config::SeedKind,
    };
    use bdsp_ledger::{Phase, RoundFrozen, RoundKey, RunLedger, StopCode, StopReport, SyncSource};
    use bdsp_rng::{blink::TimelineConfig, generator::TrainerProfile};
    use std::{
        collections::{HashSet, VecDeque},
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Copy, Debug)]
    struct Case {
        start: StartPoint,
        transition: bool,
        advance: bool,
        noisy: bool,
        timeline: TimelineConfig,
        flash: Option<u64>,
        sync: &'static str,
        rounds: LoopMode,
    }

    const OPEN: [u8; 4] = [0, 0, 255, 255];
    const CLOSED: [u8; 4] = [0, 127, 127, 255];
    const DOUBLE: [u8; 4] = [0, 128, 128, 255];

    // SPEC-03：与归档版 BDSPXorshift 独立生成的黄金输入一致。首列为调用位置，第二列为双眨标记。
    const BLINKS: [(u64, u8); 20] = [
        (80, 1),
        (92, 1),
        (102, 0),
        (124, 0),
        (128, 1),
        (132, 0),
        (151, 0),
        (152, 0),
        (156, 1),
        (159, 1),
        (170, 1),
        (173, 1),
        (174, 0),
        (176, 1),
        (177, 1),
        (186, 1),
        (194, 0),
        (206, 1),
        (208, 1),
        (216, 1),
    ];

    struct Replay {
        clock: Arc<VirtualClock>,
        frames: Mutex<VecDeque<(u64, [u8; 4])>>,
        measured: Mutex<Vec<(u32, u64)>>,
        next_round: RoundFrozen,
        case: Case,
    }

    impl Replay {
        // SPEC-03/SPEC-18：先校验运行器选择的校正模式，再交付录制帧。重复闭眼略改灰度，保留双眨。
        fn load_frames(&self, mode: CaptureWireMode, total: u32, now: u64) {
            let mut frames = self.frames.lock().unwrap();
            assert!(frames.is_empty());
            if mode == CaptureWireMode::Seed {
                assert_eq!(total, 40);
                let golden: serde_json::Value =
                    serde_json::from_str(include_str!("../../test_corpus/rng/blink_40_seed.json"))
                        .unwrap();
                for (i, pair) in golden["frameScores"].as_array().unwrap().iter().enumerate() {
                    let offset = (pair[0].as_f64().unwrap() * 1000.0).round() as u64;
                    let eye = if pair[1].as_f64().unwrap() > 0.9 {
                        OPEN
                    } else {
                        [CLOSED, DOUBLE][i % 2]
                    };
                    frames.push_back((now + 1 + offset, eye));
                }
            } else {
                assert_eq!(mode, CaptureWireMode::Correction);
                assert_eq!(
                    total,
                    if self.case.noisy { 20 } else { 7 },
                    "{:?}",
                    self.case
                );
                for &(adv, double) in &BLINKS[..total as usize] {
                    let at = now + 1_100 + (adv - 80) * 1_017;
                    frames.push_back((at, CLOSED));
                    if double == 1 {
                        frames.push_back((at + 380, DOUBLE));
                    }
                    frames.push_back((at + 750, OPEN));
                }
            }
        }
    }

    impl FrameHub for Replay {
        fn publish(&self, _: Arc<RawFrame>) -> Result<(), VideoError> {
            unreachable!("仅按黄金观测回放")
        }

        fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
            let Some((at, pixels)) = self.frames.lock().unwrap().pop_front() else {
                return Err(VideoError::NoFrames);
            };
            // 取帧时推进到录制时间，保活、脚本和等待都共用这一个单调时钟。
            assert!(self.clock.advance_to(at));
            Ok(Arc::new(RawFrame {
                source_id: "定点组合".into(),
                video_generation: generation,
                frame_id: at,
                frame_seq: at,
                captured_at_ms: at,
                width: 2,
                height: 2,
                pixel_format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 2,
                }],
                bytes: Arc::new(pixels.to_vec()),
            }))
        }
    }

    impl AutomationSink for Replay {
        fn on_event(&self, event: WorkflowEvent) {
            let now = self.clock.now_ms();
            match event {
                WorkflowEvent::RoundStarted { summary } => {
                    // SPEC-17：无限模式在首轮之后改为无可达目标，连续三轮同 Seed 应熔断。
                    assert!(summary.key.round <= 4, "{:?}", self.case);
                    assert_eq!(
                        summary.frozen.script_wait_frames,
                        self.case.flash.unwrap_or(0)
                    );
                }
                WorkflowEvent::CaptureProgress {
                    done: 0,
                    total,
                    mode,
                    ..
                } => self.load_frames(mode, total, now),
                WorkflowEvent::CaptureProgress { done, total, .. } if done == total => {
                    self.measured.lock().unwrap().push((total, now));
                }
                WorkflowEvent::TargetLocked { candidate, .. } => {
                    // SPEC-09：同一 IV 条件不限制体型，不得切换队首或误用另一张表。
                    assert_eq!(candidate.adv, 295, "{:?}", self.case);
                    let source = if self.case.sync == "sync" {
                        SyncSource::Sync
                    } else {
                        SyncSource::NoSync
                    };
                    assert_eq!(candidate.sync_source, Some(source), "{:?}", self.case);
                }
                WorkflowEvent::ProgressUpdated { progress } => {
                    assert_eq!(progress.base_adv, if self.case.noisy { 217 } else { 151 });
                    assert_eq!(progress.trigger_adv, 280);
                    assert_eq!(progress.adv_per_sec.is_none(), self.case.noisy);
                }
                _ => {}
            }
        }
        fn on_log(
            &self,
            _: Phase,
            _: &'static str,
            _: Option<&RoundKey>,
            _: bdsp_automation::ports::AutomationLogLevel,
            _: String,
        ) {
        }
    }

    impl RoundConfigProvider for Replay {
        fn latest_round_params(&self, _: u16, _: bool) -> Result<RoundFrozen, WorkflowFailure> {
            Ok(self.next_round.clone())
        }
        fn record_delay_sample(
            &self,
            _: u16,
            _: bool,
            _: Vec<u32>,
        ) -> Result<(u32, u64), WorkflowFailure> {
            unreachable!("本组关闭反查，不能产生校准样本")
        }
    }

    fn prepare(
        case: Case,
        slot: &AutomationRunSlot,
        controller_gen: u64,
    ) -> (HuntRunFrozen, RunPermit, RoundFrozen) {
        // SPEC-02/SPEC-31：B2.1 记录的达克莱伊目标在 295。固定触发点 280，过场恰好压在预留边界。
        let ivs = [31, 22, 31, 25, 27, 31];
        let delay = 15 - case.flash.unwrap_or(0);
        let config = HuntConfig::normalize(json!({
            // 本组合用例按“入口即采集”的时序排帧，采集前唤醒由 bdsp_actions 的 blink_wake 覆盖。
            "wakeBeforeCapture": false,
            "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs}]},
            "start":case.start,"loop":case.rounds,"range":295,"maxWait":if case.advance {140} else {295},
            "transitionReserve":if case.transition {280} else {0},"shinyThresholdSec":0,
            "transitionConfigId":case.transition.then_some("config_transition_replay.json"),
            "delay":{"strategy":"fixed","base":delay,"nextEstimate":delay,"window":5},
            "syncMode":case.sync,"syncNature":NATURES[0],
            "scripts":{"seed":"seed.txt","shiny":"shiny.txt","advance":case.advance.then_some("advance.txt"),
                "transition":case.transition.then_some("transition.txt")}
        })).unwrap();
        let hit = case
            .flash
            .map_or_else(|| "A 1".to_owned(), |n| format!("_闪帧 = {n}\nA 1"));
        let mut scripts = FrozenScripts::from([
            ("seed".into(), compile("seed.txt", "Y 1")),
            ("shiny".into(), compile("shiny.txt", &hit)),
        ]);
        if case.advance {
            scripts.insert(
                "advance".into(),
                compile(
                    "advance.txt",
                    "_目标帧数 = 0\nIF _目标帧数 == 280\n X 1\nENDIF",
                ),
            );
        }
        if case.transition {
            scripts.insert("transition".into(), compile("transition.txt", "B 1"));
        }
        let seed = HuntSeedTemplate {
            template: EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap(),
            capture: BlinkCaptureConfig {
                region: Rect::full(2, 2),
                threshold: 0.9,
                entry: BlinkEntryMode::Automated,
                timeout_ms: 300_000,
            },
            npc: 0,
            one_pk_npc: case.noisy,
            timeline: case.timeline,
        };
        // SPEC-03：两个模板的采样模式相反，串槽会在首次校正时暴露。
        let transition = case.transition.then(|| seed.clone());
        let seed = if case.transition {
            HuntSeedTemplate {
                one_pk_npc: !case.noisy,
                timeline: TimelineConfig::default(),
                ..seed
            }
        } else {
            seed
        };
        let template = TemplateReadiness {
            kind: SeedKind::Normal,
            template: &seed.template,
            capture: seed.capture,
        };
        // SPEC-09：仅从语料目录读取样本，用真实首轮冻结入口核对 Delay 的物种归属，整个回放不落盘。
        let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../test_corpus");
        let first_round = StoreRoundConfigProvider::new(
            &ConfigStore::new(&corpus),
            &Mutex::new(DelayStore::open(&corpus).unwrap()),
        )
        .freeze_first_round(&config)
        .unwrap();
        assert_eq!(first_round.delay, delay as i64, "{case:?}");
        let check = HuntPreflight {
            request: &PreflightRequest::default(),
            devices: PreflightDevices {
                generation: DeviceGeneration {
                    video: 1,
                    controller: controller_gen,
                },
                video_size: Some((2, 2)),
                controller_ready: true,
                ocr_ready: false,
            },
            config: &config,
            version: GameVersion::Bdsp,
            template: Some(template),
            transition_template: transition.as_ref().map(|t| TemplateReadiness {
                kind: SeedKind::Transition,
                template: &t.template,
                capture: t.capture,
            }),
            scripts: &scripts,
            estimated_delay: Some(first_round.delay),
            delay_update_issue: None,
            existing_seed: None,
        };
        let preflight = hunt_preflight(&check);
        assert!(preflight.ready(), "{case:?} {preflight:?}");
        let permit = prepare_hunt(&check, slot, StopPlan::default())
            .admission
            .unwrap();
        let run = HuntRunFrozen::new(
            &config,
            HuntPreparation {
                scripts,
                seed,
                transition,
                profile: TrainerProfile::default(),
                first_round: first_round.clone(),
                existing_seed: None,
                video_generation: 1,
                controller_generation: controller_gen,
                ocr_regions: HuntOcrRegions::default(),
            },
        )
        .unwrap();
        (run, permit, first_round)
    }

    fn run_case(case: Case, timeline_ms: u64) {
        let mock = MockEasyConTransport::new();
        let controller = ControllerPort::new();
        let controller_gen = controller
            .connect_with("COM17", Box::new(mock.clone()))
            .unwrap();
        let slot = AutomationRunSlot::default();
        let (run, permit, mut next_round) = prepare(case, &slot, controller_gen);
        // SPEC-17：首轮照常命中，后续将 Delay 增至超过上限，给无限模式一个确定的正常停机条件。
        if case.rounds == LoopMode::Infinite {
            next_round.delay = 296;
        }
        let now = Arc::new(VirtualClock::default());
        let replay = Arc::new(Replay {
            clock: now.clone(),
            frames: Mutex::default(),
            measured: Mutex::default(),
            next_round,
            case,
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let output = sent.clone();
        let clock = now.clone();
        mock.observe_reports(move |report| {
            if let Some(&button) = report.buttons.first() {
                output.lock().unwrap().push((button, clock.now_ms()));
            }
        });
        let ctx = AutomationContext {
            permit: &permit,
            slot: &slot,
            clock: &(now.clone() as Arc<dyn Clock>),
            wall_now_ms: &|| now.now_ms(),
            frame_hub: &(replay.clone() as Arc<dyn FrameHub>),
            video_generation: &|| 1,
            expected_video_gen: 1,
            controller: &controller,
            expected_controller_gen: controller_gen,
            ocr: None,
            ledger: &RunLedger::new(),
            sink: replay.as_ref(),
            sleeper: Some(&|duration, _| {
                assert!(now.advance_by(duration));
            }),
        };
        let stop = HuntRunner::new(run, replay.as_ref()).run(&ctx).unwrap();
        // SPEC-LOCK：成功和熔断都应在最后一次输入后归中并释放租约。
        assert_eq!(
            mock.reports().last(),
            Some(&SwitchReport::NEUTRAL),
            "{case:?}"
        );
        assert!(!controller.output().input_locked(), "{case:?}");
        check_output(
            case,
            timeline_ms,
            &stop,
            &sent.lock().unwrap(),
            &replay.measured.lock().unwrap(),
        );
    }

    fn check_output(
        case: Case,
        timeline_ms: u64,
        stop: &StopReport,
        sent: &[(SwitchButton, u64)],
        measured: &[(u32, u64)],
    ) {
        use SwitchButton::{A, B, L, X, Y};
        let (rounds, hits, code) = match case.rounds {
            LoopMode::Once => (1, 1, StopCode::Completed),
            LoopMode::Count { count } => (count, count, StopCode::Completed),
            LoopMode::Infinite => (4, 1, StopCode::SameSeedNoCandidate),
        };
        assert_eq!(
            (stop.key.round, stop.code),
            (rounds, code),
            "{case:?} {stop:?}"
        );
        let mut samples = measured.iter().copied();
        let mut expected = Vec::new();
        // SPEC-01/SPEC-05/SPEC-18：Y 测种，X 正确注入 280 帧，B 过场，L 保活，A 为撞闪首键。
        for round in 1..=rounds {
            if case.start == StartPoint::Script || round > 1 {
                expected.push(Y);
            }
            expected.extend([L; 3]);
            assert_eq!(samples.next().unwrap().0, 40);
            if round > hits {
                continue;
            }
            if case.transition {
                expected.push(B);
            } else if case.advance {
                expected.push(X);
            }
            if case.noisy {
                expected.push(L);
            }
            let (count, at) = samples.next().unwrap();
            assert_eq!(count, if case.noisy { 20 } else { 7 });
            // SPEC-31：显式零在 750 ms 末眨观察结束时立即撞闪，另外两种都要等到触发帧。
            let elapsed = if case.flash == Some(0) {
                750
            } else if case.noisy {
                timeline_ms
            } else {
                (280 - 151) * 1_018
            };
            assert_eq!(
                sent.get(expected.len()),
                Some(&(A, at + elapsed)),
                "{case:?} {sent:?}"
            );
            expected.push(A);
        }
        assert_eq!(samples.next(), None);
        assert_eq!(
            sent.iter().map(|p| p.0).collect::<Vec<_>>(),
            expected,
            "{case:?}"
        );
    }

    #[test]
    fn legal_hunt_pairs_reach_the_expected_slot_and_trigger() {
        // SPEC-03：固定参考值来自 archive/pyside6@5d926c9 的 ProjectXsTimelineAdvanceCounter，
        // 黄金 Seed 前进 217 次，白屏 3.2 秒，从末眨到 280 帧向上取整毫秒。行是宝可梦数量，列是两段补偿。
        let due = [
            [67_271, 64_220, 62_186, 59_135],
            [59_135, 57_101, 57_101, 53_033],
            [55_067, 53_033, 49_840, 46_931],
        ];
        let mut cases = Vec::new();
        for (npc, times) in due.into_iter().enumerate() {
            for (column, elapsed) in times.into_iter().enumerate() {
                let (early, late) = (column / 2, column % 2);
                let mut timed = false;
                for (transition, noisy) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    // SPEC-05：交叉分配其余选项。无过场且用普通校正时，必须实际执行过帧才会进入 7 眨。
                    let start = transition ^ early ^ noisy;
                    let advance = usize::from((transition == 0 && noisy == 0) || early != late);
                    let flash = (npc + transition + early + late) % 3;
                    let sync = (npc + early + noisy) % 3;
                    let rounds = (npc + late + transition + noisy) % 3;
                    let case = Case {
                        start: [StartPoint::Capture, StartPoint::Script][start],
                        transition: transition != 0,
                        advance: advance != 0,
                        noisy: noisy != 0,
                        timeline: TimelineConfig {
                            npc: 0,
                            pokemon_npc: npc as u8,
                            white_delay_sec: 3.2,
                            advance_delay: [0, 5][early],
                            advance_delay_2: [0, 3][late],
                        },
                        flash: [None, Some(0), Some(6)][flash],
                        sync: ["off", "sync", "noSync"][sync],
                        rounds: [
                            LoopMode::Once,
                            LoopMode::Count { count: 2 },
                            LoopMode::Infinite,
                        ][rounds],
                    };
                    run_case(case, elapsed);
                    timed |= case.noisy && case.flash != Some(0);
                    cases.push([
                        npc, early, late, transition, noisy, start, advance, flash, sync, rounds,
                    ]);
                }
                assert!(timed, "每组补偿与 NPC 数都必须实际等待到 Timeline 触发点");
            }
        }
        // 检查确实走完的 48 个样本覆盖全部 258 个两两组合，防止修改分配后悄悄丢失覆盖。
        let levels = [3, 2, 2, 2, 2, 2, 2, 3, 3, 3];
        for i in 0..levels.len() {
            for j in 0..i {
                let pairs: HashSet<_> = cases.iter().map(|v| (v[i], v[j])).collect();
                assert_eq!(pairs.len(), levels[i] * levels[j], "第 {i} 与 {j} 列");
            }
        }
    }
}

#[test]
fn spec21_stat_bounds_are_checked_per_field_and_per_group() {
    // SPEC-21/9C、接口 5a：实际能力值六项独立，空值不限。有效第一组不能掩盖损坏的另一组。
    // 直接构造内部对象绕过磁盘校验，保证预检与跨轮冻结也拒绝越界。
    for i in 0..6 {
        for low in [
            None,
            Some(0),
            Some(1),
            Some(500),
            Some(999),
            Some(1000),
            Some(65535),
        ] {
            for high in [
                None,
                Some(0),
                Some(1),
                Some(500),
                Some(999),
                Some(1000),
                Some(65535),
            ] {
                let mut min = [None; 6];
                min[i] = low;
                let mut max = [None; 6];
                max[i] = high;
                let valid = [low, high]
                    .into_iter()
                    .flatten()
                    .all(|n| (1..=999).contains(&n))
                    && !matches!((low,high),(Some(l),Some(h)) if l>h);
                let mut config = HuntConfig::default();
                config.target.groups.push(
                    json!({"statMin":min,"statMax":max})
                        .as_object()
                        .unwrap()
                        .clone(),
                );
                let status = check(&config, &FrozenScripts::new(), "target");
                assert_eq!(
                    status,
                    Some(if valid {
                        ReadinessCheckStatus::Ok
                    } else {
                        ReadinessCheckStatus::Missing
                    }),
                    "{i} {low:?} {high:?}"
                );
                assert_eq!(
                    HuntConfig::normalize(serde_json::to_value(config).unwrap()).is_ok(),
                    valid,
                    "{i} {low:?} {high:?}"
                );
            }
        }
    }
}

#[test]
fn spec21_automatic_targets_validate_every_group_without_a_display_limit() {
    use bdsp_automation::preflight::decode_target;
    // SPEC-08/21：自动流程保存全部命中序号，不能把界面行数或独立定点表的位宽当作条件数上限。
    for (species, managed) in [
        (493, false),
        (387, false),
        (387, true),
        (390, true),
        (393, true),
    ] {
        for n in [0, 1, 20, 21, 32, 33] {
            let mut cfg = HuntConfig::default();
            cfg.target.species = species;
            cfg.starter_auto = managed;
            cfg.target.groups = (0..n)
                .map(|i| json!({"height":[i,i]}).as_object().unwrap().clone())
                .collect();
            let status = check(&cfg, &FrozenScripts::new(), "target");
            let missing = Some(ReadinessCheckStatus::Missing);
            if n == 0 {
                assert_eq!(status, missing);
                assert!(decode_target(&cfg.target).is_err());
                continue;
            }
            assert_eq!(
                status,
                Some(ReadinessCheckStatus::Ok),
                "{species} {managed} {n}"
            );
            let target = decode_target(&cfg.target).unwrap();
            assert_eq!(target.groups.len(), n);
            assert_eq!(target.groups[n - 1].height, Some([(n - 1) as u8; 2]));
            // SPEC-21：早先有效的条件不能掩盖最后一组的倒置区间。
            cfg.target.groups[n - 1].insert("height".into(), json!([42, 41]));
            assert_eq!(check(&cfg, &FrozenScripts::new(), "target"), missing);
            assert!(decode_target(&cfg.target).is_err());
        }
    }
}
