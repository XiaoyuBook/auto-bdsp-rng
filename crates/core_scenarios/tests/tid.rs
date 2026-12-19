//! 经 Gateway 回放 64 眨、取名时序以及完成后停机。

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::{Clock, VirtualClock};
use bdsp_core_gateway::{
    CoreGateway, GatewayError, GatewayEventEnvelope, GatewayHostPorts, GatewayOptions,
    HeadlessHostPorts, VIRTUAL_EASYCON_PORT,
};
use bdsp_rng::{SeedPair64, Xorshift128};
use controller_port::{
    ControllerError, ControllerPort, ManualChannelState, MockEasyConTransport, SwitchButton,
    SwitchReport,
};
use notifier::{SecretCipher, TerminalEvent};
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
    VideoOutage,
    NoOcr,
    NoOcrScript,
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
    fn is_virtual(&self) -> bool {
        true
    }

    // SPEC-18：复核每项期限不能释放下一道采样栅栏或驱动下一张画面。
    fn peek_ms(&self) -> u64 {
        self.clock.now_ms()
    }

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

    fn publish_zoomed(&mut self, time: u64) {
        const WIDTH: usize = 64;
        const HEIGHT: usize = 48;
        let mut bytes = vec![0; WIDTH * HEIGHT];
        for row in bytes.chunks_exact_mut(WIDTH) {
            row[5..WIDTH - 5].fill(120);
        }
        for y in 27..37 {
            for x in 44..58 {
                if y == 27 || y == 36 || x == 44 || x == 57 {
                    bytes[y * WIDTH + x] = 255;
                }
            }
        }
        self.sequence += 1;
        self.hub
            .publish(Arc::new(RawFrame {
                frame_id: self.sequence,
                frame_seq: self.sequence,
                captured_at_ms: time,
                width: WIDTH as u32,
                height: HEIGHT as u32,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: WIDTH,
                }],
                bytes: bytes.into(),
                ..self.base.clone()
            }))
            .unwrap();
    }

    fn publish(&mut self, time: u64, closed: bool) {
        self.sequence += 1;
        self.hub
            .publish(Arc::new(RawFrame {
                frame_id: self.sequence,
                frame_seq: self.sequence,
                captured_at_ms: time,
                bytes: Vec::from(if closed { CLOSED } else { OPEN }).into(),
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
        // SPEC-23：眨眼间的睁眼帧用于结束冷却，最后一次闭眼立即交接，不应消费末次睁眼。
        frames.extend([(at, true), (at + 710, false)]);
        time += rng.rangefloat(100.0, 370.0) / 30.0 - 0.048;
    }
    frames
}

#[derive(Default)]
struct Observations {
    writes_at_search: Vec<usize>,
    writes_at_prepare: Option<usize>,
}

struct Driver {
    scenario: Scenario,
    events: Receiver<GatewayEventEnvelope>,
    transport: MockEasyConTransport,
    port: ControllerPort,
    frames: Frames,
    blink_frames: Vec<(u64, bool)>,
    observations: Arc<Mutex<Observations>>,
    phase: String,
    round: u64,
    capture_start: u64,
    capture_index: usize,
    keepalive_pending: Option<usize>,
    report_count_at_capture: usize,
    seed_script_fence: usize,
    eta_ms: Option<u64>,
    wait_entered: bool,
    handoff_crossed: bool,
}

impl Driver {
    fn step(&mut self, clock: &Arc<VirtualClock>, precise: bool) {
        while let Ok(envelope) = self.events.try_recv() {
            let event = envelope.event;
            match event["type"].as_str() {
                Some("phase") => {
                    self.phase = event["phase"].as_str().unwrap().to_owned();
                    if self.phase == "seedScript" {
                        self.seed_script_fence = self.transport.reports().len();
                    }
                    if self.phase == "naming" && self.scenario == Scenario::PrepareLate {
                        self.observations.lock().unwrap().writes_at_prepare =
                            Some(self.transport.writes().len());
                        assert!(clock.advance_by(Duration::from_secs(60)));
                    }
                    if self.phase == "waitTrigger" && self.scenario == Scenario::SlowHandoff {
                        self.handoff_crossed = false;
                        // SPEC-LOCK: 自动 TID 倒计时无动作租约时仍持有任务预留，禁止外部启用手动或发归中。
                        assert_eq!(
                            self.port
                                .manual_channel()
                                .set_state(ManualChannelState::Enabled),
                            Err(ControllerError::Busy)
                        );
                        assert!(matches!(
                            self.port.send_neutral(),
                            controller_port::NeutralReceipt::Failed {
                                error: ControllerError::Busy,
                                ..
                            }
                        ));
                    }
                    if self.phase == "naming" && self.scenario == Scenario::SlowHandoff {
                        self.observations.lock().unwrap().writes_at_prepare =
                            Some(self.transport.writes().len());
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
            // SPEC-14: 取名脚本在 `acquire_neutral()` 拿到租约后、发出首键前仍需复核同一时钟；
            // 即使交接阶段跨过目标帧，也必须静默释放租约且在取名窗口内发送 0 字节。
            if self.phase == "naming"
                && self.scenario == Scenario::SlowHandoff
                && self.port.output().lease_active
                && !self.handoff_crossed
            {
                self.handoff_crossed = true;
                assert!(clock.advance_by(Duration::from_secs(60)));
            }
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
                    if self.scenario == Scenario::VideoOutage {
                        // SPEC-06: 第二次读时让采集持续断流，然后推进取名时钟以检验发键门禁。
                        let hub = &self.frames.hub;
                        let deadline = Instant::now() + Duration::from_secs(7);
                        while hub.hard_fault(hub.generation()).is_none() {
                            assert!(Instant::now() < deadline, "TID 倒计时未收到断流故障");
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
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
            "seedScript" => {
                assert!(clock.advance_by(Duration::from_millis(20)));
                if self.scenario == Scenario::NoOcrScript {
                    // SPEC-01: 起步和重开模拟独立的放大。双按 HOME 后才提供复验画面。
                    let reports = self.transport.reports();
                    let homes = reports[self.seed_script_fence..]
                        .iter()
                        .filter(|r| r.buttons == [SwitchButton::Home])
                        .count();
                    if homes < 2 {
                        self.frames.publish_zoomed(clock.now_ms());
                    } else {
                        self.frames.publish(clock.now_ms(), false);
                    }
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
    fn new(scenario: Scenario) -> Self {
        Self::with_host(scenario, Arc::new(HeadlessHostPorts::default()))
    }

    // SPEC-LOCK：接管回调只由本用例的无头宿主驱动，不依赖实体键盘和串口。
    fn with_host(scenario: Scenario, host: Arc<dyn GatewayHostPorts>) -> Self {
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
        options.host = host;
        options.clock = Some(clock.clone());
        if !matches!(
            scenario,
            Scenario::NoOcr | Scenario::VideoOutage | Scenario::NoOcrScript
        ) {
            options.ocr = Some(Arc::new(MockOcrEngine::new(move |_, path| {
                if path == OcrPath::DetRec {
                    return Ok((String::new(), 0.99));
                }
                assert_eq!(path, OcrPath::RecOnly);
                count.fetch_add(1, Ordering::Relaxed);
                Ok(("573924".into(), 0.99))
            })));
        }
        let core = CoreGateway::new(options).unwrap();
        let transport = MockEasyConTransport::new();
        core.controller_port()
            .connect_with(VIRTUAL_EASYCON_PORT, Box::new(transport.clone()))
            .unwrap();
        if scenario == Scenario::VideoOutage {
            let generation = core.frame_hub().generation();
            let source = SyntheticSource::color_bars(
                "tid-outage",
                generation,
                64,
                48,
                60,
                Fault::NoFramesAfter(0),
            )
            .unwrap();
            core.video_capture()
                .lock()
                .unwrap()
                .start(source, 1_000)
                .unwrap();
        }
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
            phase: String::new(),
            round: 0,
            capture_start: 0,
            capture_index: 0,
            keepalive_pending: None,
            report_count_at_capture: 0,
            seed_script_fence: 0,
            eta_ms: None,
            wait_entered: false,
            handoff_crossed: false,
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
            "targets":[573924], "wakeBeforeCapture":false,"seedConfigId":"config_m2_tid.json", "range":13, "delay":2,
            "start":"capture", "loop":{"kind":"count", "count":2}, "ocrEnabled":true, "scripts":{"seed":"seed.ecs", "naming":"naming.ecs"}
        });
        if matches!(
            scenario,
            Scenario::WaitLate | Scenario::PrepareLate | Scenario::FirstInputLate
        ) {
            config["loop"] = json!({"kind":"once"});
        }
        if scenario == Scenario::NoOcrScript {
            config["start"] = json!("script");
            // 黄金向量的 0–13 帧不含此目标，强制走到第二轮测种脚本。
            config["targets"] = json!([999_999]);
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

// SPEC-22/LOCK：在预检成功、工作线程创建前固定暂停，精确区分接管前写盘和准入后提交。
struct StartupHost {
    entered: mpsc::Sender<()>,
    resume: Mutex<Receiver<Result<(), GatewayError>>>,
}

impl GatewayHostPorts for StartupHost {
    fn takeover(&self) -> Result<(), GatewayError> {
        self.entered.send(()).unwrap();
        self.resume.lock().unwrap().recv_timeout(TIMEOUT).unwrap()
    }
    fn write_clipboard(&self, _: &str) -> Result<(), GatewayError> {
        unreachable!()
    }
    fn save_path(&self, _: &str) -> Result<Option<PathBuf>, GatewayError> {
        unreachable!()
    }
    fn toast(&self, _: &TerminalEvent) -> Result<(), GatewayError> {
        Ok(())
    }
    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        HeadlessHostPorts::default().secret_cipher()
    }
}

#[test]
fn tid_start_commits_only_after_takeover_and_worker_admission() {
    // SPEC-22/9C：完整的新目标池也不能因失败启动而覆盖玩家之前主动保存的配置。
    for case in [
        "takeover",
        "cancel",
        "video",
        "controller",
        "shutdown",
        "corrupt",
        #[cfg(windows)]
        "write",
        "accepted",
    ] {
        let (entered, at_takeover) = mpsc::channel();
        let (resume, decision) = mpsc::channel();
        let fixture = Fixture::with_host(
            Scenario::Manual,
            Arc::new(StartupHost {
                entered,
                resume: Mutex::new(decision),
            }),
        );
        let core = &fixture.core;
        let mut draft = json!({"targets":[123456], "wakeBeforeCapture":false,"seedConfigId":"config_m2_tid.json", "range":13,
            "delay":2, "start":"capture", "loop":{"kind":"once"},
            "scripts":{"seed":"seed.ecs", "naming":"naming.ecs"}});
        request(core, "tid.saveConfig", json!({"config":draft}));
        let file = fixture._directory.0.join("config/automation/tid.json");
        let before = fs::read(&file).unwrap();
        draft["targets"] = json!([456789]);
        if case == "accepted" {
            // SPEC-22：成功启动仍沿用显式保存的目标去重、顺序和空白可选脚本清理。
            draft["targets"] = json!([456789, "001234", 456789, 1234]);
            draft["scripts"]["seed"] = json!("   ");
        }
        let payload = json!({"config":draft});
        if case == "takeover" {
            // 预检和失效的设备代数均不能触发接管或写盘。
            request(core, "tid.preflight", payload.clone());
            for field in ["targets", "deviceGeneration"] {
                let mut bad = payload.clone();
                if field == "targets" {
                    bad["config"][field] = json!([]);
                } else {
                    bad[field] = json!({"video":0,"controller":0});
                }
                let err = core.request("tid.start", bad).unwrap_err();
                assert_eq!(err.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
                assert_eq!(fs::read(&file).unwrap(), before);
            }
        }
        let (during, result) = thread::scope(|scope| {
            let start = scope.spawn(|| core.request("tid.start", payload));
            at_takeover.recv_timeout(TIMEOUT).unwrap();
            let during = fs::read(&file).unwrap();
            // 接管期间明确读一次忙碌，防止活动总线把启动前后相同的空闲状态去重。
            assert_eq!(request(core, "app.activity", json!({}))["busy"], true);
            // SPEC-LOCK：关窗时由生产 spawn 拒绝新工作线程，失败前不得发布准备事件。
            #[cfg(windows)]
            let _deny_replace = (case == "write").then(|| {
                use std::os::windows::fs::OpenOptionsExt;
                fs::File::options()
                    .read(true)
                    .share_mode(1)
                    .open(&file)
                    .unwrap()
            });
            match case {
                "cancel" => core.emergency_stop(),
                // SPEC-22/9C：接管可阻塞。预检之后才损坏的原件也不能被准备好的草稿覆盖。
                "corrupt" => fs::write(&file, "[[654321]]").unwrap(),
                "video" => {
                    core.frame_hub().advance_generation();
                }
                "controller" => core.controller_port().disconnect_neutral().unwrap(),
                "accepted" => {
                    // SPEC-LOCK：上一任务迟到的停止请求不影响本次尚未发布的任务。
                    request(core, "task.stop", json!({"runId":"old"}));
                }
                "shutdown" => {
                    scope.spawn(|| core.shutdown_drain().unwrap());
                    let deadline = Instant::now() + TIMEOUT;
                    while request(core, "app.activity", json!({}))["mode"] != "shuttingDown" {
                        assert!(Instant::now() < deadline);
                        thread::yield_now();
                    }
                }
                _ => {}
            }
            resume
                .send(if case == "takeover" {
                    Err(GatewayError::new("模拟键盘接管失败"))
                } else {
                    Ok(())
                })
                .unwrap();
            (during, start.join().unwrap())
        });
        if case == "accepted" {
            // 只有成功启动才持久化；玩家随后立即取消不能回滚已接收的目标池。
            let receipt = result.unwrap();
            let run = receipt["runId"].as_str().unwrap();
            assert_eq!(receipt, json!({"runId":run}));
            // 直接检查文件，避免 getConfig 读取时的规范化掩盖持久化错误。
            let committed: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert_eq!(committed["targets"], json!([456789, 1234]));
            assert_eq!(
                committed["scripts"],
                json!({"seed":null,"naming":"naming.ecs"})
            );
            request(core, "task.stop", json!({"runId":run}));
            let events = fixture.finish(run);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["type"] == "run.preparing")
                    .count(),
                1
            );
            assert_eq!(request(core, "tid.getConfig", json!({})), committed);
        } else {
            let err = result.unwrap_err();
            match case {
                "takeover" => assert_eq!(err.message, "模拟键盘接管失败"),
                "cancel" => assert!(err.message.contains("取消")),
                "video" | "controller" => {
                    assert_eq!(err.code.as_deref(), Some("PREFLIGHT_BLOCKED"))
                }
                "shutdown" => assert_eq!(err.code.as_deref(), Some("SHUTTING_DOWN")),
                "corrupt" => assert!(err.message.contains("备份"), "{err:?}"),
                "write" => assert!(err.message.contains("os error"), "{err:?}"),
                _ => unreachable!(),
            }
            let original: &[u8] = if case == "corrupt" {
                b"[[654321]]"
            } else {
                &before
            };
            assert_eq!(fs::read(&file).unwrap(), original, "{case}");
            // SPEC-LOCK：失败后最后一次活动广播也要反映已释放的预留，不能靠再次查询解锁界面。
            let events: Vec<_> = fixture.events.try_iter().map(|e| e.event).collect();
            assert!(!events.iter().any(|e| e["type"] == "run.preparing"));
            let last = events
                .iter()
                .rev()
                .find(|e| e["type"] == "app.activity")
                .unwrap();
            assert_eq!(last["activity"]["busy"], false, "{case}");
            assert!(
                fixture
                    .transport
                    .reports()
                    .iter()
                    .all(|r| *r == SwitchReport::NEUTRAL)
            );
        }
        assert_eq!(during, before, "接管时不能提前写盘：{case}");
        assert!(!core.controller_port().output().input_locked(), "{case}");
        assert_eq!(
            request(core, "app.activity", json!({}))["busy"],
            false,
            "{case}"
        );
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
        let fixture = Fixture::new(scenario);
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
    // SPEC-24: 历史开关不能触发取名后 OCR；SPEC-15: 64 眨解出的 Seed 回填工具页。
    let fixture = Fixture::new(Scenario::Manual);
    let run = fixture.start(Scenario::Manual);
    let events = fixture.finish(&run);
    assert_capture(&events, 1, 4);
    let accepted = events
        .iter()
        .find(|e| e["type"] == "capture.lastSuccessfulSeed")
        .unwrap();
    let seed = &accepted["lastSuccessfulSeed"];
    assert_eq!(seed["source"], "tid");
    assert_eq!(
        fixture.core.request("capture.state", json!({})).unwrap()["lastSuccessfulSeed"],
        *seed
    );
    assert!(events.iter().any(|e| e["type"] == "round.updated"
        && e["summary"]["seed0"] == seed["seed0"]
        && e["summary"]["seed1"] == seed["seed1"]));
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
fn tid_without_ocr_can_start_and_name() {
    let fixture = Fixture::new(Scenario::NoOcr);
    let run = fixture.start(Scenario::NoOcr);
    let events = fixture.finish(&run);
    assert_capture(&events, 1, 4);
    assert_eq!(naming(&events)[0]["status"], "done");
    assert!(
        fixture
            .transport
            .reports()
            .iter()
            .all(|r| r.buttons != [SwitchButton::Home])
    );
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn tid_without_ocr_checks_zoom_before_both_seed_scripts() {
    let fixture = Fixture::new(Scenario::NoOcrScript);
    let run = fixture.start(Scenario::NoOcrScript);
    let events = fixture.finish(&run);
    let seed_inputs: Vec<_> = fixture
        .transport
        .reports()
        .iter()
        .filter_map(|r| match &r.buttons[..] {
            [SwitchButton::B | SwitchButton::Home] => Some(r.buttons[0]),
            _ => None,
        })
        .collect();
    assert_eq!(
        seed_inputs,
        [
            SwitchButton::Home,
            SwitchButton::Home,
            SwitchButton::B,
            SwitchButton::Home,
            SwitchButton::Home,
            SwitchButton::B
        ]
    );
    assert_eq!(
        events.iter().find(|e| e["type"] == "run.stopped").unwrap()["report"]["round"],
        2
    );
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn tid_preparation_keeps_video_and_neutral_failures_in_the_round_zero_report() {
    // SPEC-06/22：接管时同一代视频断流，轮前保护的首个归中也失败。不能继续测种或漏掉清理结果。
    let (entered, at_takeover) = mpsc::channel();
    let (resume, decision) = mpsc::channel();
    let fixture = Fixture::with_host(
        Scenario::VideoOutage,
        Arc::new(StartupHost {
            entered,
            resume: Mutex::new(decision),
        }),
    );
    let hub = fixture.core.frame_hub();
    let transport = fixture.transport.clone();
    let before = transport.reports();
    let run = thread::scope(|scope| {
        scope.spawn(move || {
            at_takeover.recv_timeout(TIMEOUT).unwrap();
            let deadline = Instant::now() + TIMEOUT;
            while hub.hard_fault(hub.generation()).is_none() {
                assert!(Instant::now() < deadline, "准备阶段未收到断流故障");
                thread::sleep(Duration::from_millis(10));
            }
            transport.set_disconnected(true);
            resume.send(Ok(())).unwrap();
        });
        fixture.start(Scenario::VideoOutage)
    });
    let events = fixture.finish(&run);
    assert!(!events.iter().any(|e| e["type"] == "round.started"));
    let stops: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "run.stopped")
        .collect();
    assert_eq!(stops.len(), 1);
    let report = &stops[0]["report"];
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["round"], 0);
    assert_eq!(report["code"], "deviceLost");
    assert!(detail.starts_with("视频采集硬故障：连续 5 秒无新帧"));
    assert!(detail.contains("返回 Switch 桌面失败"), "{report}");
    assert_eq!(report["controllerNeutral"]["status"], "failed");
    assert_eq!(report["controllerNeutral"]["errorCode"], "neutral_failed");
    assert_eq!(report["inputsStopped"], true);
    assert_eq!(fixture.transport.reports(), before);
    assert!(!fixture.core.controller_port().output().input_locked());
    fixture.transport.set_disconnected(false);
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn tid_countdown_blocks_naming_after_sustained_video_outage() {
    let fixture = Fixture::new(Scenario::VideoOutage);
    let run = fixture.start(Scenario::VideoOutage);
    let events = fixture.finish(&run);
    assert_capture(&events, 1, 4);
    let stop = events.iter().find(|e| e["type"] == "run.stopped").unwrap();
    assert_eq!(stop["report"]["code"], "deviceLost");
    assert!(
        stop["report"]["detail"]
            .as_str()
            .unwrap()
            .starts_with("视频采集硬故障：连续 5 秒无新帧")
    );
    let fence = fixture.observations.lock().unwrap().writes_at_search[0];
    let writes = fixture.transport.writes();
    let reports = fixture.transport.reports();
    let after = &reports[reports.len() - (writes.len() - fence)..];
    assert_eq!(after[0], SwitchReport::NEUTRAL);
    assert_eq!(
        after
            .iter()
            .filter(|r| r.buttons == [SwitchButton::Home])
            .count(),
        1
    );
    assert!(
        after
            .iter()
            .all(|r| *r == SwitchReport::NEUTRAL || r.buttons == [SwitchButton::Home])
    );
    fixture.core.shutdown_drain().unwrap();
}

#[test]
fn naming_slow_handoff_crosses_frame_without_sending_any_bytes_in_window() {
    let fixture = Fixture::new(Scenario::SlowHandoff);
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
    let fixture = Fixture::new(Scenario::ScriptOutput);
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

#[test]
fn spec14_naming_may_use_a_normal_expression_named_flash() {
    // SPEC-14/24/31：取名脚本只按第 64 眨与 Delay 定时。名称恰好叫 _闪帧 的变量按 ECS 求值，
    // 不得被当作定点撞闪的固定等待。用表达式的实际结果选择按键，防止只删掉整行。
    for text in [
        "_闪帧 = 10\nA 1",
        "_闪帧 = \"普通文字\"\nA 1",
        "_闪帧 = 1000001\nA 1",
        "_闪帧 = 1 + 1\nA 1",
        "_闪帧 = 1 + 1\nIF _闪帧 == 2\nA 1\nELSE\nB 1\nENDIF",
    ] {
        let fixture = Fixture::new(Scenario::NoOcr);
        request(
            &fixture.core,
            "scripts.save",
            json!({"path":"naming.ecs","text":text}),
        );
        let run = fixture.start(Scenario::NoOcr);
        let events = fixture.finish(&run);
        assert_capture(&events, 1, 4);
        let result = naming(&events);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["status"], "done");
        assert_eq!(result[0]["triggerAdv"], 2);
        assert_eq!(result[0]["actualAdv"], 2);
        let reports = fixture.transport.reports();
        let keys: Vec<_> = reports
            .iter()
            .flat_map(|r| r.buttons.iter().copied())
            .filter(|key| *key != SwitchButton::L)
            .collect();
        assert_eq!(keys, [SwitchButton::A]);
        assert_eq!(reports.last(), Some(&SwitchReport::NEUTRAL));
        assert_eq!(fixture.ocr_calls.load(Ordering::Relaxed), 0);
        fixture.core.shutdown_drain().unwrap();
    }
}
