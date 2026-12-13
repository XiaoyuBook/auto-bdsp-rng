use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use arbiter::{
    AutomationRunSlot, CancelToken, Clock, ReadinessCheckStatus, StopPlan, VirtualClock,
};
use bdsp_actions::{
    blink::{BlinkCaptureConfig, BlinkEntryMode, EyeTemplate},
    controller_port::{ControllerPort, MockEasyConTransport},
    video_hub::{
        CaptureSource, FrameHub, LatestFrameHub, RawFrame, VideoError,
        synthetic::{Fault, SyntheticSource},
    },
    vision_ops::pixel::{GrayImage, Rect},
};
use bdsp_automation::{
    ports::{AutomationContext, AutomationSink, WorkflowEvent},
    preflight::{
        DeviceGeneration, HuntPreflight, PreflightDevices, PreflightRequest, TemplateReadiness,
        TidPreflight, hunt_preflight, prepare_tid, tid_preflight,
    },
    scripts::{FrozenScript, FrozenScripts},
};
use bdsp_config_store::{
    configs::{HuntConfig, HuntTarget, StartPoint, TidConfig},
    seed_config::SeedKind,
};
use bdsp_ledger::{Phase, RoundKey, RunLedger, StopCode};
use bdsp_rng::species::GameVersion;
use ecs_runtime::{AdapterError, ScriptBundle};
use serde_json::json;

const GEN: DeviceGeneration = DeviceGeneration {
    video: 1,
    controller: 2,
};
const CAPTURE: BlinkCaptureConfig = BlinkCaptureConfig {
    region: Rect::full(2, 2),
    threshold: 0.9,
    entry: BlinkEntryMode::Automated,
    timeout_ms: 10_000,
};

fn template() -> EyeTemplate {
    EyeTemplate::new(GrayImage::new(2, 2, vec![0, 64, 192, 255]).unwrap()).unwrap()
}

fn script(text: &str) -> FrozenScript {
    FrozenScript::compile(&ScriptBundle::standalone("自动测试.ecs", text)).unwrap()
}

fn devices() -> PreflightDevices {
    PreflightDevices {
        generation: GEN,
        video_size: Some((8, 2)),
        controller_ready: true,
        ocr_ready: false,
    }
}

#[test]
fn tid_preflight_uses_runtime_range_and_allows_capture_without_restart_script() {
    let request = PreflightRequest::default();
    let template = template();
    let scripts = FrozenScripts::from([("naming".into(), script("A 1"))]);
    // SPEC-13 / SPEC-22: 直接捕获先跑首轮，启动门禁与运行器接受同一范围上限。
    for (range, mode) in [
        (1_000_000, bdsp_config_store::configs::LoopMode::Once),
        (300, bdsp_config_store::configs::LoopMode::Infinite),
        (
            999_999,
            bdsp_config_store::configs::LoopMode::Count { count: 2 },
        ),
        (
            1_000_000_000,
            bdsp_config_store::configs::LoopMode::Infinite,
        ),
        (1_000_000_001, bdsp_config_store::configs::LoopMode::Once),
    ] {
        let config = TidConfig {
            start: StartPoint::Capture,
            range,
            loop_mode: mode,
            targets: vec![42],
            ..TidConfig::default()
        };
        let result = tid_preflight(&TidPreflight {
            request: &request,
            devices: devices(),
            config: &config,
            template: Some(TemplateReadiness {
                kind: SeedKind::Tid,
                template: &template,
                capture: CAPTURE,
            }),
            scripts: &scripts,
        });
        assert_eq!(
            result.ready(),
            range <= 1_000_000_000,
            "{range} {mode:?} {result:?}"
        );
    }
}

#[test]
fn tid_preflight_echoes_request_and_checks_stale_devices_without_ocr() {
    let req = PreflightRequest {
        request_id: Some("seed-draft-42".into()),
        config_revision: Some(42),
        device_generation: Some(GEN),
    };
    let config = TidConfig {
        start: StartPoint::Capture,
        targets: vec![42],
        ..TidConfig::default()
    };
    let template = template();
    let scripts = FrozenScripts::from([("naming".into(), script("A 1"))]);
    let mut checks = TidPreflight {
        request: &req,
        devices: devices(),
        config: &config,
        template: Some(TemplateReadiness {
            kind: SeedKind::Tid,
            template: &template,
            capture: CAPTURE,
        }),
        scripts: &scripts,
    };
    let result = tid_preflight(&checks);
    assert!(result.ready());
    assert_eq!(result.request_id, req.request_id);
    assert_eq!(result.config_revision, req.config_revision);
    assert_eq!(result.device_generation, req.device_generation);
    assert!(result.items.iter().all(|item| item.id != "displayTid"));
    checks.devices.generation.video += 1;
    let result = tid_preflight(&checks);
    assert!(!result.ready());
    assert!(
        result
            .items
            .iter()
            .any(|item| item.id == "video" && item.status == ReadinessCheckStatus::Missing)
    );
}

#[test]
fn starter_preflight_distinguishes_77_from_78_and_rejects_bad_filters() {
    let request = PreflightRequest::default();
    let template = template();
    let scripts = FrozenScripts::from([("reverse".into(), script("WAIT 1"))]);
    let config = HuntConfig {
        starter_auto: true,
        start: StartPoint::Capture,
        starter_shiny_threshold_sec: 1.5,
        target: HuntTarget {
            species: 387,
            groups: vec![json!({"shiny": "either"}).as_object().unwrap().clone()],
        },
        ..HuntConfig::default()
    };
    let mut check = HuntPreflight {
        request: &request,
        devices: PreflightDevices {
            ocr_ready: true,
            ..devices()
        },
        config: &config,
        version: GameVersion::Bd,
        template: Some(TemplateReadiness {
            kind: SeedKind::Starter,
            template: &template,
            capture: CAPTURE,
        }),
        transition_template: None,
        scripts: &scripts,
        estimated_delay: Some(77),
        delay_update_issue: None,
        existing_seed: None,
    };
    assert!(hunt_preflight(&check).ready());
    // SPEC-08：本次提交里其他物种的非法托管更新也要让 Delay 检查项缺失，并原样展示定位说明。
    let issue = "图鉴 390 的御三家托管 Delay 更新无效";
    check.delay_update_issue = Some(issue.into());
    let result = hunt_preflight(&check);
    assert!(result.items.iter().any(|item| item.id == "delay"
        && item.status == ReadinessCheckStatus::Missing
        && item.why == issue
        && item.fix.is_some()));
    assert!(!result.ready());
    check.delay_update_issue = None;
    check.estimated_delay = Some(78);
    assert!(
        hunt_preflight(&check)
            .items
            .iter()
            .any(|item| item.id == "delay" && item.status == ReadinessCheckStatus::Missing)
    );
    check.estimated_delay = Some(-1);
    assert!(!hunt_preflight(&check).ready());
    check.estimated_delay = Some(20);
    let invalid = HuntConfig {
        target: HuntTarget {
            species: 387,
            groups: vec![
                json!({"ivMin": [32, 0, 0, 0, 0, 0]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
        },
        ..config.clone()
    };
    check.config = &invalid;
    assert!(
        hunt_preflight(&check)
            .items
            .iter()
            .any(|item| item.id == "target" && item.status == ReadinessCheckStatus::Missing)
    );
}

#[derive(Default)]
struct Sink(Mutex<Vec<WorkflowEvent>>);
impl AutomationSink for Sink {
    fn on_event(&self, event: WorkflowEvent) {
        self.0.lock().unwrap().push(event);
    }
    fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, _: String) {}
}

struct CountingHub {
    inner: LatestFrameHub,
    reads: AtomicUsize,
}
impl FrameHub for CountingHub {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.inner.publish(frame)
    }
    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.latest(generation)
    }
}

#[test]
fn first_input_guard_releases_without_extra_report_or_video_access() {
    let controller = ControllerPort::new();
    let transport = MockEasyConTransport::new();
    let controller_gen = controller
        .connect_with("COM17", Box::new(transport.clone()))
        .unwrap();
    let hub = Arc::new(CountingHub {
        inner: LatestFrameHub::new(NonZeroUsize::MIN),
        reads: AtomicUsize::new(0),
    });
    let video_gen = hub.inner.generation();
    let mut source =
        SyntheticSource::color_bars("测试彩条", video_gen, 8, 2, 60, Fault::None).unwrap();
    hub.publish(source.next_frame(100).unwrap()).unwrap();
    let frame_hub: Arc<dyn FrameHub> = hub.clone();
    let virtual_clock = Arc::new(VirtualClock::default());
    let clock: Arc<dyn Clock> = virtual_clock.clone();
    let sleeper = |duration: Duration, _: &CancelToken| {
        virtual_clock.advance_by(duration);
    };
    let slot = AutomationRunSlot::default();
    let ledger = RunLedger::new();
    let sink = Sink::default();
    let req = PreflightRequest::default();
    let config = TidConfig {
        start: StartPoint::Capture,
        targets: vec![42],
        ..TidConfig::default()
    };
    let template = template();
    let naming = script("_闪帧 = 7 # 固定帧\nWAIT 25\nA DOWN\nA UP");
    assert_eq!(naming.script_wait_frames, 7);
    let scripts = FrozenScripts::from([("naming".into(), naming.clone())]);
    let checks = TidPreflight {
        request: &req,
        devices: devices(),
        config: &config,
        template: Some(TemplateReadiness {
            kind: SeedKind::Tid,
            template: &template,
            capture: CAPTURE,
        }),
        scripts: &scripts,
    };
    let permit = prepare_tid(&checks, &slot, StopPlan::default())
        .admission
        .unwrap();
    let generation = || hub.inner.generation();
    let ctx = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &clock,
        wall_now_ms: &|| 1_000,
        frame_hub: &frame_hub,
        video_generation: &generation,
        expected_video_gen: video_gen,
        controller: &controller,
        expected_controller_gen: controller_gen,
        ocr: None,
        ledger: &ledger,
        sink: &sink,
        sleeper: Some(&sleeper),
    };
    let last_reports = transport.reports().len();
    let mut blocked = || {
        Err(bdsp_automation::ports::WorkflowFailure::new(
            StopCode::MissedTrigger,
            "准备迟到",
        ))
    };
    assert_eq!(
        naming
            .run_with_checks(&ctx, Some(&mut blocked), None)
            .unwrap_err()
            .code,
        StopCode::MissedTrigger
    );
    assert_eq!(transport.reports().len(), last_reports);
    let mut fence = |_: &ecs_runtime::ScriptLocation| {
        assert_eq!(clock.now_ms(), 25);
        assert_eq!(transport.reports().len(), last_reports);
        Err(AdapterError {
            code: "MISSED_TRIGGER".into(),
            message: "首键迟到".into(),
        })
    };
    assert_eq!(
        naming.run(&ctx, Some(&mut fence)).unwrap_err().code,
        StopCode::MissedTrigger
    );
    assert!(transport.reports()[last_reports..].is_empty());
    assert!(!controller.output().lease_active);
    assert_eq!(hub.reads.load(Ordering::Relaxed), 0);

    ctx.abort_run(StopCode::MissedTrigger);
    assert_eq!(transport.reports().len(), last_reports);
}
