//! 经 Gateway 回放 64 眨、取名时序以及核对后的停机和续轮。

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::{Clock, VirtualClock};
use bdsp_core_gateway::{CoreGateway, GatewayEventEnvelope, GatewayOptions, VIRTUAL_EASYCON_PORT};
use bdsp_rng::{SeedPair64, Xorshift128};
use controller_port::{
    ControllerPort, ManualChannelState, MockEasyConTransport, SwitchButton, SwitchReport,
};
use serde_json::{Value, json};
use video_hub::{
    CaptureSource, FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame,
    synthetic::{Fault, SyntheticSource},
};
use vision_ops::ocr::{MockOcrEngine, OcrPath};

const SEED: SeedPair64 = SeedPair64(0x1111111122222222, 0x3333333344444444);
const TIMEOUT: Duration = Duration::from_secs(10);
const OPEN: [u8; 4] = [0, 0, 255, 255];
const CLOSED: [u8; 4] = [0, 128, 128, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Scenario {
    #[default]
    Manual,
    WaitLate,
    PrepareLate,
    FirstInputLate,
    SlowHandoff,
    ScriptOutput,
    Verified,
    MismatchThenVerified,
    Unreadable,
    NoFreshFrame,
}

impl Scenario {
    fn ocr(self) -> bool {
        matches!(
            self,
            Self::Verified | Self::MismatchThenVerified | Self::Unreadable | Self::NoFreshFrame
        )
    }
}

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../test_corpus/scenarios/tid_and_hunt_golden.json"
    ))
    .unwrap()
}

fn request(core: &CoreGateway, command: &str, payload: Value) -> Value {
    core.request(command, payload)
        .unwrap_or_else(|error| panic!("{command}: {error:?}"))
}

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "bdsp-tid-scenario-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("scripts")).unwrap();
        Self(root)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// 只在自动化工作线程读取时推进。网关事件由该线程发布，因而阶段切换和注入时间的顺序固定。
#[derive(Default)]
struct ReplayClock {
    clock: Arc<VirtualClock>,
    driver: Mutex<Option<Driver>>,
}

impl ReplayClock {
    fn drive(&self, precise: bool) {
        if thread::current().name() == Some("automation-run")
            && let Some(driver) = self.driver.lock().unwrap().as_mut()
        {
            driver.step(&self.clock, precise);
        }
    }
}

impl Clock for ReplayClock {
    fn now_ms(&self) -> u64 {
        self.drive(false);
        self.clock.now_ms()
    }

    fn now_us(&self) -> u64 {
        self.drive(true);
        self.clock.now_us()
    }

    fn now_instant(&self) -> Instant {
        self.clock.now_instant()
    }
}

struct Frames {
    hub: Arc<LatestFrameHub>,
    base: RawFrame,
    sequence: u64,
}

impl Frames {
    fn new(hub: Arc<LatestFrameHub>) -> Self {
        let mut source = SyntheticSource::color_bars(
            hub.generation().to_string(),
            hub.generation(),
            2,
            2,
            60,
            Fault::None,
        )
        .unwrap();
        let frame = source.next_frame(100).unwrap();
        Self {
            hub,
            base: RawFrame {
                pixel_format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 2,
                }],
                ..(*frame).clone()
            },
            sequence: 0,
        }
    }

    fn publish(&mut self, time: u64, closed: bool) {
        self.sequence += 1;
        self.hub
            .publish(Arc::new(RawFrame {
                frame_id: self.sequence,
                frame_seq: self.sequence,
                captured_at_ms: time,
                bytes: Arc::from(if closed { CLOSED } else { OPEN }),
                ..self.base.clone()
            }))
            .unwrap();
    }
}

fn blink_frames() -> Vec<(u64, bool)> {
    // 取名黄金向量的最终 Seed 倒推 63 个有效间隔，另加应被自动入口过滤的暖机眨眼。
    let mut rng = Xorshift128::new(SEED);
    rng.rewind(63);
    let mut time = 2.0;
    let mut frames = vec![(0, false), (100, true), (850, false)];
    for _ in 0..64 {
        let at = (time * 1000.0_f64).round() as u64;
        // 末眨计数后仍需睁眼帧完成分类。
        frames.extend([(at, true), (at + 710, false)]);
        time += rng.rangefloat(100.0, 370.0) / 30.0 - 0.048;
    }
    frames
}

#[derive(Default)]
struct Observations {
    writes_at_search: Vec<usize>,
    writes_at_prepare: Option<usize>,
    ocr_frames_published: usize,
}

struct Driver {
    scenario: Scenario,
    events: Receiver<GatewayEventEnvelope>,
    transport: MockEasyConTransport,
    port: ControllerPort,
    frames: Frames,
    blink_frames: Vec<(u64, bool)>,
    observations: Arc<Mutex<Observations>>,
    history_barrier: Option<(SyncSender<()>, Receiver<()>)>,
    phase: String,
    round: u64,
    capture_start: u64,
    capture_index: usize,
    keepalive_pending: Option<usize>,
    report_count_at_capture: usize,
    eta_ms: Option<u64>,
    wait_entered: bool,
    first_ocr_tick: bool,
}

impl Driver {
    fn step(&mut self, clock: &Arc<VirtualClock>, precise: bool) {
        while let Ok(envelope) = self.events.try_recv() {
            let event = envelope.event;
            match event["type"].as_str() {
                Some("phase") => {
                    self.phase = event["phase"].as_str().unwrap().to_owned();
                    if self.phase == "naming" && self.scenario == Scenario::PrepareLate {
                        self.observations.lock().unwrap().writes_at_prepare =
                            Some(self.transport.writes().len());
                        assert!(clock.advance_by(Duration::from_secs(60)));
                    }
                    if self.phase == "waitTrigger" && self.scenario == Scenario::SlowHandoff {
                        self.port
                            .manual_channel()
                            .set_state(ManualChannelState::Enabled)
                            .unwrap();
                        let gate = self.transport.block_next_write_completion();
                        let port = self.port.clone();
                        let pending = thread::spawn(move || port.send_neutral());
                        let mut states = self.port.subscribe_output();
                        assert!(gate.wait_until_entered(Instant::now() + TIMEOUT));
                        self.observations.lock().unwrap().writes_at_prepare =
                            Some(self.transport.writes().len());
                        let clock = Arc::clone(clock);
                        thread::spawn(move || {
                            let deadline = Instant::now() + TIMEOUT;
                            loop {
                                let state =
                                    states.next_until(deadline).expect("取名接管未封存手动输入");
                                if state.manual_state == ManualChannelState::Standby {
                                    break;
                                }
                            }
                            assert!(clock.advance_by(Duration::from_secs(60)));
                            gate.release();
                            assert!(matches!(
                                pending.join().unwrap(),
                                controller_port::NeutralReceipt::SerialWrite { .. }
                            ));
                        });
                    }
                    if self.phase == "ocr" {
                        self.first_ocr_tick = true;
                    }
                }
                Some("capture.progress") if event["done"] == 0 => {
                    self.round = event["round"].as_u64().unwrap();
                    self.capture_start = clock.now_ms();
                    self.capture_index = 0;
                    self.keepalive_pending = None;
                    self.report_count_at_capture = self.transport.writes().len();
                }
                Some("capture.progress") => {
                    let done = event["done"].as_u64().unwrap() as usize;
                    if done < 64 && done.is_multiple_of(10) {
                        self.keepalive_pending = Some(self.report_count_at_capture + done / 10 * 2);
                    }
                }
                Some("tid.rows") => {
                    self.observations
                        .lock()
                        .unwrap()
                        .writes_at_search
                        .push(self.transport.writes().len());
                    if self.round == 2
                        && let Some((reached, resume)) = self.history_barrier.take()
                    {
                        reached.send(()).unwrap();
                        resume.recv_timeout(TIMEOUT).unwrap();
                    }
                }
                Some("progress") if self.phase == "waitTrigger" => {
                    let eta = event["etaMs"]
                        .as_f64()
                        .or_else(|| event["progress"]["etaMs"].as_f64())
                        .unwrap();
                    if eta > 0.0 {
                        self.eta_ms = Some(eta.ceil() as u64);
                        self.wait_entered = false;
                    }
                }
                _ => {}
            }
        }
        if precise {
            return;
        }
        match self.phase.as_str() {
            "capture" if self.capture_index < self.blink_frames.len() => {
                if let Some(neutral_count) = self.keepalive_pending.take()
                    && self.transport.writes().len() < neutral_count
                {
                    self.keepalive_pending = Some(neutral_count);
                    assert!(clock.advance_by(Duration::from_millis(101)));
                    return;
                }
                let (offset, closed) = self.blink_frames[self.capture_index];
                self.capture_index += 1;
                let at = self.capture_start + offset;
                assert!(clock.advance_to(at));
                self.frames.publish(at, closed);
            }
            "waitTrigger" => {
                if !std::mem::replace(&mut self.wait_entered, true) {
                    return;
                }
                if let Some(eta) = self.eta_ms.take() {
                    let late = if self.scenario == Scenario::WaitLate {
                        60_000
                    } else {
                        0
                    };
                    assert!(clock.advance_by(Duration::from_millis(eta + late)));
                } else {
                    // 等待函数第一读建立期限，第二读必须越过最多 10 ms 的轮询等待。
                    assert!(clock.advance_by(Duration::from_millis(2)));
                }
            }
            "naming" if self.scenario == Scenario::FirstInputLate => {
                // 由脚本的 WAIT 消耗窗口，令已申请租约后的首键门禁拒绝发送。
                assert!(clock.advance_by(Duration::from_millis(60_000)));
            }
            "naming" => {
                let search = *self
                    .observations
                    .lock()
                    .unwrap()
                    .writes_at_search
                    .last()
                    .unwrap();
                if self.transport.writes()[search..]
                    .iter()
                    .any(|packet| packet.as_slice() == [0, 1, 1, 8, 4, 2, 1, 128])
                {
                    assert!(clock.advance_by(Duration::from_millis(20)));
                }
            }
            "seedScript" => assert!(clock.advance_by(Duration::from_millis(20))),
            "ocr" => {
                assert!(clock.advance_by(Duration::from_millis(20)));
                if std::mem::take(&mut self.first_ocr_tick)
                    && self.scenario != Scenario::NoFreshFrame
                {
                    self.frames.publish(clock.now_ms(), false);
                    self.observations.lock().unwrap().ocr_frames_published += 1;
                }
            }
            _ => {}
        }
    }
}

struct Fixture {
    core: CoreGateway,
    events: Receiver<GatewayEventEnvelope>,
    transport: MockEasyConTransport,
    ocr_calls: Arc<AtomicUsize>,
    observations: Arc<Mutex<Observations>>,
    _directory: Directory,
}

impl Fixture {
    fn new(scenario: Scenario, history_barrier: Option<(SyncSender<()>, Receiver<()>)>) -> Self {
        let directory = Directory::new();
        let scripts = directory.0.join("scripts");
        let naming = if scenario == Scenario::FirstInputLate {
            "WAIT 60000
A 100
"
        } else if scenario == Scenario::ScriptOutput {
            "PRINT 自动化进度\nALERT 自动化告警\nA 100\n"
        } else {
            "A 100
"
        };
        fs::write(scripts.join("naming.ecs"), naming).unwrap();
        fs::write(
            scripts.join("seed.ecs"),
            "B 100
",
        )
        .unwrap();
        let clock = Arc::new(ReplayClock::default());
        let ocr_calls = Arc::new(AtomicUsize::new(0));
        let count = ocr_calls.clone();
        let mut options = GatewayOptions::new(directory.0.join("config"), scripts);
        options.clock = Some(clock.clone());
        options.ocr = Some(Arc::new(MockOcrEngine::new(move |_, path| {
            if path == OcrPath::DetRec {
                return Ok((String::new(), 0.99));
            }
            assert_eq!(path, OcrPath::RecOnly);
            let index = count.fetch_add(1, Ordering::Relaxed);
            let reading = match (scenario, index) {
                (Scenario::MismatchThenVerified, 0) => "573924",
                (Scenario::MismatchThenVerified, _) => "065781",
                (Scenario::Unreadable, _) => "??????",
                _ => "573924",
            };
            Ok((reading.to_owned(), 0.99))
        })));
        let core = CoreGateway::new(options).unwrap();
        let transport = MockEasyConTransport::new();
        core.controller_port()
            .connect_with(VIRTUAL_EASYCON_PORT, Box::new(transport.clone()))
            .unwrap();
        let mut frames = Frames::new(core.frame_hub());
        frames.publish(0, false);
        let snapshot = request(&core, "devices.captureSnapshot", json!({}));
        let roi = json!({"x":0, "y":0, "w":2, "h":2});
        let config_id = "config_m2_tid.json";
        let draft = request(
            &core,
            "config.captureTemplate",
            json!({
                "configId":config_id, "rect":roi, "frameId":snapshot["frameId"], "sourceId":snapshot["sourceId"]
            }),
        );
        request(
            &core,
            "config.saveSeed",
            json!({
                "mode":"create", "templateDraftId":draft["draftId"],
                "config":{"id":config_id, "kind":"tid", "roi":roi, "threshold":0.9, "npc":0}
            }),
        );
        request(
            &core,
            "ocr.setRegion",
            json!({"id":"displayTid", "rect":roi, "frameId":snapshot["frameId"], "sourceId":snapshot["sourceId"]}),
        );
        request(&core, "devices.releaseSnapshot", json!({}));
        let observations = Arc::new(Mutex::new(Observations::default()));
        *clock.driver.lock().unwrap() = Some(Driver {
            scenario,
            events: core.subscribe_events(),
            transport: transport.clone(),
            port: core.controller_port(),
            frames,
            blink_frames: blink_frames(),
            observations: observations.clone(),
            history_barrier,
            phase: String::new(),
            round: 0,
            capture_start: 0,
            capture_index: 0,
            keepalive_pending: None,
            report_count_at_capture: 0,
            eta_ms: None,
            wait_entered: false,
            first_ocr_tick: false,
        });
        let events = core.subscribe_events();
        Self {
            core,
            events,
            transport,
            ocr_calls,
            observations,
            _directory: directory,
        }
    }

    fn start(&self, scenario: Scenario) -> String {
        let mut config = json!({
            "targets":[573924], "seedConfigId":"config_m2_tid.json", "range":13, "delay":2,
            "start":"capture", "loop":{"kind":"count", "count":2}, "scripts":{"seed":"seed.ecs", "naming":"naming.ecs"}
        });
        if scenario == Scenario::MismatchThenVerified {
            config["targets"] = json!([65781]);
        }
        if scenario.ocr() {
            config["ocrEnabled"] = json!(true);
        }
        if matches!(
            scenario,
            Scenario::WaitLate | Scenario::PrepareLate | Scenario::FirstInputLate
        ) {
            config["loop"] = json!({"kind":"once"});
        }
        request(&self.core, "tid.start", json!({"config": config}))["runId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn finish(&self, run_id: &str) -> Vec<Value> {
        let deadline = Instant::now() + TIMEOUT;
        let mut events = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| {
                    panic!(
                        "{error:?}; latest events: {:?}",
                        &events[events.len().saturating_sub(12)..]
                    )
                })
                .event;
            events.push(event);
            // 空闲广播可能早于终态事件，收到终态后以即时查询核实槽位是否已释放。
            if events
                .iter()
                .any(|event| event["type"] == "run.stopped" && event["report"]["runId"] == run_id)
                && request(&self.core, "app.activity", json!({}))["busy"] == false
            {
                break;
            }
        }
        assert!(!self.core.controller_port().output().lease_active);
        events
    }
}

fn naming(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["type"] == "naming.result")
        .map(|event| &event["result"])
        .collect()
}

fn assert_capture(events: &[Value], round: u64, target_adv: u64) {
    let progressed = events
        .iter()
        .filter(|event| event["type"] == "capture.progress" && event["round"] == round)
        .map(|event| event["done"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(progressed, (0..=64).collect::<Vec<_>>());
    assert!(events.iter().any(|event| event["type"] == "tid.rows"
        && event["round"] == round
        && event["matches"] == json!([target_adv])));
}

#[test]
fn naming_trigger_and_both_first_report_gates_reject_late_work() {
    // Electron tidTiming 的等待、准备、首键三个迟到路径都应在取名区间发出 0 字节。
    for (scenario, vector) in [
        (Scenario::WaitLate, 2),
        (Scenario::PrepareLate, 3),
        (Scenario::FirstInputLate, 4),
    ] {
        let fixture = Fixture::new(scenario, None);
        let run = fixture.start(scenario);
        let events = fixture.finish(&run);
        assert_capture(&events, 1, 4);
        let actual = naming(&events);
        assert_eq!(actual.len(), 1);
        let expected = &golden()["tidTiming"][vector]["result"];
        for key in ["status", "targetTid", "targetAdv", "triggerAdv"] {
            assert_eq!(actual[0][key], expected[key], "{scenario:?} {key}");
        }
        assert!(
            actual[0]["actualAdv"].as_u64().unwrap() > actual[0]["triggerAdv"].as_u64().unwrap()
        );
        let observations = fixture.observations.lock().unwrap();
        if scenario == Scenario::PrepareLate {
            assert_eq!(
                observations.writes_at_prepare,
                observations.writes_at_search.first().copied()
            );
        }
        assert!(
            fixture.transport.writes()[observations.writes_at_search[0]..].is_empty(),
            "{scenario:?}"
        );
        fixture.core.shutdown_drain().unwrap();
    }
}

#[test]
fn default_naming_keeps_the_scene_without_ocr() {
    // tidTiming[0] 与 tidScreenVerification：旧配置缺省不进入校验，保留现场供人工确认。
    let fixture = Fixture::new(Scenario::Manual, None);
    let run = fixture.start(Scenario::Manual);
    let events = fixture.finish(&run);
    assert_capture(&events, 1, 4);
    let actual = naming(&events);
    assert_eq!(actual.len(), 1);
    let corpus = golden();
    let expected = &corpus["tidTiming"][0]["result"];
    for key in [
        "status",
        "targetTid",
        "targetAdv",
        "triggerAdv",
        "actualAdv",
    ] {
        assert_eq!(actual[0][key], expected[key], "{key}");
    }
    let waited = actual[0]["waitedMs"].as_f64().unwrap();
    let expected_wait = expected["waitedMs"].as_f64().unwrap();
    assert!(
        (waited - expected_wait).abs() <= 3.0,
        "{waited} ms vs {expected_wait} ms"
    );
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == "phase" && event["phase"] == "ocr")
    );
    assert_eq!(fixture.ocr_calls.load(Ordering::Relaxed), 0);
    let observations = fixture.observations.lock().unwrap();
    assert_eq!(observations.ocr_frames_published, 0);
    let writes = fixture.transport.writes();
    let first = writes[observations.writes_at_search[0]..]
        .iter()
        .find(|packet| packet.as_slice() != [0, 0, 1, 8, 4, 2, 1, 128])
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join("");
    assert_eq!(first, corpus["namingFirstReport"][1].as_str().unwrap());
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn verified_and_unreadable_stop_without_reopening() {
    // tidScreenVerification 固定已核对、无法识别、没有新帧三个保留现场的分支。
    for (scenario, status, count) in [
        (Scenario::Verified, "verified", 1),
        (Scenario::Unreadable, "unreadable", 1),
        (Scenario::NoFreshFrame, "unreadable", 0),
    ] {
        let fixture = Fixture::new(scenario, None);
        let run = fixture.start(scenario);
        let events = fixture.finish(&run);
        assert_capture(&events, 1, 4);
        let actual = naming(&events);
        assert_eq!(actual.len(), 1);
        assert_eq!(actual[0]["status"], status);
        assert_eq!(fixture.ocr_calls.load(Ordering::Relaxed), count);
        assert!(
            !fixture
                .transport
                .reports()
                .iter()
                .any(|report| report.buttons == [SwitchButton::B])
        );
        let report = request(
            &fixture.core,
            "records.stopReport",
            json!({"runId":run, "round":1}),
        );
        assert_eq!(report["round"], 1, "{report}");
        assert_eq!(report["framePreserved"], true, "{report}");
        fixture.core.shutdown_drain().unwrap();
    }
}

#[test]
fn mismatch_reverses_and_reopens_then_clear_preserves_active_and_manual_rows() {
    // Electron tidHistoryClear 固定按 runId 和 throughRound 清历史，活跃轮及手动表不被移除。
    let (reached, wait) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let scenario = Scenario::MismatchThenVerified;
    let fixture = Fixture::new(scenario, Some((reached, resume)));
    let core = &fixture.core;
    let manual = request(
        core,
        "tid.table.generate",
        json!({"seed0":"1111111122222222", "seed1":"3333333344444444", "range":6}),
    );
    let run = fixture.start(scenario);
    wait.recv_timeout(TIMEOUT).unwrap();
    let row_page = |round| {
        request(
            core,
            "tid.rows",
            json!({"runId":run, "round":round, "offset":0, "limit":14}),
        )
    };
    let manual_page = || {
        request(
            core,
            "tid.rows",
            json!({"tableId":manual["tableId"], "offset":0, "limit":14}),
        )
    };
    assert_eq!(row_page(1)["total"], 14);
    assert_eq!(row_page(2)["total"], 14);
    let timeline = request(core, "records.timeline", json!({"runId":run, "round":1}));
    assert!(timeline.to_string().contains("反查"), "{timeline}");
    let manual_before = manual_page();
    assert_eq!(manual_before["total"], 7);
    assert_eq!(
        request(core, "records.clear", json!({"runId":run, "round":1}))["cleared"],
        1
    );
    assert_eq!(row_page(1)["total"], 0);
    assert_eq!(row_page(2)["total"], 14);
    assert_eq!(manual_page(), manual_before);
    release.send(()).unwrap();
    let events = fixture.finish(&run);
    assert_capture(&events, 1, 13);
    assert_capture(&events, 2, 13);
    let actual = naming(&events);
    assert_eq!(
        actual
            .iter()
            .map(|result| result["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["mismatch", "verified"]
    );
    // 前端回放需先重建活跃轮，再追加同轮时间轴并应用终态。
    let snapshot = serde_json::to_value(core.snapshot_bundle()).unwrap();
    let replay = snapshot["events"].as_array().unwrap();
    let round = replay
        .iter()
        .position(|e| e["type"] == "round.started" && e["summary"]["round"] == 2)
        .unwrap();
    let timeline = replay
        .iter()
        .position(|e| e["type"] == "timeline" && e["item"]["round"] == 2)
        .unwrap();
    let terminal = replay
        .iter()
        .position(|e| e["type"] == "run.stopped")
        .unwrap();
    assert!(round < timeline && timeline < terminal);
    assert!(
        snapshot["cursors"]["timeline"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );
    assert!(events.iter().any(|event| event["type"] == "records.cleared"
        && event["runId"] == run
        && event["round"] == 1
        && event["throughRound"].is_null()));
    assert_eq!(
        fixture
            .transport
            .reports()
            .iter()
            .filter(|report| report.buttons == [SwitchButton::B])
            .count(),
        1
    );
    assert_eq!(
        fixture
            .transport
            .reports()
            .iter()
            .filter(|report| report.buttons == [SwitchButton::A])
            .count(),
        2
    );
    assert_eq!(
        fixture
            .transport
            .reports()
            .iter()
            .filter(|report| **report
                == SwitchReport {
                    buttons: vec![SwitchButton::L],
                    ..SwitchReport::NEUTRAL
                })
            .count(),
        12
    );
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn naming_slow_handoff_crosses_frame_without_sending_any_bytes_in_window() {
    let fixture = Fixture::new(Scenario::SlowHandoff, None);
    let run = fixture.start(Scenario::SlowHandoff);
    let events = fixture.finish(&run);
    let result = naming(&events);
    assert_eq!(result[0]["status"], "skippedLate");
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "run.stopped"
                && event["report"]["code"] == "missedTrigger")
    );
    assert!(result[0]["actualAdv"].as_u64().unwrap() > result[0]["triggerAdv"].as_u64().unwrap());
    let boundary = fixture
        .observations
        .lock()
        .unwrap()
        .writes_at_prepare
        .unwrap();
    assert_eq!(
        fixture.transport.writes()[boundary..]
            .iter()
            .map(Vec::len)
            .sum::<usize>(),
        0
    );
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn automation_print_and_alert_keep_script_position_and_round() {
    let fixture = Fixture::new(Scenario::ScriptOutput, None);
    let run = fixture.start(Scenario::ScriptOutput);
    let events = fixture.finish(&run);
    for (command, text, level, line) in [
        ("PRINT", "自动化进度", "info", 1),
        ("ALERT", "自动化告警", "warn", 2),
    ] {
        let matching: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "log" && e["entry"]["text"] == text)
            .collect();
        let [event] = matching.as_slice() else {
            panic!("{command}: {matching:?}")
        };
        let entry = &event["entry"];
        assert_eq!(entry["runId"], run);
        assert_eq!(entry["round"], 1);
        assert_eq!(entry["level"], level);
        assert_eq!(entry["context"]["command"], command);
        assert_eq!(
            entry["context"]["location"],
            json!({"file":"naming.ecs","line":line})
        );
    }
    fixture.core.shutdown_drain().unwrap();
}
