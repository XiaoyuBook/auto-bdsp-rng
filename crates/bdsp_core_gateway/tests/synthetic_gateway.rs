use std::{
    fs,
    path::PathBuf,
    sync::{Arc, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use arbiter::{CancelToken, Clock, VirtualClock};
use bdsp_core_gateway::{
    CoreGateway, GatewayEventEnvelope, GatewayOptions, SYNTHETIC_VIDEO_ID, SYNTHETIC_VIDEO_NAME,
    VIRTUAL_EASYCON_PORT,
};
use bdsp_rng::{SeedPair64, Xorshift128};
use controller_port::{ControllerPort, SwitchButton, SwitchReport};
use serde_json::{Value, json};
use video_hub::{FrameHub, PixelFormat};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let path =
            std::env::temp_dir().join(format!("bdsp-gateway-{:016X}", u64::from_ne_bytes(bytes)));
        fs::create_dir_all(path.join("scripts")).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(core: &CoreGateway, name: &str, payload: Value) -> Value {
    core.request(name, payload)
        .unwrap_or_else(|error| panic!("{name}: {error:?}"))
}

#[track_caller]
fn wait_for(
    rx: &mpsc::Receiver<GatewayEventEnvelope>,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("等待网关事件超时")
            .event;
        if predicate(&event) {
            return event;
        }
    }
}

// SPEC-18：进度和串口写成功都早于租期起算。只在按下 L 后登记计时等待时通知驱动方。
struct CaptureTimeline {
    time: VirtualClock,
    controller: OnceLock<ControllerPort>,
    holding: mpsc::Sender<u64>,
}

impl Clock for CaptureTimeline {
    fn now_ms(&self) -> u64 {
        self.time.now_ms()
    }

    fn now_instant(&self) -> Instant {
        self.time.now_instant()
    }

    fn is_virtual(&self) -> bool {
        true
    }

    fn advance_signal(&self) -> Option<(u64, CancelToken)> {
        let signal = self.time.advance_signal()?;
        if thread::current().name() == Some("manual-capture")
            && self.controller.get().unwrap().output().report.buttons == [SwitchButton::L]
        {
            self.holding.send(signal.0).unwrap();
        }
        Some(signal)
    }
}

fn advance_frame(core: &CoreGateway, clock: &CaptureTimeline, at_ms: u64) {
    let hub = core.frame_hub();
    let generation = hub.generation();
    let (sent, published) = mpsc::channel();
    // SPEC-15：注册与发布共用锁。回调只发回执，注销返回时该帧的所有钩子（含 ROI 入环）均已退出。
    let guard = hub
        .on_publish(
            generation,
            Box::new(move |frame| {
                if frame.captured_at_ms == at_ms {
                    let _ = sent.send(frame.frame_seq);
                }
            }),
        )
        .unwrap()
        .expect("合成源必须支持发布钩子");
    assert!(clock.time.advance_to(at_ms));
    let seq = published
        .recv_timeout(Duration::from_secs(3))
        .unwrap_or_else(|error| panic!("合成视频未发布 {at_ms}ms 的帧: {error}"));
    drop(guard);
    assert_eq!(hub.latest(generation).unwrap().frame_seq, seq);
}

fn wait_open(rx: &mpsc::Receiver<GatewayEventEnvelope>) {
    // SPEC-15：闭眼转睁眼立即上报，只有真实识别消费了 ROI 才有这条回执。
    wait_for(rx, |e| {
        e["type"] == "overlay"
            && e["overlay"]["matchPreview"] == false
            && e["overlay"]["matchConfigId"] == "config_fixture.json"
            && e["overlay"]["blinking"] == false
    });
}

#[test]
fn synthetic_devices_template_capture_script_and_preflight() {
    let dir = Temp::new();
    let (holding, holds) = mpsc::channel();
    let clock = Arc::new(CaptureTimeline {
        time: VirtualClock::default(),
        controller: OnceLock::new(),
        holding,
    });
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    options.clock = Some(clock.clone());
    let core = CoreGateway::new(options).unwrap();
    let port = clock.controller.get_or_init(|| core.controller_port());
    let mut reports = port.subscribe_output();
    let rx = core.subscribe_events();
    let devices = request(&core, "devices.list", json!({}));
    assert!(
        devices["cameras"]
            .as_array()
            .unwrap()
            .contains(&json!(SYNTHETIC_VIDEO_NAME))
    );
    assert!(
        devices["ports"]
            .as_array()
            .unwrap()
            .contains(&json!(VIRTUAL_EASYCON_PORT))
    );
    request(
        &core,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    request(
        &core,
        "devices.connectVideo",
        json!({"api":"auto", "device":SYNTHETIC_VIDEO_ID}),
    );
    advance_frame(&core, &clock, 1);
    let video = core.frame_hub();
    let source = video.latest(video.generation()).unwrap();
    assert_eq!(
        (source.width, source.height, source.pixel_format),
        (1920, 1080, PixelFormat::Bgra8)
    );
    let snapshot = request(&core, "devices.captureSnapshot", json!({}));
    let rect = json!({"x":904, "y":488, "w":16, "h":16});
    let draft = request(
        &core,
        "config.captureTemplate",
        json!({"configId":"config_fixture.json", "rect":rect, "frameId":snapshot["frameId"], "sourceId":snapshot["sourceId"]}),
    );
    assert!(
        draft["url"]
            .as_str()
            .unwrap()
            .starts_with("http://bdsp-preview.localhost/draft/")
    );
    assert!(
        core.template_drafts()
            .png(draft["draftId"].as_str().unwrap())
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    let saved = request(
        &core,
        "config.saveSeed",
        json!({"mode":"create", "templateDraftId":draft["draftId"], "config":{"id":"config_fixture.json", "kind":"normal", "roi":rect, "threshold":0.85, "npc":0}}),
    );
    assert_eq!(saved["hasTemplate"], true);
    request(&core, "devices.releaseSnapshot", json!({}));
    request(
        &core,
        "capture.start",
        json!({"configId":"config_fixture.json", "mode":"seed"}),
    );

    // 注册时同步取得首帧，等实际识别后才允许推进首眨。
    wait_open(&rx);
    let mut rng = Xorshift128::new(SeedPair64(0x1234_5678_9ABC_DEF0, 0x1234_FEDC_BA98_7654));
    let mut done = 0u64;
    for i in 0..550 {
        let blink = rng.next_u32() & 15;
        if blink > 1 {
            continue;
        }
        let begin = 2_507 + 1_017 * i;
        advance_frame(&core, &clock, begin);
        done += 1;
        wait_for(&rx, |value| {
            value["type"] == "capture.progress" && value["done"] == done
        });
        let keepalive = done.is_multiple_of(10) && done < 40;
        if keepalive {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let at = holds
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("未进入保活租期");
                if at == begin {
                    break;
                }
                assert!(at < begin);
            }
            assert_eq!(port.output().report.buttons, [SwitchButton::L]);
            advance_frame(&core, &clock, begin + 120);
            while reports.next_until(deadline).expect("等待保活松键").report
                != SwitchReport::NEUTRAL
            {}
        }
        if blink == 1 {
            advance_frame(&core, &clock, begin + 356);
        }
        advance_frame(&core, &clock, begin + 820);
        wait_open(&rx);
        if done == 40 {
            // 末眨进度允许继续升级双眨。只有消费了超过 700 ms 的样本并成功求解才会写入最近 Seed。
            wait_for(&rx, |e| e["type"] == "capture.lastSuccessfulSeed");
            break;
        }
    }
    assert_eq!(done, 40);
    let captured = wait_for(&rx, |value| value["type"] == "capture.result");
    assert_eq!(captured["ok"], true, "{captured}");
    assert_eq!(captured["seed0"].as_str().unwrap().len(), 16);
    wait_for(&rx, |event| {
        event["type"] == "app.activity" && event["activity"]["busy"] == false
    });
    let logs = request(
        &core,
        "logs.query",
        json!({"limit":100, "q":VIRTUAL_EASYCON_PORT}),
    );
    assert!(
        logs.as_array().unwrap().iter().any(|entry| entry["text"]
            .as_str()
            .unwrap()
            .split_whitespace()
            .count()
            == 9)
    );
    let script = "WAIT 10000\nA 50\n";
    request(
        &core,
        "scripts.save",
        json!({"path":"fixture.txt", "text":script}),
    );
    request(
        &core,
        "scripts.run",
        json!({"path":"fixture.txt", "text":script}),
    );
    wait_for(&rx, |event| {
        event["type"] == "script.state"
            && event["state"]["status"] == "running"
            && event["state"]["line"] == 1
    });
    request(&core, "scripts.pause", json!({}));
    wait_for(&rx, |event| {
        event["type"] == "script.state" && event["state"]["status"] == "paused"
    });
    let resumed = request(
        &core,
        "scripts.resume",
        json!({"text":"WAIT 10000\nB 50\n"}),
    );
    assert_eq!(resumed["ok"], true, "{resumed}");
    request(&core, "scripts.stop", json!({}));
    wait_for(&rx, |event| {
        event["type"] == "script.state" && event["state"]["status"] == "idle"
    });

    for (task, revision) in [("hunt", 417), ("tid", 418)] {
        let config = request(&core, &format!("{task}.getConfig"), json!({}));
        let generations = json!({"video":925, "controller":338});
        let result = request(
            &core,
            &format!("{task}.preflight"),
            json!({"config":config,"requestId":task,"configRevision":revision,"deviceGeneration":generations}),
        );
        assert_eq!(result["requestId"], task);
        assert_eq!(result["configRevision"], revision);
        assert_eq!(result["deviceGeneration"], generations);
        assert!(!result["items"].as_array().unwrap().is_empty());
    }
    core.shutdown_drain().unwrap();
}

#[test]
fn keyboard_recording_uses_one_script_time_for_changes_written_together() {
    use controller_port::{
        ManualChannelState, ManualInputChange, ManualInputEdge, MockEasyConTransport,
        SwitchButton::{A, B, Home},
    };
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.clock = Some(Arc::new(VirtualClock::default()));
    let core = CoreGateway::new(options).unwrap();
    let events = core.subscribe_events();
    let port = core.controller_port();
    let mock = MockEasyConTransport::new();
    let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
    let channel = port.manual_channel();
    channel.set_state(ManualChannelState::Enabled).unwrap();
    core.gamepad_opened(1);
    request(&core, "scripts.record", json!({"action":"start"}));
    let gate = mock.block_next_write_completion();
    let submit = |seq: u64, button, pressed| {
        let edge = ManualInputEdge {
            connection_generation: generation,
            edge_seq: bdsp_core_gateway::next_manual_edge(),
            observed_at_ms: seq * 5,
            change: ManualInputChange::Button { button, pressed },
        };
        assert!(
            channel
                .submit_keyboard_with_age(edge, Duration::ZERO)
                .unwrap()
        );
    };
    submit(1, A, true);
    assert!(gate.wait_until_entered(Instant::now() + Duration::from_secs(2)));
    submit(2, Home, true);
    submit(3, A, false);
    submit(4, Home, false);
    submit(5, B, true);
    gate.release();
    let mut lines = Vec::new();
    while lines.last().is_none_or(|line| line != "B DOWN") {
        let event = wait_for(&events, |e| e["type"] == "script.recorded");
        lines.extend(
            event["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned()),
        );
    }
    // 两帧源观察时刻分别为 5 和 25 ms。慢写不得改变脚本 WAIT，同一帧的变化必须连续。
    // SPEC-30: 首次操作之前的静默裁掉，操作间隔保留。
    assert_eq!(lines, ["A DOWN", "WAIT 20", "A UP", "B DOWN"]);
    assert_eq!(mock.reports().len(), 2);
    // 使用和宿主键盘相同的进程序号；慢写期间合并的后续按键不会重复报告本窗口首报。
    let logs = request(&core, "logs.query", json!({"sources":["easycon"]}));
    let stages: Vec<_> = logs
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["context"]["padGeneration"] == "1")
        .map(|row| row["context"]["event"].as_str().unwrap())
        .collect();
    assert_eq!(stages, ["pad.open", "pad.firstWrite"]);
    request(&core, "scripts.record", json!({"action":"stop"}));
    core.shutdown_drain().unwrap();
}

#[test]
fn pad_log_records_first_written_report_once_per_window() {
    use controller_port::{ManualChannelState, SwitchReport};

    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let clock = Arc::new(VirtualClock::default());
    options.clock = Some(clock.clone());
    let core = CoreGateway::new(options).unwrap();
    request(&core, "logs.saveSettings", json!({"autoSave":true}));
    request(
        &core,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    let port = core.controller_port();
    let connected = port.output().connection_generation.to_string();
    port.manual_channel()
        .set_state(ManualChannelState::Enabled)
        .unwrap();
    let written = port.subscribe_manual_tap();
    let events = core.subscribe_events();
    let key = |name: &str, pressed: bool| {
        request(
            &core,
            "controller.key",
            json!({"key":name,"pressed":pressed}),
        );
        written.recv_timeout(Duration::from_secs(2)).unwrap().report
    };
    let mut expected = Vec::new();
    // 枚举空窗口、单次及重复输入，覆盖首报前已发生的中立释放、旧关闭迟到和录制开关。
    for (index, repetitions) in [1, 0, 2, 3, 1, 0].into_iter().enumerate() {
        let generation = index as u64 + 1;
        key("X", true); // 浮窗外的写入不得进入下一代日志。
        core.gamepad_input(generation, "hookAccepted"); // 未开窗时迟到的提示不属于新窗口。
        core.gamepad_opened(generation);
        core.gamepad_opened(generation);
        core.gamepad_closed(generation - 1);
        core.gamepad_input(generation - 1, "dispatchStale");
        core.gamepad_input(generation + 1, "submitRejected");
        core.gamepad_input(generation, "not-a-stage");
        core.gamepad_input(generation, "hookAccepted");
        assert_eq!(key("X", false), SwitchReport::NEUTRAL);
        clock.advance_by(Duration::from_millis(1));
        if index % 2 == 0 {
            request(&core, "scripts.record", json!({"action":"start"}));
        }
        expected.push((generation.to_string(), "pad.open"));
        expected.push((generation.to_string(), "pad.input"));
        for i in 0..repetitions {
            let name = if i % 2 == 0 { "A" } else { "B" };
            key(name, true);
            key(name, false);
            if index % 2 == 0 {
                let recorded = wait_for(&events, |e| e["type"] == "script.recorded");
                assert_eq!(recorded["lines"], json!([format!("{name} DOWN")]));
                let released = wait_for(&events, |e| e["type"] == "script.recorded");
                assert_eq!(released["lines"], json!([format!("{name} UP")]));
            }
        }
        if repetitions != 0 {
            expected.push((generation.to_string(), "pad.firstWrite"));
        }
        core.gamepad_closed(generation);
        core.gamepad_closed(generation);
    }
    core.shutdown_drain().unwrap();
    let path = fs::read_dir(dir.0.join("logs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let rows: Vec<Value> = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| {
            row["context"]["event"]
                .as_str()
                .is_some_and(|event| event.starts_with("pad."))
        })
        .collect();
    let actual: Vec<_> = rows
        .iter()
        .map(|row| {
            let ctx = &row["context"];
            assert_eq!(ctx["connectionGeneration"], connected);
            let event = ctx["event"].as_str().unwrap();
            if event == "pad.input" {
                assert_eq!(ctx["stage"], "hookAccepted");
                assert_eq!(row["text"], "虚拟手柄已收到映射键");
                assert_eq!(row["level"], "debug");
            }
            if event == "pad.open" {
                assert_eq!(ctx["manualState"], "enabled");
                assert_eq!(ctx["baudRate"], 115_200);
                assert_eq!(ctx["leaseActive"], false);
                assert_eq!(row["level"], "debug");
            }
            if event == "pad.firstWrite" {
                assert_eq!(row["level"], "debug");
            }
            (ctx["padGeneration"].as_str().unwrap().to_owned(), event)
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn pad_input_stage_levels_cover_all_known_stages_and_ignore_unknown() {
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    request(
        &core,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    core.gamepad_opened(1);
    let stages = [
        ("hookAccepted", "debug"),
        ("hookBlockedUi", "info"),
        ("hookStandby", "info"),
        ("hookInjected", "debug"),
        ("hookHeld", "debug"),
        ("shortcutAccepted", "debug"),
        ("shortcutPassed", "debug"),
        ("hookQueueReset", "debug"),
        ("dispatchStale", "warn"),
        ("dispatchFenced", "debug"),
        ("submitAccepted", "debug"),
        ("submitRejected", "warn"),
    ];
    for (stage, _) in stages {
        core.gamepad_input(1, stage);
    }
    core.gamepad_input(1, "unknown-stage");
    let rows = request(&core, "logs.query", json!({"sources":["easycon"]}));
    let rows = rows.as_array().unwrap();
    for (stage, level) in stages {
        let row = rows
            .iter()
            .find(|row| row["context"]["stage"] == stage)
            .unwrap_or_else(|| panic!("缺少阶段日志 {stage}"));
        assert_eq!(row["level"], level, "阶段 {stage}");
    }
    assert!(
        !rows
            .iter()
            .any(|row| row["context"]["stage"] == "unknown-stage")
    );
}

#[test]
fn delayed_duplicate_pad_close_preserves_the_next_recording() {
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    let events = core.subscribe_events();
    request(
        &core,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    core.gamepad_opened(1);
    request(&core, "scripts.record", json!({"action":"start"}));
    let (release, gate) = mpsc::channel();
    let closing_core = core.clone();
    let parked_close = thread::spawn(move || {
        gate.recv().unwrap();
        closing_core.gamepad_closed(1);
        closing_core.gamepad_closed(1);
    });
    core.gamepad_opened(2);
    request(&core, "scripts.record", json!({"action":"start"}));
    release.send(()).unwrap();
    parked_close.join().unwrap();
    request(&core, "controller.key", json!({"key":"A","pressed":true}));
    wait_for(&events, |e| {
        e["type"] == "script.recorded" && e["lines"].as_array().unwrap().contains(&json!("A DOWN"))
    });
    core.gamepad_closed(2);
    core.gamepad_closed(2);
    wait_for(&events, |e| {
        e["type"] == "script.recorded" && e["lines"].as_array().unwrap().contains(&json!("A UP"))
    });
    assert_eq!(
        events
            .try_iter()
            .filter(|e| e.event["type"] == "script.state" && e.event["state"]["recording"] == "off")
            .count(),
        1
    );
    core.shutdown_drain().unwrap();
}

#[path = "support/synthetic_tasks.rs"]
mod synthetic_tasks;

#[test]
fn synthetic_hunt_starter_and_tid_replay_through_gateway() {
    for scenario in ["hunt", "starter", "tid_punctual"] {
        let root = Temp::new();
        let core = Arc::new(CoreGateway::new(synthetic_tasks::options(&root.0, scenario)).unwrap());

        synthetic_tasks::replay(&core, scenario, |cmd, payload| request(&core, cmd, payload));
        core.shutdown_drain().unwrap();
    }
}
