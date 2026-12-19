//! 无头宿主从 Gateway 订阅事件、回放快照，再关闭持有伊机控租约的任务。

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

use arbiter::{RunSlotState, VirtualClock};
use bdsp_core_gateway::{
    CoreGateway, GatewayEventEnvelope, GatewayOptions, SYNTHETIC_VIDEO_ID, VIRTUAL_EASYCON_PORT,
};
use controller_port::{MockEasyConTransport, SwitchButton, SwitchReport};
use serde_json::{Value, json};
use video_hub::FrameHub;

const DEADLINE: Duration = Duration::from_secs(5);
const SLICES: [&str; 7] = [
    "devices",
    "controller",
    "activity",
    "capture",
    "script",
    "run",
    "prefs",
];
const STREAMS: [&str; 3] = ["log", "timeline", "recorded"];

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir();
        loop {
            let path = root.join(format!(
                "BDSP 无头回放 {} {}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    fs::create_dir(path.join("脚本 库")).unwrap();
                    return Self(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("创建测试目录失败：{error}"),
            }
        }
    }

    fn gateway(&self, clock: &Arc<VirtualClock>) -> CoreGateway {
        let mut options = GatewayOptions::new(self.0.join("配置 库"), self.0.join("脚本 库"));
        options.synthetic.enabled = true;
        options.clock = Some(clock.clone());
        CoreGateway::new(options).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn request(gateway: &CoreGateway, command: &str, payload: Value) -> Value {
    gateway
        .request(command, payload)
        .unwrap_or_else(|error| panic!("{command}: {error:?}"))
}

#[track_caller]
fn wait_for(
    rx: &Receiver<GatewayEventEnvelope>,
    kind: &str,
    matches: impl Fn(&Value) -> bool,
) -> GatewayEventEnvelope {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let event = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|error| panic!("等待 {kind} 失败：{error}"));
        if event.event["type"] == kind && matches(&event.event) {
            return event;
        }
    }
}

#[track_caller]
fn decimal(value: &Value) -> u64 {
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("水位不是十进制字符串：{value}"));
    assert!(
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()),
        "非法水位 {text}"
    );
    text.parse().unwrap()
}

#[track_caller]
fn assert_counter_object(value: &Value, keys: &[&str]) {
    assert_eq!(value.as_object().unwrap().len(), keys.len(), "{value}");
    for &key in keys {
        decimal(&value[key]);
    }
}

#[track_caller]
fn position(events: &[Value], kind: &str) -> usize {
    events
        .iter()
        .position(|item| item["type"] == kind)
        .unwrap_or_else(|| panic!("快照缺少 {kind}: {events:?}"))
}

fn connect_video(gateway: &CoreGateway, clock: &VirtualClock) {
    request(
        gateway,
        "devices.connectVideo",
        json!({"api":"auto", "device":SYNTHETIC_VIDEO_ID}),
    );
    assert!(clock.advance_to(1));
    let hub = gateway.frame_hub();
    let deadline = Instant::now() + DEADLINE;
    while !hub
        .latest(hub.generation())
        .is_ok_and(|frame| frame.captured_at_ms == 1)
    {
        assert!(Instant::now() < deadline, "合成源未发布初始帧");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

#[test]
fn real_snapshot_seeds_tauri_watermarks_and_replays_task_in_causal_order() {
    // 桌面重连基线见 tauri.ts 的 subscribe/sync 与归档 C 剧本。先注册监听，再拉取七切片、三游标和实际事件。
    let dir = Sandbox::new();
    let clock = Arc::new(VirtualClock::default());
    let gateway = dir.gateway(&clock);
    let rx = gateway.subscribe_events();
    request(
        &gateway,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    connect_video(&gateway, &clock);
    let frame = request(&gateway, "devices.captureSnapshot", json!({}));
    let rect = json!({"x":904,"y":488,"w":16,"h":16});
    let draft = request(
        &gateway,
        "config.captureTemplate",
        json!({"configId":"config_replay.json","rect":rect,"frameId":frame["frameId"],"sourceId":frame["sourceId"]}),
    );
    request(
        &gateway,
        "config.saveSeed",
        json!({"mode":"create","templateDraftId":draft["draftId"],"config":{"id":"config_replay.json","kind":"tid","roi":rect,"threshold":0.85}}),
    );
    request(&gateway, "devices.releaseSnapshot", json!({}));
    for (path, text) in [
        ("准备.ecs", "A DOWN\nWAIT 100000\nA UP\n"),
        ("取名.ecs", "B 100\n"),
    ] {
        request(&gateway, "scripts.save", json!({"path":path,"text":text}));
    }
    let started = request(
        &gateway,
        "tid.start",
        json!({"config":{"targets":[1],"wakeBeforeCapture":false,"seedConfigId":"config_replay.json","start":"script","scripts":{"seed":"准备.ecs","naming":"取名.ecs"}}}),
    );
    let live_round = wait_for(&rx, "round.started", |_| true);
    // 让停止发生在准备脚本已发送第一个输入之后，固定可回放的轮次阶段。
    wait_for(&rx, "controller.output", |event| {
        event["buttons"] == json!(["A"])
    });
    gateway.emergency_stop();
    let terminal = wait_for(&rx, "run.stopped", |_| true);
    // 观察器可能先于终态发布空闲广播，网关会合并重复状态。先查询槽位是否已空闲。
    if request(&gateway, "app.activity", json!({}))["busy"] != false {
        wait_for(&rx, "app.activity", |event| {
            event["activity"]["busy"] == false
        });
    }

    request(&gateway, "scripts.record", json!({"action":"start"}));
    request(
        &gateway,
        "controller.key",
        json!({"key":"A","pressed":true}),
    );
    let first_edge = wait_for(&rx, "script.recorded", |_| true);
    let first = serde_json::to_value(gateway.snapshot_bundle()).unwrap();
    assert_eq!(first.as_object().unwrap().len(), 4, "{first}");
    assert_eq!(first["sessionEpoch"], terminal.session_epoch);
    assert!(!terminal.session_epoch.is_empty());
    assert_counter_object(&first["watermarks"], &SLICES);
    assert_counter_object(&first["cursors"], &STREAMS);
    assert!(decimal(&first["cursors"]["log"]) > 0);

    let terminal_delta = serde_json::to_value(terminal).unwrap();
    assert_eq!(terminal_delta["slice"], "run");
    assert!(decimal(&terminal_delta["sliceSeq"]) <= decimal(&first["watermarks"]["run"]));
    assert!(live_round.slice_seq.unwrap() < decimal(&terminal_delta["sliceSeq"]));
    let already_replayed = serde_json::to_value(first_edge).unwrap();
    assert_eq!(already_replayed["stream"], "recorded");
    assert!(decimal(&already_replayed["cursor"]) <= decimal(&first["cursors"]["recorded"]));

    let events = first["events"].as_array().unwrap();
    let run = position(events, "run.started");
    let round = position(events, "round.started");
    let stop = position(events, "run.stopped");
    let recording = position(events, "script.state");
    let lines = position(events, "script.recorded");
    assert!(position(events, "hello") < position(events, "device.status"));
    assert!(position(events, "device.status") < position(events, "frame"));
    assert!(run < round && round < stop && stop < lines);
    assert!(recording < lines);
    assert_eq!(events[run]["runId"], started["runId"]);
    assert_eq!(events[round]["summary"]["runId"], started["runId"]);
    assert_eq!(events[round]["summary"]["round"], 1);
    assert_eq!(events[stop]["report"]["runId"], started["runId"]);
    assert_eq!(events[recording]["state"]["recording"], "on");
    assert_eq!(events[lines]["lines"], json!(["A DOWN"]));
    assert!(
        events
            .iter()
            .all(|event| event["type"].is_string() && event.get("event").is_none())
    );
    assert_eq!(events.last().unwrap()["type"], "log");

    // 保存在仓库中的前端样本来自本剧本的实际快照。比对稳定的脚本字段，会话号和墙钟值独立生成。
    let fixture = serde_json::from_str::<bdsp_core_gateway::GatewaySnapshotBundle>(include_str!(
        "fixtures/tauri_snapshot.json"
    ))
    .unwrap();
    for kind in ["script.state", "script.recorded"] {
        assert_eq!(
            events[position(events, kind)],
            fixture.events[position(&fixture.events, kind)]
        );
    }

    // 缓冲区里的旧游标已被快照覆盖，同会话的下一次松键必须能通过前端增量门禁。
    assert!(clock.advance_to(26));
    request(
        &gateway,
        "controller.key",
        json!({"key":"A","pressed":false}),
    );
    let next = serde_json::to_value(wait_for(&rx, "script.recorded", |_| true)).unwrap();
    assert_eq!(next["sessionEpoch"], first["sessionEpoch"]);
    assert!(decimal(&next["cursor"]) > decimal(&first["cursors"]["recorded"]));
    assert_eq!(next["event"]["lines"], json!(["WAIT 25", "A UP"]));

    // 可把生产快照作为前端订阅测试的 invoke('host_snapshot') 返回值。
    if let Some(path) = std::env::var_os("BDSP_SCENARIO_SNAPSHOT_OUT") {
        fs::write(path, serde_json::to_string_pretty(&first).unwrap() + "\n").unwrap();
    }
    gateway.shutdown_drain().unwrap();
    let next_dir = Sandbox::new();
    let restarted = next_dir.gateway(&clock);
    assert_ne!(
        restarted.snapshot_bundle().session_epoch,
        first["sessionEpoch"].as_str().unwrap()
    );
    restarted.shutdown_drain().unwrap();
}

#[test]
fn shutdown_cancels_a_held_key_and_confirms_neutral_before_disconnect() {
    // 归档 EasyCon 黄金 reset 报文，及 D 剧本在 WAIT 中停止后释放按住的键。
    let dir = Sandbox::new();
    let clock = Arc::new(VirtualClock::default());
    let gateway = dir.gateway(&clock);
    let transport = MockEasyConTransport::new();
    let controller = gateway.controller_port();
    controller
        .connect_with(VIRTUAL_EASYCON_PORT, Box::new(transport.clone()))
        .unwrap();
    let generation = controller.output().connection_generation;
    let rx = gateway.subscribe_events();
    let path = "关窗 回放.ecs";
    let text = "A DOWN\nWAIT 100000\nB DOWN\n";
    request(&gateway, "scripts.save", json!({"path":path,"text":text}));
    request(&gateway, "scripts.run", json!({"path":path,"text":text}));
    wait_for(&rx, "script.state", |event| {
        event["state"]["status"] == "running" && event["state"]["line"] == 2
    });
    let before = transport.writes().len();
    assert!(controller.output().lease_active);
    assert_eq!(controller.output().report.buttons, [SwitchButton::A]);

    // 排空必须取消 WAIT 并回收同代租约，本轮虚拟时钟不继续推进。
    gateway.shutdown_drain().unwrap();
    wait_for(&rx, "script.state", |event| {
        event["state"]["status"] == "idle"
    });
    assert_eq!(gateway.core_snapshot().run.data, RunSlotState::Idle);
    assert_eq!(request(&gateway, "app.activity", json!({}))["busy"], false);
    let output = controller.output();
    assert!(!output.lease_active);
    assert!(output.baud_rate.is_none());
    assert_eq!(output.report, SwitchReport::NEUTRAL);
    assert!(output.connection_generation > generation);

    let golden: Value = serde_json::from_str(include_str!(
        "../../test_corpus/controller/easycon_protocol_and_keepalive.json"
    ))
    .unwrap();
    let reset = golden["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["action"] == "reset")
        .unwrap();
    let hex = reset["packets"][0].as_str().unwrap();
    let neutral: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let writes = transport.writes();
    assert!(!writes[before..].is_empty(), "排空必须获得真实串口归中写入");
    assert!(
        writes[before..].iter().all(|packet| *packet == neutral),
        "取消后的报文：{:02x?}",
        &writes[before..]
    );
    assert!(
        gateway
            .request("scripts.run", json!({"path":path,"text":text}))
            .is_err()
    );
    gateway.shutdown_drain().unwrap();
    assert_eq!(transport.writes(), writes, "重复排空不得增加串口报文");
}
