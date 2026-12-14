//! 使用与页面相同的命令及预检，在等待脚本时取消，有界等待每个串口动作实际到达。
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use bdsp_core_gateway::{
    CoreGateway, GatewayEventEnvelope, GatewayOptions, SYNTHETIC_VIDEO_ID, VIRTUAL_EASYCON_PORT,
};
use controller_port::{ControllerError, ManualChannelState, SwitchButton, SwitchReport};
use serde_json::{Value, json};

pub fn options(root: &std::path::Path, scenario: &str) -> GatewayOptions {
    let mut options = GatewayOptions::new(root, root.join("scripts"));
    options.synthetic.enabled = true;
    options.synthetic.scenario = Some(scenario.into());
    options
}

#[track_caller]
fn event(rx: &mpsc::Receiver<GatewayEventEnvelope>, matches: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let current = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("等待任务事件超时")
            .event;
        if matches(&current) {
            return current;
        }
    }
}

pub fn replay(core: &CoreGateway, scenario: &str, request: impl Fn(&str, Value) -> Value) {
    let rx = core.subscribe_events();
    request(
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    request(
        "devices.connectVideo",
        json!({"api":"auto","device":SYNTHETIC_VIDEO_ID}),
    );
    event(&rx, |e| e["type"] == "frame");
    let snapshot = request("devices.captureSnapshot", json!({}));
    let rect = json!({"x":904,"y":488,"w":16,"h":16});
    let (id, kind, mode) = match scenario {
        "starter" => ("config_starter.json", "starter", "update"),
        "tid_punctual" => ("config_fixture_tid.json", "tid", "create"),
        _ => ("config_fixture_hunt.json", "normal", "create"),
    };
    let draft = request(
        "config.captureTemplate",
        json!({"configId":id, "rect":rect,
        "frameId":snapshot["frameId"], "sourceId":snapshot["sourceId"]}),
    );
    let seed = request(
        "config.saveSeed",
        json!({"mode":mode, "templateDraftId":draft["draftId"],
        "config":{"id":id,"kind":kind,"roi":rect,"threshold":0.85,"npc":0}}),
    );
    assert_eq!(seed["hasTemplate"], true, "{seed}");
    if scenario == "starter" {
        for field in [
            "nature",
            "characteristic",
            "hp",
            "atk",
            "def",
            "spa",
            "spd",
            "spe",
        ] {
            request(
                "ocr.setRegion",
                json!({"id":field, "rect":rect,
                "frameId":snapshot["frameId"], "sourceId":snapshot["sourceId"]}),
            );
        }
    }
    request("devices.releaseSnapshot", json!({}));
    request(
        "scripts.save",
        json!({"path":"task-fixture.txt", "text":"A 20\nB 20\nWAIT 60000\n"}),
    );
    // SPEC-05: 过帧槽主动选择了脚本时必须声明可注入的 `_目标帧数`。
    request(
        "scripts.save",
        json!({"path":"advance-fixture.txt", "text":"_目标帧数 = 0\nA 20\nWAIT 60000\n"}),
    );
    let (task, config, expected_buttons) = match scenario {
        "tid_punctual" => (
            "tid",
            json!({"targets":[123456], "seedConfigId":id, "ocrEnabled":false,
            "start":"script", "scripts":{"seed":"task-fixture.txt","naming":"task-fixture.txt"}}),
            vec![SwitchButton::A, SwitchButton::B],
        ),
        "starter" => (
            "hunt",
            json!({"starterAuto":true,"start":"script", "seedConfigId":id}),
            vec![SwitchButton::LStick],
        ),
        _ => (
            "hunt",
            json!({"seedConfigId":id,"start":"script","shinyThresholdSec":0,
            "scripts":{"seed":"task-fixture.txt","shiny":"task-fixture.txt","advance":"advance-fixture.txt"}}),
            vec![SwitchButton::A, SwitchButton::B],
        ),
    };
    let payload = json!({"config":config,"requestId":scenario,"configRevision":1});
    let check = request(&format!("{task}.preflight"), payload.clone());
    assert_eq!(check["requestId"], scenario);
    assert!(
        check["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["required"] != true || item["status"] == "ok"),
        "{scenario}: {check}"
    );
    if scenario == "tid_punctual" {
        assert!(
            check["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["id"] != "displayTid")
        );
        // SPEC-24: 历史开关的值不能改变启动门禁。
        for legacy in [json!(true), json!(false), json!(null), json!("legacy")] {
            let mut request_with_legacy_ocr = payload.clone();
            request_with_legacy_ocr["config"]["ocrEnabled"] = legacy;
            assert_eq!(request("tid.preflight", request_with_legacy_ocr), check);
        }
    }
    // SPEC-LOCK: 三类任务都要接管此前已启用的浮窗，并拒绝同一入口再次启用。
    let port = core.controller_port();
    let manual = port.manual_channel();
    manual.set_state(ManualChannelState::Enabled).unwrap();
    // SPEC-LOCK/29：接管前已开始的录制必须结算，运行中不能通过脚本页重新开始录制。
    request("scripts.record", json!({"action":"start"}));
    let started = request(&format!("{task}.start"), payload);
    assert!(port.output().automation_reserved);
    assert!(
        core.snapshot_bundle().events.iter().any(|event| {
            event["type"] == "script.state" && event["state"]["recording"] == "off"
        })
    );
    assert!(
        core.request("scripts.record", json!({"action":"start"}))
            .is_err()
    );
    assert_eq!(
        manual.set_state(ManualChannelState::Enabled),
        Err(ControllerError::Busy)
    );
    assert_ne!(port.output().manual_state, ManualChannelState::Enabled);
    let run = started["runId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap();
    let round = event(&rx, |e| {
        e["type"] == "round.started" && e["summary"]["runId"] == run
    });
    let number = round["summary"]["round"].as_u64().unwrap();
    let query = json!({"runId":run,"round":number,"sources":["easycon"],"limit":64});
    // 脚本先将租约输出归中，再发出第一个按键。
    let mut expected = vec![SwitchReport::NEUTRAL];
    for button in expected_buttons {
        expected.push(SwitchReport {
            buttons: vec![button],
            ..SwitchReport::NEUTRAL
        });
        expected.push(SwitchReport::NEUTRAL);
    }
    let packet = |report: SwitchReport| {
        let hex = report
            .to_easycon_bytes()
            .map(|b| format!("{b:02X}"))
            .join(" ");
        format!("{VIRTUAL_EASYCON_PORT}: {hex}")
    };
    let neutral = packet(SwitchReport::NEUTRAL);
    let expected: Vec<_> = expected.into_iter().map(packet).collect();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let logs = request("logs.query", query.clone());
        let rows = logs.as_array().unwrap();
        let mut observed = Vec::new();
        for entry in rows {
            assert_eq!(entry["runId"], run);
            assert_eq!(entry["round"], number);
            let text = entry["text"].as_str().unwrap();
            // 托管脚本初始化可能额外归中。相邻归中可合并，按下和释放的顺序仍需完全一致。
            if text != neutral || observed.last() != Some(&text) {
                observed.push(text);
            }
        }
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["id"].as_u64().unwrap() < pair[1]["id"].as_u64().unwrap())
        );
        if observed.len() >= expected.len() {
            assert_eq!(&observed[..expected.len()], expected, "{scenario}: {logs}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "串口动作未到达：{scenario}, {logs}"
        );
        std::thread::park_timeout(Duration::from_millis(5));
    }
    request("task.stop", json!({"runId":run}));
    let stopped = event(&rx, |e| {
        e["type"] == "run.stopped" && e["report"]["runId"] == run
    });
    assert_eq!(stopped["report"]["runId"], run);
    // SPEC-LOCK: 终态事件可能先于工作线程退场，等预留释放后才允许玩家主动接管。
    let mut controller = port.subscribe_output();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let output = controller
            .next_until(deadline)
            .expect("等待自动任务释放手柄");
        assert_ne!(output.manual_state, ManualChannelState::Enabled);
        if !output.automation_reserved {
            break;
        }
    }
    manual.set_state(ManualChannelState::Enabled).unwrap();
    // SPEC-LOCK：预留释放后，玩家可主动重新录制。
    request("scripts.record", json!({"action":"start"}));
    request("scripts.record", json!({"action":"stop"}));
    let record = request("records.rounds", json!({"runId":run}));
    let records = record.as_array().unwrap();
    assert_eq!(records.len(), 1, "{record}");
    assert_eq!(records[0]["runId"], run);
    assert_eq!(records[0]["round"], number);
    assert_eq!(records[0]["outcome"], "userStopped", "{record}");
    assert!(records[0]["endedAt"].is_u64());
}
