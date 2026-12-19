//! M2 场景 1 和 6。用生产网关回放归档眨眼，虚拟外设只负责图像与串口 I/O。

use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::Clock;
use bdsp_core_gateway::{
    CoreGateway, GatewayError, GatewayEventEnvelope, GatewayHostPorts, GatewayOptions,
    HeadlessHostPorts, SYNTHETIC_VIDEO_ID,
};
use controller_port::{MockEasyConTransport, SerialTransport, SwitchButton, SwitchReport};
use notifier::{SecretCipher, TerminalEvent};
use serde_json::{Value, json};
use video_hub::{FrameHub, PixelFormat, PlaneLayout, RawFrame, VideoError};

const TIMEOUT: Duration = Duration::from_secs(30);
const CONFIG: &str = "config_m2_blink.json";
const OPEN: [u8; 4] = [0, 0, 255, 255];
const CLOSED: [[u8; 4]; 2] = [[0, 128, 128, 255], [1, 128, 128, 254]];
const GOLDEN: &str = include_str!("../../test_corpus/rng/blink_40_seed.json");
const FIRST: &str = include_str!("../../test_corpus/actions/first_blink_entry_diff.json");

type ClockGate = mpsc::Sender<mpsc::Sender<()>>;
type SerialWrites = Arc<Mutex<Vec<(u64, Vec<u8>)>>>;

/// 私有虚拟单调钟。定向暂停采样线程的时钟读取，以便最新帧总线逐张消费。
/// 其他线程可继续读到当前时间。每个暂停有真实时限，断言失败后也能退出。
#[derive(Default)]
struct ReplayClock {
    ms: AtomicU64,
    gate: Mutex<Option<(&'static str, ClockGate)>>,
}

impl ReplayClock {
    fn time(&self) -> u64 {
        self.ms.load(Ordering::SeqCst)
    }

    fn advance(&self, at_ms: u64) {
        assert!(at_ms >= self.time(), "虚拟时钟不能倒退");
        self.ms.store(at_ms, Ordering::SeqCst);
    }

    fn arm(&self, worker: &'static str) -> ClockSteps<'_> {
        let (tx, rx) = mpsc::channel();
        assert!(self.gate.lock().unwrap().replace((worker, tx)).is_none());
        ClockSteps { clock: self, rx }
    }
}

impl Clock for ReplayClock {
    fn is_virtual(&self) -> bool {
        true
    }

    // SPEC-18：复核每项期限不能释放下一道采样栅栏或驱动下一张画面。
    fn peek_ms(&self) -> u64 {
        self.time()
    }

    fn now_ms(&self) -> u64 {
        let current = thread::current();
        let sender = self
            .gate
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(worker, _)| current.name() == Some(*worker))
            .map(|(_, sender)| sender.clone());
        if let Some(sender) = sender {
            let (release, wait) = mpsc::channel();
            if sender.send(release).is_ok() {
                let _ = wait.recv_timeout(TIMEOUT);
            }
        }
        self.time()
    }

    fn now_us(&self) -> u64 {
        self.time() * 1000
    }
}

struct ClockSteps<'a> {
    clock: &'a ReplayClock,
    rx: mpsc::Receiver<mpsc::Sender<()>>,
}

impl ClockSteps<'_> {
    fn next(&self) -> mpsc::Sender<()> {
        self.rx.recv_timeout(TIMEOUT).expect("采样线程未读取时钟")
    }

    fn tick(&self, delta_ms: u64) {
        let release = self.next();
        self.clock.advance(self.clock.time() + delta_ms);
        release.send(()).unwrap();
    }
}

impl Drop for ClockSteps<'_> {
    fn drop(&mut self) {
        self.clock.gate.lock().unwrap().take();
    }
}

/// 用现成的虚拟 EasyCon 完成握手和解码，同时记录每笔实际写入的单调时间与字节。
struct TimedEasyCon {
    inner: MockEasyConTransport,
    clock: Arc<ReplayClock>,
    writes: SerialWrites,
}

impl SerialTransport for TimedEasyCon {
    fn open(&mut self, port: &str, baud_rate: u32, deadline: Instant) -> io::Result<()> {
        self.inner.open(port, baud_rate, deadline)
    }

    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        self.inner.write_all(bytes, deadline)?;
        self.writes
            .lock()
            .unwrap()
            .push((self.clock.time(), bytes.to_vec()));
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize> {
        self.inner.read(buffer, deadline)
    }

    fn clear_input(&mut self, deadline: Instant) -> io::Result<()> {
        self.inner.clear_input(deadline)
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("BDSP 眨眼回放 {}-{id}", std::process::id()));
        fs::create_dir_all(path.join("scripts")).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 导出写入本次回放的临时目录，其余端口采用无头宿主。
struct ReplayHost {
    dir: PathBuf,
    headless: HeadlessHostPorts,
}

impl GatewayHostPorts for ReplayHost {
    fn save_path(&self, name: &str) -> Result<Option<PathBuf>, GatewayError> {
        Ok(Some(self.dir.join(name)))
    }

    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
        self.headless.write_clipboard(text)
    }

    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.headless.secret_cipher()
    }

    fn toast(&self, event: &TerminalEvent) -> Result<(), GatewayError> {
        self.headless.toast(event)
    }
}

struct Rig {
    core: CoreGateway,
    clock: Arc<ReplayClock>,
    _temp: Temp,
}

impl Rig {
    fn new() -> Self {
        let temp = Temp::new();
        // 生产视频入口先提供可锁定的睁眼图。下一帧排在一小时以后，期间由测试在采集边界喂黄金帧。
        fs::write(temp.0.join("open.gray"), OPEN).unwrap();
        let manifest = temp.0.join("回放.json");
        let frames: Vec<_> = [0, 3_600_000]
            .map(|at_ms| {
                json!({"path":"open.gray", "atMs":at_ms, "raw":{
                    "width":2,"height":2,"pixelFormat":"gray8","planes":[{"offset":0,"stride":2}]
                }})
            })
            .into();
        fs::write(
            &manifest,
            json!({"looping":false,"frames":frames}).to_string(),
        )
        .unwrap();
        fs::write(temp.0.join("scripts/重开.txt"), "B DOWN\nB UP\n").unwrap();
        fs::write(temp.0.join("scripts/撞帧.txt"), "X DOWN\nX UP\n").unwrap();
        let clock = Arc::new(ReplayClock::default());
        clock.advance(10_000);
        let mut options = GatewayOptions::new(&temp.0, temp.0.join("scripts"));
        options.clock = Some(clock.clone());
        options.host = Arc::new(ReplayHost {
            dir: temp.0.clone(),
            headless: HeadlessHostPorts::default(),
        });
        options.synthetic.enabled = true;
        options.synthetic.replay_manifest = Some(manifest);
        let core = CoreGateway::new(options).unwrap();
        let rig = Self {
            core,
            clock,
            _temp: temp,
        };
        rig.connect_video("devices.connectVideo");
        rig
    }

    #[track_caller]
    fn call(&self, cmd: &str, payload: Value) -> Value {
        self.core
            .request(cmd, payload)
            .unwrap_or_else(|err| panic!("{cmd}: {err:?}"))
    }

    fn connect_video(&self, cmd: &str) {
        let events = self.core.subscribe_events();
        self.call(cmd, json!({"device":SYNTHETIC_VIDEO_ID,"api":"auto"}));
        let hub = self.core.frame_hub();
        let generation = hub.generation();
        let source_id = generation.to_string();
        wait_for(&events, |e| {
            e["type"] == "device.status" && e["devices"]["video"]["sourceId"] == source_id
        });
        assert_eq!(hub.latest(generation).unwrap().bytes.as_slice(), &OPEN);
    }

    fn connect_port(&self) -> (MockEasyConTransport, SerialWrites) {
        let inner = MockEasyConTransport::new();
        let writes = Arc::default();
        let timed = TimedEasyCon {
            inner: inner.clone(),
            clock: self.clock.clone(),
            writes: Arc::clone(&writes),
        };
        self.core
            .controller_port()
            .connect_with("COM20", Box::new(timed))
            .unwrap();
        (inner, writes)
    }

    fn template(&self, threshold: Value) -> Value {
        let snap = self.call("devices.captureSnapshot", json!({}));
        let rect = json!({"x":0,"y":0,"w":2,"h":2});
        let draft = self.call(
            "config.captureTemplate",
            json!({
                "configId":CONFIG,"rect":rect,"frameId":snap["frameId"],"sourceId":snap["sourceId"]
            }),
        );
        assert!(
            self.core
                .template_drafts()
                .png(draft["draftId"].as_str().unwrap())
                .unwrap()
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        let saved = self.call(
            "config.saveSeed",
            json!({
                "mode":"create","templateDraftId":draft["draftId"],"config":{
                    "id":CONFIG,"kind":"normal","roi":rect,"threshold":threshold,"npc":0
                }
            }),
        );
        assert_eq!(saved["id"], CONFIG);
        assert_eq!(saved["hasTemplate"], true);
        snap
    }

    fn publish(&self, at_ms: u64, bytes: [u8; 4]) {
        let hub = self.core.frame_hub();
        let generation = hub.generation();
        let seq = hub.latest(generation).map_or(1, |f| f.frame_seq + 1);
        hub.publish(Arc::new(RawFrame {
            source_id: generation.to_string(),
            frame_id: seq,
            frame_seq: seq,
            video_generation: generation,
            captured_at_ms: at_ms,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 2,
            }],
            bytes: Arc::new(bytes.to_vec()),
        }))
        .unwrap();
    }

    fn step_frame(&self, steps: &ClockSteps<'_>, at_ms: u64, bytes: [u8; 4]) {
        let release = steps.next();
        // 注册发布钩子已同步接收当前最新帧。回放在同一时间点再次喂入同一图像只会制造
        // 单槽语义中不存在的重复观测，先沿用已入环的首帧再释放采样栅栏。
        let hub = self.core.frame_hub();
        let generation = hub.generation();
        let duplicate = hub
            .latest(generation)
            .ok()
            .is_some_and(|frame| frame.captured_at_ms == at_ms && frame.bytes.as_slice() == bytes);
        if !duplicate {
            self.publish(at_ms, bytes);
        }
        self.clock.advance(at_ms);
        release.send(()).unwrap();
    }

    fn start_capture(&self, test: bool) {
        // SPEC-15: 配置试测必须使用刚保存的模板，就绪后以 test 区分入口。
        // 发布钩子注册会同步接收当前最新帧。每次场景采样先喂入起点睁眼帧，
        // 避免上一轮停在闭眼帧时把它误当成本轮 elapsed=0 的观测。
        self.publish(self.clock.time(), OPEN);
        self.call(
            "capture.start",
            json!({"configId":CONFIG,"mode":"seed","test":test}),
        );
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.core.shutdown_drain();
    }
}

#[track_caller]
fn wait_for(events: &mpsc::Receiver<GatewayEventEnvelope>, f: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("等待生产网关事件超时")
            .event;
        if f(&event) {
            return event;
        }
    }
}

fn millis(value: &Value) -> u64 {
    (value.as_f64().unwrap() * 1000.0).round() as u64
}

fn frames(samples: &Value, threshold: f64) -> impl Iterator<Item = (u64, [u8; 4])> + '_ {
    samples
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(move |(i, sample)| {
            let pixels = if sample[1].as_f64().unwrap() < threshold {
                CLOSED[i % 2]
            } else {
                OPEN
            };
            (millis(&sample[0]), pixels)
        })
}

/// 记录包筛选掉 EasyCon 握手字节。按规范保留完整的八字节有效报告。
fn reports(writes: &SerialWrites) -> Vec<(u64, Vec<u8>)> {
    writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, bytes)| bytes.len() == 8)
        .cloned()
        .collect()
}

fn replay_40(
    rig: &Rig,
    golden: &Value,
    timed: Option<(&MockEasyConTransport, &SerialWrites)>,
) -> Value {
    let events = rig.core.subscribe_events();
    let steps = rig.clock.arm("manual-capture");
    let start = rig.clock.time();
    let mut progress = golden["progress"].as_array().unwrap().iter().peekable();
    let threshold = golden["threshold"].as_f64().unwrap();
    let pressed = SwitchReport {
        buttons: vec![SwitchButton::L],
        ..SwitchReport::NEUTRAL
    };
    let initial_reports = timed.map_or(0, |(port, _)| port.reports().len());
    let mut down_times = Vec::new();
    rig.start_capture(false);
    steps.tick(0); // observe 的起点，首样本随后入视频总线。
    for (at_ms, bytes) in frames(&golden["frameScores"], threshold) {
        rig.step_frame(&steps, start + at_ms, bytes);
        if progress.peek().is_some_and(|row| millis(&row[0]) == at_ms) {
            let row = progress.next().unwrap();
            let done = row[1].as_u64().unwrap();
            let event = wait_for(&events, |e| {
                e["type"] == "capture.progress" && e["done"] != 0
            });
            assert_eq!(event["done"], row[1]);
            assert_eq!(event["total"], row[2]);
            if let Some((port, _)) = timed.filter(|_| done.is_multiple_of(10) && done < 40) {
                // 保活的等待在 L 报文写入成功后开始。逐个 10 ms 检查，过早松键也会使测试失败。
                steps.tick(0);
                for elapsed in (0..100).step_by(10) {
                    assert_eq!(
                        port.reports().last(),
                        Some(&pressed),
                        "提前松键 {elapsed} ms"
                    );
                    steps.tick(if elapsed == 0 { 0 } else { 10 });
                }
                steps.tick(10);
                down_times.push(start + at_ms);
            }
        }
    }
    assert!(progress.next().is_none());
    drop(steps);
    let result = wait_for(&events, |e| e["type"] == "capture.result");
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["seeds"], golden["recoveredState"]);
    assert_eq!(result["adv"], 0, "恢复状态锚定在黄金最后一眨");
    let ended = wait_for(&events, |e| {
        e["type"] == "app.activity" && e["activity"]["busy"] == false
    });
    assert_eq!(ended["activity"]["busy"], false);
    if let Some((port, writes)) = timed {
        let decoded = port.reports();
        let decoded = &decoded[initial_reports..];
        let bytes = reports(writes);
        let bytes = &bytes[initial_reports..];
        let actual_down: Vec<_> = decoded
            .iter()
            .enumerate()
            .filter_map(|(i, report)| (report == &pressed).then_some(i))
            .collect();
        assert_eq!(actual_down.len(), 3);
        for (&index, expected) in actual_down.iter().zip(down_times) {
            assert_eq!(
                (bytes[index].0, bytes[index + 1].0),
                (expected, expected + 100)
            );
            assert_eq!(decoded[index + 1], SwitchReport::NEUTRAL);
            assert_ne!(bytes[index].1, bytes[index + 1].1);
        }
        assert!(
            decoded
                .iter()
                .all(|report| *report == pressed || *report == SwitchReport::NEUTRAL)
        );
        assert_eq!(decoded.last(), Some(&SwitchReport::NEUTRAL));
    }
    result
}

#[test]
fn forty_blinks_template_seed_keepalive_stop_and_reconnect() {
    // §4.12 / T10 / M1 的归档 Project_Xs 40 眨用例。只用帧分数选择像素，匹配、观测与 Seed 求解均由生产链路执行。
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let rig = Rig::new();
    let old_snap = rig.template(golden["threshold"].clone());
    let first = replay_40(&rig, &golden, None);
    assert_eq!(rig.core.controller_port().output().baud_rate, None);

    // 使用已知最后眨眼的黄金时间对齐推进基准，并在三次 1.018 s 周期后验实时 Adv（SPEC-25）。
    let events = rig.core.subscribe_events();
    let anchor_ms = 10_000 + millis(&golden["observation"]["offset_time"]);
    rig.clock.advance(anchor_ms + 3 * 1_018 + 1);
    wait_for(&events, |e| {
        e["type"] == "capture.live" && e["active"] == true && e["adv"] == 3
    });

    let (old_serial, old_writes) = rig.connect_port();
    let controller = rig.core.controller_port();
    let old_gen = controller.output().connection_generation;
    let old_frame = rig
        .core
        .frame_hub()
        .latest(rig.core.frame_hub().generation())
        .unwrap();
    let steps = rig.clock.arm("manual-capture");
    rig.start_capture(false);
    // 等待动作已拿手柄且开始采样。停止必须释放租约、归中，并保留前次成功 Seed。
    steps.tick(0);
    let pending = steps.next();
    rig.call("capture.stop", json!({}));
    rig.call("capture.stop", json!({}));
    drop(pending);
    drop(steps);
    let stopped = wait_for(&events, |e| e["type"] == "capture.result");
    assert_eq!(stopped["ok"], false);
    let state = rig.call("capture.state", json!({}));
    assert_eq!(state["attempt"]["status"], "stopped");
    assert_eq!(state["accepted"]["seed0"], first["seed0"]);
    let logs = rig.call("logs.query", json!({"sources":["capture"],"limit":1}));
    assert_eq!(logs[0]["context"]["status"], "stopped");
    assert_eq!(logs[0]["context"]["stage"], "cancelled");
    assert_eq!(logs[0]["context"]["done"], 0);
    assert_eq!(logs[0]["context"]["test"], false);
    assert!(logs[0]["context"].get("observation").is_none());
    assert_eq!(old_serial.reports().last(), Some(&SwitchReport::NEUTRAL));
    assert!(!controller.output().lease_active);

    let steps = rig.clock.arm("manual-capture");
    rig.start_capture(false);
    steps.tick(0);
    let pending = steps.next();
    rig.call("devices.disconnectVideo", json!({}));
    rig.call("devices.disconnectEasyCon", json!({}));
    let old_serial_count = old_writes.lock().unwrap().len();
    drop(pending);
    drop(steps);
    let lost = wait_for(&events, |e| e["type"] == "capture.result");
    assert_eq!(lost["ok"], false);
    assert!(
        lost["message"].as_str().unwrap().contains("视频源已断开"),
        "{lost}"
    );
    let logs = rig.call("logs.query", json!({"sources":["capture"],"limit":1}));
    assert_eq!(logs[0]["context"]["stage"], "sourceChanged");
    let hub = rig.core.frame_hub();
    assert_eq!(hub.publish(old_frame), Err(VideoError::FrameExpired));
    assert!(rig.core.request("capture.liveStart", json!({})).is_err());
    rig.connect_video("devices.reconnectVideo");
    // SPEC-15：重连后即使帧号相同，旧来源的裁剪也必须明确报原图过期。
    let expired = rig.core.request(
        "config.captureTemplate",
        json!({"configId":CONFIG,"rect":{"x":0,"y":0,"w":2,"h":2},
            "frameId":old_snap["frameId"],"sourceId":old_snap["sourceId"]}),
    );
    assert_eq!(expired.unwrap_err().code.as_deref(), Some("FRAME_EXPIRED"));
    let (serial, writes) = rig.connect_port();
    let new_gen = controller.output().connection_generation;
    assert!(new_gen > old_gen);
    let reconnected = replay_40(&rig, &golden, Some((&serial, &writes)));
    assert_eq!(reconnected["seed0"], first["seed0"]);
    assert_eq!(reconnected["seed1"], first["seed1"]);
    assert_eq!(old_writes.lock().unwrap().len(), old_serial_count);
    assert!(!controller.output().lease_active);
    rig.core.shutdown_drain().unwrap();
}

#[test]
fn failed_seed_test_logs_the_observation_used_by_the_solver() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let rig = Rig::new();
    rig.template(golden["threshold"].clone());
    let events = rig.core.subscribe_events();
    let steps = rig.clock.arm("manual-capture");
    let start = rig.clock.time();
    let last = millis(&golden["observation"]["offset_time"]);
    rig.start_capture(true);
    steps.tick(0);
    for (at_ms, bytes) in frames(
        &golden["frameScores"],
        golden["threshold"].as_f64().unwrap(),
    ) {
        rig.step_frame(&steps, start + at_ms, bytes);
        if at_ms == last {
            // 第 40 次进度已入样，随后一次闭眼把最后的单眨误判成双眨。
            wait_for(&events, |e| {
                e["type"] == "capture.progress" && e["done"] == 40
            });
            let double = if bytes == CLOSED[0] {
                CLOSED[1]
            } else {
                CLOSED[0]
            };
            rig.step_frame(&steps, start + at_ms + 320, double);
        }
    }
    drop(steps);
    let result = wait_for(&events, |e| e["type"] == "capture.result");
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["test"], true);
    let logs = rig.call("logs.query", json!({"sources":["capture"]}));
    let rows = logs.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{logs}");
    assert_eq!(rows[0]["context"]["status"], "running");
    let failed = &rows[1];
    assert_eq!(failed["level"], "error");
    assert!(failed["text"].as_str().unwrap().contains("40/40"));
    let ctx = &failed["context"];
    assert_eq!(ctx["configId"], CONFIG);
    assert_eq!(ctx["test"], true);
    assert_eq!(ctx["mode"], "seed");
    assert_eq!(ctx["stage"], "solve");
    assert_eq!(ctx["status"], "failed");
    assert_eq!(ctx["done"], 40);
    assert_eq!(ctx["total"], 40);
    let mut blinks = golden["observation"]["blinks"].clone();
    assert_eq!(blinks[39], 0);
    blinks[39] = json!(1);
    assert_eq!(ctx["observation"]["blinks"], blinks);
    assert_eq!(
        ctx["observation"]["intervals"],
        golden["observation"]["intervals"]
    );
    // 用户从「导出筛选结果」得到的最后一列必须保留同一份诊断 JSON。
    let export = rig.call(
        "logs.export",
        json!({"sources":["capture"],"minLevel":"error"}),
    );
    assert_eq!(export["rows"], 1);
    let text = fs::read_to_string(export["path"].as_str().unwrap()).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("id\tts\tlevel\tsource\trunId\tround\ttext\tcontext")
    );
    let escaped_context = format!("\"{}\"", ctx.to_string().replace('"', "\"\""));
    assert_eq!(
        lines.next().unwrap().split('\t').nth(7),
        Some(escaped_context.as_str())
    );
    assert!(lines.next().is_none());
    let observation = serde_json::from_value(ctx["observation"].clone()).unwrap();
    let npc = serde_json::from_value(ctx["npc"].clone()).unwrap();
    assert_eq!(
        bdsp_rng::blink::recover_player_seed(&observation, npc),
        Err(bdsp_rng::blink::BlinkError::Inconsistent)
    );
}

/// SPEC-32/9C：已有 `hunt.json` 时网关只接受契约完整的全量草稿。这里只写关心的字段，
/// 其余字段取 `HuntConfig::default()`，与网关首次建档时补齐的默认值一致。
fn hunt_config(start: &str, loop_kind: &str) -> Value {
    let mut config =
        serde_json::to_value(bdsp_config_store::configs::HuntConfig::default()).unwrap();
    // SPEC-05：首眨和连续采集失败回放不跑过帧脚本，直接等待整个搜索区间。
    config["maxWait"] = config["range"].clone();
    for (key, value) in json!({"wakeBeforeCapture":false,"seedConfigId":CONFIG, "start":start, "loop":{"kind":loop_kind},
        "shinyThresholdSec":0, "scripts":{"seed":"重开.txt","shiny":"撞帧.txt"}
    })
    .as_object()
    .unwrap()
    {
        config[key] = value.clone();
    }
    config
}

fn start_hunt(rig: &Rig, config: Value) -> Value {
    let payload = json!({"config":config});
    let result = rig.call("hunt.start", payload);
    assert!(result["runId"].is_string(), "定点预检未通过：{result}");
    result["runId"].clone()
}

#[test]
fn first_blink_matches_config_manual_and_both_hunt_entries() {
    // §4.12 的归档入口对照含 0.5 s、1.0 s 及刚过边界样本。配置试测和手动测种保留首眨，两个自动定点入口跳过 1.0 s 以内首眨。
    let golden: Value = serde_json::from_str(FIRST).unwrap();
    let threshold = golden["threshold"].as_f64().unwrap();
    let rig = Rig::new();
    rig.template(golden["threshold"].clone());
    for case in golden["cases"].as_array().unwrap() {
        for (entry, test) in [("manual_seed", false), ("configuration_test", true)] {
            let start = rig.clock.time();
            let events = rig.core.subscribe_events();
            let steps = rig.clock.arm("manual-capture");
            rig.start_capture(test);
            steps.tick(0);
            compare_first_progress(&rig, &steps, &events, start, case, threshold, entry, None);
            rig.call("capture.stop", json!({}));
            drop(steps);
            let result = wait_for(&events, |e| e["type"] == "capture.result");
            assert_eq!(result["test"] == true, test);
            assert_eq!(rig.call("capture.state", json!({}))["attempt"]["done"], 3);
        }
    }
    let (serial, _) = rig.connect_port();
    // 自动入口分别走测种脚本和直接捕获，经预检和同一 HuntRunner 发出进度。
    for (start_point, entry) in [
        ("capture", "hunt_direct_capture"),
        ("script", "hunt_seed_script"),
    ] {
        for case in golden["cases"].as_array().unwrap() {
            let start = rig.clock.time() + 1000;
            rig.clock.advance(start);
            rig.publish(start, OPEN);
            let events = rig.core.subscribe_events();
            let run = start_hunt(&rig, hunt_config(start_point, "once"));
            wait_for(&events, |e| {
                e["type"] == "phase" && e["phase"] == "capture" && e["runId"] == run
            });
            let steps = rig.clock.arm("automation-run");
            steps.tick(0); // 无论采样起点或读帧轮询先到，锚点仍为 start。
            compare_first_progress(
                &rig,
                &steps,
                &events,
                start,
                case,
                threshold,
                entry,
                Some(&run),
            );
            drop(steps);
            rig.call("task.stop", json!({"runId":run}));
            let stopped = wait_for(&events, |e| {
                e["type"] == "run.stopped" && e["report"]["runId"] == run
            });
            assert_eq!(stopped["report"]["code"], "userStopped");
            assert_eq!(serial.reports().last(), Some(&SwitchReport::NEUTRAL));
        }
    }
    rig.core.shutdown_drain().unwrap();
}

#[allow(clippy::too_many_arguments)]
fn compare_first_progress(
    rig: &Rig,
    steps: &ClockSteps<'_>,
    events: &mpsc::Receiver<GatewayEventEnvelope>,
    start: u64,
    case: &Value,
    threshold: f64,
    entry: &str,
    run: Option<&Value>,
) {
    let expected = case["observations"][entry]["progress"].as_array().unwrap();
    let mut observed = Vec::new();
    for (at_ms, bytes) in frames(&case["frameScores"], threshold) {
        rig.step_frame(steps, start + at_ms, bytes);
        // 让已经等待轮询的游标离开 wait_until。下一个时钟请求是对此帧处理完毕的边界。
        if at_ms != 0 {
            steps.tick(0);
        }
        let next = steps.next();
        for event in events.try_iter().map(|e| e.event).filter(|e| {
            e["type"] == "capture.progress"
                && e["done"] != 0
                && run.is_none_or(|id| e["runId"] == *id)
        }) {
            assert_eq!(event["total"], 40);
            observed.push((at_ms, event["done"].as_u64().unwrap()));
        }
        next.send(()).unwrap();
        if at_ms == millis(&expected.last().unwrap()[0]) {
            break;
        }
    }
    assert_eq!(
        observed,
        expected
            .iter()
            .map(|row| (millis(&row[0]), row[1].as_u64().unwrap()))
            .collect::<Vec<_>>(),
        "{entry}, 首眨 {} s",
        case["firstBlinkSec"]
    );
}

#[test]
fn five_failed_captures_trip_hunt_circuit_breaker() {
    // §4.13 A.3 / §5.2 B.4。保持视频与串口代数存活，只越过生产采样时限，模拟无有效眨眼。
    let rig = Rig::new();
    rig.template(json!(0.9));
    let (serial, writes) = rig.connect_port();
    let events = rig.core.subscribe_events();
    let run = start_hunt(&rig, hunt_config("capture", "infinite"));
    for round in 1..=5 {
        let phase = wait_for(&events, |e| {
            e["type"] == "phase" && e["phase"] == "capture" && e["runId"] == run
        });
        assert_eq!(phase["round"], round);
        let steps = rig.clock.arm("automation-run");
        steps.tick(0);
        steps.tick(600_001);
        drop(steps);
    }
    let stop = wait_for(&events, |e| {
        e["type"] == "run.stopped" && e["report"]["runId"] == run
    });
    let rounds = rig.call("records.rounds", json!({"runId":run}));
    let rounds = rounds.as_array().unwrap();
    assert_eq!(rounds.len(), 5);
    let final_round = rounds.iter().find(|summary| summary["round"] == 5).unwrap();
    assert_eq!(final_round["outcome"], "captureExhausted");
    assert_eq!(stop["report"]["round"], 5);
    assert_eq!(stop["report"]["code"], "captureExhausted");
    assert!(
        stop["report"]["detail"].as_str().unwrap().contains("5 次"),
        "{stop}"
    );
    assert_eq!(stop["report"]["inputsStopped"], true);
    assert_eq!(serial.reports().last(), Some(&SwitchReport::NEUTRAL));
    assert!(!rig.core.controller_port().output().lease_active);
    assert_eq!(
        serial
            .reports()
            .iter()
            .filter(|r| r.buttons == [SwitchButton::B])
            .count(),
        4
    );
    assert!(
        serial
            .reports()
            .iter()
            .all(|r| r.buttons.is_empty() || r.buttons == [SwitchButton::B])
    );
    let terminal_count = reports(&writes).len();
    rig.clock.advance(rig.clock.time() + 600_001);
    assert_eq!(rig.call("app.activity", json!({}))["busy"], false);
    assert_eq!(reports(&writes).len(), terminal_count);
    rig.core.shutdown_drain().unwrap();
}

#[test]
fn manual_one_pokemon_npc_correction_keeps_alive_on_blink_ten_only() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_reidentify.json")).unwrap();
    let case = &fixture["cases"][1];
    let observation: bdsp_rng::blink::BlinkObservation =
        serde_json::from_value(case["observation"].clone()).unwrap();
    assert_eq!(observation.blinks.len(), 20);
    for connected in [false, true] {
        let rig = Rig::new();
        let serial = connected.then(|| rig.connect_port());
        rig.template(json!(0.9));
        let events = rig.core.subscribe_events();
        let steps = rig.clock.arm("manual-capture");
        let start = rig.clock.time();
        rig.call("capture.correct", json!({"configId":CONFIG,"seed0":"123456789ABCDEF0","seed1":"1111111122222222","maxAdv":2000,"npcMode":"onePkNpc"}));
        steps.tick(0);
        rig.step_frame(&steps, start, OPEN);
        let mut at = 2.0;
        let mut keepalive_at = None;
        for (index, (&interval, &blink)) in observation
            .intervals
            .iter()
            .zip(&observation.blinks)
            .enumerate()
        {
            at += interval as f64 * bdsp_rng::blink::PLAYER_PERIOD_SEC;
            let millis = |sec: f64| start + (sec * 1000.0).round() as u64;
            let at_ms = millis(at);
            rig.step_frame(&steps, at_ms, CLOSED[0]);
            let done = index + 1;
            let progress = wait_for(&events, |e| {
                e["type"] == "capture.progress" && e["done"] != 0
            });
            assert_eq!(progress["done"], done, "{progress}");
            if done == 10 && serial.is_some() {
                steps.tick(0);
                for _ in 0..10 {
                    steps.tick(10);
                }
                keepalive_at = Some(at_ms);
            }
            if blink == 1 {
                rig.step_frame(&steps, millis(at + 0.32), CLOSED[1]);
            }
            rig.step_frame(&steps, millis(at + 0.71), OPEN);
        }
        drop(steps);
        let result = wait_for(&events, |e| e["type"] == "capture.result");
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["adv"], 1314);
        if let Some((port, writes)) = serial {
            let decoded = port.reports();
            let packets = reports(&writes);
            let l: Vec<_> = decoded
                .iter()
                .enumerate()
                .filter(|(_, report)| report.buttons == [SwitchButton::L])
                .collect();
            assert_eq!(l.len(), 1);
            let down = l[0].0;
            assert_eq!(decoded[down + 1], SwitchReport::NEUTRAL);
            assert_eq!(packets[down + 1].0 - packets[down].0, 100);
            assert_eq!(packets[down].0, keepalive_at.unwrap());
        }
    }
}
