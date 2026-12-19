//! SPEC-26：前端按钮测试与真实定点任务共用保存载荷，防止写回字段与启动读值再次分离。
#[allow(dead_code)]
#[path = "hunt/replay.rs"]
mod replay;

use arbiter::Clock;
use bdsp_rng::{
    generator::{Lead, ScanRange, StaticRequest, TrainerProfile, generate_static},
    species::encounter,
};
use controller_port::SwitchButton;
use replay::{Replay, corpus, full_hunt_config, golden_seed};
use serde_json::{Value, json};
use std::sync::mpsc;
use vision_ops::ocr::OcrPath;

#[test]
fn managed_starter_freezes_the_applied_threshold_on_launch() {
    let samples: Value =
        serde_json::from_str(include_str!("fixtures/shiny-calibration.json")).unwrap();
    let sample = &samples[1];
    let mut file = std::path::PathBuf::new();
    let mut replay = Replay::new(
        |_, _, _| String::new(),
        |options| file = options.config_dir.join("automation/hunt.json"),
    );
    // 普通模板快照已释放，发布新帧作为托管模板的明确来源。
    replay.frame(2, 0);
    let snapshot = replay.request("devices.captureSnapshot", json!({}));
    let rect = json!({"x":0,"y":0,"w":16,"h":16});
    let draft = replay.request(
        "config.captureTemplate",
        json!({"configId":"config_starter.json",
        "rect":rect,"frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]}),
    );
    replay.request(
        "config.saveSeed",
        json!({"mode":"update","templateDraftId":draft["draftId"],
        "config":{"id":"config_starter.json","kind":"starter","roi":rect,"threshold":0.9,"npc":0}}),
    );
    replay.request("devices.releaseSnapshot", json!({}));

    let mut config = replay.request("hunt.getConfig", json!({}));
    config["target"]["species"] = json!(387);
    config["starterAuto"] = sample["starterAuto"].clone();
    config["start"] = json!("capture");
    // SPEC-26：先存旧值，再走页面实际使用的单字段事务，不能提前把预期结果填入整份配置。
    for (field, value) in sample["before"].as_object().unwrap() {
        config[field] = value.clone();
    }
    replay.request(
        "hunt.saveConfig",
        json!({"config":config,"delayUpdates":[]}),
    );
    replay.request(
        "hunt.saveConfig",
        json!({"calibrationThresholdSec":sample["intervalMs"].as_f64().unwrap() / 1000.0 * 1.2}),
    );
    let saved = replay.request("hunt.getConfig", json!({}));
    assert_eq!(
        saved["shinyThresholdSec"].as_f64(),
        sample["after"]["shinyThresholdSec"].as_f64()
    );
    // SPEC-08 / SPEC-LOCK：错误的模板和脚本路径不应替代托管配方随包资源。
    let mut draft = saved.clone();
    draft["seedConfigId"] = json!("missing.json");
    draft["scripts"] =
        json!({"seed":"missing.ecs","reverse":"missing.ecs","transition":"missing.ecs"});
    let before = std::fs::read(&file).unwrap();
    for species in [387, 390, 393] {
        draft["target"]["species"] = json!(species);
        for (start, permitted) in [("capture", true), ("script", true), ("correction", false)] {
            draft["start"] = json!(start);
            let response = replay.request("hunt.preflight", json!({"config":draft}));
            let items = response["items"].as_array().unwrap();
            for id in ["target", "starterScripts", "seedConfig", "reverse", "delay"] {
                let row = items.iter().find(|i| i["id"] == id).unwrap();
                assert_eq!(row["status"], "ok", "{species} {start} {row}");
            }
            let params = items.iter().find(|i| i["id"] == "parameters").unwrap();
            assert_eq!(params["status"] == "ok", permitted);
            if !permitted {
                assert!(
                    replay
                        .core
                        .request("hunt.start", json!({"config":draft}))
                        .is_err()
                );
            }
            assert_eq!(std::fs::read(&file).unwrap(), before);
        }
    }
    // SPEC-9C：模拟启动最后一步 Windows 不允许替换已有文件。失败必须释放准入，随后能正常启动。
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let locked = std::fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        draft["start"] = json!("capture");
        let err = replay
            .core
            .request("hunt.start", json!({"config":draft}))
            .unwrap_err();
        assert_ne!(err.code.as_deref(), Some("PREFLIGHT_BLOCKED"), "{err}");
        drop(locked);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(replay.request("hunt.getConfig", json!({})), saved);
    }
    let started = replay.request("hunt.start", json!({"config":saved}));
    assert_eq!(started["config"], saved);
    let round = replay.event("round.started", |event| {
        event["summary"]["runId"] == started["runId"]
    });
    assert_eq!(
        round["summary"]["frozen"]["shinyThresholdSec"].as_f64(),
        sample["after"]["starterShinyThresholdSec"].as_f64()
    );
    assert_eq!(round["summary"]["frozen"]["delay"], 66);
    assert_eq!(
        replay.request("hunt.getConfig", json!({}))["starterDelaysBySpecies"],
        json!({})
    );
    replay.request("task.stop", json!({"runId":started["runId"]}));
    replay.event("run.stopped", |event| {
        event["report"]["runId"] == started["runId"]
    });
    replay.shutdown();
}

#[test]
fn custom_starter_task_judges_using_the_applied_calibration_threshold() {
    // SPEC-12 / SPEC-26: 自定义脚本仍按物种识别两阶段对话，判闪阈值取普通模式。
    for (species, first, second, use_region) in [
        (387, "去吧", "战斗", false),
        (390, "上吧", "戰鬥", true),
        (393, "去吧", "战斗", true),
    ] {
        check_starter_dialog(species, first, second, use_region);
    }
}

fn check_starter_dialog(
    species: u16,
    opening: &'static str,
    battle: &'static str,
    use_region: bool,
) {
    let samples: Value =
        serde_json::from_str(include_str!("fixtures/shiny-calibration.json")).unwrap();
    let sample = &samples[0];
    let corpus = corpus();
    let profile = TrainerProfile::default();
    let target = generate_static(
        &StaticRequest {
            seed: golden_seed(&corpus),
            range: ScanRange {
                initial_adv: 60,
                extra_adv: 0,
                offset: 0,
            },
            encounter: *encounter(species, profile.version).unwrap(),
            profile,
            lead: Lead::None,
        },
        &[],
        None,
    )
    .unwrap()
    .pop()
    .unwrap();

    // 同一对话间隔用旧配置和应用后配置各跑一轮，确认改变的是实际判闪决策。
    for (thresholds, outcome) in [
        ("before", "shiny"),
        ("after", "notShiny"),
        ("after", "unknown"),
    ] {
        let (text_read, reads) = mpsc::channel();
        let mut replay = Replay::new(
            move |image, path, _| {
                let text = match (path, image.bytes()[0]) {
                    (OcrPath::DetRec, 140) if image.width() == 10 => opening,
                    (OcrPath::DetRec, 127) => battle,
                    _ => "",
                };
                if !text.is_empty() {
                    text_read
                        .send((text, image.width(), image.height()))
                        .unwrap();
                }
                text.into()
            },
            |_| {},
        );
        let battle_size = if use_region {
            replay.frame(2, 0);
            let snapshot = replay.request("devices.captureSnapshot", json!({}));
            replay.request("ocr.setRegion", json!({"id":"starterBattle", "rect":{"x":36,"y":40,"w":23,"h":11}, "frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]}));
            replay.request("devices.releaseSnapshot", json!({}));
            (23, 11)
        } else {
            // SPEC-12: 默认战斗区在 1920×1080 为 (1540,620)..(1710,715)，64×64 回放边界为 (51,37)..(57,42)。
            (6, 5)
        };
        let mut config = full_hunt_config(json!({
            "target":{"species":species,"groups":[{"ivMin":target.ivs,"ivMax":target.ivs}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","range":64,"maxWait":1000,
            "start":"capture","loop":{"kind":"once"},"starterAuto":sample["starterAuto"],
            "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},
            "scripts":{"shiny":"shiny.txt"},"autoRecordOnShiny":false
        }));
        for (field, value) in sample["before"].as_object().unwrap() {
            config[field] = value.clone();
        }
        // SPEC-09：现行调用的 Delay 只能经显式更新写入，草稿顶层 delay 只是回显。
        let delay =
            json!({"species":species,"starter":sample["starterAuto"],"delay":config["delay"]});
        replay.request(
            "hunt.saveConfig",
            json!({"config":config,"delayUpdates":[delay]}),
        );
        // SPEC-26：自定义御三家仍写普通阈值，冻结与实测结论都应来自修改后的磁盘配置。
        if thresholds == "after" {
            replay.request("hunt.saveConfig", json!({"calibrationThresholdSec":sample["intervalMs"].as_f64().unwrap() / 1000.0 * 1.2}));
        }
        let saved = replay.request("hunt.getConfig", json!({}));
        assert_eq!(
            saved["shinyThresholdSec"].as_f64(),
            sample[thresholds]["shinyThresholdSec"].as_f64()
        );
        assert_eq!(
            saved["starterShinyThresholdSec"].as_f64(),
            sample[thresholds]["starterShinyThresholdSec"].as_f64()
        );
        let started = replay.request("hunt.start", json!({"config":saved}));
        let round = replay.event("round.started", |_| true);
        assert_eq!(
            round["summary"]["frozen"]["shinyThresholdSec"].as_f64(),
            sample[thresholds]["shinyThresholdSec"].as_f64()
        );
        let anchor = replay.capture(1, &corpus);
        let progress = replay.event("progress", |event| event["progress"]["etaMs"].is_number());
        let eta = progress["progress"]["etaMs"].as_f64().unwrap();
        let before = replay.reports().len();
        replay.clock.tick_to(anchor + eta.ceil() as u64);
        replay.release_after(before, |r| r.buttons == [SwitchButton::A]);
        replay.event("phase", |event| event["label"] == "读取撞闪结果");
        let first = replay.clock.now_ms() + 20;
        replay.next_frame(first, 4, "定点判闪");
        assert_eq!(reads.recv_timeout(replay::WAIT).unwrap(), (opening, 10, 4));
        if outcome == "unknown" {
            // SPEC-11 / SPEC-12: 跨过第二段的 30 秒期限，迟到的战斗文字不能被计作闪光。
            replay.next_frame(first + 30_001, 5, "定点判闪");
        } else {
            replay.next_frame(
                first + sample["measuredMs"].as_u64().unwrap(),
                5,
                "定点判闪",
            );
            // SPEC-12: 自定义脚本刷御三家，第二段仍需读取战斗按钮区域。
            assert_eq!(
                reads.recv_timeout(replay::WAIT).unwrap(),
                (battle, battle_size.0, battle_size.1)
            );
        }
        let stop = replay.event("run.stopped", |_| true);
        if outcome == "shiny" {
            assert_eq!(stop["report"]["code"], "starterShiny");
        } else if outcome == "unknown" {
            assert_eq!(stop["report"]["code"], "starterUnknown");
            assert_eq!(stop["report"]["framePreserved"], true);
            assert!(reads.try_recv().is_err());
        }
        let records = replay.request("records.rounds", json!({"runId":started["runId"]}));
        assert_eq!(
            records[0]["outcome"], outcome,
            "{thresholds}: {stop}; {records}"
        );
        replay.shutdown();
    }
}
