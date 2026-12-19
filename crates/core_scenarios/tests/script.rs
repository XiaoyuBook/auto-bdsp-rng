//! M2 场景 5。用正式网关命令、解释器和虚拟串口回放 A-core 与 D。

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use arbiter::{Clock, VirtualClock};
use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
use bdsp_core_gateway::{
    CoreGateway, GatewayError, GatewayEventEnvelope, GatewayHostPorts, GatewayOptions,
    HeadlessHostPorts, next_manual_edge,
};

use controller_port::{
    ControllerError, HatDir, ManualChannelState, ManualInputChange, ManualInputEdge,
    MockEasyConTransport, SwitchButton, SwitchReport,
};
use ecs_assets::{ImageLabel, ScriptLocation, ScriptRepository};
use ecs_runtime::{
    AdapterError, LabelEvaluator, ScriptProgress, ScriptRuntime, ScriptStatus, compile_bundle,
};
use notifier::{SecretCipher, TerminalEvent};
use serde_json::{Value, json};
use video_hub::{FrameHub, LatestFrameHub, RawFrame, VideoError};
use vision_ops::{
    ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath, OcrReading},
    pixel::RgbaImage,
};

const SCRIPT_GOLDEN: &str = include_str!("../../test_corpus/scripts/ecs_and_il_vectors.json");
const PAD_GOLDEN: &str =
    include_str!("../../test_corpus/controller/easycon_protocol_and_keepalive.json");
const SCRIPT_PATH: &str = "场景 回放.ecs";

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(4)
}

#[derive(Default)]
struct Host {
    inner: HeadlessHostPorts,
    takeovers: AtomicUsize,
}

impl GatewayHostPorts for Host {
    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
        self.inner.write_clipboard(text)
    }
    fn save_path(&self, name: &str) -> Result<Option<PathBuf>, GatewayError> {
        self.inner.save_path(name)
    }
    fn toast(&self, event: &TerminalEvent) -> Result<(), GatewayError> {
        self.inner.toast(event)
    }
    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.inner.secret_cipher()
    }
    fn takeover(&self) -> Result<(), GatewayError> {
        // 记录宿主钩子调用。输入拒绝、排队和待机由生产手动通道处理。
        self.takeovers.fetch_add(1, Relaxed);
        Ok(())
    }
}

struct Replay {
    core: CoreGateway,
    clock: Arc<VirtualClock>,
    serial: MockEasyConTransport,
    host: Arc<Host>,
    root: PathBuf,
}

impl Replay {
    fn new(ocr: Option<Arc<dyn OcrEngine>>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "BDSP 场景五 {}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let clock = Arc::new(VirtualClock::default());
        let host = Arc::new(Host::default());
        let mut options = GatewayOptions::new(root.join("用户 配置"), root.join("内置 脚本"));
        options.clock = Some(clock.clone());
        options.ocr = ocr;
        options.host = host.clone();
        let core = CoreGateway::new(options).unwrap();
        let serial = MockEasyConTransport::new();
        core.controller_port()
            .connect_with("COM17", Box::new(serial.clone()))
            .unwrap();
        Self {
            core,
            clock,
            serial,
            host,
            root,
        }
    }

    fn request(&self, command: &str, payload: Value) -> Value {
        self.core
            .request(command, payload)
            .unwrap_or_else(|error| panic!("{command}: {error}"))
    }

    fn start_script(&self, text: &str) {
        self.request("scripts.run", json!({"path": SCRIPT_PATH, "text":text}));
    }

    fn keyboard(&self, pressed: bool) -> bool {
        let port = self.core.controller_port();
        port.manual_channel()
            .submit(ManualInputEdge {
                connection_generation: port.output().connection_generation,
                edge_seq: next_manual_edge(),
                observed_at_ms: self.clock.now_ms(),
                change: ManualInputChange::Button {
                    button: SwitchButton::Home,
                    pressed,
                },
            })
            .unwrap()
    }

    fn enable_keyboard(&self) {
        self.core
            .controller_port()
            .manual_channel()
            .set_state(ManualChannelState::Enabled)
            .unwrap();
    }

    fn assert_standby(&self) {
        assert_eq!(
            self.core.core_snapshot().controller.data.manual_channel,
            ManualChannelState::Standby
        );
        assert!(!self.keyboard(true));
    }

    fn writes(&self) -> Vec<String> {
        // 对拍已经写入虚拟串口的 8 字节手柄报文。
        self.serial
            .writes()
            .iter()
            .filter(|bytes| bytes.len() == 8)
            .map(|bytes| bytes.iter().map(|byte| format!("{byte:02x}")).collect())
            .collect()
    }

    fn assert_writes(&self, start: usize, expected: &[&str]) {
        assert_eq!(&self.writes()[start..], expected);
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        let _ = self.core.shutdown_drain();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wait_event(
    rx: &mpsc::Receiver<GatewayEventEnvelope>,
    mut matches: impl FnMut(&Value) -> bool,
) -> Value {
    let end = deadline();
    loop {
        let event = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .expect("超时等待网关事件");
        if matches(&event.event) {
            return event.event;
        }
    }
}

fn script_state(
    rx: &mpsc::Receiver<GatewayEventEnvelope>,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    wait_event(rx, |event| {
        event["type"] == "script.state" && matches(&event["state"])
    })["state"]
        .clone()
}

fn idle(rx: &mpsc::Receiver<GatewayEventEnvelope>) {
    wait_event(rx, |event| {
        event["type"] == "app.activity" && event["activity"]["busy"] == false
    });
}

#[test]
fn first_editor_key_sees_the_published_running_state() {
    // SPEC-LOCK：脚本首行就按键时，停止入口必须已收到运行态。只在串口实际写出 A 的
    // 回调内读取已经发布的事件，避免事后等待运行态掩盖首键抢跑。忽略接管产生的归中。
    let replay = Replay::new(None);
    let events = replay.core.subscribe_events();
    let (sent, observed) = mpsc::channel();
    replay.serial.observe_reports(move |report| {
        if report.buttons == [SwitchButton::A] {
            let running = events.try_iter().any(|e| {
                e.event["type"] == "script.state" && e.event["state"]["status"] == "running"
            });
            let _ = sent.send(running);
        }
    });
    let done = replay.core.subscribe_events();
    replay.start_script("A DOWN\nA UP\n");
    assert!(observed.recv_timeout(Duration::from_secs(4)).unwrap());
    script_state(&done, |state| state["status"] == "idle");
    assert_eq!(replay.serial.reports().last(), Some(&SwitchReport::NEUTRAL));
}

#[test]
fn stopping_during_release_or_resume_prevents_the_next_physical_edge() {
    // SPEC-LOCK：卡住已交给串口的 A 松开或恢复帧。停止返回后才放开写入，
    // 同次解释器轮询中的 B 和后续恢复的按键都不能穿透，原租约仍须归中。
    for resume in [false, true] {
        let replay = Replay::new(None);
        let rx = replay.core.subscribe_events();
        let text = if resume {
            "A DOWN\nB DOWN\nWAIT 5000"
        } else {
            "A 10\nB DOWN\nWAIT 5000"
        };
        replay.start_script(text);
        script_state(&rx, |state| {
            state["waitLeftMs"] == if resume { 5000 } else { 10 }
        });
        if resume {
            replay.request("scripts.pause", json!({}));
            script_state(&rx, |state| state["status"] == "paused");
        }
        let fence = replay.serial.reports().len();
        let gate = replay.serial.block_next_write_completion();
        thread::scope(|scope| {
            let reply = resume
                .then(|| scope.spawn(|| replay.request("scripts.resume", json!({"text":text}))));
            if !resume {
                replay.clock.advance_to(10);
            }
            assert!(gate.wait_until_entered(deadline()));
            replay.request("scripts.stop", json!({}));
            gate.release();
            let receipt = reply.map(|worker| worker.join().unwrap());
            script_state(&rx, |state| state["status"] == "idle");
            idle(&rx);
            let reports = replay.serial.reports();
            let sent = &reports[fence..];
            assert_eq!(sent.last(), Some(&SwitchReport::NEUTRAL));
            assert_eq!(
                sent.iter()
                    .filter(|r| r.buttons == [SwitchButton::A])
                    .count(),
                usize::from(resume)
            );
            assert!(
                sent.iter().all(|r| !r.buttons.contains(&SwitchButton::B)),
                "恢复={resume}，{sent:?}"
            );
            if let Some(receipt) = receipt {
                assert_eq!(receipt["ok"], false);
            }
            assert!(!replay.core.controller_port().output().lease_active);
        });
    }
}

#[test]
fn keyboard_hat_recordings_round_trip_through_editor_and_serial() {
    // SPEC-29/30：从生产手动输入通道录制八方向，回放应按住 100 ms，抬起后 A 不能带方向。
    for direction in [
        HatDir::Down,
        HatDir::Up,
        HatDir::Left,
        HatDir::Right,
        HatDir::DownLeft,
        HatDir::DownRight,
        HatDir::UpLeft,
        HatDir::UpRight,
    ] {
        let replay = Replay::new(None);
        replay.enable_keyboard();
        let port = replay.core.controller_port();
        let taps = port.subscribe_manual_tap();
        let rx = replay.core.subscribe_events();
        replay.request("scripts.record", json!({"action":"start"}));
        for (at, hat) in [(0, direction), (100, HatDir::Center)] {
            replay.clock.advance_to(at);
            assert!(
                port.manual_channel()
                    .submit(ManualInputEdge {
                        connection_generation: port.output().connection_generation,
                        edge_seq: next_manual_edge(),
                        observed_at_ms: at,
                        change: ManualInputChange::Hat(hat),
                    })
                    .unwrap()
            );
            taps.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        replay.request("scripts.record", json!({"action":"stop"}));
        let mut lines: Vec<_> = rx
            .try_iter()
            .filter(|e| e.event["type"] == "script.recorded")
            .flat_map(|e| e.event["lines"].as_array().unwrap().clone())
            .map(|line| line.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(lines.len(), 3);
        lines.extend(["WAIT 50".to_owned(), "A DOWN".to_owned(), "A UP".to_owned()]);
        let fence = replay.serial.reports().len();
        replay.start_script(&lines.join("\n"));
        script_state(&rx, |state| state["waitLeftMs"] == 100);
        replay.clock.advance_to(200);
        script_state(&rx, |state| state["waitLeftMs"] == 50);
        replay.clock.advance_to(250);
        script_state(&rx, |state| state["status"] == "idle");
        let neutral = SwitchReport::NEUTRAL;
        assert_eq!(
            &replay.serial.reports()[fence..],
            &[
                neutral.clone(),
                SwitchReport {
                    hat: direction,
                    ..neutral.clone()
                },
                neutral.clone(),
                SwitchReport {
                    buttons: vec![SwitchButton::A],
                    ..neutral.clone()
                },
                neutral,
            ],
            "{direction:?} {lines:?}"
        );
    }
}

#[test]
fn wait_hot_edit_freezes_exact_remainder_and_restores_held_input() {
    // PySide6 tests/automation/test_easycon_pause.py → scenarioD.waitHotEdit。
    let corpus: Value = serde_json::from_str(SCRIPT_GOLDEN).unwrap();
    let golden = &corpus["scenarioD"]["waitHotEdit"];
    let neutral = golden["neutralReport"].as_str().unwrap();
    let a_down = golden["resumedReport"].as_str().unwrap();
    let a_up = golden["finalReport"].as_str().unwrap();
    let replay = Replay::new(None);
    replay.enable_keyboard();
    let rx = replay.core.subscribe_events();
    let begin = replay.writes().len();
    replay.start_script(golden["script"].as_str().unwrap());
    script_state(&rx, |state| {
        state["line"] == golden["pausedLine"] && state["waitLeftMs"] == 400
    });
    replay.assert_standby();
    replay.assert_writes(begin, &[neutral, a_down]);

    assert!(replay.clock.advance_to(150));
    replay.request("scripts.pause", Value::Null);
    let paused = script_state(&rx, |state| state["status"] == golden["pausedState"]);
    assert_eq!(paused["file"], SCRIPT_PATH);
    assert_eq!(paused["line"], golden["pausedLine"]);
    assert_eq!(paused["waitLeftMs"], 250);
    replay.assert_writes(begin, &[neutral, a_down, neutral]);
    let port = replay.core.controller_port();
    assert_eq!(port.output().report, SwitchReport::NEUTRAL);
    assert!(matches!(port.acquire(), Err(ControllerError::Busy)));
    let competing = replay
        .core
        .request("scripts.run", json!({"path":"冲突.ecs", "text":"X 10"}));
    assert_eq!(competing.unwrap_err().code.as_deref(), Some("TOOL_BUSY"));

    // 暂停可长于原始 WAIT。暂停期间推进的 3000 ms 不计入脚本等待。
    assert!(replay.clock.advance_to(3150));
    let state = replay.core.core_snapshot().script.data;
    assert_eq!(state.status, ScriptStatus::Paused);
    assert_eq!(state.wait_left_ms, Some(250));
    replay.assert_writes(begin, &[neutral, a_down, neutral]);

    // 用归档 stdout 的期望值 8 触发额外按键，验证新后缀保留旧变量。
    let edited = format!(
        "{}\nIF $n == 8\n B DOWN\n B UP\nENDIF",
        golden["editedScript"].as_str().unwrap()
    );
    assert_eq!(
        replay.request("scripts.resume", json!({"text":edited})),
        json!({"ok":true})
    );
    script_state(&rx, |state| {
        state["status"] == "running" && state["waitLeftMs"] == 250
    });
    replay.assert_writes(begin, &[neutral, a_down, neutral, a_down]);
    assert!(replay.clock.advance_to(3399));
    script_state(&rx, |state| state["waitLeftMs"] == 1);
    replay.assert_writes(begin, &[neutral, a_down, neutral, a_down]);
    assert!(replay.clock.advance_to(3400));
    let terminal = script_state(&rx, |state| state["status"] == "idle");
    assert!(terminal["error"].is_null());
    idle(&rx);
    assert!(!port.output().lease_active);
    replay.assert_standby();
    assert_eq!(replay.host.takeovers.load(Relaxed), 1);
    replay.assert_writes(
        begin,
        &[
            neutral,
            a_down,
            neutral,
            a_down,
            a_up,
            "0000410804020180",
            a_up,
        ],
    );
}

#[test]
fn slow_serial_preserves_double_home_and_script_takeover_fences_the_queued_edges() {
    // Electron 游戏手柄轨迹 → controller/easycon_protocol_and_keepalive.json#aCore。
    let corpus: Value = serde_json::from_str(PAD_GOLDEN).unwrap();
    let expected = |index: usize| {
        corpus["aCore"][index]["switchReports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|report| report.as_str().unwrap())
            .collect::<Vec<_>>()
    };
    let replay = Replay::new(None);
    let rx = replay.core.subscribe_events();
    replay.enable_keyboard();
    let begin = replay.writes().len();
    let gate = replay.serial.block_next_write();
    assert!(replay.keyboard(true));
    assert!(gate.wait_until_entered(deadline()));
    for pressed in [false, true, false] {
        assert!(replay.keyboard(pressed));
    }
    replay.assert_writes(begin, &[]);
    gate.release();
    assert!(replay.serial.wait_for_reports(begin + 4, deadline()));
    replay.assert_writes(begin, &expected(0));

    let begin = replay.writes().len();
    let gate = replay.serial.block_next_write();
    assert!(replay.keyboard(true));
    assert!(gate.wait_until_entered(deadline()));
    for pressed in [false, true, false] {
        assert!(replay.keyboard(pressed));
    }
    let port = replay.core.controller_port();
    let start = thread::scope(|scope| {
        let mut outputs = port.subscribe_output();
        let start = scope.spawn(|| replay.start_script("WAIT 50"));
        let end = deadline();
        // 串口放行前等租约生效，确保剩余三个边沿属于接管前的旧队列。
        loop {
            let output = outputs.next_until(end);
            if output.is_some_and(|state| state.lease_active) {
                break;
            }
            if Instant::now() >= end {
                gate.release();
                panic!("脚本未取得手柄租约");
            }
        }
        gate.release();
        start.join()
    });
    start.unwrap();
    script_state(&rx, |state| state["waitLeftMs"] == 50);
    replay.assert_standby();
    replay.assert_writes(begin, &expected(1));
    assert!(replay.clock.advance_to(50));
    script_state(&rx, |state| state["status"] == "idle");
    idle(&rx);
    replay.assert_standby();
    assert!(!port.output().lease_active);
    replay.assert_writes(begin, &expected(1));
    replay.enable_keyboard();
    assert!(replay.keyboard(true));
    assert!(replay.keyboard(false));
    assert!(replay.serial.wait_for_reports(begin + 4, deadline()));
    replay.assert_writes(begin, &expected(0));
}

#[derive(Default)]
struct OcrCalls(AtomicUsize);

impl OcrEngine for OcrCalls {
    fn recognize(
        &self,
        _: &RgbaImage,
        _: OcrPath,
        _: OcrConstraint<'_>,
        _: f64,
    ) -> Result<OcrReading, OcrError> {
        self.0.fetch_add(1, Relaxed);
        Err(OcrError::Unreadable)
    }
}

struct FrameReads {
    hub: Arc<LatestFrameHub>,
    reads: AtomicUsize,
}

impl FrameHub for FrameReads {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.hub.publish(frame)
    }
    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.reads.fetch_add(1, Relaxed);
        self.hub.latest(generation)
    }
}

struct LabelRequests<'a> {
    evaluator: VisionLabelEvaluator<'a>,
    requests: usize,
}

impl LabelEvaluator for LabelRequests<'_> {
    fn evaluate(&mut self, label: &str, location: &ScriptLocation) -> Result<i32, AdapterError> {
        self.requests += 1;
        self.evaluator.evaluate(label, location)
    }
}

fn install_text_label(replay: &Replay, method: i32, text: &str) -> ScriptRepository {
    let builtin = replay.root.join("内置 脚本");
    let labels = builtin.join("ImgLabel");
    fs::create_dir_all(&labels).unwrap();
    let label = ImageLabel {
        name: "文字".into(),
        search_method: method,
        image_base64: text.into(),
        range_x: 0,
        range_y: 0,
        range_width: 12,
        range_height: 12,
        target_x: 2,
        target_y: 4,
        target_width: 3,
        target_height: 3,
        extra: Default::default(),
    };
    label.write(labels.join("文字.IL")).unwrap();
    ScriptRepository::new(builtin, replay.root.join("用户 配置/script-overrides"))
}

#[test]
fn skipped_ocr_branch_makes_zero_label_requests_and_zero_frame_reads() {
    let corpus: Value = serde_json::from_str(SCRIPT_GOLDEN).unwrap();
    let skipped = &corpus["scenarioD"]["skipped"];
    let label = &corpus["textLabel"];
    let source = skipped["text"].as_str().unwrap();
    let executed = source.replacen("IF FALSE", "IF TRUE", 1);
    let reports = skipped["reports"].as_array().unwrap();
    let x_down = reports[0][1].as_str().unwrap();
    let neutral = reports[1][1].as_str().unwrap();
    let ocr = Arc::new(OcrCalls::default());
    let replay = Replay::new(Some(ocr.clone()));
    let repository = install_text_label(
        &replay,
        label["method"].as_i64().unwrap() as i32,
        label["expectedText"].as_str().unwrap(),
    );
    let rx = replay.core.subscribe_events();
    let begin = replay.writes().len();
    replay.start_script(source);
    let wait_ms = skipped["elapsedMs"].as_u64().unwrap();
    // SPEC-LOCK、接口 §5c：编辑器按同一运行时回执启用暂停，引用文字标签不应禁用按钮。
    let running = script_state(&rx, |state| state["waitLeftMs"] == wait_ms);
    assert_eq!(running["canPause"], true);
    let snapshot = replay.core.snapshot_bundle();
    let state = snapshot
        .events
        .iter()
        .find(|event| event["type"] == "script.state")
        .unwrap();
    assert_eq!(state["state"], running);
    assert!(replay.clock.advance_to(wait_ms));
    script_state(&rx, |state| state["status"] == "idle");
    idle(&rx);
    replay.assert_writes(begin, &[neutral, x_down, neutral]);
    assert_eq!(ocr.0.load(Relaxed), 0);

    // 同一个 .IL 和空帧源，只翻转归档用例的条件。网关应在 OCR 所在行报错并释放租约。
    let begin = replay.writes().len();
    replay.start_script(&executed);
    let failed = script_state(&rx, |state| state["status"] == "error");
    assert_eq!(failed["file"], SCRIPT_PATH);
    assert_eq!(failed["line"], 2);
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("NO_FRAMES"),
        "{failed}"
    );
    idle(&rx);
    assert!(!replay.core.controller_port().output().lease_active);
    replay.assert_writes(begin, &[neutral]);

    // 复用相同资产和生产适配器，在脚本边界隔离后台预览读取，分别计数标签请求和帧读取。
    // 翻转条件作为两个计数器的正向对照。
    let hub = replay.core.frame_hub();
    let frames = FrameReads {
        hub: hub.clone(),
        reads: AtomicUsize::new(0),
    };
    replay.request("scripts.save", json!({"path": SCRIPT_PATH, "text":source}));
    let bundle = repository.bundle(SCRIPT_PATH).unwrap();
    let port = replay.core.controller_port();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let mut labels = LabelRequests {
        evaluator: VisionLabelEvaluator::new(&frames, hub.generation(), &bundle.labels)
            .with_ocr(ocr.as_ref()),
        requests: 0,
    };
    let clock = ecs_runtime::VirtualClock::default();
    let mut runtime = ScriptRuntime::new(
        "跳过 OCR",
        compile_bundle(&bundle).unwrap(),
        clock.clone(),
        &mut pad,
        &mut labels,
    );
    assert_eq!(
        runtime.poll(32).unwrap(),
        ScriptProgress::Waiting(wait_ms.try_into().unwrap())
    );
    clock.advance(wait_ms);
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Finished);
    drop(runtime);
    assert_eq!(
        labels.requests as u64,
        skipped["videoRequests"].as_u64().unwrap()
    );
    assert_eq!(frames.reads.load(Relaxed), 0);
    assert_eq!(ocr.0.load(Relaxed), 0);

    let mut bundle = bundle;
    bundle.main.replace_text(&executed);
    let program = compile_bundle(&bundle).unwrap();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let mut labels = LabelRequests {
        evaluator: VisionLabelEvaluator::new(&frames, hub.generation(), &bundle.labels)
            .with_ocr(ocr.as_ref()),
        requests: 0,
    };
    let mut runtime = ScriptRuntime::new("执行 OCR", program, clock, &mut pad, &mut labels);
    let error = runtime.poll(32).unwrap_err();
    assert_eq!(error.location.line, 2);
    assert_eq!(error.code, "NO_FRAMES");
    drop(runtime);
    assert_eq!(labels.requests, 1);
    assert_eq!(frames.reads.load(Relaxed), 1);
    assert_eq!(ocr.0.load(Relaxed), 0);
}

#[test]
fn tid_takeover_keeps_keyboard_in_standby_after_cancel() {
    // SPEC-LOCK: 接管准备阶段已置 busy，但此时还没有轮次账本。分别在入账、进入测种、取得租约后取消。
    for boundary in ["round.started", "phase", "capture.progress"] {
        cancel_tid_during_capture(boundary);
    }
}

fn cancel_tid_during_capture(boundary: &str) {
    use video_hub::{
        CaptureSource,
        synthetic::{Fault, SyntheticSource},
    };

    // 走生产 tid.start 预检、接管和停止。静止画面使任务停在测种，取消完成后键盘仍保持待机。
    let replay = Replay::new(None);
    let hub = replay.core.frame_hub();
    let mut source =
        SyntheticSource::color_bars("TID 回放", hub.generation(), 32, 24, 60, Fault::None).unwrap();
    hub.publish(source.next_frame(0).unwrap()).unwrap();
    let frame = replay.request("devices.captureSnapshot", Value::Null);
    let rect = json!({"x":0, "y":0, "w":16, "h":16});
    let draft = replay.request(
        "config.captureTemplate",
        json!({"configId":"config_tid.json", "rect":rect, "frameId":frame["frameId"], "sourceId":frame["sourceId"]}),
    );
    let saved = replay.request("config.saveSeed", json!({"mode":"create", "templateDraftId":draft["draftId"], "config":{"id":"config_tid.json", "kind":"tid", "roi":rect,"threshold":0.85,"npc":0}}));
    assert_eq!(saved["hasTemplate"], true);
    replay.request(
        "scripts.save",
        json!({"path":"取名 回放.ecs","text":"A DOWN\nWAIT 50\nA UP"}),
    );
    let mut config = replay.request("tid.getConfig", Value::Null);
    config["seedConfigId"] = saved["id"].clone();
    config["scripts"] = json!({"naming":"取名 回放.ecs"});
    config["targets"] = json!([123456]);
    config["wakeBeforeCapture"] = json!(false);
    config["start"] = json!("capture");
    config["loop"] = json!({"kind":"once"});

    replay.enable_keyboard();
    let begin = replay.writes().len();
    assert!(replay.keyboard(true));
    assert!(replay.serial.wait_for_reports(begin + 1, deadline()));
    let rx = replay.core.subscribe_events();
    let started = replay.request("tid.start", json!({"config":config}));
    let run_id = started["runId"].as_str().unwrap();
    wait_event(&rx, |event| {
        event["type"] == "app.activity" && event["activity"]["busy"] == true
    });
    assert!(replay.serial.wait_for_reports(begin + 2, deadline()));
    replay.assert_standby();
    wait_event(&rx, |event| {
        let key = if boundary == "round.started" {
            &event["summary"]
        } else {
            event
        };
        event["type"] == boundary && key["runId"] == run_id && key["round"] == 1
    });
    replay.request("task.stop", json!({"runId":run_id}));
    // SPEC-LOCK: 设备观察器可在释放运行槽后先发空闲，必须等同一任务的终态和空闲都到达。
    let (mut stopped, mut idle) = (false, false);
    wait_event(&rx, |event| {
        stopped |= event["type"] == "run.stopped" && event["report"]["runId"] == run_id;
        idle |= event["type"] == "app.activity" && event["activity"]["busy"] == false;
        stopped && idle
    });
    let state = replay.core.core_snapshot();
    assert_eq!(state.run.data, arbiter::RunSlotState::Idle);
    let terminal = state.terminal.data.expect("取消应生成终态");
    assert_eq!(terminal.run_id, run_id);
    assert!(
        matches!(
            terminal.code.to_ascii_lowercase().as_str(),
            "user" | "user_stopped" | "userstopped"
        ),
        "{terminal:?}"
    );
    assert_eq!(replay.host.takeovers.load(Relaxed), 1);
    replay.assert_standby();
    assert!(!replay.core.controller_port().output().lease_active);
    assert_eq!(
        replay.core.controller_port().output().report,
        SwitchReport::NEUTRAL
    );
    let writes = replay.writes();
    assert_eq!(writes[begin], "0800010804020180");
    assert!(
        writes[begin + 1..]
            .iter()
            .all(|report| report == "0000010804020180"),
        "{writes:?}"
    );
}

#[test]
fn disconnect_and_replacement_neutralize_a_held_editor_key() {
    for replace in [false, true] {
        let replay = Replay::new(None);
        let events = replay.core.subscribe_events();
        replay.start_script("A DOWN\nWAIT 60000\nB DOWN\n");
        script_state(&events, |state| state["waitLeftMs"] == 60000);
        assert_eq!(
            replay.serial.reports().last().unwrap().buttons,
            [SwitchButton::A]
        );
        let new = MockEasyConTransport::new();
        if replace {
            replay
                .core
                .controller_port()
                .connect_with("COM18", Box::new(new.clone()))
                .unwrap();
        } else {
            replay.request("devices.disconnectEasyCon", json!({}));
        }
        idle(&events);
        assert_eq!(replay.serial.reports().last(), Some(&SwitchReport::NEUTRAL));
        assert!(new.reports().is_empty());
    }
}

#[test]
fn disconnect_reports_failure_when_the_old_endpoint_is_unplugged() {
    let replay = Replay::new(None);
    let events = replay.core.subscribe_events();
    replay.start_script("A DOWN\nWAIT 60000\n");
    script_state(&events, |state| state["waitLeftMs"] == 60000);
    replay.serial.set_disconnected(true);
    assert!(
        replay
            .core
            .request("devices.disconnectEasyCon", json!({}))
            .is_err()
    );
    assert!(replay.core.controller_port().output().baud_rate.is_none());
    idle(&events);
}

#[test]
fn editor_print_and_alert_reach_the_live_log_once_with_source_lines() {
    let replay = Replay::new(None);
    let events = replay.core.subscribe_events();
    replay.start_script("PRINT \"编辑器日志\"\nALERT \"编辑器告警\"\n");
    for (command, summary, level, line) in [
        ("PRINT", "编辑器日志", "info", 1),
        ("ALERT", "编辑器告警", "warn", 2),
    ] {
        let output = wait_event(&events, |e| {
            e["type"] == "log" && e["entry"]["text"] == summary
        });
        let entry = &output["entry"];
        assert_eq!(entry["level"], level);
        assert_eq!(entry["context"]["command"], command);
        assert_eq!(
            entry["context"]["location"],
            json!({"file":SCRIPT_PATH,"line":line})
        );
        assert!(entry["runId"].is_null());
    }
    idle(&events);
    assert!(
        !events
            .try_iter()
            .any(|e| e.event["entry"]["source"] == "script")
    );
}

#[test]
fn archive_raw_image_scores_drive_both_ecs_button_branches() {
    let corpus: Value = serde_json::from_str(SCRIPT_GOLDEN).unwrap();
    let golden = &corpus["imageLabels"];
    let replay = Replay::new(None);
    let dir = replay.root.join("内置 脚本").join("ImgLabel");
    fs::create_dir_all(&dir).unwrap();
    for (method, name) in [(2, "raw2"), (4, "raw4")] {
        let label = ImageLabel {
            name: name.into(),
            search_method: method,
            image_base64: golden["templatePngBase64"].as_str().unwrap().into(),
            range_x: 0,
            range_y: 0,
            range_width: 12,
            range_height: 12,
            target_x: 2,
            target_y: 4,
            target_width: 3,
            target_height: 3,
            extra: Default::default(),
        };
        fs::write(
            dir.join(format!("{name}.IL")),
            serde_json::to_vec(&label).unwrap(),
        )
        .unwrap();
    }
    let hub = replay.core.frame_hub();
    let hex = golden["frameBgrHex"].as_str().unwrap();
    let pixels = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let generation = hub.generation();
    hub.publish(Arc::new(RawFrame {
        source_id: "golden".into(),
        frame_id: 1,
        frame_seq: 1,
        video_generation: generation,
        captured_at_ms: 0,
        width: 12,
        height: 12,
        pixel_format: video_hub::PixelFormat::Bgra8,
        planes: vec![video_hub::PlaneLayout {
            offset: 0,
            stride: 48,
        }],
        bytes: pixels
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect::<Vec<_>>()
            .into(),
    }))
    .unwrap();
    let mut eval_labels = std::collections::BTreeMap::new();
    for label in ["raw2", "raw4"] {
        let raw = fs::read(dir.join(format!("{label}.IL"))).unwrap();
        eval_labels.insert(label.to_owned(), serde_json::from_slice(&raw).unwrap());
    }
    let mut evaluator = VisionLabelEvaluator::new(hub.as_ref(), generation, &eval_labels);
    let location = ScriptLocation {
        file: SCRIPT_PATH.into(),
        line: 1,
    };
    assert_eq!(evaluator.evaluate("raw4", &location).unwrap(), 7391883);
    let events = replay.core.subscribe_events();
    replay.start_script("IF @raw2 > 100 && @raw2 == 35272200\n A DOWN\n A UP\nENDIF\nIF @raw4 > 100 && @raw4 == 7391883\n B DOWN\n B UP\nENDIF");
    idle(&events);
    let buttons: Vec<_> = replay
        .serial
        .reports()
        .into_iter()
        .filter_map(|report| (!report.buttons.is_empty()).then_some(report.buttons))
        .collect();
    assert_eq!(buttons, [vec![SwitchButton::A], vec![SwitchButton::B]]);
}
