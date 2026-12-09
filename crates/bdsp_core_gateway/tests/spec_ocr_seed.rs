use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use arbiter::VirtualClock;
use bdsp_config_store::{
    Rect,
    configs::{ConfigStore, OcrRegion},
};
use bdsp_core_gateway::{CoreGateway, GatewayOptions};
use serde_json::{Value, json};
use video_hub::FrameHub;
use vision_ops::ocr::MockOcrEngine;

struct Fixture {
    core: CoreGateway,
    clock: Arc<VirtualClock>,
    dir: PathBuf,
}

impl Fixture {
    fn new(ocr: MockOcrEngine) -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "bdsp-spec-ocr-seed-{:016X}",
            u64::from_ne_bytes(bytes)
        ));
        fs::create_dir_all(dir.join("scripts")).unwrap();
        let clock = Arc::new(VirtualClock::default());
        let mut options = GatewayOptions::new(&dir, dir.join("scripts"));
        options.clock = Some(clock.clone());
        options.ocr = Some(Arc::new(ocr));
        let core = CoreGateway::new(options).unwrap();
        Self { core, clock, dir }
    }

    fn request(&self, command: &str, payload: Value) -> Value {
        self.core
            .request(command, payload)
            .unwrap_or_else(|error| panic!("{command}: {error:?}"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.core.shutdown_drain();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn test_all_reads_only_the_saved_notes_boxes_without_a_controller() {
    for (fields, text) in [
        (&["nature"][..], "勤奋"),
        (&["characteristic"][..], "非常喜欢吃东西"),
    ] {
        let fixture = Fixture::new(MockOcrEngine::fixed(text, 0.99));
        let pixels = vec![0; 900 * 700];
        publish_gray(&fixture, 1, 900, 700, &pixels);
        assert!(
            fixture
                .core
                .request("ocr.testAll", json!({}))
                .unwrap_err()
                .message
                .contains("至少 1 个")
        );
        for id in fields {
            fixture.request(
                "ocr.setRegion",
                json!({"id":id,"rect":{"x":100,"y":100,"w":120,"h":35}}),
            );
        }
        let result = fixture.request("ocr.testAll", json!({}));
        assert_eq!(
            result["results"],
            json!({(fields[0]): {"ok":true, "text":text}})
        );
    }
}

#[test]
fn display_tid_is_hidden_and_rejected_even_when_legacy_data_contains_it() {
    let fixture = Fixture::new(MockOcrEngine::fixed("001234", 0.99));
    let rect = Rect {
        x: 20,
        y: 30,
        w: 50,
        h: 20,
    };
    let _ = ConfigStore::new(&fixture.dir).set_ocr_region(
        "displayTid",
        Some(OcrRegion {
            width: 1920,
            height: 1080,
            rect,
        }),
    );
    assert!(
        fixture
            .request("ocr.regions", json!({}))
            .as_array()
            .unwrap()
            .iter()
            .all(|region| region["id"] != "displayTid")
    );
    publish_gray(&fixture, 1, 1920, 1080, &vec![0; 1920 * 1080]);
    for command in ["ocr.test", "ocr.setRegion", "ocr.resetRegion"] {
        assert!(
            fixture
                .core
                .request(command, json!({"id":"displayTid","rect":rect}))
                .is_err(),
            "{command}"
        );
    }
}

#[test]
fn probe_rejects_missing_config_or_unsaved_changes_before_looking_for_video() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    for payload in [
        json!({"mode":"seed","test":true}),
        json!({"mode":"seed","test":true,"seedConfigId":"config_missing.json"}),
        json!({"mode":"tid","test":true,"seedConfigId":"config_missing.json"}),
        json!({"mode":"tid","test":true,"seedConfigId":"config_starter.json"}),
        json!({"mode":"seed","test":true,"seedConfigId":"config_missing.json","unsavedChanges":true}),
        json!({"mode":"seed","useDraft":true,"configId":"config_missing.json"}),
    ] {
        let error = fixture.core.request("capture.start", payload).unwrap_err();
        assert!(
            error.to_string().contains("请先保存 Seed 配置后再试测"),
            "{error}"
        );
    }
}

#[test]
fn calibration_suggests_one_point_two_times_the_measured_interval_in_either_mode() {
    for (starter, interval_ms, override_mode) in [
        (false, 4000, true),
        (true, 1018, true),
        (false, 77, false),
        (true, 2045, false),
    ] {
        let (first_seen, first) = std::sync::mpsc::channel();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let fixture = Fixture::new(MockOcrEngine::new(move |_, _| {
            use std::sync::atomic::Ordering::Relaxed;
            let text = if calls.fetch_add(1, Relaxed) == 0 {
                first_seen.send(()).unwrap();
                if starter { "去吧" } else { "出现了" }
            } else if starter {
                "战斗"
            } else {
                "去吧"
            };
            Ok((text.into(), 0.99))
        }));
        let store = ConfigStore::new(&fixture.dir);
        let mut hunt = store.hunt().unwrap();
        hunt.target.species = if starter != override_mode { 390 } else { 25 };
        ConfigStore::new(&fixture.dir)
            .save_hunt(hunt, &Default::default())
            .unwrap();
        let pixels = [220; 640];
        publish_gray(&fixture, 1, 32, 20, &pixels);
        let core = fixture.core.clone();
        let calibration = thread::spawn(move || {
            let mut request = json!({"timeoutMs":4000});
            if override_mode {
                request["starter"] = json!(starter);
            }
            core.request("ocr.calibrateShiny", request).unwrap()
        });
        first.recv_timeout(Duration::from_secs(5)).unwrap();
        publish_gray(&fixture, 1 + interval_ms, 32, 20, &pixels);
        let result = calibration.join().unwrap();
        assert_eq!(result["intervalMs"], interval_ms);
        assert_eq!(result["mode"], if starter { "starter" } else { "normal" });
        assert!(
            (result["suggestedThresholdSec"].as_f64().unwrap() - interval_ms as f64 * 0.0012).abs()
                < 1e-10
        );
    }
}

fn publish_gray(fixture: &Fixture, at: u64, width: u32, height: u32, pixels: &[u8]) {
    use video_hub::{PixelFormat, PlaneLayout, RawFrame};
    fixture.clock.advance_to(at);
    let hub = fixture.core.frame_hub();
    hub.publish(Arc::new(RawFrame {
        source_id: "spec-ocr-seed".into(),
        video_generation: hub.generation(),
        frame_id: at,
        frame_seq: at,
        captured_at_ms: at,
        width,
        height,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: width as usize,
        }],
        bytes: Arc::from(pixels),
    }))
    .unwrap();
}

#[track_caller]
fn wait_event(
    rx: &std::sync::mpsc::Receiver<bdsp_core_gateway::GatewayEventEnvelope>,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    // SPEC-25: 完整一百万帧的噪声校正在 debug 下可能超过 5 秒。
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let event = rx
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap()
            .event;
        if predicate(&event) {
            return event;
        }
    }
}

fn mock_controller(fixture: &Fixture) -> controller_port::MockEasyConTransport {
    let mock = controller_port::MockEasyConTransport::new();
    fixture
        .core
        .controller_port()
        .connect_with("COM20", Box::new(mock.clone()))
        .unwrap();
    mock
}

#[test]
fn test_all_with_only_hp_waits_for_the_stable_stats_and_expands_the_box() {
    use controller_port::HatDir;
    let (tx, rx) = std::sync::mpsc::channel();
    let fixture = Fixture::new(MockOcrEngine::new(move |image, _| {
        tx.send(image.width()).unwrap();
        if image.width() > 8 {
            Ok(("52/61".into(), 0.99))
        } else {
            Err(vision_ops::ocr::OcrError::Unreadable)
        }
    }));
    let mock = mock_controller(&fixture);
    const IMAGE: [u8; 640] = [230; 640];
    let publish = |at| publish_gray(&fixture, at, 32, 20, &IMAGE);
    publish(1);
    fixture.request(
        "ocr.setRegion",
        json!({"id":"hp","rect":{"x":9,"y":6,"w":8,"h":5}}),
    );
    let core = fixture.core.clone();
    let test = thread::spawn(move || core.request("ocr.testAll", json!({})));
    let wait_hat = |hat| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mock
            .reports()
            .last()
            .is_some_and(|report| report.hat == hat)
        {
            assert!(!test.is_finished(), "未翻到能力页");
            assert!(Instant::now() < deadline, "控制器未发送 {hat:?}");
            thread::park_timeout(Duration::from_millis(5));
        }
    };
    wait_hat(HatDir::Right);
    // 按下后等待一个轮询周期以让计时起于同一毫秒，再跨越按住边界。
    thread::park_timeout(Duration::from_millis(25));
    publish(200);
    assert_eq!(mock.reports().last().unwrap().hat, HatDir::Right);
    publish(201);
    wait_hat(controller_port::SwitchReport::NEUTRAL.hat);
    thread::park_timeout(Duration::from_millis(25));
    publish(2200);
    assert!(
        rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "动画完成前进行了 OCR"
    );
    publish(2201);
    assert_eq!(
        test.join().unwrap().unwrap()["results"],
        json!({"hp":{"ok":true,"text":"61"}})
    );
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [8, 16]);
}

const OPEN_EYE: [u8; 4] = [0, 0, 255, 255];
const CLOSED_EYE: [u8; 4] = [0, 128, 128, 255];
const SEED_CONFIG_ID: &str = "config_spec.json";

fn saved_seed(fixture: &Fixture, kind: &str, npc: u8, one_pk: bool) {
    saved_seed_with_threshold(fixture, kind, npc, one_pk, 0.9);
}

// 通过实际模板保存命令传递匹配阈值，验证配置落盘与采集使用同一参数。
fn saved_seed_with_threshold(fixture: &Fixture, kind: &str, npc: u8, one_pk: bool, threshold: f64) {
    let rect = json!({"x":0,"y":0,"w":2,"h":2});
    publish_gray(fixture, 1, 2, 2, &OPEN_EYE);
    let draft = fixture.request(
        "config.captureTemplate",
        json!({
            "configId":SEED_CONFIG_ID,"rect":rect,"frameId":1
        }),
    );
    fixture.request("config.saveSeed", json!({
        "mode":"create", "templateDraftId":draft["draftId"],
        "config":{"id":SEED_CONFIG_ID,"kind":kind,"roi":rect,"threshold":threshold,"npc":npc,
                  "onePkNpc":one_pk,"advanced":{"timelineNpc":4,"pokemonNpc":1,"timeDelay":0.7,"advanceDelay":14,"advanceDelay2":25}}
    }));
}

fn publish_eye(fixture: &Fixture, at: u64, closed: bool) {
    publish_gray(
        fixture,
        at,
        2,
        2,
        if closed { &CLOSED_EYE } else { &OPEN_EYE },
    );
    // 推进一次虚拟轮询，覆盖读到上一帧与新帧发布交错的情况。
    fixture.clock.advance_to(at + 12);
}

#[test]
fn seed_eye_threshold_accepts_the_same_range_in_every_start_path() {
    // SPEC-15: 0.35 是固定反例。即使识别区间为空，也应能开始采集。
    for (kind, mode, task) in [("tid", "tid", "tid"), ("normal", "seed", "hunt")] {
        for threshold in [0.35, 0.0, 0.01, 0.40, 1.0] {
            for test in [true, false] {
                let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
                saved_seed_with_threshold(&fixture, kind, 0, false, threshold);
                let rx = fixture.core.subscribe_events();
                fixture.request(
                    "capture.start",
                    json!({"seedConfigId":SEED_CONFIG_ID,"mode":mode,"test":test}),
                );
                let event = wait_event(&rx, |e| e["type"] == "capture.progress");
                assert_eq!(event["done"], 0);
                assert_eq!(event["mode"], mode);
                fixture.request("capture.stop", json!({}));
                wait_event(&rx, |e| e["type"] == "capture.result");

                let mut config = fixture.request(&format!("{task}.getConfig"), json!({}));
                config["seedConfigId"] = json!(SEED_CONFIG_ID);
                config["start"] = json!("capture");
                config["starterAuto"] = json!(false);
                let preflight =
                    fixture.request(&format!("{task}.preflight"), json!({"config":config}));
                let seed = preflight["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["id"] == "seedConfig")
                    .unwrap();
                assert_eq!(seed["status"], "ok", "{kind} {threshold}: {preflight}");
            }
        }
    }
}

#[test]
fn seed_eye_threshold_save_still_rejects_values_outside_the_closed_interval() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let configs = fixture.request("config.listSeed", json!({}));
    let mut seed = configs
        .as_array()
        .unwrap()
        .iter()
        .find(|config| config["id"] == SEED_CONFIG_ID)
        .unwrap()
        .clone();
    // JSON 不能承载非有限数，序列化为 null 时也不能改写已保存的阈值。
    for invalid in [
        json!(-0.01),
        json!(1.01),
        json!(f64::NAN),
        json!(f64::INFINITY),
    ] {
        seed["threshold"] = invalid;
        assert!(
            fixture
                .core
                .request("config.saveSeed", json!({"mode":"update","config":seed}))
                .is_err()
        );
    }
    let configs = fixture.request("config.listSeed", json!({}));
    let seed = configs
        .as_array()
        .unwrap()
        .iter()
        .find(|config| config["id"] == SEED_CONFIG_ID)
        .unwrap();
    assert_eq!(seed["threshold"], 0.9);
}

#[test]
fn keepalive_lease_and_write_errors_are_visible_in_manual_and_probe() {
    for (test, busy) in [(false, false), (true, true), (true, false), (false, true)] {
        let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
        saved_seed(&fixture, "normal", 0, false);
        let rx = fixture.core.subscribe_events();
        let mock = mock_controller(&fixture);
        let lease = busy.then(|| fixture.core.controller_port().acquire().unwrap());
        fixture.request(
            "capture.start",
            json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test}),
        );
        if !busy {
            // 第 9 眨后设定下一次写入出错，避免把握手或占锁的初始归中当作保活失败。
            thread::park_timeout(Duration::from_millis(80));
            for done in 1..=10 {
                let at = 2034 * done;
                publish_eye(&fixture, at, true);
                wait_event(&rx, |e| {
                    e["type"] == "capture.progress" && e["done"] == done
                });
                if done == 9 {
                    mock.fail_next_write(std::io::Error::other("保活夹具写入失败"));
                }
                if done < 10 {
                    publish_eye(&fixture, at + 800, false);
                    thread::park_timeout(Duration::from_millis(35));
                }
            }
        }
        let event = wait_event(&rx, |e| e["type"] == "capture.warning");
        assert_eq!(event["test"], test);
        assert_eq!(event["blink"], if busy { Value::Null } else { json!(10) });
        let logs = fixture.request("logs.query", json!({"limit":100}));
        assert!(
            logs.as_array()
                .unwrap()
                .iter()
                .any(|row| row["context"]["stage"] == "keepAlive"
                    && row["context"]["blink"] == event["blink"]),
            "{logs}"
        );
        fixture.request("capture.stop", json!({}));
        wait_event(&rx, |e| e["type"] == "capture.result");
        assert!(fixture.request("capture.state", json!({}))["lastSuccessfulSeed"].is_null());
        drop(lease);
    }
}

fn drive_blinks(
    fixture: &Fixture,
    rx: &std::sync::mpsc::Receiver<bdsp_core_gateway::GatewayEventEnvelope>,
    seed: bdsp_rng::SeedPair64,
    start: u64,
    count: u64,
) -> (u64, u64) {
    use bdsp_rng::Xorshift128;
    let mut due = Xorshift128::new(seed).advanced(start);
    let mut done = 0;
    let origin = arbiter::Clock::now_ms(fixture.clock.as_ref());
    // 入口抓取当前时钟之后才开始投递回放；每次闭眼由网关进度确认。
    thread::park_timeout(Duration::from_millis(70));
    for i in 0..1000 {
        let mark = due.next_u32() & 15;
        if mark > 1 {
            continue;
        }
        let at = origin + 2507 + i * 1017;
        publish_eye(fixture, at, true);
        done += 1;
        wait_event(rx, |e| e["type"] == "capture.progress" && e["done"] == done);
        if mark == 1 {
            // 双眨的第二次闭眼需要不同像素，重复采集的上一帧会被去重。
            publish_gray(fixture, at + 356, 2, 2, &[0, 129, 128, 255]);
            fixture.clock.advance_to(at + 368);
            thread::park_timeout(Duration::from_millis(35));
        }
        publish_eye(fixture, at + 820, false);
        if done == count {
            return (at, start + i + 1);
        }
        thread::park_timeout(Duration::from_millis(35));
    }
    panic!("回放未达到 {count} 眨");
}

#[test]
fn probe_and_manual_seed_capture_share_recent_success_and_use_saved_parameters() {
    use bdsp_rng::SeedPair64;
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    fixture.request(
        "config.previewRoi",
        json!({"configId":SEED_CONFIG_ID,"roi":{"x":100,"y":200,"w":2,"h":2},"threshold":0.1}),
    );
    let rx = fixture.core.subscribe_events();
    for (test, source, pair) in [
        (
            true,
            "probe",
            SeedPair64(0x1234_5678_9ABC_DEF0, 0x1234_FEDC_BA98_7654),
        ),
        (
            false,
            "manual",
            SeedPair64(0x5184_5678_9ABC_DEF0, 0x9234_FEDC_BA98_7654),
        ),
    ] {
        fixture.request("capture.start", json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test,"npc":61,"threshold":1.0}));
        let (at, _) = drive_blinks(&fixture, &rx, pair, 0, 40);
        let recent = wait_event(&rx, |e| e["type"] == "capture.lastSuccessfulSeed");
        let result = wait_event(&rx, |e| e["type"] == "capture.result");
        assert_eq!(result["ok"], true, "{result}");
        let state = fixture.request("capture.state", json!({}));
        let expected = json!({"seed0":result["seed0"],"seed1":result["seed1"],"source":source});
        assert_eq!(recent["lastSuccessfulSeed"], expected);
        assert_eq!(state["lastSuccessfulSeed"], expected);
        if test {
            assert!(state["accepted"].is_null());
        } else {
            wait_event(&rx, |e| e["type"] == "capture.live");
            // 同一 Adv 的走表事件会被去重，1.017 s 只检查未提前走表。
            fixture.clock.advance_to(at + 1017);
            let until = Instant::now() + Duration::from_millis(450);
            while let Ok(envelope) =
                rx.recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                if envelope.event["type"] == "capture.live" {
                    assert_eq!(envelope.event["adv"], 0);
                }
            }
            for (offset, adv) in [(1018, 1), (2036, 2)] {
                fixture.clock.advance_to(at + offset);
                let live = wait_event(&rx, |e| e["type"] == "capture.live");
                assert_eq!(live["active"], true);
                assert_eq!(live["adv"], adv);
            }
        }
    }
}

#[test]
fn twenty_blink_correction_searches_through_one_million_and_starts_timeline() {
    use bdsp_rng::{
        SeedPair64, Xorshift128,
        blink::{AdvAnchor, AdvanceMode, project_adv},
    };
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let rx = fixture.core.subscribe_events();
    let seed = SeedPair64(0x1234_5678_9ABC_DEF0, 0x1234_FEDC_BA98_7654);
    fixture.request("capture.correct", json!({"configId":SEED_CONFIG_ID,"seed0":format!("{:016X}",seed.0),"seed1":format!("{:016X}",seed.1),"npcMode":"onePkNpc","maxAdv":1}));
    let (at, located) = drive_blinks(&fixture, &rx, seed, 999_450, 20);
    let result = wait_event(&rx, |e| e["type"] == "capture.result");
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["adv"], located);
    assert!(located <= 1_000_000);
    let anchor = AdvAnchor {
        state: Xorshift128::new(seed).advanced(located).state(),
        advances: located,
        measured_at_sec: at as f64 / 1000.0,
        mode: AdvanceMode::Timeline {
            npc: 0,
            pokemon_npc: 1,
        },
    };
    for offset in [1017, 8300, 14_000] {
        fixture.clock.advance_to(at + offset);
        let expected = project_adv(&anchor, (at + offset) as f64 / 1000.0).unwrap();
        assert!(expected > located);
        wait_event(&rx, |e| e["type"] == "capture.live" && e["adv"] == expected);
    }
    assert!(fixture.request("capture.state", json!({}))["lastSuccessfulSeed"].is_null());
}

#[test]
fn transition_probe_uses_the_saved_correction_mode_and_advanced_settings() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "transition", 3, true);
    let rx = fixture.core.subscribe_events();
    let payload = json!({"seedConfigId":SEED_CONFIG_ID, "test":true, "seed0":"1234", "seed1":"FEDC",
        "npcMode":"normal", "npc":0, "advanced":{"timeDelay":2.0}, "maxAdv":1});
    for key in ["useDraft", "unsavedChanges"] {
        let mut unsaved = payload.clone();
        unsaved[key] = json!(true);
        let denied = fixture
            .core
            .request("capture.correct", unsaved)
            .unwrap_err();
        assert_eq!(denied.code.as_deref(), Some("SEED_CONFIG_SAVE_REQUIRED"));
    }
    fixture.request("capture.correct", payload);
    let progress = wait_event(&rx, |e| e["type"] == "capture.progress");
    assert_eq!(progress["total"], 20);
    fixture.request("capture.stop", json!({}));
    wait_event(&rx, |e| e["type"] == "capture.result");
    let logs = fixture.request("logs.query", json!({"limit":100}));
    let logs = logs.as_array().unwrap();
    assert!(logs.iter().any(|row| {
        let context = &row["context"];
        context["npc"] == 3 && context["maxAdv"] == 1_000_000 && context["npcMode"] == "onePkNpc"
            && context["advanced"] == json!({"timeDelay":0.7,"timelineNpc":4,"pokemonNpc":1,"advanceDelay":14,"advanceDelay2":25})
    }), "{logs:?}");
}
