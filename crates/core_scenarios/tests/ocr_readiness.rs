//! SPEC-01/10/13/24/30：经实际脚本库、预检与启动入口核对文字标签的 OCR 依赖。

#[allow(dead_code)]
#[path = "hunt/replay.rs"]
mod replay;

use std::{fs, path::PathBuf};

use controller_port::SwitchButton;
use replay::{Replay, full_hunt_config};
use serde_json::{Value, json};

const TEXT_SCRIPT: &str = "B 100\n$v=@对白\nA 100";

fn save_template(replay: &mut Replay, id: &str, kind: &str) {
    // SPEC-15：跟普通模板一样从已固定的新帧截取，避免其它资源导致启动被拒。
    replay.frame(2, 0);
    let snapshot = replay.request("devices.captureSnapshot", json!({}));
    let rect = json!({"x":0,"y":0,"w":16,"h":16});
    let draft = replay.request(
        "config.captureTemplate",
        json!({
            "configId":id,"rect":rect,"frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]
        }),
    );
    let mode = if kind == "starter" {
        "update"
    } else {
        "create"
    };
    replay.request(
        "config.saveSeed",
        json!({"mode":mode,"templateDraftId":draft["draftId"],
        "config":{"id":id,"kind":kind,"roi":rect,"threshold":0.9,"npc":0}}),
    );
    replay.request("devices.releaseSnapshot", json!({}));
}

fn fixture(mode: &str, ocr: bool) -> (Replay, Value, PathBuf) {
    let mut file = PathBuf::new();
    let mut replay = Replay::new(
        |_, _, _| "宝可梦".into(),
        |options| {
            file = options.config_dir.join(format!("automation/{mode}.json"));
            if !ocr {
                options.ocr = None;
            }
        },
    );
    let rect = json!({"x":0,"y":0,"w":16,"h":16});
    replay.request(
        "labels.save",
        json!({"mode":"create","label":{
            "name":"对白","method":107,"text":"宝可梦","range":rect,"target":rect
        }}),
    );
    let config = if mode == "hunt" {
        // SPEC-19：关闭判闪且没有反查槽，隔离脚本本身对引擎的需求。
        full_hunt_config(json!({
            "target":{"species":491,"groups":[{}]},"seedConfigId":"config_hunt_replay.json",
            "start":"script","range":295,"maxWait":295,"shinyThresholdSec":0,
            "scripts":{"seed":"seed.txt","shiny":"shiny.txt"}
        }))
    } else {
        save_template(&mut replay, "config_m2_tid.json", "tid");
        json!({"targets":[573924],"seedConfigId":"config_m2_tid.json","range":13,"delay":2,
            "start":"script","loop":{"kind":"once"},"scripts":{"seed":"seed.txt","naming":"shiny.txt"}})
    };
    (replay, config, file)
}

fn save(replay: &Replay, path: &str, text: &str) {
    replay.request("scripts.save", json!({"path":path,"text":text}));
}

fn item<'a>(checks: &'a Value, id: &str) -> &'a Value {
    checks["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("缺少 {id}：{checks}"))
}

fn ready(checks: &Value) {
    assert!(
        !checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["required"] == true && i["status"] == "missing"),
        "{checks}"
    );
}

fn rejected(replay: &Replay, mode: &str, config: &Value, id: &str) {
    // SPEC-LOCK/30：具体槽位必须指出标签名和缺少的引擎，启动被拒时也不能发送接管用的归中报文。
    let before = replay.reports();
    let request = json!({"config":config});
    let checks = replay.request(&format!("{mode}.preflight"), request.clone());
    let row = item(&checks, id);
    assert!(
        checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["required"] == true && i["status"] == "missing")
            .all(|i| i["id"] == id || (i["id"] == "ocr" && matches!(id, "escape" | "reverse"))),
        "{checks}"
    );
    assert_eq!(row["required"], true, "{checks}");
    assert_eq!(row["status"], "missing", "{checks}");
    assert_eq!(row["fix"], json!({"kind":"pickScript","slot":id}));
    let error = replay
        .core
        .request(&format!("{mode}.start"), request)
        .unwrap_err();
    assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
    assert!(
        error.message.contains(row["label"].as_str().unwrap()),
        "{error:?}"
    );
    for message in [row["why"].as_str().unwrap(), &error.message] {
        assert!(
            message.contains("对白") && message.contains("OCR"),
            "{message}"
        );
    }
    assert_eq!(before, replay.reports());
}

#[test]
fn required_text_labels_block_before_the_first_key_and_keep_the_saved_config() {
    for (mode, seed, last) in [("hunt", "seed", "shiny"), ("tid", "tidSeed", "tidNaming")] {
        let (replay, config, file) = fixture(mode, false);
        let mut old = config.clone();
        old["range"] = json!(7);
        replay.request(&format!("{mode}.saveConfig"), json!({"config":old}));
        let before = fs::read(&file).unwrap();
        ready(&replay.request(&format!("{mode}.preflight"), json!({"config":config})));
        // 修前两种任务均先按 B，直到读取已存在的「对白」才报未配置引擎。
        save(&replay, "seed.txt", TEXT_SCRIPT);
        rejected(&replay, mode, &config, seed);
        assert_eq!(fs::read(&file).unwrap(), before);
        // SPEC-30：末段脚本的二级导入也属于启动资产，不能先发测种按键。
        save(&replay, "seed.txt", "B 100");
        save(&replay, "lib/read.ecs", "$v=@对白");
        save(&replay, "lib/wrapper.ecs", "IMPORT 'read.ecs'");
        save(&replay, "shiny.txt", "IMPORT 'wrapper.ecs'\nA 100");
        rejected(&replay, mode, &config, last);
        assert_eq!(fs::read(&file).unwrap(), before);
        replay.shutdown();
    }
}

#[test]
fn active_hunt_slots_check_their_own_text_labels() {
    let (mut replay, config, _) = fixture("hunt", false);
    save_template(&mut replay, "config_transition_replay.json", "transition");
    save(&replay, "visual.txt", "_目标帧数=10\n$v=@对白");
    for slot in ["advance", "transition", "escape", "reverse"] {
        // SPEC-02/05/19：即使可以原地等待，已选过帧仍须检查。逃跑、反查还会需要判闪或面板 OCR。
        let mut draft = config.clone();
        draft["scripts"][slot] = json!("visual.txt");
        if slot == "transition" {
            draft["transitionReserve"] = json!(295);
            draft["transitionConfigId"] = json!("config_transition_replay.json");
        } else if slot == "escape" {
            draft["escapeContinue"] = json!(true);
            draft["shinyThresholdSec"] = json!(1);
        }
        rejected(&replay, "hunt", &draft, slot);
    }
    replay.shutdown();
}

fn expect_b_then_a(replay: &Replay, before: usize) {
    let next = replay.release_after(before, |report| report.buttons == [SwitchButton::B]);
    replay.pressed_index(next, |report| report.buttons == [SwitchButton::A]);
    replay.core.emergency_stop();
}

#[test]
fn available_text_labels_and_ordinary_scripts_reach_both_buttons() {
    for mode in ["hunt", "tid"] {
        for script in [
            TEXT_SCRIPT,
            "B 100\n# @对白\nA 100",
            "B 100\n$v=@画面\nA 100",
        ] {
            let (mut replay, mut config, _) = fixture(mode, script == TEXT_SCRIPT);
            if script.contains("@画面") {
                // SPEC-30：普通图像与文字标签共存。核对真实模板评分后还能继续按键。
                replay.frame(3, 0);
                let snapshot = replay.request("devices.captureSnapshot", json!({}));
                let rect = json!({"x":0,"y":0,"w":16,"h":16});
                let draft = replay.request(
                    "labels.captureTemplate",
                    json!({
                        "frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"],"rect":rect
                    }),
                );
                replay.request(
                    "labels.save",
                    json!({"mode":"create","templateDraftId":draft["draftId"],
                    "label":{"name":"画面","method":5,"range":rect,"target":rect}}),
                );
                replay.request("devices.releaseSnapshot", json!({}));
            }
            // SPEC-02/09/19/20/24：零预留、关闭逃跑、历史槽和 TID 无关槽都不能带入 OCR 要求。
            save(&replay, "unused.txt", TEXT_SCRIPT);
            for slot in [
                "transition",
                "escape",
                "record",
                "sync_switch",
                "sync_shiny",
            ] {
                config["scripts"][slot] = json!("unused.txt");
            }
            if mode == "hunt" {
                config["transitionReserve"] = json!(0);
            } else {
                config["ocrEnabled"] = json!(true);
                config["scripts"]["reverse"] = json!("unused.txt");
            }
            save(&replay, "seed.txt", script);
            let request = json!({"config":config});
            let checks = replay.request(&format!("{mode}.preflight"), request.clone());
            ready(&checks);
            assert!(
                checks["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row["id"] != "displayTid")
            );
            let before = replay.reports().len();
            replay.request(&format!("{mode}.start"), request);
            expect_b_then_a(&replay, before);
            replay.shutdown();
        }
    }
}

#[test]
fn optional_seed_keeps_the_first_capture_and_skips_an_unavailable_restart() {
    for (mode, id) in [("hunt", "seed"), ("tid", "tidSeed")] {
        for ocr in [false, true] {
            let (mut replay, mut config, _) = fixture(mode, ocr);
            let status = if ocr { "ok" } else { "warn" };
            save(&replay, "seed.txt", TEXT_SCRIPT);
            config["loop"] = json!({"kind":"count", "count":2});
            if mode == "hunt" {
                config["start"] = json!("correction");
                config["existingSeed"] = json!({"seed0":"1","seed1":"2","adv":0});
                let checks = replay.request("hunt.preflight", json!({"config":config}));
                ready(&checks);
                assert_eq!(item(&checks, id)["status"], status);
            }
            // SPEC-01/10/13：现场起步无需脚本，但首轮捕获超时后不能再运行会先按 B 的副本。
            config["start"] = json!("capture");
            let request = json!({"config":config});
            let checks = replay.request(&format!("{mode}.preflight"), request.clone());
            ready(&checks);
            let row = item(&checks, id);
            assert_eq!(row["required"], false);
            assert_eq!(row["status"], status);
            if !ocr {
                let why = row["why"].as_str().unwrap();
                assert!(why.contains("对白") && why.contains("首轮"));
            }
            let before = replay.reports().len();
            replay.request(&format!("{mode}.start"), request);
            replay.event("capture.progress", |e| e["round"] == 1 && e["done"] == 0);
            // 从采样等待直接送入超过两类采集时限的新帧，视频仍在线。
            replay.next_frame(1_200_010, 0, "automation-run");
            if ocr {
                // 引擎可用时保留重开能力，首轮从现场采集，第二轮才按 B、A。
                expect_b_then_a(&replay, before);
            } else {
                let stop = replay.event("run.stopped", |_| true);
                assert_eq!(stop["report"]["round"], 1, "{stop}");
                assert_eq!(stop["report"]["code"], "captureExhausted", "{stop}");
                assert!(
                    replay.reports()[before..]
                        .iter()
                        .all(|report| report.buttons.is_empty())
                );
            }
            assert_eq!(
                replay.request(&format!("{mode}.getConfig"), json!({}))["scripts"]["seed"],
                "seed.txt"
            );
            replay.shutdown();
        }
    }
}

#[test]
fn managed_starter_uses_its_own_scripts_and_still_requires_dialog_ocr() {
    for ocr in [false, true] {
        let (mut replay, mut config, _) = fixture("hunt", ocr);
        save_template(&mut replay, "config_starter.json", "starter");
        save(&replay, "seed.txt", TEXT_SCRIPT);
        config["target"]["species"] = json!(387);
        config["starterAuto"] = json!(true);
        config["starterShinyThresholdSec"] = json!(1);
        config["scripts"]["reverse"] = json!("seed.txt");
        // SPEC-08：托管固定使用内置测种与反查，普通槽位不参与校验或执行。
        let request = json!({"config":config,"delayUpdates":[]});
        let before = replay.reports().len();
        let checks = replay.request("hunt.preflight", request.clone());
        for id in ["seed", "reverse", "starterScripts"] {
            assert_eq!(item(&checks, id)["status"], "ok", "{checks}");
        }
        if ocr {
            ready(&checks);
            replay.request("hunt.start", request);
            replay.pressed_index(before, |report| report.buttons == [SwitchButton::LStick]);
            replay.core.emergency_stop();
        } else {
            assert_eq!(item(&checks, "ocr")["status"], "missing");
            let error = replay.core.request("hunt.start", request).unwrap_err();
            assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
            assert!(error.message.contains("御三家") && !error.message.contains("对白"));
            assert_eq!(replay.reports().len(), before);
        }
        replay.shutdown();
    }
}

#[test]
fn automatic_label_checks_are_static_but_manual_ocr_is_lazy() {
    for condition in ["FALSE", "TRUE"] {
        let (replay, config, _) = fixture("tid", false);
        let text = format!("B DOWN\nB UP\nIF {condition}\n$v=@对白\nENDIF\nA DOWN\nA UP");
        // SPEC-24/30：自动预检按编译器的静态引用核对资源，不能靠运行脚本探测分支。
        save(&replay, "seed.txt", &text);
        rejected(&replay, "tid", &config, "tidSeed");
        let before = replay.reports().len();
        replay.request("scripts.run", json!({"path":"seed.txt","text":text}));
        replay.pressed_index(before, |report| report.buttons == [SwitchButton::B]);
        replay.event("script.state", |e| e["state"]["status"] == "running");
        let event = replay.event("script.state", |e| {
            matches!(e["state"]["status"].as_str(), Some("idle" | "error"))
        });
        let state = &event["state"];
        if condition == "FALSE" {
            assert_eq!(state["status"], "idle", "{event}");
            assert!(
                replay.reports()[before..]
                    .iter()
                    .any(|report| report.buttons == [SwitchButton::A])
            );
        } else {
            assert_eq!(state["line"], 4, "{event}");
            assert!(state["error"]["message"].as_str().unwrap().contains("OCR"));
            assert!(
                !replay.reports()[before..]
                    .iter()
                    .any(|report| report.buttons == [SwitchButton::A])
            );
        }
        replay.shutdown();
    }
}
