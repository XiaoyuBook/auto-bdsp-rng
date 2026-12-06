use std::{
    fs,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use arbiter::VirtualClock;
use bdsp_core_gateway::{
    CoreGateway, GatewayEventEnvelope, GatewayOptions, SYNTHETIC_VIDEO_ID, SYNTHETIC_VIDEO_NAME,
    VIRTUAL_EASYCON_PORT,
};
use bdsp_rng::{SeedPair64, Xorshift128};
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

fn advance_frame(core: &CoreGateway, clock: &VirtualClock, at_ms: u64) {
    clock.advance_to(at_ms);
    let hub = core.frame_hub();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if hub
            .latest(hub.generation())
            .is_ok_and(|frame| frame.captured_at_ms == at_ms)
        {
            // 动作轮询以虚拟时间等待下一次读取。先等该帧发布，再越过 10ms 轮询边界。
            clock.advance_by(Duration::from_millis(12));
            break;
        }
        assert!(Instant::now() < deadline, "合成视频未发布 {at_ms}ms 的帧");
        thread::park_timeout(Duration::from_millis(2));
    }
}

#[test]
fn synthetic_devices_template_capture_script_and_preflight() {
    let dir = Temp::new();
    let clock = Arc::new(VirtualClock::default());
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    options.clock = Some(clock.clone());
    let core = CoreGateway::new(options).unwrap();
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

    thread::park_timeout(Duration::from_millis(90));
    // 只推进真实追踪器需要的帧。等待每个进度和新视频头，避免把多个虚拟帧合并。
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
        if done.is_multiple_of(10) && done < 40 {
            // 保活具有真实串口路径，时间至少满足 100 ms 的按键租期。
            thread::park_timeout(Duration::from_millis(60));
            advance_frame(&core, &clock, begin + 120);
            thread::park_timeout(Duration::from_millis(40));
        }
        if blink == 1 {
            advance_frame(&core, &clock, begin + 356);
            thread::park_timeout(Duration::from_millis(45));
        }
        advance_frame(&core, &clock, begin + 820);
        thread::park_timeout(Duration::from_millis(40));
        if done == 40 {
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
