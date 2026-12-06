use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use arbiter::{
    AutomationRunSlot, CancelToken, Clock, ReadinessChecker, RunSlotState, StopPlan, VirtualClock,
};
use bdsp_actions::{
    blink::{BlinkCaptureConfig, BlinkEntryMode, EyeTemplate},
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton},
    video_hub::{
        CaptureSource, FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame, RectPx,
        VideoError,
        synthetic::{Fault, SyntheticSource},
    },
    vision_ops::{
        ocr::{MockOcrEngine, OcrEngine, OcrPath},
        pixel::{GrayImage, Rect},
    },
};
use bdsp_automation::{
    ports::{AutomationContext, AutomationSink, NamingResultWire, NamingStatus, WorkflowEvent},
    scripts::FrozenScript,
    tid::{TidRunFrozen, TidRunner, TidVerification},
};
use bdsp_config_store::configs::{LoopMode, StartPoint, TidConfig};
use bdsp_ledger::{Phase, RoundKey, RunLedger, StopCode, StopReport, TableSource};
use bdsp_rng::prng::{SeedPair64, Xorshift128};
use ecs_runtime::ScriptBundle;
use serde_json::Value;

const SEED: SeedPair64 = SeedPair64(0x1111111122222222, 0x3333333344444444);
const OPEN: [u8; 4] = [0, 0, 255, 255];

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../test_corpus/scenarios/tid_and_hunt_golden.json"
    ))
    .unwrap()
}

/// 从时间语料中的最终 Seed 逆推出此前 63 个有效间隔，再走生产模板、采集和求解链路。
fn blink_frames() -> Vec<(u64, bool)> {
    let mut rng = Xorshift128::new(SEED);
    rng.rewind(63);
    let mut time = 2.0;
    // 首眨暖机样本应被自动入口丢弃。
    let mut frames = vec![(0, false), (100, true), (850, false)];
    for index in 0..64 {
        let at = (time * 1000.0_f64).round() as u64;
        frames.extend([(at, true), (at + if index == 63 { 10 } else { 710 }, false)]);
        time += rng.rangefloat(100.0, 370.0) / 30.0 - 0.048;
    }
    frames
}

struct Replay {
    hub: LatestFrameHub,
    clock: Arc<VirtualClock>,
    frames: Vec<(u64, bool)>,
    frame: RawFrame,
    cursor: AtomicUsize,
    capture_started_ms: std::sync::atomic::AtomicU64,
    next_seq: std::sync::atomic::AtomicU64,
    latest_calls: AtomicUsize,
    fresh_screen: AtomicBool,
}

impl Replay {
    fn new(clock: Arc<VirtualClock>) -> Self {
        let hub = LatestFrameHub::new(NonZeroUsize::new(1).unwrap());
        let mut source =
            SyntheticSource::color_bars("TID 回放", hub.generation(), 2, 2, 60, Fault::None)
                .unwrap();
        let frame = (*source.next_frame(100).unwrap()).clone();
        Self {
            hub,
            clock,
            frames: blink_frames(),
            frame,
            cursor: AtomicUsize::new(0),
            capture_started_ms: std::sync::atomic::AtomicU64::new(0),
            next_seq: std::sync::atomic::AtomicU64::new(1),
            latest_calls: AtomicUsize::new(0),
            fresh_screen: AtomicBool::new(false),
        }
    }

    fn restart_capture(&self) {
        self.fresh_screen.store(false, Ordering::Relaxed);
        self.capture_started_ms
            .store(self.clock.now_ms(), Ordering::Relaxed);
        self.cursor.store(0, Ordering::Relaxed);
        self.publish_due();
    }

    fn publish_due(&self) {
        let origin = self.capture_started_ms.load(Ordering::Relaxed);
        let now = self.clock.now_ms() - origin;
        loop {
            let index = self.cursor.load(Ordering::Relaxed);
            let Some(&(at, closed)) = self.frames.get(index).filter(|&&(at, _)| at <= now) else {
                break;
            };
            let pixels = if closed { [0, 128, 128, 255] } else { OPEN };
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            let frame = RawFrame {
                frame_id: seq,
                frame_seq: seq,
                captured_at_ms: origin + at,
                pixel_format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 2,
                }],
                bytes: Arc::from(pixels),
                ..self.frame.clone()
            };
            self.hub.publish(Arc::new(frame)).unwrap();
            self.cursor.store(index + 1, Ordering::Relaxed);
        }
    }
}

impl FrameHub for Replay {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.hub.publish(frame)
    }

    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.latest_calls.fetch_add(1, Ordering::Relaxed);
        if self.fresh_screen.load(Ordering::Relaxed) {
            return Ok(Arc::new(RawFrame {
                captured_at_ms: self.clock.now_ms(),
                ..self.frame.clone()
            }));
        }
        self.hub.latest(generation)
    }
}

struct Events {
    replay: Arc<Replay>,
    mock: MockEasyConTransport,
    events: Mutex<Vec<WorkflowEvent>>,
    search_lag: u64,
    prepare_lag: u64,
    sleep_lag: AtomicBool,
    waiting: AtomicBool,
    allow_fresh_screen: bool,
    before_naming_writes: AtomicUsize,
    before_naming_reads: AtomicUsize,
}

impl AutomationSink for Events {
    fn on_event(&self, event: WorkflowEvent) {
        match &event {
            WorkflowEvent::RoundStarted { .. } => {
                self.replay.fresh_screen.store(false, Ordering::Relaxed);
            }
            WorkflowEvent::CaptureProgress { done: 0, .. } => self.replay.restart_capture(),
            WorkflowEvent::TidRowsPublished { .. } => {
                self.before_naming_writes
                    .store(self.mock.writes().len(), Ordering::Relaxed);
                self.before_naming_reads.store(
                    self.replay.latest_calls.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                self.replay
                    .clock
                    .advance_by(Duration::from_millis(self.search_lag));
            }
            WorkflowEvent::PhaseChanged {
                phase: Phase::WaitTrigger,
                ..
            } => self.waiting.store(true, Ordering::Relaxed),
            WorkflowEvent::PhaseChanged {
                phase: Phase::Naming,
                ..
            } => {
                self.waiting.store(false, Ordering::Relaxed);
                self.replay
                    .clock
                    .advance_by(Duration::from_millis(self.prepare_lag));
            }
            WorkflowEvent::PhaseChanged {
                phase: Phase::Ocr, ..
            } if self.allow_fresh_screen => {
                self.replay.fresh_screen.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
        self.events.lock().unwrap().push(event);
    }

    fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, _: String) {}
}

struct ReplayResult {
    report: Arc<StopReport>,
    naming: Vec<NamingResultWire>,
    serial_since_search: Vec<Vec<u8>>,
    reads_since_search: usize,
    reads_ocr: usize,
    seed_restarts: usize,
    ledger: RunLedger,
}

fn run(
    options: &Value,
    config: TidConfig,
    screen: Option<&str>,
    missing_frame: bool,
) -> ReplayResult {
    let clock = Arc::new(VirtualClock::default());
    let replay = Arc::new(Replay::new(Arc::clone(&clock)));
    replay.publish_due();
    let slot = AutomationRunSlot::default();
    let permit = ReadinessChecker::<()>::default()
        .check_and_prepare(&(), &slot, StopPlan::default())
        .admission
        .unwrap();
    let controller = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    controller
        .connect_with("COM17", Box::new(mock.clone()))
        .unwrap();
    let lag = |kind: &str| options[kind].as_u64().unwrap_or_default();
    let sink = Events {
        replay: Arc::clone(&replay),
        mock: mock.clone(),
        events: Mutex::default(),
        search_lag: lag("searchLag"),
        prepare_lag: lag("prepareLag"),
        sleep_lag: AtomicBool::new(lag("sleepLag") != 0),
        waiting: AtomicBool::new(false),
        allow_fresh_screen: !missing_frame,
        before_naming_writes: AtomicUsize::new(0),
        before_naming_reads: AtomicUsize::new(0),
    };
    let sleeper = |duration: Duration, _: &CancelToken| {
        if sink.waiting.load(Ordering::Relaxed) && sink.sleep_lag.swap(false, Ordering::Relaxed) {
            clock.advance_by(Duration::from_millis(750 + lag("sleepLag")));
        } else {
            clock.advance_by(duration);
        }
        replay.publish_due();
    };
    let reads_ocr = Arc::new(AtomicUsize::new(0));
    let reads = reads_ocr.clone();
    let text = screen.unwrap_or_default().to_owned();
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, path| {
        if path == OcrPath::RecOnly {
            reads.fetch_add(1, Ordering::Relaxed);
        }
        Ok((text.clone(), 0.99))
    }));
    let hub: Arc<dyn FrameHub> = replay.clone();
    let runtime_clock: Arc<dyn Clock> = clock.clone();
    let ledger = RunLedger::new();
    let context = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &runtime_clock,
        wall_now_ms: &|| 1_700_000_000_000 + clock.now_ms(),
        frame_hub: &hub,
        video_generation: &|| replay.hub.generation(),
        expected_video_gen: replay.hub.generation(),
        controller: &controller,
        expected_controller_gen: controller.output().connection_generation,
        ocr: Some(&ocr),
        ledger: &ledger,
        sink: &sink,
        sleeper: Some(&sleeper),
    };
    // 在解释器内、收到租约之后插入首键等待，验证与租约申请前门禁的边界不同。
    let text = if lag("firstInputLag") == 0 {
        "A 100\n".to_owned()
    } else {
        format!("WAIT {}\nA 100\n", lag("firstInputLag"))
    };
    let frozen = TidRunFrozen::new(
        config,
        EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap(),
        BlinkCaptureConfig {
            region: Rect::full(2, 2),
            threshold: 0.9,
            entry: BlinkEntryMode::ManualOrConfigTest,
            timeout_ms: 900_000,
        },
        Some(FrozenScript::compile(&ScriptBundle::standalone("seed.ecs", "B 100\n")).unwrap()),
        FrozenScript::compile(&ScriptBundle::standalone("name.ecs", text)).unwrap(),
        Some(TidVerification::new(RectPx {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
        })),
    )
    .unwrap();
    let report = TidRunner.run(&context, &frozen).unwrap();
    assert_eq!(slot.state(), RunSlotState::Idle);
    assert!(!controller.output().lease_active);
    assert_eq!(
        mock.reports()
            .iter()
            .filter(|r| r.buttons == [SwitchButton::L])
            .count(),
        6 * report.key.round as usize
    );
    let seed_restarts = mock
        .reports()
        .iter()
        .filter(|r| r.buttons == [SwitchButton::B])
        .count();
    let naming = sink
        .events
        .into_inner()
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            WorkflowEvent::NamingFinished { result } => Some(result),
            _ => None,
        })
        .collect();
    let serial_since_search =
        mock.writes()[sink.before_naming_writes.load(Ordering::Relaxed)..].to_vec();
    let reads_since_search = replay.latest_calls.load(Ordering::Relaxed)
        - sink.before_naming_reads.load(Ordering::Relaxed);
    ReplayResult {
        report,
        naming,
        serial_since_search,
        reads_since_search,
        reads_ocr: reads_ocr.load(Ordering::Relaxed),
        seed_restarts,
        ledger,
    }
}

fn config(targets: Vec<u32>) -> TidConfig {
    TidConfig {
        targets,
        start: StartPoint::Capture,
        range: 13,
        delay: 2,
        ..TidConfig::default()
    }
}

fn hex(packet: &[u8]) -> String {
    packet.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn naming_replays_all_four_late_paths_and_reports_no_input_after_fence() {
    let fixture = golden();
    assert_eq!(fixture["namingFirstAction"], "Down A");
    for case in fixture["tidTiming"].as_array().unwrap() {
        let options = &case["options"];
        let result = run(options, config(vec![65_781, 573_924]), None, false);
        let [event] = result.naming.as_slice() else {
            panic!("missing naming event: {:?}", result.report);
        };
        let expected = &case["result"];
        assert_eq!(
            event.target_tid as u64,
            expected["targetTid"].as_u64().unwrap()
        );
        assert_eq!(event.target_adv, expected["targetAdv"].as_u64().unwrap());
        assert_eq!(event.trigger_adv, expected["triggerAdv"].as_i64().unwrap());
        assert_eq!(event.actual_adv, expected["actualAdv"].as_u64().unwrap());
        // 回放整数毫秒与实际捕获结束的尾帧最多比旧 Electron 测种桩晚一格。
        assert!(
            (event.waited_ms - expected["waitedMs"].as_f64().unwrap()).abs() <= 15.0,
            "{options}: {event:?}"
        );
        assert_eq!(result.reads_since_search, 0);
        let table = result
            .ledger
            .tid_table(&TableSource::Round(result.report.key.clone()))
            .unwrap();
        assert_eq!(table.len(), 14);
        assert_eq!(table.row(13).unwrap().display, 65_781);
        match case["namingStarts"].as_u64().unwrap() {
            1 => {
                assert_eq!(event.status, NamingStatus::Done);
                assert_eq!(result.report.code, StopCode::Completed);
                assert_eq!(
                    hex(&result.serial_since_search[0]),
                    fixture["namingFirstReport"][1].as_str().unwrap()
                );
                assert_eq!(result.serial_since_search.len(), 2);
                assert_eq!(
                    hex(result.serial_since_search.last().unwrap()),
                    "0000010804020180"
                );
            }
            0 => {
                assert_eq!(event.status, NamingStatus::SkippedLate);
                assert_eq!(result.report.code, StopCode::MissedTrigger);
                // 四条迟到路径（含首键前脚本等待超时）在触发门禁拒绝后均不得写出任何串口报文。
                assert!(
                    result.serial_since_search.is_empty(),
                    "迟到路径不应写出任何串口报文：{options}: {:?}",
                    result.serial_since_search
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn screen_ocr_matches_golden_and_unreadable_keeps_scene() {
    let fixture = golden();
    let contract = &fixture["tidScreenVerification"];
    let target = contract["targetDisplayTid"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    for case in contract["cases"].as_array().unwrap() {
        let mut config = config(vec![target]);
        config.ocr_enabled = case["enabled"].as_bool().unwrap();
        if case["expected"] == "manualVerificationPreserveScene" {
            config.loop_mode = LoopMode::Count { count: 2 };
        }
        let result = run(&Value::Null, config, case["read"].as_str(), false);
        let [event] = result.naming.as_slice() else {
            panic!("missing naming event: {:?}", result.report);
        };
        assert_eq!(result.reads_ocr, case["reads"].as_u64().unwrap() as usize);
        assert_eq!(event.verified_tid.as_deref(), case["read"].as_str());
        let row = result.ledger.snapshot();
        let row = row.round(&result.report.key).unwrap();
        match case["expected"].as_str().unwrap() {
            "manualVerification" => {
                assert_eq!(event.status, NamingStatus::Done);
                assert_eq!(result.reads_since_search, 0);
                assert!(row.frame.is_none());
            }
            "verifiedHit" => {
                assert_eq!(event.status, NamingStatus::Verified);
                assert!(row.frame.is_some());
            }
            "reverseLookupThenMissPolicy" => {
                assert_eq!(event.status, NamingStatus::Mismatch);
                assert_eq!(result.report.code, StopCode::NoCandidate);
                assert!(
                    row.timeline()
                        .any(|item| item.phase == Phase::Reverse && item.text.contains("065782"))
                );
            }
            "manualVerificationPreserveScene" => {
                assert_eq!(event.status, NamingStatus::Unreadable);
                assert!(row.frame.is_some());
                assert_eq!(result.report.key.round, 1);
                assert_eq!(result.serial_since_search.len(), 2);
                assert_eq!(
                    hex(result.serial_since_search.last().unwrap()),
                    "0000010804020180"
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn no_fresh_ocr_frame_stops_and_preserves_last_picture() {
    let mut config = config(vec![65_781]);
    config.ocr_enabled = true;
    config.loop_mode = LoopMode::Infinite;
    let result = run(&Value::Null, config, Some("065781"), true);
    assert_eq!(result.naming[0].status, NamingStatus::Unreadable);
    assert_eq!(result.reads_ocr, 0);
    assert_eq!(result.report.code, StopCode::Completed);
    assert_eq!(result.report.frame_preserved, Some(true));
    assert_eq!(result.report.key.round, 1);
    assert_eq!(result.serial_since_search.len(), 2);
    assert_eq!(
        hex(result.serial_since_search.last().unwrap()),
        "0000010804020180"
    );
}

#[test]
fn known_mismatch_records_actual_advance_and_reopens_once() {
    let mut config = config(vec![65_781]);
    config.ocr_enabled = true;
    config.loop_mode = LoopMode::Count { count: 2 };
    // 语料中 573924 由 Adv 4 生成，和本轮锁定的目标 Adv 13 不同。
    let result = run(&Value::Null, config, Some("573924"), false);
    assert_eq!(result.report.key.round, 2);
    assert_eq!(result.seed_restarts, 1);
    assert_eq!(result.reads_ocr, 2);
    assert_eq!(result.report.code, StopCode::NoCandidate);
    assert_eq!(
        result
            .naming
            .iter()
            .map(|event| (event.round, event.status))
            .collect::<Vec<_>>(),
        [(1, NamingStatus::Mismatch), (2, NamingStatus::Mismatch)],
    );
    let snapshot = result.ledger.snapshot();
    let first = snapshot
        .round(&RoundKey::new(&result.report.key.run_id, 1))
        .unwrap();
    assert_eq!(first.summary.actual_delay, Some(4 - 11));
    assert!(
        first
            .timeline()
            .any(|item| item.phase == Phase::Reverse && item.text.ends_with("：4。"))
    );
}
