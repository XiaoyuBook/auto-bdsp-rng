#![cfg(windows)]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bdsp_core_gateway::{
    CoreGateway, GatewayOptions, SYNTHETIC_VIDEO_ID, SYNTHETIC_VIDEO_NAME, VIRTUAL_EASYCON_PORT,
};
use serde_json::json;
use tauri::http::{Request, StatusCode};
use tauri_shell::host::{host_commands::HostState, protocol::ProtocolState};

#[test]
fn synthetic_gateway_through_host() {
    let root = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(root.path(), root.path().join("scripts"));
    options.live_preview = true;
    options.synthetic.enabled = true;
    let gateway = Arc::new(CoreGateway::new(options).unwrap());
    let host = HostState::default();
    host.attach_gateway(gateway.clone());
    let preview = ProtocolState::from_gateway(gateway.clone());
    let events = gateway.subscribe_events();

    let snapshot = host.snapshot_value("host-test").unwrap();
    let epoch = snapshot["sessionEpoch"].as_str().unwrap();
    assert!(!epoch.is_empty());
    assert!(
        snapshot["watermarks"]["devices"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .is_ok()
    );
    assert!(
        snapshot["cursors"]["log"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .is_ok()
    );
    let replay = snapshot["events"].as_array().unwrap();
    assert_eq!(
        replay[0],
        json!({"type": "hello", "sample": false, "version": "host-test"})
    );
    for kind in [
        "device.status",
        "prefs.changed",
        "controller.keyboard",
        "app.updateStatus",
    ] {
        assert!(replay.iter().any(|event| event["type"] == kind), "{kind}");
    }
    let request = |cmd, payload| host.request_core("main", cmd, payload).unwrap();
    let devices = request("devices.list", json!({}));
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
    for label in ["preview", "pad", "external"] {
        let error = host
            .request_core(label, "devices.list", json!({}))
            .unwrap_err();
        assert_eq!(error.code.as_deref(), Some("WINDOW_FORBIDDEN"));
        // 自绘标题栏命令只属于无边框主窗，预览和浮窗不能借此移动或关闭主窗。
        for command in [
            "devices.beginFrameEdit",
            "devices.endFrameEdit",
            "window.minimize",
            "window.toggleMaximize",
            "window.startDragging",
            "window.close",
            "window.state",
        ] {
            let error = host.request_core(label, command, json!({})).unwrap_err();
            assert_eq!(
                error.code.as_deref(),
                Some("WINDOW_FORBIDDEN"),
                "{label} {command}"
            );
        }
    }
    assert!(
        host.request_core("preview", "app.activity", json!({}))
            .is_ok()
    );
    assert!(
        host.request_typing_in_input("main", json!({"typing": true}))
            .is_ok()
    );
    assert!(
        host.request_typing_in_input("main", json!({"typingInInput": false}))
            .is_ok()
    );
    assert!(
        host.request_typing_in_input("pad", json!({"typing": true}))
            .is_err()
    );
    let invalid = host
        .request_core("main", "devices.connectEasyCon", json!({}))
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(invalid).unwrap()["code"],
        "CONTROLLER_PORT_REQUIRED"
    );

    request(
        "devices.connectEasyCon",
        json!({"port": VIRTUAL_EASYCON_PORT}),
    );
    request(
        "devices.connectVideo",
        json!({"api": "auto", "device": SYNTHETIC_VIDEO_ID}),
    );
    let generation = gateway.frame_hub().generation();
    let live_url = format!("http://bdsp-preview.localhost/live/{generation}");
    let respond = |url: &str| preview.respond(&Request::builder().uri(url).body(()).unwrap());
    // 连接命令在采集线程开始后返回，首帧到达前协议可响应 NO_FRAMES。
    let deadline = Instant::now() + Duration::from_secs(10);
    let live = loop {
        let response = respond(&live_url);
        if response.body() != b"NO_FRAMES" || Instant::now() >= deadline {
            break response;
        }
        std::thread::park_timeout(Duration::from_millis(20));
    };
    assert_eq!(
        live.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(live.body())
    );
    assert_eq!(live.headers()["content-type"], "image/jpeg");
    assert_eq!(
        live.headers()["x-stream-gen"].to_str().unwrap(),
        generation.to_string()
    );
    assert!(
        live.headers()["x-frame-seq"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .is_ok()
    );
    assert!(live.body().starts_with(b"\xff\xd8\xff"));
    for bad in [json!({}), json!({"sourceId":1}), json!({"sourceId":"-1"})] {
        let invalid = host
            .request_core("main", "devices.beginFrameEdit", bad)
            .unwrap_err();
        assert_eq!(invalid.code.as_deref(), Some("INVALID_PAYLOAD"));
    }
    let session = request(
        "devices.beginFrameEdit",
        json!({"sourceId":generation.to_string()}),
    );
    let id = session["sessionId"].as_str().unwrap();
    let edit_url = format!("{live_url}?sessionId={id}&requestId=1&keep=");
    let edit = respond(&edit_url);
    assert_eq!(edit.status(), StatusCode::OK);
    request("devices.endFrameEdit", session);
    assert_eq!(respond(&edit_url).status(), StatusCode::CONFLICT);
    assert!(
        events
            .try_iter()
            .any(|event| event.session_epoch == epoch && event.event["type"] == "devices")
    );

    let frame = request("devices.captureSnapshot", json!({}));
    let image = respond(frame["url"].as_str().unwrap());
    assert_eq!(image.status(), StatusCode::OK);
    assert!(image.body().starts_with(b"\x89PNG"));
    let draft = request(
        "config.captureTemplate",
        json!({
            "configId": "config_synthetic.json", "rect": {"x": 904, "y": 488, "w": 16, "h": 16},
            "frameId": frame["frameId"], "sourceId": frame["sourceId"],
        }),
    );
    let png = respond(draft["url"].as_str().unwrap());
    assert_eq!(png.status(), StatusCode::OK);
    assert_eq!(png.headers()["content-type"], "image/png");
    assert!(png.body().starts_with(b"\x89PNG"));

    host.shutdown_drain().unwrap();
    let activity = request("app.activity", json!({}));
    assert_eq!(activity["mode"], "shuttingDown");
    assert!(
        host.request_core("main", "devices.list", json!({}))
            .is_err()
    );
}

#[test]
fn unmounted_host_returns_legacy_snapshot() {
    let snapshot = HostState::default().snapshot_value("host-test").unwrap();
    assert!(snapshot["video"]["seq"].is_string());
    assert!(snapshot.get("sessionEpoch").is_none());
}

#[test]
fn confirmed_close_after_neutral_failure_keeps_hardware_admission_closed() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Arc::new(CoreGateway::new(GatewayOptions::new(dir.path(), dir.path())).unwrap());
    let transport = controller_port::MockEasyConTransport::new();
    gateway
        .controller_port()
        .connect_with("COM-test", Box::new(transport.clone()))
        .unwrap();
    transport.fail_next_write(std::io::Error::other("fixture neutral failure"));
    let host = HostState::default();
    host.attach_gateway(gateway.clone());
    let failure = host.shutdown_drain().unwrap_err();
    assert_eq!(failure.code.as_deref(), Some("DRAIN_FAILED"));
    assert!(
        failure.message.contains("fixture neutral failure"),
        "{failure:?}"
    );
    // SPEC-LOCK：主窗排空失败后，其他窗口仍无权代替玩家确认关窗，设备也不能重新连接。
    for label in ["preview", "pad", "external"] {
        let err = host
            .request_core(label, "window.close", json!({}))
            .unwrap_err();
        assert_eq!(err.code.as_deref(), Some("WINDOW_FORBIDDEN"));
    }
    let activity = host
        .request_core("main", "app.activity", json!({}))
        .unwrap();
    assert_eq!(activity["mode"], "shuttingDown");
    assert_eq!(activity["busy"], true);
    assert!(gateway.controller_port().output().baud_rate.is_none());
    assert_eq!(
        host.request_core("main", "devices.connectEasyCon", json!({}))
            .unwrap_err()
            .code
            .as_deref(),
        Some("SHUTTING_DOWN")
    );
    host.shutdown_drain().unwrap();
    assert_eq!(gateway.shutdown_drain().unwrap_err(), failure);
    // SPEC-LOCK：确认离开只影响退出决定，保留原始归中失败并持续拒绝硬件命令。
    let err = host
        .request_core("main", "devices.connectEasyCon", json!({}))
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SHUTTING_DOWN"));
}

#[test]
fn second_close_retries_recoverable_log_flush() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    std::fs::write(&logs, "blocked by fixture").unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.synthetic.enabled = true;
    let gateway = Arc::new(CoreGateway::new(options).unwrap());
    let host = HostState::default();
    host.attach_gateway(gateway.clone());
    host.request_core("main", "logs.saveSettings", json!({"autoSave":true}))
        .unwrap();
    host.request_core(
        "main",
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    )
    .unwrap();
    // 关窗的归中与刷盘并行，先同步写一帧虚拟串口报告，让刷盘开始前已有日志。
    host.request_core("main", "controller.release", json!({}))
        .unwrap();
    assert_eq!(
        host.shutdown_drain().unwrap_err().code.as_deref(),
        Some("DRAIN_FAILED")
    );
    assert_eq!(
        host.request_core("main", "devices.list", json!({}))
            .unwrap_err()
            .code
            .as_deref(),
        Some("SHUTTING_DOWN")
    );
    std::fs::remove_file(&logs).unwrap();
    host.shutdown_drain().unwrap();
    assert!(
        logs.read_dir()
            .unwrap()
            .any(|item| std::fs::metadata(item.unwrap().path()).unwrap().len() > 0)
    );
}

#[path = "../../crates/bdsp_core_gateway/tests/support/synthetic_tasks.rs"]
mod synthetic_tasks;

#[test]
fn synthetic_hunt_starter_and_tid_replay_through_host() {
    for scenario in ["hunt", "starter", "tid_punctual"] {
        let root = tempfile::tempdir().unwrap();
        let mut options = synthetic_tasks::options(root.path(), scenario);
        options.live_preview = true;
        let core = Arc::new(CoreGateway::new(options).unwrap());
        let host = HostState::default();
        host.attach_gateway(core.clone());
        let preview = ProtocolState::from_gateway(core.clone());
        synthetic_tasks::replay(&core, scenario, |cmd, payload| {
            let result = host
                .request_core("main", cmd, payload)
                .unwrap_or_else(|error| panic!("{cmd}: {error:?}"));
            // SPEC-06/LOCK：同一组串口回放在宿主增加主窗编辑与独窗读图，逐键对照直连网关。
            if matches!(cmd, "hunt.start" | "tid.start") {
                let generation = core.frame_hub().generation();
                let live = format!("http://bdsp-preview.localhost/live/{generation}");
                for _ in 0..3 {
                    let session = host
                        .request_core(
                            "main",
                            "devices.beginFrameEdit",
                            json!({"sourceId":generation.to_string()}),
                        )
                        .unwrap();
                    let id = session["sessionId"].as_str().unwrap();
                    let edit = format!("{live}?sessionId={id}&requestId=1&keep=");
                    for (window, url) in [("main", &edit), ("preview", &live)] {
                        let response =
                            preview.respond_for(window, &Request::get(url).body(()).unwrap());
                        assert_eq!(response.status(), StatusCode::OK);
                    }
                    host.request_core("main", "devices.endFrameEdit", session)
                        .unwrap();
                }
            }
            result
        });
        core.shutdown_drain().unwrap();
    }
}
