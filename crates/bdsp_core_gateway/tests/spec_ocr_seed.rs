use std::{
    fs,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use arbiter::{Clock, VirtualClock};
use bdsp_config_store::{
    Rect,
    configs::{ConfigStore, HuntConfig, OcrRegion},
};
use bdsp_core_gateway::{CoreGateway, GatewayOptions};
use controller_port::{MockEasyConTransport, SwitchButton, SwitchReport};
use serde_json::{Value, json};
use video_hub::{FrameHub, PinnedFrames};
use vision_ops::ocr::MockOcrEngine;

struct Fixture {
    core: CoreGateway,
    clock: Arc<VirtualClock>,
    dir: PathBuf,
}

impl Fixture {
    fn new(ocr: MockOcrEngine) -> Self {
        Self::with_keepalive(ocr, None)
    }

    // SPEC-18: 自动测种的保活由手柄写入完成后建立的业务等待驱动。空闲等帧时不推进计时。
    fn with_keepalive(ocr: MockOcrEngine, controller: Option<&MockEasyConTransport>) -> Self {
        Self::configured(ocr, controller, |_, _| {})
    }

    fn configured(
        ocr: MockOcrEngine,
        controller: Option<&MockEasyConTransport>,
        configure: impl FnOnce(&mut GatewayOptions, &Arc<VirtualClock>),
    ) -> Self {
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
        if let Some(pad) = controller.cloned() {
            let clock = clock.clone();
            options.automation_sleeper = Some(Arc::new(move |duration, cancel| {
                if pad
                    .reports()
                    .last()
                    .is_some_and(|r| r.buttons == [SwitchButton::L])
                {
                    assert!(clock.advance_by(duration));
                } else {
                    cancel.wait_cancelled_until(Instant::now() + duration);
                }
            }));
        }
        configure(&mut options, &clock);
        let core = CoreGateway::new(options).unwrap();
        if let Some(pad) = controller {
            core.controller_port()
                .connect_with("COM20", Box::new(pad.clone()))
                .unwrap();
        }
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

#[test]
fn calibration_starts_the_100ms_sampling_window_after_warmup_and_cancels_warmup() {
    let (first_seen_tx, first_seen_rx) = mpsc::channel();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let engine = MockOcrEngine::new(move |_, _| {
        let call = seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if call == 0 {
            first_seen_tx.send(()).unwrap();
        }
        Ok((if call == 0 { "出现了" } else { "去吧" }.into(), 0.99))
    })
    .with_warmup(move |cancelled| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(150) {
            if cancelled() {
                return Err(vision_ops::ocr::OcrError::Cancelled);
            }
            thread::yield_now();
        }
        Ok(())
    });
    let fixture = Fixture::new(engine);
    publish_gray(&fixture, 1, 32, 20, &[220; 640]);
    let core = fixture.core.clone();
    let calibration = thread::spawn(move || {
        core.request(
            "ocr.calibrateShiny",
            json!({"timeoutMs":100,"starter":false}),
        )
    });
    first_seen_rx.recv().unwrap();
    publish_gray(&fixture, 2, 32, 20, &[220; 640]);
    let result = calibration.join().unwrap().unwrap();
    assert_eq!(result["intervalMs"], 1);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (cancel_seen_tx, cancel_seen_rx) = mpsc::channel();
    let engine = MockOcrEngine::fixed("出现了", 0.99).with_warmup(move |cancelled| {
        entered_tx.send(()).unwrap();
        while !cancelled() {
            thread::yield_now();
        }
        cancel_seen_tx.send(()).unwrap();
        Err(vision_ops::ocr::OcrError::Cancelled)
    });
    let fixture = Fixture::new(engine);
    publish_gray(&fixture, 1, 32, 20, &[220; 640]);
    let core = fixture.core.clone();
    let calibration = thread::spawn(move || {
        core.request(
            "ocr.calibrateShiny",
            json!({"timeoutMs":100,"starter":false}),
        )
    });
    entered_rx.recv().unwrap();
    fixture.request("ocr.cancel", json!({}));
    cancel_seen_rx.recv().unwrap();
    let error = calibration.join().unwrap().unwrap_err();
    assert_eq!(error.code.as_deref(), Some("OCR_CANCELLED"));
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
        bytes: Arc::new(pixels.to_vec()),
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

// SPEC-03/15：收起编辑卡后不再显示旧识别框。切回原模式仍能预览并保存先前截取的模板，显式取消才作废。
#[test]
fn hiding_seed_preview_keeps_the_template_until_save_or_explicit_cancel() {
    for finish in ["save", "cancel", "legacyCancel"] {
        let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
        saved_seed(&fixture, "normal", 0, false);
        let rx = fixture.core.subscribe_events();
        let rect = json!({"x":0,"y":0,"w":2,"h":2});
        let draft = fixture.request(
            "config.captureTemplate",
            json!({"configId":SEED_CONFIG_ID,"rect":rect,"frameId":1}),
        );
        let id = draft["draftId"].as_str().unwrap();
        let preview =
            json!({"configId":SEED_CONFIG_ID,"roi":rect,"threshold":0.56,"templateDraftId":id});
        let show = || {
            fixture.request("config.previewRoi", preview.clone());
            let event = wait_event(&rx, |e| {
                e["type"] == "overlay" && e["overlay"]["matchPreview"] == true
            });
            assert_eq!(event["overlay"]["threshold"], 0.56);
            assert!(event["overlay"]["matchScore"].is_number());
        };
        show();
        fixture.request("config.previewRoi", json!({"clear":true,"keepDrafts":true}));
        let hidden = wait_event(&rx, |e| e["type"] == "overlay");
        assert_eq!(hidden["overlay"], json!({}));
        assert!(fixture.core.template_drafts().png(id).is_some());
        show();
        if finish == "save" {
            let saved = fixture.request("config.saveSeed", json!({
                "mode":"update", "templateDraftId":id,
                "config":{"id":SEED_CONFIG_ID,"kind":"normal","roi":rect,"threshold":0.56,"npc":0}
            }));
            assert_eq!(saved["threshold"], 0.56);
        } else {
            let mut clear = json!({"clear":true});
            if finish == "cancel" {
                clear["keepDrafts"] = json!(false);
            }
            fixture.request("config.previewRoi", clear);
        }
        assert!(fixture.core.template_drafts().png(id).is_none());
    }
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

// SPEC-15: 闭眼状态切换必定穿透覆盖层限频。等真实匹配结果再覆盖 latest，避免用墙钟猜测采集进度。
#[track_caller]
fn wait_eye(rx: &std::sync::mpsc::Receiver<bdsp_core_gateway::GatewayEventEnvelope>, closed: bool) {
    wait_event(rx, |e| {
        e["type"] == "overlay"
            && e["overlay"]["matchPreview"] == false
            && e["overlay"]["blinking"] == closed
    });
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
fn hunt_profile_rejects_exclusive_targets_before_any_input() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let mock = mock_controller(&fixture);
    let reports_before = mock.reports();
    fixture.request("scripts.save", json!({"path":"profile.txt","text":"A 20"}));
    // SPEC-05/32：等待覆盖搜索上限，隔离版本限制。仅版本不匹配时也须在脚本首键前拒绝。
    for species in [483, 243, 244, 245, 250, 484, 144, 145, 146, 249, 493] {
        for version in [None, Some("SP"), Some("BD")] {
            let mut payload = json!({"config":{
                "wakeBeforeCapture":false,"seedConfigId":SEED_CONFIG_ID,"start":"script","shinyThresholdSec":0,
                "range":100000,"maxWait":100000,
                "target":{"species":species,"groups":[{}]},"scripts":{"seed":"profile.txt","shiny":"profile.txt"}
            }});
            if let Some(version) = version {
                payload["config"]["profile"] = json!({"version":version,"tid":0,"sid":65535});
            }
            let check = fixture.request("hunt.preflight", payload.clone());
            let items = check["items"].as_array().unwrap();
            let target = items.iter().find(|item| item["id"] == "target").unwrap();
            // SPEC-32：未提供档案时使用 BD，493 在两版均可选。
            let allowed = match version {
                Some("SP") => !matches!(species, 483 | 243 | 244 | 245 | 250),
                Some("BD") => !matches!(species, 484 | 144 | 145 | 146 | 249),
                None => !matches!(species, 484 | 144 | 145 | 146 | 249),
                Some(_) => false,
            };
            let expected = if allowed { "ok" } else { "missing" };
            assert_eq!(target["status"], expected, "{payload}: {check}");
            let required = items.iter().filter(|item| item["required"] == true);
            for item in required.filter(|item| item["id"] != "target") {
                assert_eq!(item["status"], "ok", "{check}");
            }
            if !allowed {
                let error = fixture.core.request("hunt.start", payload).unwrap_err();
                assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
                assert!(error.message.contains("版本"), "{error}");
                assert_eq!(mock.reports(), reports_before);
            }
        }
    }

    let payload = json!({"config":{
        "wakeBeforeCapture":false,"seedConfigId":SEED_CONFIG_ID,"start":"script","shinyThresholdSec":0,
        "range":100000,"maxWait":100000,
        "target":{"species":493,"groups":[{}]},"scripts":{"seed":"profile.txt","shiny":"profile.txt"},
        "profile":{"version":"BDSP","tid":0,"sid":65535}
    }});
    let error = fixture.core.request("hunt.preflight", payload).unwrap_err();
    assert_eq!(error.code.as_deref(), Some("CONFIG_INVALID"));
    assert!(error.message.contains("BD 或 SP"), "{error}");
    assert_eq!(mock.reports(), reports_before);
}

#[test]
fn hunt_search_uses_the_trainer_profile_frozen_at_admission() {
    use bdsp_rng::SeedPair64;
    let run = |tid: u16, sid: u16| {
        let mock = MockEasyConTransport::new();
        let fixture = Fixture::with_keepalive(MockOcrEngine::fixed("", 0.99), Some(&mock));
        saved_seed(&fixture, "normal", 0, false);
        let rx = fixture.core.subscribe_events();
        fixture.request(
            "scripts.save",
            json!({"path":"profile.txt","text":"WAIT 60000"}),
        );
        // SPEC-32/9C：启动会落盘，之后的全量保存须契约完整，未关心的字段取默认值。
        let mut config = serde_json::to_value(HuntConfig::default()).unwrap();
        for (key, value) in json!({
            "wakeBeforeCapture":false,"seedConfigId":SEED_CONFIG_ID,"start":"capture","shinyThresholdSec":0,"range":64,
            "target":{"species":483,"groups":[{}]},"scripts":{"shiny":"profile.txt"},
            "profile":{"version":"BD","tid":tid,"sid":sid}
        })
        .as_object()
        .unwrap()
        {
            config[key] = value.clone();
        }
        let mut payload = json!({ "config": config });
        let started = fixture.request("hunt.start", payload.clone());
        // SPEC-32: 在首轮搜索前保存不兼容的档案，运行必须继续使用准入时冻结的版本和 ID。
        payload["config"]["profile"] = json!({"version":"SP","tid":0,"sid":0});
        let saved = fixture.request("hunt.saveConfig", payload);
        assert_eq!(saved["profile"]["version"], "SP");
        drive_blinks(
            &fixture,
            &rx,
            SeedPair64(0x1234_5678_9ABC_DEF0, 0x1234_FEDC_BA98_7654),
            0,
            40,
            Some(&mock),
        );
        let event = wait_event(&rx, |e| {
            e["type"] == "search.snapshot"
                && e["snapshot"]["runId"] == started["runId"]
                && e["snapshot"]["round"] == 1
        });
        let snapshot = &event["snapshot"];
        let page = fixture.request("records.candidates", json!({
            "runId":started["runId"],"round":snapshot["round"],"snapshotId":snapshot["snapshotId"],
            "offset":0,"limit":65
        }));
        fixture.request("task.stop", json!({"runId":started["runId"]}));
        (snapshot["seed0"].clone(), snapshot["seed1"].clone(), page)
    };
    let (seed0, seed1, first) = run(12345, 54321);
    let first = first["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["shiny"] == "none")
        .unwrap();
    let pid = u32::from_str_radix(first["pid"].as_str().unwrap(), 16).unwrap();
    // 将玩家 XOR 设为这行原展示 PID 的两半异或，迫使示例有可观测的 PID 差异。
    let (next_seed0, next_seed1, second) = run((pid >> 16) as u16, pid as u16);
    assert_eq!((seed0, seed1), (next_seed0, next_seed1));
    let second = second["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["adv"] == first["adv"])
        .unwrap();
    assert_eq!(second["pid"], format!("{:08X}", pid ^ 0x1000_0000));
    for property in [
        "species", "ec", "ivs", "nature", "ability", "gender", "shiny",
    ] {
        assert_eq!(first[property], second[property], "{property}");
    }
}

#[test]
fn automatic_preflight_reports_both_template_edges_in_the_missing_item() {
    // SPEC-15：与两个启动页共用 16 对 15 的反例，缺少其它脚本时也要保留准确的像素差和编辑入口。
    for (task, kind) in [("hunt", "normal"), ("tid", "tid")] {
        let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
        let mock = mock_controller(&fixture);
        let before = mock.reports();
        let rect = json!({"x":0,"y":0,"w":16,"h":16});
        let pixels = std::array::from_fn::<_, 256, _>(|i| ((i + i / 16) % 2 * 255) as u8);
        publish_gray(&fixture, 1, 16, 16, &pixels);
        let draft = fixture.request(
            "config.captureTemplate",
            json!({
                "configId":SEED_CONFIG_ID,"rect":rect,"frameId":1
            }),
        );
        let mut seed = fixture.request(
            "config.saveSeed",
            json!({
                "mode":"create","templateDraftId":draft["draftId"],
                "config":{"id":SEED_CONFIG_ID,"kind":kind,"roi":rect,"threshold":0.9,"npc":0}
            }),
        );
        let mut cfg = fixture.request(&format!("{task}.getConfig"), json!({}));
        cfg["seedConfigId"] = json!(SEED_CONFIG_ID);
        cfg["start"] = json!("capture");
        for (dimension, axis) in [("w", "宽度"), ("h", "高度")] {
            seed["roi"] = rect.clone();
            seed["roi"][dimension] = json!(15);
            fixture.request("config.saveSeed", json!({"mode":"update","config":seed}));
            let reply = fixture.request(&format!("{task}.preflight"), json!({"config":cfg}));
            let item = reply["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "seedConfig")
                .unwrap();
            assert_eq!(item["status"], "missing", "{reply}");
            assert!(
                item["why"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("眼睛模板{axis} 16 像素大于识别区域{axis} 15 像素")),
                "{item}"
            );
            assert_eq!(item["fix"]["kind"], "editSeedConfig");
            assert_eq!(mock.reports(), before);
        }
    }
}

#[test]
fn manual_capture_and_probe_validate_both_template_edges_before_any_input() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    let mock = mock_controller(&fixture);
    let reports_before = mock.reports();
    let events = fixture.core.subscribe_events();
    let input = |test| json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test});
    let roi = |x, y, w, h| json!({"x":x,"y":y,"w":w,"h":h});
    let pixels = std::array::from_fn::<_, { 64 * 64 }, _>(|i| ((i + i / 64) % 2 * 255) as u8);
    publish_gray(&fixture, 1, 64, 64, &pixels);
    let draft = fixture.request(
        "config.captureTemplate",
        json!({
            "configId":SEED_CONFIG_ID,"rect":roi(0, 0, 16, 16),"frameId":1
        }),
    );
    let mut config = fixture.request("config.saveSeed", json!({
        "mode":"create","templateDraftId":draft["draftId"],
        "config":{"id":SEED_CONFIG_ID,"kind":"normal","roi":roi(0, 0, 16, 16),"threshold":0.9,"npc":0}
    }));
    // SPEC-15: 两条入口读取同一份保存值，同尺寸刚好贴边可以采集，非法尺寸在任何输入前拒绝。
    for (rect, reason) in [
        (
            roi(0, 0, 8, 8),
            Some("眼睛模板宽度 16 像素大于识别区域宽度 8 像素"),
        ),
        (
            roi(0, 0, 15, 16),
            Some("眼睛模板宽度 16 像素大于识别区域宽度 15 像素"),
        ),
        (
            roi(0, 0, 16, 15),
            Some("眼睛模板高度 16 像素大于识别区域高度 15 像素"),
        ),
        (roi(49, 48, 16, 16), Some("识别区域须完整放入当前视频画面")),
        (roi(48, 49, 16, 16), Some("识别区域须完整放入当前视频画面")),
        (roi(48, 48, 16, 16), None),
    ] {
        config["roi"] = rect;
        fixture.request("config.saveSeed", json!({"mode":"update","config":config}));
        for test in [false, true] {
            let result = fixture.core.request("capture.start", input(test));
            if let Some(reason) = reason {
                let error = result.unwrap_err();
                assert!(error.message.contains(reason), "{error}");
                assert_eq!(mock.reports(), reports_before);
                assert!(fixture.request("capture.state", json!({}))["attempt"].is_null());
            } else {
                result.unwrap();
                let started = wait_event(&events, |event| event["type"] == "capture.progress");
                assert_eq!(started["done"], 0);
                fixture.request("capture.stop", json!({}));
                wait_event(&events, |event| event["type"] == "capture.result");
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
            wait_eye(&rx, false);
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
                    wait_eye(&rx, false);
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

#[test]
fn spec06_manual_capture_rejects_a_queued_tenth_blink_on_window_close() {
    use std::sync::{Mutex, mpsc};
    use video_hub::{CaptureSource, RawFrame, VideoError};

    struct BlockedClock {
        clock: Arc<VirtualClock>,
        entered: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }
    impl Clock for BlockedClock {
        fn now_ms(&self) -> u64 {
            let now = self.clock.now_ms();
            if now == 19_000 && thread::current().name() == Some("manual-capture") {
                self.entered.send(()).unwrap();
                self.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
            now
        }
    }

    struct ClosedWindow(mpsc::Sender<()>);
    impl CaptureSource for ClosedWindow {
        fn next_frame(&mut self, _: u64) -> Result<Arc<RawFrame>, VideoError> {
            Err(VideoError::WindowClosed)
        }
        fn stop(&mut self, _: u64) -> Result<(), VideoError> {
            self.0.send(()).unwrap();
            Ok(())
        }
    }

    for (test, holding) in [(false, true), (true, true), (false, false), (true, false)] {
        let (entered, blocked) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let fixture = Fixture::configured(MockOcrEngine::fixed("", 0.99), None, |opts, clock| {
            if holding {
                return;
            }
            opts.clock = Some(Arc::new(BlockedClock {
                clock: clock.clone(),
                entered,
                resume: Mutex::new(resume),
            }));
        });
        saved_seed(&fixture, "normal", 0, false);
        let rx = fixture.core.subscribe_events();
        let mock = mock_controller(&fixture);
        fixture.request(
            "capture.start",
            json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test}),
        );
        wait_eye(&rx, false);
        for done in 1..=9 {
            publish_eye(&fixture, 2000 * done, true);
            wait_event(&rx, |e| {
                e["type"] == "capture.progress" && e["done"] == done
            });
            publish_eye(&fixture, 2000 * done + 800, false);
            wait_eye(&rx, false);
        }
        // SPEC-06/18：分别在第十眨入环后、L 已写出但虚拟租期尚未结束时关闭窗口。
        let before = mock.reports().len();
        if !holding {
            assert!(fixture.clock.advance_to(19_000));
            blocked.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        publish_eye(&fixture, 20_000, true);
        if holding {
            assert!(mock.wait_for_reports(before + 1, Instant::now() + Duration::from_secs(5)));
            assert_eq!(mock.reports()[before].buttons, [SwitchButton::L]);
        }
        let (stopped, failed) = mpsc::channel();
        let generation = fixture.core.frame_hub().generation();
        let video = fixture.core.video_capture();
        let started = video.lock().unwrap().start(ClosedWindow(stopped), 3000);
        assert_eq!(started, Ok(generation));
        failed.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            fixture.core.frame_hub().hard_fault(generation),
            Some(VideoError::WindowClosed)
        );
        if holding {
            assert!(
                mock.wait_for_reports(before + 2, Instant::now() + Duration::from_secs(5)),
                "虚拟时间暂停时硬故障未打断 L 租期"
            );
            assert_eq!(mock.reports()[before + 1], SwitchReport::NEUTRAL);
        } else {
            release.send(()).unwrap();
        }
        let result = wait_event(&rx, |e| e["type"] == "capture.result");
        assert_eq!(result["ok"], false);
        assert_eq!(result["message"], "VIDEO_WINDOW_CLOSED");
        assert_eq!(
            mock.reports()
                .iter()
                .filter(|r| r.buttons.contains(&SwitchButton::L))
                .count(),
            usize::from(holding)
        );
        video.lock().unwrap().stop(3000).unwrap();
    }
}

fn drive_blinks(
    fixture: &Fixture,
    rx: &std::sync::mpsc::Receiver<bdsp_core_gateway::GatewayEventEnvelope>,
    seed: bdsp_rng::SeedPair64,
    start: u64,
    count: u64,
    controller: Option<&MockEasyConTransport>,
) -> (u64, u64) {
    use bdsp_rng::Xorshift128;
    let mut due = Xorshift128::new(seed).advanced(start);
    let mut done = 0;
    let origin = fixture.clock.now_ms();
    // SPEC-15: 当前画面已实际参与 NCC 匹配，首眨才不会落进启动暖机窗口。
    wait_event(rx, |e| {
        e["type"] == "capture.progress" && e["done"] == 0 && e["total"] == count
    });
    wait_eye(rx, false);
    for i in 0..1000 {
        let mark = due.next_u32() & 15;
        if mark > 1 {
            continue;
        }
        let at = origin + 2507 + i * 1017;
        done += 1;
        // SPEC-18: 在第 10、20、30 眨故意挂住串口写回执，模拟计眨进度先于保活动作完成。
        let hold = controller
            .filter(|_| done % 10 == 0 && done < count)
            .map(|pad| (pad, pad.reports().len(), pad.block_next_write_completion()));
        publish_eye(fixture, at, true);
        wait_event(rx, |e| e["type"] == "capture.progress" && e["done"] == done);
        if let Some((pad, before, gate)) = hold {
            let deadline = Instant::now() + Duration::from_secs(5);
            assert!(gate.wait_until_entered(deadline));
            assert_eq!(pad.reports()[before].buttons, [SwitchButton::L]);
            let pressed = fixture.clock.now_ms();
            gate.release();
            assert!(pad.wait_for_reports(before + 2, deadline));
            assert_eq!(pad.reports()[before + 1], SwitchReport::NEUTRAL);
            assert_eq!(fixture.clock.now_ms() - pressed, 100);
        }
        if mark == 1 {
            // SPEC-15: 双眨中间的短暂睁眼不结束 700ms 观察窗，状态翻转让第二次闭眼也有确定回执。
            publish_eye(fixture, at + 200, false);
            wait_eye(rx, false);
            publish_gray(fixture, at + 356, 2, 2, &[0, 129, 128, 255]);
            fixture.clock.advance_to(at + 368);
            wait_eye(rx, true);
        }
        publish_eye(fixture, at + 820, false);
        wait_eye(rx, false);
        if done == count {
            return (at, start + i + 1);
        }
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
        // 上次播放的轮询时钟已越过末帧时间。每次启动前提供一张符合新起点的独立帧。
        publish_gray(&fixture, fixture.clock.now_ms() + 1, 2, 2, &OPEN_EYE);
        fixture.request("capture.start", json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test,"npc":61,"threshold":1.0}));
        let (at, _) = drive_blinks(&fixture, &rx, pair, 0, 40, None);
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
    let (at, located) = drive_blinks(&fixture, &rx, seed, 999_450, 20, None);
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

#[test]
fn consecutive_manual_capture_stops_match_live_events_and_reconnect() {
    // SPEC-15：在同一网关先停于 1/40，再连续两次停于 0/40。每次都应收到零进度和停止，
    // 重连状态须与 capture.state 相同。用清空识别框确认已收尾，避免拿待验结果自身作同步点。
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let rx = fixture.core.subscribe_events();
    let overlays = fixture.core.subscribe_events();
    for done in [1, 0, 0] {
        let at = fixture.clock.now_ms() + 1;
        publish_gray(&fixture, at, 2, 2, &OPEN_EYE);
        fixture.request(
            "capture.start",
            json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed"}),
        );
        wait_eye(&overlays, false);
        if done == 1 {
            publish_eye(&fixture, at + 2507, true);
            wait_event(&overlays, |e| {
                e["type"] == "capture.progress" && e["done"] == 1
            });
        }
        fixture.request("capture.stop", json!({}));
        wait_event(&overlays, |e| {
            e["type"] == "overlay" && e["overlay"] == json!({})
        });
        let state = fixture.request("capture.state", json!({}));
        assert_eq!(state["attempt"]["status"], "stopped");
        assert_eq!(state["attempt"]["done"], done);
        let events: Vec<_> = rx
            .try_iter()
            .filter(|e| e.slice == Some(bdsp_core_gateway::GatewaySlice::Capture))
            .collect();
        assert_eq!(events.len(), done + 2, "{events:?}");
        assert_eq!(events[0].event["done"], 0);
        let stopped = events.last().unwrap();
        assert_eq!(stopped.event["type"], "capture.result");
        assert_eq!(stopped.event["message"], state["attempt"]["message"]);
        let snapshot = fixture.core.snapshot_bundle();
        assert_eq!(Some(snapshot.watermarks.capture), stopped.slice_seq);
        assert!(snapshot.events.contains(&stopped.event));
        assert!(
            !snapshot
                .events
                .iter()
                .any(|e| e["type"] == "capture.progress")
        );
    }
}

#[test]
fn manual_and_probe_capture_emit_live_eye_overlay_and_clear_on_stop() {
    // SPEC-15: 手动测种与配置试测均须实时推送眼睛框与 Project_Xs 双态置信度，并在结束时清空。
    for test in [false, true] {
        let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
        saved_seed(&fixture, "normal", 0, false);
        let rx = fixture.core.subscribe_events();
        fixture.request(
            "capture.start",
            json!({"seedConfigId":SEED_CONFIG_ID,"mode":"seed","test":test}),
        );
        wait_event(&rx, |e| e["type"] == "capture.progress");
        let open = wait_event(&rx, |e| {
            e["type"] == "overlay" && e["overlay"]["blinking"] == false
        });
        assert_eq!(open["overlay"]["matchConfigId"], SEED_CONFIG_ID);
        assert_eq!(
            open["overlay"]["matchRoi"],
            json!({"x":0,"y":0,"w":2,"h":2})
        );
        assert_eq!(open["overlay"]["matchAt"], json!({"x":0,"y":0,"w":2,"h":2}));
        assert_eq!(open["overlay"]["threshold"], 0.9);
        assert_eq!(open["overlay"]["matchPreview"], false);
        assert!(open["overlay"]["matchScore"].as_f64().unwrap() >= 0.99);

        // SPEC-15/18：上一张编辑卡的停止 IPC 可能晚于手动采集的启动，反向亦然。
        // 旧入口的停止不能阻挡这次闭眼，只有本次入口的停止能结束采集。
        fixture.request("capture.stop", json!({"test": !test}));
        // 发布闭眼帧后，闭眼切换必须立即穿透 33 ms 限频推送。
        publish_eye(&fixture, 2500, true);
        let closed = wait_event(&rx, |e| {
            e["type"] == "capture.result"
                || (e["type"] == "overlay" && e["overlay"]["blinking"] == true)
        });
        assert_eq!(closed["type"], "overlay", "{closed}");
        assert_eq!(closed["overlay"]["matchConfigId"], SEED_CONFIG_ID);
        let score = closed["overlay"]["matchScore"].as_f64().unwrap();
        assert!(score > 0.01 && score < 0.9, "score={score}");

        fixture.request("capture.stop", json!({"test":test}));
        wait_event(&rx, |e| e["type"] == "capture.result");
        let cleared = wait_event(&rx, |e| e["type"] == "overlay" && e["overlay"] == json!({}));
        assert_eq!(cleared["overlay"], json!({}));
    }
}

#[test]
fn automation_sink_live_blink_overlay_respects_generation_state_flip_and_cleanup() {
    use bdsp_actions::{blink::BlinkSample, vision_ops::pixel::Rect as VisionRect};
    use bdsp_automation::ports::AutomationSink;

    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let rx = fixture.core.subscribe_events();
    let video_gen = fixture.core.frame_hub().generation();
    let sample = |score: f64, blinking: bool| BlinkSample {
        roi: VisionRect {
            x: 10,
            y: 20,
            width: 40,
            height: 30,
        },
        hit: VisionRect {
            x: 18,
            y: 25,
            width: 12,
            height: 10,
        },
        score,
        threshold: 0.85,
        blinking,
    };

    // 1. 过期视频代的采样必须被忽略，不得发出覆盖层事件。
    fixture
        .core
        .on_blink_sample(video_gen.wrapping_add(1), Some(sample(0.95, false)));
    assert!(
        rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "过期视频代不应推送覆盖层"
    );

    // 2. 当前视频代首帧立即发出；紧随其后的闭眼态翻转绕过 33 ms 限频立即发出。
    fixture
        .core
        .on_blink_sample(video_gen, Some(sample(0.96, false)));
    let first = wait_event(&rx, |e| e["type"] == "overlay");
    assert_eq!(first["overlay"]["blinking"], false);
    assert_eq!(
        first["overlay"]["matchRoi"],
        json!({"x":10,"y":20,"w":40,"h":30})
    );
    assert_eq!(
        first["overlay"]["matchAt"],
        json!({"x":18,"y":25,"w":12,"h":10})
    );
    assert_eq!(first["overlay"]["matchPreview"], false);

    // 同状态高频帧在 33 ms 内被限频，但闭眼状态切换立即推送。
    fixture
        .core
        .on_blink_sample(video_gen, Some(sample(0.95, false)));
    fixture
        .core
        .on_blink_sample(video_gen, Some(sample(0.55, true)));
    let flip = wait_event(&rx, |e| e["type"] == "overlay");
    assert_eq!(flip["overlay"]["blinking"], true);
    assert_eq!(flip["overlay"]["matchScore"], 0.55);

    // 3. 清除时在无编辑预览下回退为空覆盖层 {}。
    fixture.core.on_blink_sample(video_gen, None);
    let cleared = wait_event(&rx, |e| e["type"] == "overlay");
    assert_eq!(cleared["overlay"], json!({}));

    // 4. 若存在编辑器草稿预览，实时采样结束后应自动恢复草稿预览（matchPreview: true）。
    fixture.request(
        "config.previewRoi",
        json!({"configId":SEED_CONFIG_ID,"roi":{"x":0,"y":0,"w":2,"h":2},"threshold":0.9}),
    );
    let _ = wait_event(&rx, |e| {
        e["type"] == "overlay" && e["overlay"]["matchPreview"] == true
    });
    fixture
        .core
        .on_blink_sample(video_gen, Some(sample(0.62, true)));
    let live = wait_event(&rx, |e| {
        e["type"] == "overlay" && e["overlay"]["matchPreview"] == false
    });
    assert_eq!(live["overlay"]["blinking"], true);
    fixture.core.on_blink_sample(video_gen, None);
    let restored = wait_event(&rx, |e| {
        e["type"] == "overlay" && e["overlay"]["matchPreview"] == true
    });
    assert_eq!(restored["overlay"]["matchConfigId"], SEED_CONFIG_ID);
    assert_eq!(restored["overlay"]["blinking"], false);
}

#[test]
fn automated_hunt_capture_emits_live_eye_overlay_and_clears_on_stop() {
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 0, false);
    let _mock = mock_controller(&fixture);
    let rx = fixture.core.subscribe_events();
    fixture.request(
        "scripts.save",
        json!({"path":"profile.txt","text":"WAIT 60000"}),
    );
    let started = fixture.request(
        "hunt.start",
        json!({"config":{
            "wakeBeforeCapture":false,"seedConfigId":SEED_CONFIG_ID,"start":"capture","shinyThresholdSec":0,"range":64,
            "target":{"species":483,"groups":[{}]},"scripts":{"shiny":"profile.txt"},
            "profile":{"version":"BD","tid":12345,"sid":54321}
        }}),
    );
    let open = wait_event(&rx, |e| {
        e["type"] == "overlay"
            && e["overlay"]["matchPreview"] == false
            && e["overlay"]["blinking"] == false
    });
    assert_eq!(
        open["overlay"]["matchRoi"],
        json!({"x":0,"y":0,"w":2,"h":2})
    );
    assert_eq!(open["overlay"]["matchAt"], json!({"x":0,"y":0,"w":2,"h":2}));

    publish_eye(&fixture, 2500, true);
    let blink = wait_event(&rx, |e| {
        e["type"] == "overlay"
            && e["overlay"]["matchPreview"] == false
            && e["overlay"]["blinking"] == true
    });
    assert!(blink["overlay"]["matchScore"].as_f64().unwrap() < 0.9);

    fixture.request("task.stop", json!({"runId":started["runId"]}));
    let cleared = wait_event(&rx, |e| e["type"] == "overlay" && e["overlay"] == json!({}));
    assert_eq!(cleared["overlay"], json!({}));
}

#[test]
fn named_seed_settings_and_ocr_boxes_reject_positional_payloads() {
    // SPEC-03/15/27/9C：测种保存、模板和定位框均用源像素对象。Project_Xs 文件内仍用 view 四元数组。
    let fixture = Fixture::new(MockOcrEngine::fixed("", 0.99));
    saved_seed(&fixture, "normal", 2, false);
    let seed_path = fixture.dir.join("seed-config/configs").join(SEED_CONFIG_ID);
    let before = fs::read(&seed_path).unwrap();
    let raw: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(raw["view"], json!([0, 0, 2, 2]));
    let roi = json!({"x":0,"y":0,"w":2,"h":2});
    let tuple = json!([0, 0, 2, 2]);
    let mut invalid = vec![];
    for (name, cfg) in [
        ("config", json!([SEED_CONFIG_ID, "normal", roi, 0.8])),
        (
            "kind",
            json!({"id":SEED_CONFIG_ID,"kind":{"normal":null},"roi":roi,"threshold":0.8}),
        ),
        (
            "mode",
            json!({"id":SEED_CONFIG_ID,"kind":"normal","roi":roi,"threshold":0.8}),
        ),
        (
            "roi",
            json!({"id":SEED_CONFIG_ID,"roi":tuple,"threshold":0.8}),
        ),
        (
            "advanced",
            json!({"id":SEED_CONFIG_ID,"roi":roi,"threshold":0.8,"advanced":[]}),
        ),
    ] {
        // SPEC-9C：保存模式和配置用途都是字符串，不能用外部标签对象触发更新。
        let mode = if name == "mode" {
            json!({"update":null})
        } else {
            json!("update")
        };
        let result = fixture
            .core
            .request("config.saveSeed", json!({"mode":mode,"config":cfg}));
        if !result.is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
            || fs::read(&seed_path).unwrap() != before
        {
            invalid.push(name);
            fs::write(&seed_path, &before).unwrap();
        }
    }
    for (command, payload) in [
        (
            "config.captureTemplate",
            json!({"configId":SEED_CONFIG_ID,"frameId":1,"rect":tuple}),
        ),
        (
            "config.previewRoi",
            json!({"configId":SEED_CONFIG_ID,"roi":tuple,"threshold":0.8}),
        ),
    ] {
        if !fixture
            .core
            .request(command, payload)
            .is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
        {
            invalid.push(command);
        }
    }
    publish_gray(&fixture, 2, 900, 700, &vec![0; 900 * 700]);
    fixture.request(
        "ocr.setRegion",
        json!({"id":"hp","rect":{"x":20,"y":10,"w":120,"h":35}}),
    );
    let file = fixture.dir.join("ocr/regions-v1.json");
    let bytes = fs::read(&file).unwrap();
    let result = fixture
        .core
        .request("ocr.setRegion", json!({"id":"hp","rect":[100,100,120,35]}));
    if !result.is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
        || fs::read(&file).unwrap() != bytes
    {
        invalid.push("ocr.setRegion");
    }
    assert!(invalid.is_empty(), "误收位置数组：{invalid:?}");
}

// SPEC-15：WGC 静止时两次打开画布可能拿到同一帧，重拍仍须从这张原图截取模板。
#[test]
fn recapture_static_frame_and_ignore_late_release() {
    for replace in [false, true] {
        let fixture = Fixture::new(MockOcrEngine::fixed("", 1.0));
        publish_gray(&fixture, 42, 2, 2, &OPEN_EYE);
        let first = fixture.request("devices.captureSnapshot", json!({}));
        let release = json!({"sourceId":first["sourceId"],"frameId":first["frameId"]});
        if replace {
            publish_gray(&fixture, 43, 2, 2, &OPEN_EYE);
        } else {
            fixture.request("devices.releaseSnapshot", release.clone());
        }
        let current = fixture.request("devices.captureSnapshot", json!({}));
        if replace {
            fixture.request("devices.releaseSnapshot", release);
        }
        let hub = fixture.core.frame_hub();
        let key = hub.latest(hub.generation()).unwrap().key();
        assert_eq!(key.frame_id, if replace { 43 } else { 42 });
        for wrong in [
            json!({"sourceId":"0","frameId":current["frameId"]}),
            json!({"sourceId":current["sourceId"],"frameId":"41"}),
        ] {
            fixture.request("devices.releaseSnapshot", wrong);
            assert!(hub.get(key).is_ok());
        }
        for partial in [
            json!({"sourceId":current["sourceId"]}),
            json!({"frameId":current["frameId"]}),
            json!({"frameId":null,"sourceId":null}),
        ] {
            let error = fixture
                .core
                .request("devices.releaseSnapshot", partial)
                .unwrap_err();
            assert_eq!(error.code.as_deref(), Some("INVALID_PAYLOAD"));
            assert!(hub.get(key).is_ok());
        }
        publish_gray(&fixture, 44, 2, 2, &[0; 4]);
        let draft = fixture.request(
            "config.captureTemplate",
            json!({"configId":SEED_CONFIG_ID,"rect":{"x":0,"y":0,"w":2,"h":2},
                "frameId":current["frameId"],"sourceId":current["sourceId"]}),
        );
        let png = fixture
            .core
            .template_drafts()
            .png(draft["draftId"].as_str().unwrap())
            .unwrap();
        let expected = OPEN_EYE
            .into_iter()
            .flat_map(|v| [v, v, v, 255])
            .collect::<Vec<_>>();
        assert_eq!(
            vision_ops::pixel::decode_image(&png).unwrap().bytes(),
            expected
        );
        fixture.request("devices.releaseSnapshot", current);
        assert_eq!(
            hub.get(key).unwrap_err(),
            video_hub::VideoError::FrameExpired
        );
    }
}

// SPEC-15/27/9C：同代 WGC 改变分辨率后，模板和 OCR 仍按玩家所见帧的尺寸和像素处理。
#[test]
fn selected_pixels_and_size_survive_a_same_generation_resize() {
    use video_hub::{PixelFormat, PlaneLayout, RawFrame};
    let (send, reads) = std::sync::mpsc::channel();
    let fixture = Fixture::new(MockOcrEngine::new(move |image, _| {
        send.send(image.bytes().to_vec()).unwrap();
        Ok(("42".into(), 1.0))
    }));
    let hub = fixture.core.frame_hub();
    let generation = hub.generation();
    let pixels: Vec<u8> = (0..32u8)
        .flat_map(|i| [i.wrapping_mul(181), 255 - i, i.wrapping_mul(71), 255])
        .collect();
    let raw = Arc::new(RawFrame {
        source_id: generation.to_string(),
        video_generation: generation,
        frame_id: 1,
        frame_seq: 1,
        captured_at_ms: 1,
        width: 8,
        height: 4,
        pixel_format: PixelFormat::Rgba8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 32,
        }],
        bytes: Arc::new(pixels.clone()),
    });
    hub.publish(raw.clone()).unwrap();
    let snapshot = fixture.request("devices.captureSnapshot", json!({}));
    let session = fixture.core.begin_frame_edit("main", generation).unwrap();
    fixture
        .core
        .confirm_frame_edit("main", generation, session, 1, &[])
        .unwrap();
    fixture
        .core
        .retain_live_frame("main", session, 1, raw)
        .unwrap();
    publish_gray(&fixture, 2, 4, 2, &[0; 8]);
    let request = json!({"configId":SEED_CONFIG_ID,"id":"hp","rect":{"x":5,"y":1,"w":3,"h":2},
        "frameId":"1","sourceId":generation.to_string()});
    let expected = [&pixels[52..64], &pixels[84..96]].concat();
    for command in ["config.captureTemplate", "labels.captureTemplate"] {
        if command == "labels.captureTemplate" {
            fixture.request("devices.releaseSnapshot", snapshot.clone());
        }
        let draft = fixture.request(command, request.clone());
        let id = draft["draftId"].as_str().unwrap();
        let png = fixture.core.template_drafts().png(id).unwrap();
        assert_eq!(
            vision_ops::pixel::decode_image(&png).unwrap().bytes(),
            expected
        );
    }
    fixture.request("ocr.setRegion", request.clone());
    fixture.request("ocr.test", request.clone());
    assert_eq!(reads.try_recv().unwrap(), expected);
    let path = fixture.dir.join("ocr/regions-v1.json");
    let saved = fs::read(&path).unwrap();
    for (field, value) in [("frameId", "404"), ("sourceId", "0")] {
        let mut invalid = request.clone();
        invalid[field] = json!(value);
        for cmd in [
            "ocr.setRegion",
            "ocr.test",
            "config.captureTemplate",
            "labels.captureTemplate",
        ] {
            let error = fixture.core.request(cmd, invalid.clone()).unwrap_err();
            assert_eq!(error.code.as_deref(), Some("FRAME_EXPIRED"));
            assert_eq!(fs::read(&path).unwrap(), saved);
        }
    }
    fixture.core.end_frame_edit("main", session);
}
