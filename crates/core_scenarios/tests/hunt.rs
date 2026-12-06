//! 定点回放。眨眼取自 `blink_40_seed.json`，反查保护取自 `tid_and_hunt_golden.json`。
#[path = "hunt/qq.rs"]
mod qq;
#[path = "hunt/replay.rs"]
mod replay;

use controller_port::{HatDir, SwitchButton};
use replay::{Replay, corpus, golden_seed};
use serde_json::{Value, json};

const SPECIES: u32 = 483;

fn config(groups: Vec<Value>) -> Value {
    json!({"target":{"species":SPECIES,"groups":groups},"seedConfigId":"config_hunt_replay.json",
        "range":64,"maxWait":100000,"start":"capture","loop":{"kind":"infinite"},
        "delay":{"strategy":"last","base":8,"nextEstimate":8,"window":5},
        "shinyThresholdSec":0,"reverseWindow":4,
        "scripts":{"seed":"seed.txt","shiny":"shiny.txt","reverse":"reverse.txt","escape":"escape.txt"}})
}

#[test]
fn same_seed_zero_candidates_breaks_after_three_rounds() {
    let corpus = corpus();
    let seed = golden_seed(&corpus);
    let mut replay = Replay::new(
        |image, path, _| {
            assert_eq!((image.width(), path), (64, OcrPath::DetRec));
            String::new()
        },
        |_| {},
    );
    let mut config = config(vec![json!({"ivMin": [31, 31, 31, 31, 31, 31]})]);
    config["scripts"]["reverse"] = Value::Null;
    let run = replay.request("hunt.start", json!({"config":config}));
    let run_id = &run["runId"];
    let mut fence = replay.reports().len();
    for round in 1..=3 {
        replay.event("round.started", |e| e["summary"]["round"] == round);
        if round > 1 {
            // 两次重开均经真实脚本发送 ZL，然后回到同一组眼睛时序。
            replay.release_after(fence, |r| r.buttons == [SwitchButton::Zl]);
        }
        replay.capture(round, &corpus);
        fence = replay.reports().len();
    }
    let stop = replay.event("run.stopped", |_| true);
    assert_eq!(stop["report"]["code"], "sameSeedNoCandidate", "{stop}");
    assert_eq!(stop["report"]["round"], 3);
    let summaries = replay.request("records.rounds", json!({"runId":run_id}));
    assert_eq!(summaries.as_array().unwrap().len(), 3);
    for summary in summaries.as_array().unwrap() {
        assert_eq!(summary["seed0"], format!("{:016X}", seed.0));
        assert_eq!(summary["seed1"], format!("{:016X}", seed.1));
        assert_eq!(summary["outcome"], "noCandidate");
    }
    assert_eq!(
        replay
            .reports()
            .iter()
            .filter(|r| r.buttons == [SwitchButton::Zl])
            .count(),
        2
    );
    replay.shutdown();
}

use arbiter::Clock;
use bdsp_rng::{
    SeedPair64,
    generator::{Lead, ScanRange, StaticRequest, StaticRow, TrainerProfile, generate_static},
    species::{CHARACTERISTICS, NATURES, encounter},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use vision_ops::ocr::OcrPath;

fn rows(seed: SeedPair64) -> Vec<StaticRow> {
    let profile = TrainerProfile::default();
    generate_static(
        &StaticRequest {
            seed,
            range: ScanRange {
                initial_adv: 0,
                extra_adv: 25_000,
                offset: 0,
            },
            encounter: *encounter(SPECIES as u16, profile.version).unwrap(),
            profile,
            lead: Lead::None,
        },
        &[],
        None,
    )
    .unwrap()
}

fn exact(row: &StaticRow) -> Value {
    json!({"ivMin":row.ivs,"ivMax":row.ivs})
}

fn assert_frozen(summary: &Value, delay: u64, target: &StaticRow) {
    assert_eq!(summary["frozen"]["delay"], delay, "{summary}");
    assert_eq!(
        summary["frozen"]["target"]["groups"][0]["ivMin"],
        json!(target.ivs),
        "{summary}"
    );
}

fn run_reverse(
    replay: &mut Replay,
    round: u32,
    anchor: u64,
    target: &StaticRow,
    delay: u64,
    read: &mpsc::Receiver<(OcrPath, u32, usize)>,
) -> usize {
    let progress = replay.event("progress", |event| event["progress"]["round"] == round);
    assert_eq!(
        progress["progress"]["targetAdv"], target.advances,
        "{progress}"
    );
    assert_eq!(progress["progress"]["triggerAdv"], target.advances - delay);
    let before = replay.reports().len();
    let eta = progress["progress"]["etaMs"].as_f64().unwrap();
    assert_eq!(replay.clock.now_ms(), anchor);
    replay.clock.tick_to(anchor + eta.ceil() as u64);
    let after_shiny = replay.release_after(before, |r| r.buttons == [SwitchButton::A]);
    // 两条新对话相距 300 ms，低于判闪阈值。第二条必须在第一条识别后才发布。
    replay.event("phase", |event| event["label"] == "测量对话判闪间隔");
    replay.clock.observed_reads(3);
    replay.frame(replay.clock.now_ms() + 20, 4);
    assert_eq!(read.recv_timeout(replay::WAIT).unwrap().0, OcrPath::DetRec);
    replay.clock.observed_reads(3);
    replay.frame(replay.clock.now_ms() + 300, 5);
    assert_eq!(read.recv_timeout(replay::WAIT).unwrap().0, OcrPath::DetRec);
    let reverse = replay.pressed_index(after_shiny, |r| r.buttons == [SwitchButton::X]);
    replay.frame(replay.clock.now_ms(), 2);
    let after_reverse = replay.release_after(reverse, |r| r.buttons == [SwitchButton::X]);
    for width in 11..=12 {
        let (path, observed, _) = loop {
            let sample = read.recv_timeout(replay::WAIT).unwrap();
            if sample.0 != OcrPath::DetRec {
                break sample;
            }
        };
        assert_eq!((path, observed), (OcrPath::RecOnly, width));
    }
    replay.release_after(after_reverse, |r| r.hat == HatDir::Right);
    replay.clock.observed_reads(2);
    replay.frame(replay.clock.now_ms() + 130, 3);
    let mut bytes = 0;
    for width in 13..=18 {
        let (path, observed, fence) = read.recv_timeout(replay::WAIT).unwrap();
        assert_eq!((path, observed), (OcrPath::RecOnly, width));
        bytes = fence;
    }
    bytes
}

#[test]
fn normal_reverse_freezes_filter_then_shiny_reverse_stops_without_more_bytes() {
    let corpus = corpus();
    let rows = rows(golden_seed(&corpus));
    let ordinary = &rows[22];
    let shiny = rows.iter().skip(30).find(|r| r.shiny != 0).unwrap();
    assert_eq!(ordinary.shiny, 0);
    let observed = [ordinary.clone(), shiny.clone()];
    let ocr_round = Arc::new(AtomicUsize::new(0));
    let current = ocr_round.clone();
    let (ocr_tx, ocr_rx) = mpsc::channel();
    let local = qq::LocalQq::new();
    let (toast_tx, toast_rx) = mpsc::channel();
    let mut replay = Replay::new(
        move |image, path, serial| {
            let width = image.width();
            let row = &observed[current.load(Ordering::Relaxed)];
            let text = match (path, width) {
                (OcrPath::DetRec, 64) => String::new(),
                (OcrPath::DetRec, 10) if image.bytes()[0] == 140 => "出现了！".into(),
                (OcrPath::DetRec, 10) => "去吧".into(),
                (OcrPath::RecOnly, 11) => NATURES[row.nature as usize].into(),
                (OcrPath::RecOnly, 12) => CHARACTERISTICS[row.characteristic as usize].into(),
                (OcrPath::RecOnly, 13) => format!("HP 1/{}", row.stats[0]),
                (OcrPath::RecOnly, 14..=18) => row.stats[(width - 13) as usize].to_string(),
                _ => panic!("意外 OCR 路径与裁剪 {path:?}，宽 {width}"),
            };
            ocr_tx
                .send((path, width, serial.writes().iter().map(Vec::len).sum()))
                .unwrap();
            text
        },
        |options| local.configure(options, toast_tx),
    );
    replay.request("notify.saveSettings", json!({"enabled":true}));
    replay.request("notify.saveQqSettings", json!({"appId":"fixture","secret":"fixture-secret","enabled":true,"attachImage":true,"onStopped":false}));
    let target = &rows[ordinary.advances as usize - 2];
    let next_target = &rows[shiny.advances as usize - 2];
    let later = &rows[shiny.advances as usize + 20];
    let mut config = config(vec![exact(target)]);
    config["range"] = json!(later.advances + 1);
    config["escapeContinue"] = json!(true);
    config["shinyThresholdSec"] = json!(3.5);
    let run = replay.request("hunt.start", json!({"config":config}));
    let run_id = &run["runId"];
    let first = replay.event("round.started", |_| true);
    assert_frozen(&first["summary"], 8, target);
    config["target"]["groups"] = json!([exact(next_target), exact(later)]);
    replay.request("hunt.saveConfig", json!({"config":config}));
    let anchor = replay.capture(1, &corpus);
    run_reverse(&mut replay, 1, anchor, target, 8, &ocr_rx);
    let estimate = replay.event("delay.estimate", |e| e["reason"] == "reverse");
    assert_eq!(estimate["nextEstimate"], 10);
    let second = replay.event("round.started", |e| e["summary"]["round"] == 2);
    assert_frozen(&second["summary"], 10, next_target);
    let records = replay.request("records.rounds", json!({"runId":run_id}));
    let old = records
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["round"] == 1)
        .unwrap();
    assert_frozen(old, 8, target);
    assert_eq!(old["actualDelay"], 10);
    assert_eq!(old["outcome"], "notShiny");
    let reports = replay.reports();
    let restart = reports
        .iter()
        .position(|r| r.buttons == [SwitchButton::Zl])
        .unwrap_or(reports.len());
    replay.release_after(restart, |r| r.buttons == [SwitchButton::Zl]);
    ocr_round.store(1, Ordering::Relaxed);
    let anchor = replay.capture(2, &corpus);
    let fence = run_reverse(&mut replay, 2, anchor, next_target, 10, &ocr_rx);
    let estimate = replay.event("delay.estimate", |e| e["reason"] == "reverse");
    assert_eq!(estimate["nextEstimate"], 12);
    let stop = replay.event("run.stopped", |_| true);
    let report = &stop["report"];
    assert_eq!(report["code"], "reverseGuard", "{report}");
    assert_eq!(report["round"], 2);
    assert_eq!(report["framePreserved"], true);
    assert_eq!(report["inputsStopped"], true);
    let samples = replay.request("hunt.delaySamples", json!({"species":SPECIES}));
    assert_eq!(samples["rows"][0]["candidates"], json!([12]), "{samples}");
    assert_eq!(samples["rows"][1]["candidates"], json!([10]), "{samples}");
    // 设备观察器可能先于 run.stopped 发布空闲。终态读取不依赖这两个事件的先后。
    if replay.request("app.activity", json!({}))["busy"] != false {
        replay.event("app.activity", |e| e["activity"]["busy"] == false);
    }
    let toast = toast_rx.recv_timeout(replay::WAIT).unwrap();
    assert_eq!(toast.run_id, run_id.as_str().unwrap());
    assert_eq!(toast.status, notifier::TerminalStatus::ProtectedStop);
    assert_eq!(toast.code, "reverseGuard");
    local.receive("/auth/app/getAppAccessToken");
    let text = local.receive("/api/v2/users/player/messages").json();
    assert_eq!(text["msg_type"], 0);
    assert!(text["content"].as_str().unwrap().contains(&toast.title));
    let prepare = local.receive("/api/v2/users/player/upload_prepare").json();
    assert_eq!(prepare["file_name"], "notification.png");
    let png = local.receive("/png").body;
    assert_eq!(prepare["file_size"], png.len().to_string());
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let frame = vision_ops::pixel::decode_image(&png).unwrap();
    assert_eq!((frame.width(), frame.height()), (64, 64));
    assert_eq!(&frame.bytes()[(26 * 4)..(27 * 4)], &[29, 73, 127, 255]);
    local.receive("/api/v2/users/player/upload_part_finish");
    local.receive("/api/v2/users/player/files");
    let media = local.receive("/api/v2/users/player/messages").json();
    assert_eq!(
        media,
        json!({"msg_type":7,"media":{"file_info":"scene-png"}})
    );
    for _ in 0..2 {
        replay.request("task.stop", json!({"runId":run_id}));
        assert_eq!(
            replay.core.core_snapshot().terminal.data.as_ref(),
            Some(&toast)
        );
    }
    local.assert_no_repeat();
    assert!(toast_rx.try_recv().is_err());
    assert_eq!(
        replay.serial.writes().iter().map(Vec::len).sum::<usize>(),
        fence,
        "保护边界后的串口输出必须为 0 字节"
    );
    replay.shutdown();
}
