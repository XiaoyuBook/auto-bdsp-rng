//! 定点回放。眨眼取自 `blink_40_seed.json`，反查保护取自 `tid_and_hunt_golden.json`。
#[path = "hunt/qq.rs"]
mod qq;
#[path = "hunt/replay.rs"]
mod replay;

use bdsp_core_gateway::GatewayEventEnvelope;
use controller_port::{HatDir, SwitchButton};
use replay::{Replay, corpus, full_hunt_config, golden_seed};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const SPECIES: u32 = 483;

fn config(groups: Vec<Value>) -> Value {
    full_hunt_config(
        json!({"target":{"species":SPECIES,"groups":groups},"wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "range":64,"maxWait":100000,"start":"capture","loop":{"kind":"infinite"},
        "delay":{"strategy":"last","base":8,"nextEstimate":8,"window":5},
        "shinyThresholdSec":0,"reverseWindow":4,
        "scripts":{"seed":"seed.txt","shiny":"shiny.txt","reverse":"reverse.txt","escape":"escape.txt"}}),
    )
}

fn builtin_scripts(options: &mut bdsp_core_gateway::GatewayOptions) {
    options.scripts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
}

#[test]
fn invalid_selected_advance_is_rejected_before_any_button() {
    let replay = Replay::new(|_, _, _| String::new(), builtin_scripts);
    let mut setup = config(vec![json!({})]);
    for (advance, reason) in [
        ("录屏.txt", "_目标帧数"),
        ("不存在的过帧脚本.txt", "文件不存在"),
    ] {
        setup["scripts"] = json!({"shiny":"红圣菇.txt", "advance":advance});
        let before = replay.reports().len();
        let error = replay
            .core
            .request("hunt.start", json!({"config":setup}))
            .unwrap_err();
        assert!(
            error.message.contains("过帧脚本") && error.message.contains(reason),
            "{error:?}"
        );
        assert_eq!(replay.reports().len(), before);
    }
    replay.shutdown();
}

#[test]
fn missing_advance_requires_wait_covering_the_whole_search() {
    // SPEC-05：原反例为上限 60、最大等待 50，锁定 59 后才发现没有过帧脚本。
    // 预检与启动必须在采集和保活之前拒绝，等于搜索上限就能原地等到目标。
    for wait in [50, 59, 60, 61] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let samples = corpus();
        let mut setup = config(vec![exact(&rows(golden_seed(&samples))[60])]);
        setup["range"] = json!(60);
        setup["maxWait"] = json!(wait);
        setup["scripts"] = json!({"shiny":"shiny.txt"});
        let payload = json!({"config":setup});
        let before = replay.reports().len();
        let check = replay.request("hunt.preflight", payload.clone());
        let item = check["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "advance")
            .unwrap();
        assert_eq!(item["required"], wait < 60, "{item}");
        if wait < 60 {
            assert_eq!(item["status"], "missing");
            let error = replay.core.request("hunt.start", payload).unwrap_err();
            assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
            assert!(error.message.contains("最大等待") && error.message.contains("搜索上限"));
            assert_eq!(replay.reports().len(), before);
        } else {
            replay.request("hunt.start", payload);
            replay.capture(1, &samples);
            replay.event("phase", |e| e["phase"] == "waitTrigger");
            replay.core.emergency_stop();
        }
        replay.shutdown();
    }
}

#[test]
fn spec02_empty_slot_covers_wait_and_the_transition_boundary_before_any_input() {
    // SPEC-02/05：即使最大等待覆盖整张表，过场前仍需能把剩余推进压到预留以内。
    for (reserve, delay, flash, blocked) in [
        (10, 0, 0, true),
        (59, 0, 0, true),
        (60, 0, 0, false),
        (0, 0, 0, false),
        (10, 30, 19, true),
        (10, 30, 20, false),
        (10, 50, 0, false),
        (10, 0, 60, false),
    ] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let transition = save_transition(&mut replay, false, json!({}));
        let mut setup = config(vec![exact(&rows(golden_seed(&corpus()))[59])]);
        setup["range"] = json!(60);
        setup["maxWait"] = json!(60);
        setup["loop"] = json!({"kind":"once"});
        setup["transitionConfigId"] = transition["id"].clone();
        setup["transitionReserve"] = json!(reserve);
        setup["delay"] = json!({"strategy":"fixed","base":delay,"nextEstimate":delay,"window":5});
        setup["scripts"] = json!({"shiny":"shiny.txt","transition":"transition.txt"});
        if flash > 0 {
            replay.request(
                "scripts.save",
                json!({"path":"shiny.txt","text":format!("_闪帧 = {flash}\nA 100")}),
            );
        }
        let before = replay.reports();
        let payload = json!({"config":setup});
        let check = replay.request("hunt.preflight", payload.clone());
        let item = check["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "advance")
            .unwrap();
        assert_eq!(
            item["required"], blocked,
            "{reserve}/{delay}/{flash} {item}"
        );
        if blocked {
            let error = replay.core.request("hunt.start", payload).unwrap_err();
            assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
            assert!(error.message.contains("过场预留") && error.message.contains("过帧脚本"));
            assert_eq!(replay.reports(), before);
        } else {
            assert!(
                check["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| item["status"] != "missing"),
                "{check}"
            );
        }
        replay.shutdown();
    }
}

#[test]
fn spec05_advance_declaration_is_required_independently_of_active_switches() {
    // SPEC-05/09：最外层目标声明始终必需，过场和换队首只决定是否校验各自的开关。
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let transition = save_transition(&mut replay, false, json!({}));
    let mut setup = config(vec![json!({"height":[0,254]})]);
    setup["transitionConfigId"] = transition["id"].clone();
    setup["syncNature"] = json!("固执");
    setup["start"] = json!("script");
    setup["scripts"] = json!({"seed":"seed.txt", "advance":"advance.txt", "shiny":"shiny.txt", "transition":"transition.txt"});
    for (wait, reserve) in [(1, 0), (1, 10), (100_000, 0), (100_000, 10)] {
        setup["maxWait"] = json!(wait);
        for mode in ["off", "sync", "noSync"] {
            let passed = reserve > 0;
            let switch = mode != "off";
            setup["transitionReserve"] = json!(reserve);
            setup["syncMode"] = json!(mode);
            for (text, blocked) in [
                (
                    "$地下过帧=1\n$精灵切换开关=0\nIF $地下过帧\n_目标帧数=100\nENDIF",
                    true,
                ),
                (
                    "$精灵切换开关=0\nIF $精灵切换开关==0\n_目标帧数=100\nENDIF",
                    true,
                ),
                (
                    "_目标帧数=100\n$地下过帧=1\nIF $地下过帧\n$精灵切换开关=0\nENDIF",
                    switch,
                ),
                (
                    "_目标帧数=1000\nIF _目标帧数>300\n$精灵切换开关=0\nENDIF",
                    switch,
                ),
                ("$精灵切换开关=0\n_目标帧数=[5][$精灵切换开关]", true),
                ("_目标帧数=100\n$精灵切换开关=0\n$地下过帧=-1+5", passed),
                (
                    "_目标帧数=100\n$精灵切换开关=0\nFUNC 补帧\n$地下过帧+=1\nENDFUNC",
                    passed,
                ),
                (
                    "_目标帧数=100\n$精灵切换开关=0\nFUNC 补帧\n$地下过帧=+ 001\nENDFUNC",
                    false,
                ),
                ("_目标帧数=100\n$精灵切换开关=0\n$精灵切换开关=+0+2", switch),
                ("_目标帧数=100\n$精灵切换开关=0", false),
            ] {
                replay.request(
                    "scripts.save",
                    json!({"path":"advance.txt","text":format!("{text}\nA 1")}),
                );
                let before = replay.reports();
                let payload = json!({"config":setup});
                let check = replay.request("hunt.preflight", payload.clone());
                let item = check["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|i| i["id"] == "advance")
                    .unwrap();
                assert_eq!(
                    item["status"],
                    if blocked { "missing" } else { "ok" },
                    "{text} {mode} {reserve}: {item}"
                );
                if blocked {
                    let error = replay.core.request("hunt.start", payload).unwrap_err();
                    assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
                    assert!(error.message.contains("过帧脚本"), "{error:?}");
                    assert!(
                        error.message.contains(item["why"].as_str().unwrap()),
                        "{error:?}"
                    );
                }
                assert_eq!(replay.reports(), before);
            }
        }
    }
    replay.shutdown();
}

#[test]
fn spec09_only_an_otherwise_reachable_lead_switch_explains_the_empty_search() {
    // SPEC-09/17：B2.3 收窄到 0..=1，当前表的 2 不在窗口。只有另一表的 0 仍可达时
    // 才提示需要换队首，关闭同步或 Delay 已将其推成负帧时不能误导玩家补脚本。
    for (mode, delay, blocked) in [("noSync", 0, true), ("noSync", 2, false), ("off", 0, false)] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let setup = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"natures":["冷静"],"height":[0,254]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"capture","range":1,"maxWait":500,
            "syncMode":mode,"syncNature":"固执","loop":{"kind":"once"},
            "delay":{"strategy":"fixed","base":delay,"nextEstimate":delay,"window":5},"shinyThresholdSec":0,
            "scripts":{"shiny":"shiny.txt"}
        }));
        replay.request("hunt.start", json!({"config":setup}));
        replay.capture(1, &corpus());
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["code"], "noCandidate", "{stop}");
        let detail = stop["report"]["detail"].as_str().unwrap();
        assert_eq!(
            detail.contains("换队首") && detail.contains("过帧脚本"),
            blocked,
            "{mode} {delay} {detail}"
        );
        assert!(
            replay.reports()[replay.capture_fence..]
                .iter()
                .all(|r| r.buttons.is_empty())
        );
        replay.shutdown();
    }
}

#[test]
fn spec09_new_body_filter_reuses_only_the_frozen_scripts_executable_paths() {
    // SPEC-05/09/21：首轮单表只需推进量。保存筛选后第二轮增加同步表，冻结脚本缺少
    // 换队首开关，不能让另一表的 0 抢占可直接执行的 2。
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let text = "_目标帧数=100\nB (_目标帧数+1)";
    replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
    let mut setup = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"natures":["冷静"]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"capture","range":250,"maxWait":500,
        "syncMode":"noSync","syncNature":"固执","loop":{"kind":"count","count":2},
        "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},"shinyThresholdSec":0,
        "scripts":{"advance":"advance.txt","seed":"seed.txt","shiny":"shiny.txt"}
    }));
    replay.request("hunt.start", json!({"config":setup}));
    let mut fence = replay.reports().len();
    for round in 1..=2 {
        let start = replay.event("round.started", |e| e["summary"]["round"] == round);
        let height = &start["summary"]["frozen"]["target"]["groups"][0]["height"];
        if round == 1 {
            assert!(height.is_null(), "{start}");
            setup["target"]["groups"][0]["height"] = json!([0, 254]);
            replay.request("hunt.saveConfig", json!({"config":setup}));
        } else {
            assert_eq!(height, &json!([0, 254]), "{start}");
            replay.release_after(fence, |r| r.buttons == [SwitchButton::Zl]);
        }
        replay.capture(round, &corpus());
        let lock = replay.event("target.locked", |_| true);
        assert_eq!(lock["candidate"]["adv"], 2, "{lock}");
        assert_eq!(lock["candidate"]["syncSource"], "no_sync");
        replay.event("progress", |_| true);
        replay.clock.tick_to(replay.last_blink_ms + 2036);
        fence = replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::A]);
    }
    assert_eq!(
        replay.event("run.stopped", |_| true)["report"]["code"],
        "completed"
    );
    let reports = replay.reports();
    assert!(!reports.iter().any(|r| r.buttons.contains(&SwitchButton::B)));
    assert_eq!(
        reports
            .iter()
            .filter(|r| r.buttons == [SwitchButton::A])
            .count(),
        2
    );
    replay.shutdown();
}

#[test]
fn spec09_empty_slot_preserves_the_executable_candidate_in_the_current_table() {
    // SPEC-09/17/21：B2.3 的同步表 0 需换队首，非同步表 2 可直接撞闪。停用同步的同一 Seed 作对照。
    for mode in ["noSync", "off"] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let setup = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"natures":["冷静"],"height":[0,254]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"capture","range":250,"maxWait":500,
            "syncMode":mode,"syncNature":"固执","loop":{"kind":"once"},
            "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},"shinyThresholdSec":0,
            "scripts":{"shiny":"shiny.txt"}
        }));
        replay.request("hunt.start", json!({"config":setup}));
        replay.capture(1, &corpus());
        let locked = replay.event("target.locked", |_| true);
        assert_eq!(locked["candidate"]["adv"], 2, "{locked}");
        if mode == "noSync" {
            assert_eq!(locked["candidate"]["syncSource"], "no_sync");
        }
        replay.event("progress", |_| true);
        replay.clock.tick_to(replay.last_blink_ms + 2036);
        replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::A]);
        assert_eq!(
            replay.event("run.stopped", |_| true)["report"]["code"],
            "completed"
        );
        replay.shutdown();
    }
}

// SPEC-03/SPEC-10：普通校正与原地补救都使用测种模板，无需过场脚本或过场配置。
fn enable_noisy_correction(replay: &Replay, setup: &Value) {
    let list = replay.request("config.listSeed", json!({}));
    let mut template = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == setup["seedConfigId"])
        .unwrap()
        .clone();
    template["onePkNpc"] = json!(true);
    template["advanced"] =
        json!({"timelineNpc":0,"pokemonNpc":1,"timeDelay":3.2,"advanceDelay":5,"advanceDelay2":3});
    replay.request(
        "config.saveSeed",
        json!({"mode":"update","config":template}),
    );
}

#[test]
fn noisy_correction_is_required_again_after_successful_rescue() {
    // SPEC-03/10：普通模板开启 1 PK NPC，模拟校正超时、原地补救又测得同一 Seed。
    // 40 眨只提供线性起点，不能继承先前的校正状态或直接按线性时钟撞闪。
    for attempts in [1, 2] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let samples = corpus();
        let mut setup = config(vec![exact(&rows(golden_seed(&samples))[60])]);
        setup["loop"] = json!({"kind":"once"});
        setup["scripts"] = json!({"shiny":"shiny.txt"});
        setup["correction"]["attempts"] = json!(attempts);
        setup["correction"]["onFail"] = json!("reseed");
        enable_noisy_correction(&replay, &setup);
        replay.request("hunt.start", json!({"config":setup}));
        for _ in 0..2 {
            replay.capture(1, &samples);
            let phase = replay.event("phase", |e| {
                matches!(
                    e["phase"].as_str(),
                    Some("correction" | "waitTrigger" | "shiny")
                )
            });
            assert_eq!(phase["phase"], "correction");
            // SPEC-10：同一阶段连续超时时网关会合并相同的 0/20，按每次实际进入等待推进时钟。
            replay.event("capture.progress", |e| e["total"] == 20 && e["done"] == 0);
            for _ in 0..attempts {
                replay.clock.tick_to(replay.clock.now_ms() + 600_001);
            }
        }
        // SPEC-10：补救只给一次，第二次耗尽不得再开启第三次 40 眨。
        assert_eq!(
            replay.event("run.stopped", |_| true)["report"]["code"],
            "missedTrigger"
        );
        assert!(
            !replay
                .reports()
                .iter()
                .any(|r| r.buttons == [SwitchButton::A])
        );
        replay.shutdown();
    }
}

// SPEC-03/SPEC-10：普通校正首次超时，原地补救测回同一颗 Seed，第二次校正必须建立新的 Timeline。
// 返回本次运行编号和从末眨计算的单调触发毫秒，停在首键前 1 ms，便于逐项核对停止边界。
fn rescue_until_trigger(replay: &mut Replay) -> (Value, u64) {
    let samples = corpus();
    let ivs = [31, 22, 31, 25, 27, 31];
    let mut setup = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"capture","range":295,"maxWait":295,
        "transitionReserve":0,"shinyThresholdSec":0,"scripts":{"shiny":"shiny.txt"},
        "delay":{"strategy":"fixed","base":15,"nextEstimate":15,"window":5}
    }));
    setup["correction"]["attempts"] = json!(1);
    setup["correction"]["onFail"] = json!("reseed");
    setup["correction"]["reseedAttempts"] = json!(1);
    enable_noisy_correction(replay, &setup);
    let run = replay.request("hunt.start", json!({"config":setup}));
    replay.capture(1, &samples);
    let first = replay.event("search.snapshot", |_| true);
    let SeedPair64(seed0, seed1) = golden_seed(&samples);
    assert_eq!(
        first["snapshot"]["seed"],
        json!({"seed0":format!("{seed0:016X}"),"seed1":format!("{seed1:016X}")})
    );
    assert_eq!(first["snapshot"]["lockedAdv"], 295);
    replay.event("capture.progress", |e| {
        e["mode"] == "correction" && e["total"] == 20 && e["done"] == 0
    });
    replay.clock.tick_to(replay.clock.now_ms() + 600_001);
    replay.event("phase", |e| e["phase"] == "reseed" && e["round"] == 1);
    replay.capture(1, &samples);
    let rescued = replay.event("search.snapshot", |_| true);
    assert_eq!(rescued["snapshot"]["seed"], first["snapshot"]["seed"]);
    assert_eq!(rescued["snapshot"]["lockedAdv"], 295);
    let measured = feed_correction(replay, 20);
    replay.event("phase", |e| e["phase"] == "waitTrigger");
    let progress = replay.event("progress", |_| true);
    let p = &progress["progress"];
    assert_eq!(p["baseAdv"], 217);
    assert_eq!(p["targetAdv"], 295);
    assert_eq!(p["triggerAdv"], 280);
    assert!(p["advPerSec"].is_null());
    // SPEC-03：archive/pyside6@5d926c9 的 ProjectXsTimelineAdvanceCounter 从 Adv 217 走到 280
    // 用时 53.033 s，含白屏 3.2 s、1 只宝可梦、补偿 5 和 3 帧。期望值独立于生产时钟。
    let due = measured + 53_033;
    assert!(
        (p["etaMs"].as_f64().unwrap() - (due - replay.clock.now_ms()) as f64).abs() < 0.001,
        "{p}"
    );
    replay.clock.tick_to(due - 1);
    let edge = replay.event("progress", |_| true);
    assert_eq!(edge["progress"]["currentAdv"], 279);
    assert!(
        (edge["progress"]["etaMs"].as_f64().unwrap() - 1.0).abs() < 0.001,
        "{edge}"
    );
    (run["runId"].clone(), due)
}

#[test]
fn spec10_rescued_timeline_obeys_stop_and_controller_generation() {
    use controller_port::{
        ControllerError, ManualChannelState, MockEasyConTransport, SwitchReport,
    };
    for code in ["completed", "userStopped", "deviceLost"] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        // SPEC-03：记录模拟串口实际收到按键的时刻，避免把进度事件当成撞闪首键。
        let (write, received) = mpsc::channel();
        let clock = replay.clock.clone();
        replay.serial.observe_reports(move |report| {
            if *report != SwitchReport::NEUTRAL {
                let _ = write.send((clock.now_ms(), report.buttons.clone()));
            }
        });
        let (run_id, due) = rescue_until_trigger(&mut replay);
        let port = replay.core.controller_port();
        // SPEC-LOCK/SPEC-18：两次 40 眨共六次保活，第二次 20 眨再按一次。倒计时释放动作租约，仍拒绝手动接管。
        let before = replay.reports();
        assert_eq!(
            received
                .try_iter()
                .map(|(_, buttons)| buttons)
                .collect::<Vec<_>>(),
            vec![vec![SwitchButton::L]; 7]
        );
        assert_eq!(before.last(), Some(&SwitchReport::NEUTRAL));
        assert!(!port.output().lease_active);
        assert_eq!(
            port.manual_channel().set_state(ManualChannelState::Enabled),
            Err(ControllerError::Busy)
        );
        let replacement = MockEasyConTransport::new();
        match code {
            "completed" => {
                replay.clock.tick_to(due);
                replay.release_after(before.len(), |r| r.buttons == [SwitchButton::A]);
                assert_eq!(received.try_recv(), Ok((due, vec![SwitchButton::A])));
            }
            "userStopped" => {
                replay.request("task.stop", json!({"runId":run_id}));
            }
            _ => {
                // SPEC-LOCK：直接更换模拟端点，避免主动断开命令同时请求用户停止，遮蔽真实的换代原因。
                let old = port.output().connection_generation;
                let new = port
                    .connect_with("VIRTUAL-NEXT", Box::new(replacement.clone()))
                    .unwrap();
                assert_ne!(new, old);
            }
        }
        let stopped = replay.event("run.stopped", |_| true);
        let report = &stopped["report"];
        assert_eq!(report["runId"], run_id);
        assert_eq!(report["round"], 1);
        assert_eq!(report["code"], code, "{report}");
        assert_eq!(report["inputsStopped"], true);
        let history = replay.request("records.rounds", json!({"runId":run_id}));
        assert_eq!(history.as_array().unwrap().len(), 1);
        assert_eq!(
            history[0]["outcome"],
            if code == "completed" { "unknown" } else { code }
        );
        assert!(!port.output().input_locked());
        assert_eq!(port.output().report, SwitchReport::NEUTRAL);
        replay.shutdown();
        // SPEC-LOCK：正常只允许撞闪的一个 A，取消或换代后旧、新串口都不能再按键。
        assert!(received.try_recv().is_err(), "{code} 后不应出现额外输入");
        assert!(
            replacement
                .reports()
                .iter()
                .all(|r| *r == SwitchReport::NEUTRAL)
        );
    }
}

#[test]
fn spec09_both_sync_modes_use_the_bundled_six_slots() {
    for mode in ["sync", "noSync"] {
        let mut replay = Replay::new(|_, _, _| String::new(), builtin_scripts);
        // SPEC-09: 用互补收窄身高真正启用体型筛选，验证随包六槽下双表预检与撞闪启动。
        let mut setup = config(vec![json!({"height":[0,254]}), json!({"height":[255,255]})]);
        setup["target"]["species"] = json!(481);
        setup["scripts"] = json!({
            "seed":"BDSP测种.txt", "advance":"bdsp过帧.txt", "shiny":"红圣菇.txt",
            "transition":null, "reverse":null, "escape":null,
            "sync_switch":"旧切换.txt", "sync_shiny":"旧撞闪.txt"
        });
        setup["syncMode"] = json!(mode);
        setup["syncNature"] = json!(NATURES[0]);
        setup["loop"] = json!({"kind":"once"});
        setup["delay"] = json!({"strategy":"fixed","base":0,"nextEstimate":0,"window":5});
        let result = replay.request("hunt.preflight", json!({"config":setup}));
        let items = result["items"].as_array().unwrap();
        assert!(
            items.iter().all(|item| item["status"] != "missing"),
            "{result}"
        );
        assert!(
            items
                .iter()
                .all(|item| !matches!(item["id"].as_str(), Some("sync_switch" | "sync_shiny")))
        );
        replay.request("hunt.start", json!({"config":setup}));
        replay.event("round.started", |_| true);
        replay.capture(1, &corpus());
        let fence = replay.capture_fence;
        replay.clock.run_live();
        replay.event("phase", |event| event["phase"] == "shiny");
        // 红圣菇的首个物理输入是 HOME。到首键即停止回放，实机路线仍由玩家复测。
        replay.release_after(fence, |report| report.buttons == [SwitchButton::Home]);
        replay.core.emergency_stop();
        replay.shutdown();
    }
}

#[test]
fn disabled_judgment_records_unknown_with_each_round_policy() {
    for mode in ["once", "infinite"] {
        let mut replay = Replay::new(
            |image, _, _| {
                assert_eq!(image.width(), 64, "关闭判闪只允许轮前缩放 OCR");
                String::new()
            },
            |_| {},
        );
        let mut setup = config(vec![json!({})]);
        setup["loop"] = json!({"kind":mode});
        setup["scripts"] = json!({"shiny":"shiny.txt","seed":"seed.txt"});
        setup["range"] = json!(4);
        setup["delay"] = json!({"strategy":"fixed","base":0,"nextEstimate":0,"window":5});
        let run = replay.request("hunt.start", json!({"config":setup}));
        replay.event("round.started", |_| true);
        replay.capture(1, &corpus());
        replay.clock.run_live();
        if mode == "once" {
            let stop = replay.event("run.stopped", |_| true);
            assert_eq!(stop["report"]["code"], "completed");
        } else {
            replay.event("round.started", |event| event["summary"]["round"] == 2);
            replay.core.emergency_stop();
        }
        let rows = replay.request("records.rounds", json!({"runId":run["runId"]}));
        let first = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["round"] == 1)
            .unwrap();
        assert_eq!(first["outcome"], "unknown");
        replay.shutdown();
    }
}

fn dense_window(range: u64, mode: &str, both: bool) {
    use arbiter::Clock;
    use bdsp_rng::blink::{AdvAnchor, AdvanceMode, project_adv};

    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let (report_tx, report_rx) = std::sync::mpsc::channel();
    let clock = replay.clock.clone();
    replay.serial.observe_reports(move |report| {
        if report.buttons == [SwitchButton::A] {
            report_tx.send(clock.now_us()).unwrap();
        }
    });
    let mut config = config(vec![json!({})]);
    config["range"] = json!(range);
    // SPEC-05/07：稠密表只验证按实时时钟锁定和准点触发，不运行过帧脚本。
    config["maxWait"] = json!(range);
    config["loop"] = json!({"kind":"once"});
    config["delay"] = json!({"strategy":"fixed","base":0,"nextEstimate":0,"window":5});
    config["scripts"] = json!({"shiny":"shiny.txt"});
    // SPEC-07/09：单表与双表在同一批首键前跨拍。两组互补的身高范围让每帧都有两条来源，
    // 过帧留空，只有当前队首可以执行。测试仍核对真实模拟串口时间，而非只等锁定事件。
    config["syncMode"] = json!(mode);
    if mode != "off" {
        config["syncNature"] = json!("固执");
    }
    if both {
        config["target"]["groups"] = json!([{"height":[0,254]},{"height":[255,255]}]);
    }
    let events = replay.core.subscribe_events();
    replay.request("hunt.start", json!({"config":config}));
    replay.event("round.started", |_| true);
    let corpus = corpus();
    replay.capture(1, &corpus);
    let anchor = AdvAnchor {
        state: golden_seed(&corpus).into(),
        advances: 0,
        measured_at_sec: replay.last_blink_ms as f64 / 1_000.0,
        mode: AdvanceMode::Tracking { npc: 0 },
    };
    // SPEC-07: 走表覆盖全窗扫描、大表构造、选帧与真实模拟串口写入。
    replay.clock.run_live();
    let deadline = Instant::now() + Duration::from_secs(90);
    let (scans, snapshot_count, trigger, pressed_at) =
        observe_dense_window(&events, &report_rx, deadline);
    replay.core.emergency_stop();
    replay.shutdown();
    let presses = replay
        .reports()
        .iter()
        .filter(|report| report.buttons == [SwitchButton::A])
        .count();
    let actual = pressed_at.and_then(|us| project_adv(&anchor, us as f64 / 1_000_000.0));
    println!("range={range} scans={scans} trigger={trigger:?} actual={actual:?} A={presses}");
    assert_eq!(presses, 1);
    assert_eq!((scans, snapshot_count), (1, 1));
    assert_eq!(actual, trigger);
    assert!(actual.is_some());
}

// SPEC-07: 回放需要将串口按下时刻与按下前的最后一个触发事件配对。
fn observe_dense_window(
    events: &mpsc::Receiver<GatewayEventEnvelope>,
    report_rx: &mpsc::Receiver<u64>,
    deadline: Instant,
) -> (usize, usize, Option<u64>, Option<u64>) {
    let mut scans = 0;
    let mut snapshots = std::collections::HashSet::new();
    let mut missed = 0;
    let mut trigger = None;
    let mut record = |e: Value| {
        match e["type"].as_str() {
            Some("phase") if e["phase"] == "search" => scans += 1,
            Some("search.snapshot") => {
                snapshots.insert(e["snapshot"]["snapshotId"].as_str().unwrap().to_owned());
            }
            Some("progress") => trigger = e["progress"]["triggerAdv"].as_u64(),
            Some("timeline")
                if e["item"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("继续搜索同 Seed")) =>
            {
                missed += 1;
                return missed == 3;
            }
            Some("run.stopped") => return true,
            _ => {}
        }
        false
    };
    let pressed_at = loop {
        if let Ok(sample) = report_rx.try_recv() {
            // SPEC-07: 首键可能先于测试线程读到进度，先处理已入队的锁帧和触发事件。
            for message in events.try_iter() {
                record(message.event);
            }
            break Some(sample);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break None;
        }
        // 两个通道独立，视频判闪等待期间也要及时收取串口报告。
        match events.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Ok(message) => {
                if record(message.event) {
                    break report_rx.try_recv().ok();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break report_rx.try_recv().ok(),
        }
    };
    (scans, snapshots.len(), trigger, pressed_at)
}

#[test]
fn dense_window_observer_drains_queued_trigger_after_press() {
    // A 和事件队列可以同时就绪。插入任意数量的无关事件都不能遮住最终锁帧。
    for prefix in 0..=4 {
        let (event_tx, events) = mpsc::channel();
        let (report_tx, reports) = mpsc::channel();
        let send = |event: Value| {
            event_tx
                .send(
                    serde_json::from_value(json!({"sessionEpoch":"replay", "event":event}))
                        .unwrap(),
                )
                .unwrap();
        };
        for _ in 0..prefix {
            send(json!({"type":"phase", "phase":"capture"}));
        }
        send(json!({"type":"phase", "phase":"search"}));
        send(json!({"type":"search.snapshot", "snapshot":{"snapshotId":"window"}}));
        send(json!({"type":"progress", "progress":{"triggerAdv":4}}));
        send(json!({"type":"progress", "progress":{"triggerAdv":9}}));
        report_tx.send(9_000).unwrap();
        let found =
            observe_dense_window(&events, &reports, Instant::now() + Duration::from_secs(1));
        assert_eq!(found, (1, 1, Some(9), Some(9_000)));
    }
}

#[test]
fn dense_window_1500000() {
    dense_window(1_500_000, "off", false);
}

#[test]
fn dense_window_5000000() {
    dense_window(5_000_000, "off", false);
}

#[test]
fn dense_window_sync_single_and_both_leads() {
    dense_window(1_500_000, "noSync", false);
    dense_window(750_000, "sync", true);
}

#[test]
fn spec17_four_late_locks_on_one_seed_never_count_as_empty_searches() {
    // SPEC-17/31：R02 已撤回。搜索已锁定，余 2、3 帧才发现正闪帧不能缩短，连错四轮仍应按
    // 指定次数结束。未声明闪帧时，同一批目标、同一触发帧可正常等待并实际按 A。
    let samples = corpus();
    let seed = golden_seed(&samples);
    // SPEC-21：相邻两行可能共享 IV。沿用原版另算的达克莱伊 295，体型和 IV 同时筛选。
    let ivs = [31, 22, 31, 25, 27, 31];
    for remaining in [2, 3] {
        let adv = 295;
        for declared in [true, false] {
            let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
            let mut setup = config(vec![
                json!({"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}),
            ]);
            setup["target"]["species"] = json!(491);
            setup["range"] = json!(adv);
            let count = if declared { 4 } else { 1 };
            let delay = adv - remaining - if declared { 60 } else { 0 };
            setup["delay"] =
                json!({"strategy":"fixed","base":delay,"nextEstimate":delay,"window":5});
            setup["loop"] = json!({"kind":"count","count":count});
            setup["scripts"] = json!({"seed":"seed.txt","shiny":"shiny.txt"});
            if declared {
                replay.request(
                    "scripts.save",
                    json!({"path":"shiny.txt","text":"_闪帧 = 60\nA 100"}),
                );
            }
            let run = replay.request("hunt.start", json!({"config":setup}));
            let mut fence = replay.reports().len();
            for round in 1..=count {
                replay.event("round.started", |e| e["summary"]["round"] == round);
                if round > 1 {
                    replay.release_after(fence, |r| r.buttons == [SwitchButton::Zl]);
                }
                replay.capture(round, &samples);
                fence = replay.capture_fence;
                let lock = replay.event("target.locked", |_| true);
                assert_eq!(lock["candidate"]["adv"], adv);
                if !declared {
                    replay.event("progress", |_| true);
                    let due = replay.last_blink_ms + remaining as u64 * 1_018;
                    replay.clock.tick_to(due - 1);
                    assert!(
                        replay.reports()[fence..]
                            .iter()
                            .all(|r| r.buttons.is_empty())
                    );
                    replay.clock.tick_to(due);
                    replay.release_after(fence, |r| r.buttons == [SwitchButton::A]);
                }
            }
            let stop = replay.event("run.stopped", |_| true);
            assert_eq!(stop["report"]["round"], count);
            assert_eq!(
                stop["report"]["code"],
                if declared {
                    "missedTrigger"
                } else {
                    "completed"
                }
            );
            let history = replay.request("records.rounds", json!({"runId":run["runId"]}));
            assert_eq!(history.as_array().unwrap().len(), count as usize);
            for summary in history.as_array().unwrap() {
                assert_eq!(summary["seed0"], format!("{:016X}", seed.0));
                assert_eq!(summary["seed1"], format!("{:016X}", seed.1));
                assert_eq!(
                    summary["outcome"],
                    if declared { "missed" } else { "unknown" }
                );
            }
            let reports = replay.reports();
            let presses = |button| reports.iter().filter(|r| r.buttons == [button]).count();
            assert_eq!(presses(SwitchButton::A), usize::from(!declared));
            assert_eq!(presses(SwitchButton::Zl), count as usize - 1);
            replay.shutdown();
        }
    }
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
        fence = replay.capture_fence;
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

#[test]
fn zoom_is_checked_only_before_starting_a_seed_script() {
    use std::sync::{Mutex, OnceLock};

    // SPEC-01: 玩家已框眼时，首轮从原画面直接测种；脚本起步和重开均需确认并退出放大。
    for start in ["capture", "script"] {
        // 缩放 OCR 执行时单独读取生产事件，给每次观察标注实际任务、轮次和当时的串口边界。
        let journal = Arc::new(OnceLock::<Mutex<mpsc::Receiver<GatewayEventEnvelope>>>::new());
        let (probe, probes) = mpsc::channel();
        let mut replay = Replay::new(
            {
                let journal = journal.clone();
                let key = Mutex::new((Value::Null, Value::Null));
                let reads = AtomicUsize::new(0);
                move |_, _, serial| {
                    let mut key = key.lock().unwrap();
                    for event in journal.get().unwrap().lock().unwrap().try_iter() {
                        if event.event["type"] == "round.started" {
                            let summary = &event.event["summary"];
                            *key = (summary["runId"].clone(), summary["round"].clone());
                        }
                    }
                    probe.send((key.clone(), serial.reports().len())).unwrap();
                    if reads.fetch_add(1, Ordering::Relaxed) < 2 {
                        "缩放模式".into()
                    } else {
                        String::new()
                    }
                }
            },
            |_| {},
        );
        let corpus = corpus();
        let seed = golden_seed(&corpus);
        let mut settings = config(vec![json!({"ivMin": [31, 31, 31, 31, 31, 31]})]);
        settings["scripts"]["reverse"] = Value::Null;
        settings["scripts"]["transition"] = json!("旧过场脚本不存在.txt");
        settings["transitionConfigId"] = json!("旧过场模板不存在.json");
        settings["transitionReserve"] = json!(0);
        settings["start"] = json!(start);
        settings["loop"] = json!({"kind":"count","count":2});
        let seed_events = replay.core.subscribe_events();
        journal
            .set(Mutex::new(replay.core.subscribe_events()))
            .unwrap();
        let mut fence = replay.reports().len();
        let run = replay.request("hunt.start", json!({"config":settings}));
        let observe = |round| {
            let ((id, observed), boundary) = probes.recv_timeout(replay::WAIT).unwrap();
            assert_eq!(id, run["runId"]);
            assert_eq!(observed, round);
            boundary
        };
        for round in 1..=2 {
            replay.event("round.started", |e| e["summary"]["round"] == round);
            if start == "script" || round == 2 {
                if round == 1 {
                    observe(round);
                }
                let expected = if (start == "script" && round == 1) || start == "capture" {
                    replay.confirm_zoom_and_recover(fence, || {
                        observe(round);
                    })
                } else {
                    fence
                };
                replay.release_after(expected, |r| r.buttons == [SwitchButton::Zl]);
            }
            replay.capture(round, &corpus);
            if round == 1 {
                // SPEC-01: 故意把首轮快照留在队列里，直到第二轮首次缩放 OCR 已执行。
                // 直接起步时若首轮曾经探测，第一条记录就会错误地归属第 1 轮。
                let next_probe = observe(2);
                if start == "capture" {
                    assert!(
                        replay.reports()[fence..next_probe]
                            .iter()
                            .all(|r| { r.buttons.is_empty() || r.buttons == [SwitchButton::L] })
                    );
                }
                fence = next_probe;
            }
            let backfill = loop {
                let event = seed_events.recv_timeout(replay::WAIT).unwrap().event;
                if event["type"] == "capture.lastSuccessfulSeed" {
                    break event;
                }
            };
            assert_eq!(
                backfill["lastSuccessfulSeed"],
                json!({
                    "seed0":format!("{:016X}", seed.0), "seed1":format!("{:016X}", seed.1), "source":"hunt"
                })
            );
            let search = replay.event("search.snapshot", |e| e["snapshot"]["round"] == round);
            assert_eq!(search["snapshot"]["seed0"], format!("{:016X}", seed.0));
            assert_eq!(search["snapshot"]["seed1"], format!("{:016X}", seed.1));
        }
        let stopped = replay.event("run.stopped", |_| true);
        assert!(probes.try_recv().is_err(), "存在未归属预定轮次的额外 OCR");
        assert_eq!(stopped["report"]["runId"], run["runId"]);
        assert_eq!(stopped["report"]["round"], 2);
        replay.shutdown();
    }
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
    replay.event("phase", |event| event["label"] == "读取撞闪结果");
    replay.next_frame(replay.clock.now_ms() + 20, 4, "定点判闪");
    assert_eq!(read.recv_timeout(replay::WAIT).unwrap().0, OcrPath::DetRec);
    replay.next_frame(replay.clock.now_ms() + 300, 5, "定点判闪");
    assert_eq!(read.recv_timeout(replay::WAIT).unwrap().0, OcrPath::DetRec);
    let reverse = replay.pressed_index(after_shiny, |r| r.buttons == [SwitchButton::X]);
    replay.frame(replay.clock.now_ms(), 2);
    let after_reverse = replay.release_after(reverse, |r| r.buttons == [SwitchButton::X]);
    replay.next_frame(replay.clock.now_ms() + 1_010, 2, "automation-run");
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
    replay.next_frame(replay.clock.now_ms() + 2_010, 3, "automation-run");
    let mut bytes = 0;
    for width in 13..=18 {
        let (path, observed, fence) = read.recv_timeout(replay::WAIT).unwrap();
        assert_eq!((path, observed), (OcrPath::RecOnly, width));
        bytes = fence;
    }
    bytes
}

#[test]
fn spec19_reverse_evidence_keeps_its_row_in_selection_copy_and_export() {
    use bdsp_core_gateway::{GatewayError, GatewayHostPorts, HeadlessHostPorts};
    use std::path::PathBuf;

    // SPEC-19：只写回放临时目录和内存剪贴板，核对真正交给玩家的 CSV 与 TSV 字段。
    struct ExportHost(Arc<HeadlessHostPorts>, PathBuf);
    impl GatewayHostPorts for ExportHost {
        fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
            self.0.write_clipboard(text)
        }
        fn save_path(&self, _: &str) -> Result<Option<PathBuf>, GatewayError> {
            Ok(Some(self.1.clone()))
        }
        fn toast(&self, event: &notifier::TerminalEvent) -> Result<(), GatewayError> {
            self.0.toast(event)
        }
        fn secret_cipher(&self) -> Arc<dyn notifier::SecretCipher> {
            self.0.secret_cipher()
        }
    }

    let corpus = corpus();
    let rows = rows(golden_seed(&corpus));
    // SPEC-19：既要保留同 Adv 的锁定行，也要能定位只在反查中出现的偏移行。
    for actual in [20, 22] {
        let read = rows[actual].clone();
        let host = Arc::new(HeadlessHostPorts::default());
        let mut replay = Replay::new(
            move |image, path, _| match (path, image.width()) {
                (OcrPath::RecOnly, 11) => NATURES[read.nature as usize].into(),
                (OcrPath::RecOnly, 12) => CHARACTERISTICS[read.characteristic as usize].into(),
                (OcrPath::RecOnly, 13) => format!("HP 1/{}", read.stats[0]),
                (OcrPath::RecOnly, n @ 14..=18) => read.stats[(n - 13) as usize].to_string(),
                _ => String::new(),
            },
            |options| {
                options.host = Arc::new(ExportHost(
                    host.clone(),
                    options.config_dir.join("记录.csv"),
                ));
            },
        );
        let mut setup = config(vec![exact(&rows[20])]);
        setup["loop"] = json!({"kind":"once"});
        let run = replay.request("hunt.start", json!({"config":setup}));
        let id = &run["runId"];
        let anchor = replay.capture(1, &corpus);
        let progress = replay.event("progress", |_| true);
        assert_eq!(progress["progress"]["targetAdv"], 20);
        let fence = replay.reports().len();
        replay
            .clock
            .tick_to(anchor + progress["progress"]["etaMs"].as_f64().unwrap().ceil() as u64);
        let after = replay.release_after(fence, |r| r.buttons == [SwitchButton::A]);
        let reverse = replay.pressed_index(after, |r| r.buttons == [SwitchButton::X]);
        replay.frame(replay.clock.now_ms(), 2);
        let after = replay.release_after(reverse, |r| r.buttons == [SwitchButton::X]);
        replay.next_frame(replay.clock.now_ms() + 1_010, 2, "automation-run");
        replay.release_after(after, |r| r.hat == HatDir::Right);
        replay.next_frame(replay.clock.now_ms() + 2_010, 3, "automation-run");
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["code"], "completed");
        let all = replay.request(
            "records.candidates",
            json!({"runId":id,"round":1,"offset":0,"limit":10}),
        );
        assert_eq!(all["total"], 2);
        let normal = &all["rows"][0];
        let hit = &all["rows"][1];
        assert_eq!(normal["source"], "normal");
        assert_eq!(normal["id"], "1:20");
        assert_eq!(hit["source"], "reverse");
        assert_eq!(hit["adv"], actual);
        assert_ne!(normal["id"], hit["id"]);
        let snapshot = &hit["snapshotId"];
        let evidence = replay.request("records.reverseEvidence", json!({"snapshotId":snapshot}));
        assert_eq!(evidence[0]["rows"], json!([hit]));
        let row_id = format!("reverse:0:{actual}");
        assert_eq!(hit["rowId"], row_id);
        let trace = format!(
            "{row_id},reverse,,{}:reverse,unique",
            snapshot.as_str().unwrap()
        );
        for key in [
            json!({"candidateId":hit["id"]}),
            json!({"snapshotId":snapshot,"rowId":row_id}),
        ] {
            let mut query = key;
            query["runId"] = id.clone();
            query["round"] = json!(1);
            query["offset"] = json!(0);
            query["limit"] = json!(1);
            let page = replay.request("records.candidates", query.clone());
            assert_eq!(page["foundIndex"], 1);
            assert_eq!(page["rows"], json!([hit]));
            assert_eq!(replay.request("records.copy", query)["rows"], 1);
            assert!(host.clipboard().contains(&trace.replace(',', "\t")));
        }
        for (scope, expected) in [
            (
                json!({"scope":"snapshot","snapshotId":snapshot,"rowId":row_id}),
                1,
            ),
            (json!({"scope":"snapshot","snapshotId":snapshot}), 2),
            (json!({"scope":"round","runId":id,"round":1}), 2),
            (json!({"scope":"session"}), 2),
        ] {
            let saved = replay.request("records.export", scope);
            assert_eq!(saved["rows"], expected, "{saved}");
            let csv = std::fs::read_to_string(saved["path"].as_str().unwrap()).unwrap();
            assert_eq!(csv.matches(&trace).count(), 1, "{csv}");
            assert_eq!(csv.contains(",1:20,normal,"), expected == 2);
        }
        // SPEC-19 / SPEC-LOOP：删掉这一轮后，旧引用不能再取出归档行或覆盖剪贴板。
        let text = host.clipboard();
        assert_eq!(
            replay.request("records.clear", json!({"runId":id}))["cleared"],
            1
        );
        assert_eq!(
            replay.request("records.reverseEvidence", json!({"snapshotId":snapshot})),
            json!([])
        );
        assert_eq!(
            replay.request(
                "records.copy",
                json!({"snapshotId":snapshot,"rowId":row_id})
            )["rows"],
            0
        );
        assert_eq!(host.clipboard(), text);
        replay.shutdown();
    }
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
    // SPEC-19: 仅保留本轮最后一个目标；更晚目标会走逃跑续搜并跳过反查。
    config["target"]["groups"] = json!([exact(next_target)]);
    replay.request("hunt.saveConfig", json!({"config":config}));
    let anchor = replay.capture(1, &corpus);
    run_reverse(&mut replay, 1, anchor, target, 8, &ocr_rx);
    let estimate = replay.event("delay.estimate", |e| e["reason"] == "reverse");
    assert_eq!(estimate["nextEstimate"], 10);
    // SPEC-09：真实反查发布的修订必须晚于首轮冻结；第二轮吸收同一提交。
    let first_revision = first["summary"]["frozen"]["delayRevision"]
        .as_u64()
        .unwrap();
    let sample_revision = estimate["delayRevision"].as_u64().unwrap();
    assert!(sample_revision > first_revision);
    let second = replay.event("round.started", |e| e["summary"]["round"] == 2);
    assert_frozen(&second["summary"], 10, next_target);
    assert_eq!(
        second["summary"]["frozen"]["delayRevision"],
        sample_revision
    );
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
    // SPEC-19：保护停机同时提供兼容 ID 和快照引用，两个入口必须指向同一条实测证据。
    let reference = &report["candidateRefs"][0];
    let evidence = replay.request(
        "records.reverseEvidence",
        json!({"snapshotId":reference["snapshotId"],"evidenceId":reference["evidenceId"]}),
    );
    let hit = &evidence[0]["rows"][0];
    assert_eq!(hit["adv"], shiny.advances);
    assert_eq!(hit["rowId"], reference["rowId"]);
    assert_eq!(report["candidateIds"], json!([hit["id"]]));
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

// 经过真实采集线程将指定故障写入帧总线，保留其最后一张有效帧。
struct ControlledCapture(mpsc::Receiver<video_hub::VideoError>);
impl video_hub::CaptureSource for ControlledCapture {
    fn next_frame(
        &mut self,
        timeout_ms: u64,
    ) -> Result<Arc<video_hub::RawFrame>, video_hub::VideoError> {
        Err(self
            .0
            .recv_timeout(std::time::Duration::from_millis(timeout_ms))
            .unwrap_or(video_hub::VideoError::NoFrames))
    }

    fn stop(&mut self, _: u64) -> Result<(), video_hub::VideoError> {
        Ok(())
    }
}

struct FaultHost {
    takeover: Box<dyn Fn() + Send + Sync>,
    toast: mpsc::Sender<notifier::TerminalEvent>,
}
impl bdsp_core_gateway::GatewayHostPorts for FaultHost {
    fn takeover(&self) -> Result<(), bdsp_core_gateway::GatewayError> {
        (self.takeover)();
        Ok(())
    }
    fn toast(
        &self,
        event: &notifier::TerminalEvent,
    ) -> Result<(), bdsp_core_gateway::GatewayError> {
        self.toast.send(event.clone()).unwrap();
        Ok(())
    }
    fn write_clipboard(&self, _: &str) -> Result<(), bdsp_core_gateway::GatewayError> {
        Ok(())
    }
    fn save_path(
        &self,
        _: &str,
    ) -> Result<Option<std::path::PathBuf>, bdsp_core_gateway::GatewayError> {
        Ok(None)
    }
    fn secret_cipher(&self) -> Arc<dyn notifier::SecretCipher> {
        Arc::new(notifier::MemorySecretCipher::default())
    }
}

#[test]
fn video_fault_parks_controller_and_notifies_during_preparation_and_wait() {
    use controller_port::SwitchReport;
    use std::time::Instant;
    use video_hub::{FrameHub, VideoError};

    // SPEC-06: 接管时和纯倒计时时都回传真实后端故障。缓存末帧有缩放提示时才双按退出。
    for (preparing, zoomed, no_frames, home_fails) in [
        (true, false, false, true),
        (true, true, false, false),
        (false, true, false, false),
        (false, false, false, false),
        (false, true, true, false),
    ] {
        let (fault_tx, fault_rx) = mpsc::channel();
        let (toast_tx, toast_rx) = mpsc::channel();
        let fault = if no_frames {
            "连续 5 秒无新帧".to_owned()
        } else {
            "采集卡报告：测试 USB 端点掉线".into()
        };
        let inject_hub = Arc::new(std::sync::OnceLock::<Arc<video_hub::LatestFrameHub>>::new());
        let inject = {
            let hub = inject_hub.clone();
            let fault = fault.clone();
            move || {
                if !no_frames {
                    fault_tx.send(VideoError::Backend(fault.clone())).unwrap();
                }
                let hub = hub.get().unwrap();
                let deadline = Instant::now() + replay::WAIT + std::time::Duration::from_secs(1);
                while hub.hard_fault(hub.generation()).is_none() {
                    assert!(Instant::now() < deadline, "采集线程未发布故障");
                    std::thread::park_timeout(std::time::Duration::from_millis(5));
                }
            }
        };
        let inject = Arc::new(inject);
        let ocr_reports = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut replay = Replay::new(
            {
                let ocr_reports = ocr_reports.clone();
                move |image, _, serial| {
                    // 只读断流前带标记的缓存帧。OCR 回调被调用时应已写出归中。
                    assert_eq!(
                        image.bytes()[4 * (16 * 64 + 16)],
                        if preparing { 86 } else { 220 }
                    );
                    ocr_reports
                        .lock()
                        .unwrap()
                        .push(serial.reports().last().cloned());
                    // SPEC-06：已收到首个归中报文，退 HOME 前串口才掉线。保护失败不能只写日志。
                    if home_fails {
                        serial.set_disconnected(true);
                    }
                    if zoomed {
                        "缩放模式".into()
                    } else {
                        String::new()
                    }
                }
            },
            |options| {
                let inject = inject.clone();
                options.host = Arc::new(FaultHost {
                    takeover: Box::new(move || {
                        if preparing {
                            inject();
                        }
                    }),
                    toast: toast_tx,
                });
            },
        );
        inject_hub.set(replay.core.frame_hub()).ok().unwrap();
        replay
            .core
            .video_capture()
            .lock()
            .unwrap()
            .start(ControlledCapture(fault_rx), 1_000)
            .unwrap();
        replay.request("notify.saveSettings", json!({"enabled":true}));
        let corpus = corpus();
        let seed = golden_seed(&corpus);
        let wanted = rows(seed)
            .into_iter()
            .find(|row| row.advances >= 60)
            .unwrap();
        let mut settings = config(vec![exact(&wanted)]);
        settings["scripts"]["reverse"] = Value::Null;
        settings["loop"] = json!({"kind":"once"});
        let initial = replay.reports().len();
        let run = replay.request("hunt.start", json!({"config":settings}));
        let fence = if preparing {
            initial
        } else {
            replay.event("round.started", |_| true);
            let at = replay.capture(1, &corpus);
            replay.event("phase", |e| e["phase"] == "waitTrigger");
            replay.frame(at + 1, 2);
            let fence = replay.reports().len();
            inject();
            fence
        };
        let mut next = fence;
        let homes = if home_fails {
            0
        } else if zoomed {
            3
        } else {
            1
        };
        for index in 0..homes {
            let pressed =
                replay.pressed_index(next, |report| report.buttons == [SwitchButton::Home]);
            next = replay.release_after(next, |report| report.buttons == [SwitchButton::Home]);
            assert_eq!(next, pressed + 2);
            if zoomed && index < 2 {
                // SPEC-06: 双 HOME 间隔 100ms，退出缩放后等 500ms 才能单按回桌面。
                let gap = if index == 0 { 100 } else { 500 };
                replay.clock.tick_to(replay.clock.now_ms() + gap);
            }
        }
        let stop = replay.event("run.stopped", |_| true);
        let reason = stop["report"]["detail"].as_str().unwrap();
        assert!(
            reason.starts_with(&format!("视频采集硬故障：{fault}")),
            "{stop}"
        );
        assert_eq!(stop["report"]["code"], "deviceLost");
        assert_eq!(stop["report"]["runId"], run["runId"]);
        assert_eq!(stop["report"]["round"], if preparing { 0 } else { 1 });
        let toast = toast_rx.recv_timeout(replay::WAIT).unwrap();
        assert_eq!(toast.run_id, run["runId"].as_str().unwrap());
        // SPEC-06：第 0 轮和已入账轮次的弹窗、通知与重连快照都保留停机结果。串口写出并非设备确认。
        let receipt = &stop["report"]["controllerNeutral"];
        assert_eq!(
            reason.contains("返回 Switch 桌面失败"),
            home_fails,
            "{stop}"
        );
        assert_eq!(stop["report"]["inputsStopped"], true);
        assert_eq!(
            receipt["status"],
            if home_fails { "failed" } else { "unconfirmed" }
        );
        assert!(toast.detail.starts_with(reason), "{toast:?}");
        assert!(toast.detail.contains(if home_fails {
            "归中失败"
        } else {
            "归中尚未确认"
        }));
        let restored = replay.core.snapshot_bundle().events;
        let stops: Vec<_> = restored
            .iter()
            .filter(|e| e["type"] == "run.stopped")
            .collect();
        assert_eq!(stops, [&stop]);
        assert!(
            toast
                .detail
                .starts_with(&format!("视频采集硬故障：{fault}"))
        );
        let reports = replay.reports();
        assert_eq!(
            reports[fence..]
                .iter()
                .filter(|r| r.buttons == [SwitchButton::Home])
                .count(),
            homes
        );
        assert_eq!(reports[fence], SwitchReport::NEUTRAL);
        assert!(
            reports[fence..]
                .iter()
                .all(|r| *r == SwitchReport::NEUTRAL || r.buttons == [SwitchButton::Home])
        );
        assert_eq!(*ocr_reports.lock().unwrap(), [Some(SwitchReport::NEUTRAL)]);
        replay.serial.set_disconnected(false);
        replay.shutdown();
    }
}

#[test]
fn transition_correction_waits_for_the_frozen_clock() {
    replay_transition_correction(None);
    let due = [0, 1, 2].map(|count| replay_transition_correction(Some(count)));
    // SPEC-03: 同一颗 Seed、同一目标下，0、1 和 2 只的走表触发时间应各不相同。
    assert!(
        due[0] != due[1] && due[0] != due[2] && due[1] != due[2],
        "{due:?}"
    );
}

// SPEC-03：两种撞闪脚本共用同一条截取模板、保存配置、过场和送帧路径。
fn save_transition(replay: &mut Replay, noisy: bool, advanced: Value) -> Value {
    replay.frame(2, 0);
    let snapshot = replay.request("devices.captureSnapshot", json!({}));
    let rect = json!({"x":0,"y":0,"w":16,"h":16});
    let id = "config_transition_replay.json";
    let draft = replay.request("config.captureTemplate", json!({"configId":id,"rect":rect,"frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]}));
    let transition = json!({
        "id":id,"kind":"transition","roi":rect,"threshold":0.9,"npc":0,"onePkNpc":noisy,
        "advanced":advanced
    });
    replay.request(
        "config.saveSeed",
        json!({"mode":"create","templateDraftId":draft["draftId"],"config":transition}),
    );
    replay.request("devices.releaseSnapshot", json!({}));
    replay.request(
        "scripts.save",
        json!({"path":"transition.txt","text":"B 100"}),
    );
    transition
}

// archive/pyside6 BDSPXorshift.next 从黄金 Seed 第 80 次调用开始，低四位为 0/1 的位置。
// 固定观测输入，避免用待测发生器同时构造输入和校正期望。末次调用前 216，调用后 217。
const CORRECTION_BLINKS: [(u64, u8); 20] = [
    (80, 1),
    (92, 1),
    (102, 0),
    (124, 0),
    (128, 1),
    (132, 0),
    (151, 0),
    (152, 0),
    (156, 1),
    (159, 1),
    (170, 1),
    (173, 1),
    (174, 0),
    (176, 1),
    (177, 1),
    (186, 1),
    (194, 0),
    (206, 1),
    (208, 1),
    (216, 1),
];

/// SPEC-03/18：交付 7 或 20 眨，返回末次闭眼的单调毫秒。保活必须先松键才能交付下一张画面。
fn feed_transition(replay: &mut Replay, count: usize) -> u64 {
    replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::B]);
    feed_correction(replay, count)
}

// SPEC-03/SPEC-18：普通和过场校正共用观测样本，返回末眨的单调毫秒。
fn feed_correction(replay: &mut Replay, count: usize) -> u64 {
    replay.event("phase", |e| e["phase"] == "correction");
    replay.event("capture.progress", |e| {
        e["mode"] == "correction" && e["done"] == 0 && e["total"] == count
    });
    let blinks = &CORRECTION_BLINKS[..count];
    let start = replay.clock.now_ms() + 1_100;
    let mut measured = start;
    for (idx, &(adv, double)) in blinks.iter().enumerate() {
        measured = start + (adv - blinks[0].0) * 1_017;
        let reports = replay.reports().len();
        replay.next_frame(measured, 1, "automation-run");
        replay.event("capture.progress", |e| {
            e["mode"] == "correction" && e["done"] == idx + 1 && e["total"] == count
        });
        if idx == 9 {
            replay.release_after(reports, |r| r.buttons == [SwitchButton::L]);
        }
        if double == 1 {
            replay.next_frame(measured + 380, 6, "automation-run");
        }
        replay.next_frame(measured + 750, 0, "automation-run");
    }
    measured
}

#[test]
fn spec31_darkrai_adjusts_once_on_the_measured_timeline() {
    use controller_port::SwitchReport;
    // SPEC-03/31：B2.1 的固定目标 295，触发 235。与空补偿对照，禁止用生产时钟求期望。
    let text = include_str!("../../../script/达克莱伊.txt");
    assert_eq!(
        text.lines().take(4).collect::<Vec<_>>(),
        ["_闪帧 = 60", "FOR _闪帧", "WAIT 1000", "NEXT"]
    );
    for (delay, waits) in [(0, 17u64), (5, 12)] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let transition = save_transition(
            &mut replay,
            true,
            json!({"timelineNpc":0,"pokemonNpc":0,"timeDelay":0.0,"advanceDelay":delay,"advanceDelay2":0}),
        );
        replay.request("scripts.save", json!({"path":"达克莱伊.txt","text":text}));
        let ivs = [31, 22, 31, 25, 27, 31];
        let setup = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","transitionConfigId":transition["id"],
            "start":"capture","range":295,"maxWait":295,"transitionReserve":295,
            "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},"shinyThresholdSec":0,
            "scripts":{"transition":"transition.txt","shiny":"达克莱伊.txt"}
        }));
        let clock = replay.clock.clone();
        let (tx, rx) = mpsc::channel();
        replay.serial.observe_reports(move |report| {
            let _ = tx.send((clock.now_ms(), report.clone()));
        });
        replay.request("hunt.start", json!({"config":setup}));
        replay.capture(1, &corpus());
        assert_eq!(
            replay.event("target.locked", |_| true)["candidate"]["adv"],
            295
        );
        let measured = feed_transition(&mut replay, 20);
        let snapshot = replay.event("search.snapshot", |e| e["snapshot"]["kind"] == "refilter");
        assert_eq!(snapshot["snapshot"]["lockedAdv"], 295);
        replay.event("phase", |e| e["phase"] == "shiny");
        let start = measured + 750;
        assert_eq!(replay.clock.now_ms(), start);
        // 每次 WAIT 单独驱动，最后一毫秒之前不得按 HOME。多等一次也无法通过首键检查。
        for n in 1..waits {
            replay.clock.tick_to(start + n * 1000);
        }
        let home = start + waits * 1000;
        replay.clock.tick_to(home - 1);
        assert!(
            !replay
                .reports()
                .iter()
                .any(|r| r.buttons.contains(&SwitchButton::Home))
        );
        let fence = replay.reports().len();
        replay.clock.tick_to(home);
        replay.pressed_index(fence, |r| r.buttons == [SwitchButton::Home]);
        // 随包脚本后缀只有固定的 WAIT 和按键，逐个推进等待，再独立检查实际串口轨迹。
        let mut at = home;
        for line in text.lines().skip(4) {
            if let Some(ms) = line.strip_prefix("WAIT ") {
                at += ms.parse::<u64>().unwrap();
                replay.clock.tick_to(at);
            }
        }
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["code"], "completed", "{stop}");
        let mut changes = rx.try_iter().collect::<Vec<_>>();
        changes.dedup_by(|a, b| a.1 == b.1);
        let pressed = changes
            .iter()
            .filter_map(|(at, r)| r.buttons.first().map(|b| (*at, *b)))
            .collect::<Vec<_>>();
        use SwitchButton::{A, B, Home, L};
        assert_eq!(
            pressed.iter().take(7).map(|p| p.1).collect::<Vec<_>>(),
            [L, L, L, B, L, Home, Home]
        );
        assert_eq!(&pressed[5..7], &[(home, Home), (home + 140, Home)]);
        assert_eq!(
            pressed[7..].iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![A; 36]
        );
        assert_eq!(changes.last(), Some(&(at, SwitchReport::NEUTRAL)));
        replay.shutdown();
    }
}

/// 回放未勾选的线性校正，或指定只数的 20 眨校正。返回从末眨到按键的秒数。
fn replay_transition_correction(pokemon_npc: Option<u8>) -> f64 {
    use bdsp_rng::{
        Xorshift128,
        blink::{AdvAnchor, AdvanceMode, TimelineConfig, project_adv, time_to_adv_sec},
    };
    let noisy = pokemon_npc.is_some();
    let count = if noisy { 20 } else { 7 };
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut transition = save_transition(
        &mut replay,
        noisy,
        json!({"timelineNpc":1,"pokemonNpc":pokemon_npc.unwrap_or(2),"timeDelay":3.2,"advanceDelay":5,"advanceDelay2":3}),
    );
    let corpus = corpus();
    let seed = golden_seed(&corpus);
    let blinks = &CORRECTION_BLINKS[..count];
    // 噪声求解器的锚点在末眨 RNG 调用后，普通求解器的锚点在调用前。
    let base_adv = blinks.last().unwrap().0 + u64::from(noisy);
    let timeline = TimelineConfig {
        npc: 1,
        pokemon_npc: pokemon_npc.unwrap_or_default(),
        white_delay_sec: 3.2,
        advance_delay: 5,
        advance_delay_2: 3,
    };
    let mut anchor = AdvAnchor {
        state: Xorshift128::new(seed).advanced(base_adv).state(),
        advances: base_adv,
        measured_at_sec: 0.0,
        mode: if noisy {
            AdvanceMode::TimelineWithDelay(timeline)
        } else {
            AdvanceMode::Tracking { npc: 0 }
        },
    };
    let wanted = rows(seed)
        .into_iter()
        .filter(|row| row.advances >= base_adv + 51)
        .find(|row| {
            // 三种只数的回放选同一个可达目标，比较其触发时刻。
            !noisy
                || (0..=2).all(|pokemon_npc| {
                    let anchor = AdvAnchor {
                        mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                            pokemon_npc,
                            ..timeline
                        }),
                        ..anchor
                    };
                    let due = time_to_adv_sec(&anchor, row.advances).unwrap();
                    bdsp_rng::blink::project_adv(&anchor, (due * 1000.0).ceil() / 1000.0)
                        == Some(row.advances)
                })
        })
        .unwrap();
    let mut settings = config(vec![exact(&wanted)]);
    settings["scripts"]["reverse"] = Value::Null;
    // SPEC-02：范围比预留多 10 帧，启动前须具备逼近能力。已知目标恰在预留边界，不能实际运行此脚本。
    replay.request(
        "scripts.save",
        json!({"path":"advance.txt","text":"_目标帧数 = 0\nX 100"}),
    );
    settings["scripts"]["advance"] = json!("advance.txt");
    settings["scripts"]["transition"] = json!("transition.txt");
    settings["transitionConfigId"] = transition["id"].clone();
    settings["transitionReserve"] = json!(wanted.advances);
    settings["range"] = json!(wanted.advances + 10);
    settings["delay"] = json!({"strategy":"fixed","base":0,"nextEstimate":0,"window":5});
    settings["loop"] = json!({"kind":"once"});
    replay.request("hunt.start", json!({"config":settings}));
    replay.event("round.started", |_| true);
    // SPEC-03: 启动后改存所有字段，本次仍使用原勾选、原只数及原补偿。
    transition["onePkNpc"] = json!(!noisy);
    transition["advanced"] =
        json!({"timelineNpc":0,"pokemonNpc":3,"timeDelay":0.0,"advanceDelay":0,"advanceDelay2":0});
    replay.request(
        "config.saveSeed",
        json!({"mode":"update","config":transition}),
    );
    replay.capture(1, &corpus);
    let measured = feed_transition(&mut replay, count);
    anchor.measured_at_sec = measured as f64 / 1000.0;
    let due = time_to_adv_sec(&anchor, wanted.advances).unwrap() * 1000.0;
    let now = replay.clock.now_ms();
    let reports = replay.reports().len();
    let (pressed, presses) = mpsc::channel();
    let clock = replay.clock.clone();
    replay.serial.observe_reports(move |report| {
        if report.buttons == [SwitchButton::A] {
            let _ = pressed.send(clock.now_us());
        }
    });
    // SPEC-03: 末帧交付后立即请求推进，故意迟读首个进度。它必须以末帧的时刻建立等待，
    // 否则会错误地在触发前 2ms 处又等 500ms。用真实串口收到 A 的时刻投影检查触发帧。
    let tick = due.ceil() as u64;
    replay.clock.tick_to(tick - 2);
    replay.event("phase", |e| e["phase"] == "waitTrigger");
    let event = replay.event("progress", |e| {
        e["progress"]["targetAdv"] == wanted.advances
    });
    let progress = &event["progress"];
    assert_eq!(progress["baseAdv"], base_adv);
    assert_eq!(progress["advPerSec"].is_null(), noisy);
    assert!(
        (progress["etaMs"].as_f64().unwrap() - (due - now as f64)).abs() < 0.001,
        "{progress}"
    );
    // SPEC-03: 主流程在截止前必须确实计算过同一目标的剩余时间；判闪线程或上次的时钟访问不能充当确认。
    let edge = replay.event("progress", |e| {
        e["progress"]["targetAdv"] == wanted.advances && e["progress"]["round"] == 1
    });
    let remaining = edge["progress"]["etaMs"].as_f64().unwrap();
    assert!((remaining - (due - (tick - 2) as f64)).abs() < 0.001);
    assert_eq!(replay.reports().len(), reports);
    replay.clock.tick_to(tick + 2);
    replay.release_after(reports, |r| r.buttons == [SwitchButton::A]);
    let pressed_at = presses.recv_timeout(Duration::from_secs(1)).unwrap() as f64 / 1_000_000.0;
    assert_eq!(project_adv(&anchor, pressed_at), Some(wanted.advances));
    assert!((pressed_at * 1_000.0 - due).abs() <= 3.0);
    replay.event("run.stopped", |_| true);
    replay.shutdown();
    pressed_at - anchor.measured_at_sec
}

#[test]
fn spec21_characteristic_ids_win_in_both_searches_and_on_the_wire() {
    // SPEC-21/32：黄金 Seed 的 493 在 Adv 100..=102 依次为个性 26、6、26。
    // 旧文字与界面显示的编号冲突时不能取并集，否则玩家选 0 也会在 100 帧误按 A。
    for (group, matched) in [
        (
            json!({"characteristicIds":[0],"characteristics":["有一点点爱慕虚荣"]}),
            0,
        ),
        (json!({"characteristicIds":[0]}), 0),
        (
            json!({"characteristicIds":[26],"characteristics":["非常喜欢吃东西"]}),
            2,
        ),
        (json!({"characteristics":["有一点点爱慕虚荣"]}), 2),
        (json!({"characteristics":["喜欢跑步"]}), 0),
        (
            json!({"characteristicIds":[26],"characteristics":["不再使用的译名"]}),
            2,
        ),
    ] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let setup = full_hunt_config(json!({
            "target":{"species":493,"groups":[group]},"wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
            "start":"capture","range":102,"maxWait":102,"loop":{"kind":"once"},"shinyThresholdSec":0,
            "delay":{"strategy":"fixed","base":100,"nextEstimate":100,"window":5},"scripts":{"shiny":"shiny.txt"}
        }));
        replay.request("hunt.saveConfig", json!({"config":setup}));
        let saved = replay.request("hunt.getConfig", json!({}));
        assert_eq!(saved["target"]["groups"][0], group);
        replay.request("static.generate",json!({"query":{"seed0":"DE15C3C06E3C491D","seed1":"5679AE7823512BA9","initialAdv":100,"extraAdv":2,"offset":0,"species":493,"lead":"none","filter":group}}));
        let table = replay.event("static.progress", |e| e["done"] == true);
        assert_eq!(table["matched"], matched, "{group}");
        let events = replay.core.subscribe_events();
        replay.request("hunt.start", json!({"config":saved}));
        replay.capture(1, &corpus());
        replay.clock.run_live();
        let stop = replay.event("run.stopped", |_| true);
        let keys: Vec<_> = replay
            .reports()
            .into_iter()
            .flat_map(|r| r.buttons)
            .collect();
        let locks: Vec<_> = events
            .try_iter()
            .filter(|e| e.event["type"] == "target.locked")
            .map(|e| e.event["candidate"].clone())
            .collect();
        let mut expected = vec![SwitchButton::L; 3];
        if matched != 0 {
            expected.push(SwitchButton::A);
        }
        assert_eq!(keys, expected, "{group} {locks:?}");
        if matched == 0 {
            assert!(locks.is_empty());
            assert_eq!(stop["report"]["code"], "noCandidate");
        } else {
            assert_eq!(locks.len(), 1);
            assert_eq!(locks[0]["adv"], 100);
            assert_eq!(locks[0]["characteristic"], "有一点点爱慕虚荣");
            assert_eq!(locks[0]["matchedGroups"], json!([0]));
            assert_eq!(stop["report"]["code"], "completed");
        }
        replay.shutdown();
    }
}

#[test]
fn spec21_stat_bounds_block_before_seed_and_do_not_drop_other_groups() {
    // SPEC-21/9C：合法组和脚本均已就绪，第二组的非法能力值必须在发测种键、写盘之前拦截。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut cfg = full_hunt_config(json!({
        "target":{"species":493,"groups":[{}, {"statMin":[1,null,null,null,null,null],"statMax":[999,null,null,null,null,null]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","range":102,"maxWait":102,"start":"script","shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","shiny":"shiny.txt"}
    }));
    let checks = replay.request("hunt.preflight", json!({"config":cfg}));
    assert!(
        checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["required"] != true || i["status"] != "missing"),
        "{checks}"
    );
    let saved = replay.request("hunt.saveConfig", json!({"config":cfg}));
    // SPEC-21/9C：与越界能力值一样，未知的生效名称必须在测种脚本前拒绝，且不能只忽略第二组。
    for (field, group) in [
        ("能力值", json!({"statMax":[0,null,null,null,null,null]})),
        ("能力值", json!({"statMin":[1000,null,null,null,null,null]})),
        ("性格", json!({"natures":["不存在的性格"]})),
        ("个性", json!({"characteristics":["不存在的个性"]})),
    ] {
        cfg["target"]["groups"][1] = group;
        let before = replay.reports();
        let err = replay
            .core
            .request("hunt.start", json!({"config":cfg}))
            .unwrap_err();
        assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"));
        assert!(err.message.contains(field));
        assert_eq!(
            replay.request("hunt.getConfig", json!({}))["target"],
            saved["target"]
        );
        assert_eq!(replay.reports(), before);
    }
    replay.shutdown();
}

#[test]
fn spec21_hunt_keeps_late_and_overlapping_indices_beyond_the_twentieth_group() {
    // SPEC-21：固定语料的 493 在 Adv 100 只有个性 26。校验实际锁定、存档回读和手柄按键。
    for (n, all) in [(21, false), (33, false), (33, true)] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let mut groups = vec![json!({"characteristicIds":[if all {26} else {0}]}); n];
        groups[n - 1] = json!({"characteristicIds":[26]});
        let setup = full_hunt_config(json!({
            "target":{"species":493,"groups":groups},"wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
            "start":"capture","range":100,"maxWait":100,"loop":{"kind":"once"},"shinyThresholdSec":0,
            "delay":{"strategy":"fixed","base":100,"nextEstimate":100,"window":5},"scripts":{"shiny":"shiny.txt"}
        }));
        replay.request("hunt.saveConfig", json!({"config":setup}));
        let saved = replay.request("hunt.getConfig", json!({}));
        assert_eq!(saved["target"]["groups"], json!(groups));
        let events = replay.core.subscribe_events();
        let run = replay.request("hunt.start", json!({"config":saved}));
        replay.capture(1, &corpus());
        replay.clock.run_live();
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["code"], "completed");
        let locked: Vec<_> = events
            .try_iter()
            .filter(|e| e.event["type"] == "target.locked")
            .map(|e| e.event["candidate"].clone())
            .collect();
        assert_eq!(locked.len(), 1);
        let expected = if all {
            (0..n).collect::<Vec<_>>()
        } else {
            vec![n - 1]
        };
        assert_eq!(locked[0]["adv"], 100);
        assert_eq!(locked[0]["matchedGroups"], json!(expected));
        let page = replay.request(
            "records.candidates",
            json!({"runId":run["runId"],"round":1,"offset":0,"limit":1}),
        );
        assert_eq!(page["rows"][0]["matchedGroups"], json!(expected), "{page}");
        let keys: Vec<_> = replay
            .reports()
            .into_iter()
            .flat_map(|r| r.buttons)
            .collect();
        assert_eq!(
            keys,
            [
                SwitchButton::L,
                SwitchButton::L,
                SwitchButton::L,
                SwitchButton::A
            ]
        );
        replay.shutdown();
    }
}

#[test]
fn spec05_post_transition_resets_signed_underground_before_the_first_advance_press() {
    // SPEC-05：Rust 允许一元正号。出洞后同一个开关不能因为写成 +1 就误走地下脚本。
    // 实跑 40 眨、过场和 7 眨，确认过场 B 之后只有地面 X，松键归中后再回到校正。
    for initial in ["+1", "1", "-1", "+ 001"] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let transition = save_transition(&mut replay, false, json!({}));
        let text = format!(
            "_目标帧数=100\n$地下过帧={initial}\nIF $地下过帧 == 0\n X 100\nELSE\n Y 100\nENDIF"
        );
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        let ivs = [31, 22, 31, 25, 27, 31];
        let setup = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"capture","range":295,"maxWait":1,
            "transitionConfigId":transition["id"],"transitionReserve":295,
            "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},"shinyThresholdSec":0,
            "scripts":{"transition":"transition.txt","advance":"advance.txt","shiny":"shiny.txt"}
        }));
        let payload = json!({"config":setup});
        let checks = replay.request("hunt.preflight", payload.clone());
        assert!(
            checks["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == "advance" && i["status"] == "ok"),
            "{initial} {checks}"
        );
        replay.request("hunt.start", payload);
        replay.capture(1, &corpus());
        assert_eq!(
            replay.event("target.locked", |_| true)["candidate"]["adv"],
            295
        );
        let end = replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::B]);
        feed_correction(&mut replay, 7);
        replay.release_after(end, |r| r.buttons == [SwitchButton::X]);
        replay.event("phase", |e| e["phase"] == "correction");
        let buttons: Vec<_> = replay.reports()[replay.capture_fence..]
            .iter()
            .flat_map(|r| r.buttons.iter().copied())
            .collect();
        assert_eq!(buttons, [SwitchButton::B, SwitchButton::X], "{initial}");
        replay.core.emergency_stop();
        replay.shutdown();
    }
}

#[test]
fn spec09_static_size_uses_fresh_draws_after_duplicate_guaranteed_ivs() {
    // SPEC-09/21：飘飘球 3V 抽到重复位置要继续取数。不能把归档缓存的 32 槽当作随机数周期。
    // 第一组四行分别消费 34、33、32、31 个数。按 Xorshift 原始字独立复算，体重均为
    // 0x1e87a82e % 129 + 0x9f6d8eaf % 128 = 57。归档前两行回读旧字得到 116、112。
    // 第二组前 32 个数模 6 只有 0 和 4，第 33 个才有 3，回绕会永远选不出第三个槽。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    for (seed0, seed1, ivs, height, weight) in [
        (
            "8111CB9EFB320434",
            "2CC998FEDA5FE13B",
            [31, 31, 24, 9, 26, 31],
            62,
            57,
        ),
        (
            "5AA85C8274B42E64",
            "BE219F91F977A990",
            [31, 29, 8, 31, 31, 16],
            180,
            86,
        ),
    ] {
        for (wanted, count) in [(weight, 4), (116, 0)] {
            let job = replay.request("static.generate",json!({"query":{
                "seed0":seed0,"seed1":seed1,"species":425,"initialAdv":0,"extraAdv":3,"offset":0,
                "profile":{"version":"BD","tid":496,"sid":71},"lead":"none","filter":{"weight":[wanted,wanted]}
            }}));
            let done = replay.event("static.progress", |e| {
                e["done"] == true && e["jobId"] == job["jobId"]
            });
            assert!(done["error"].is_null(), "{done}");
            assert_eq!(done["matched"], count, "{seed0} weight={wanted}");
            let page = replay.request(
                "static.page",
                json!({"jobId":job["jobId"],"offset":0,"limit":4}),
            );
            let rows = page["rows"].as_array().unwrap();
            assert_eq!(rows.len(), count);
            for (adv, row) in rows.iter().enumerate() {
                assert_eq!(row["adv"], adv);
                assert_eq!(row["ivs"], json!(ivs));
                assert_eq!(row["height"], height);
                assert_eq!(row["weight"], weight);
            }
        }
    }
    replay.shutdown();
}

#[test]
fn spec06_recording_loss_hands_the_neutral_controller_to_home_before_stopping() {
    use controller_port::{MockEasyConTransport, SwitchReport};
    use video_hub::VideoError;

    // SPEC-06/20：截图键尚未按满 5 秒时断流。覆盖末帧正常、放大、玩家主动停止和手柄换代。仅视频故障且原手柄在线才退 HOME。
    for (elapsed, zoomed, cancel, replace) in [
        (2_000, false, false, false),
        (4_990, true, false, false),
        (10, false, true, false),
        (250, true, false, true),
    ] {
        let (fault, source) = mpsc::channel();
        let (read, reads) = mpsc::channel();
        let mut replay = Replay::new(
            move |image, path, _| match (path, image.width(), image.bytes()[0]) {
                (OcrPath::DetRec, 10, 140) => {
                    read.send(()).unwrap();
                    "出现了！".into()
                }
                (OcrPath::DetRec, 10, 127) => "去吧".into(),
                (OcrPath::DetRec, 64, _) if zoomed => "缩放模式".into(),
                _ => String::new(),
            },
            |_| {},
        );
        replay
            .core
            .video_capture()
            .lock()
            .unwrap()
            .start(ControlledCapture(source), 1_000)
            .unwrap();
        let corpus = corpus();
        let mut setup = config(vec![exact(&rows(golden_seed(&corpus))[60])]);
        setup["scripts"]["reverse"] = Value::Null;
        setup["loop"] = json!({"kind":"once"});
        setup["shinyThresholdSec"] = json!(1.0);
        setup["autoRecordOnShiny"] = json!(true);
        let run = replay.request("hunt.start", json!({"config":setup}));
        let anchor = replay.capture(1, &corpus);
        let progress = replay.event("progress", |_| true);
        replay
            .clock
            .tick_to(anchor + progress["progress"]["etaMs"].as_f64().unwrap().ceil() as u64);
        let fence = replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::A]);
        replay.event("phase", |e| e["label"] == "读取撞闪结果");
        replay.next_frame(replay.clock.now_ms() + 20, 4, "定点判闪");
        reads.recv_timeout(replay::WAIT).unwrap();
        replay.next_frame(replay.clock.now_ms() + 1_000, 5, "定点判闪");
        let capture = replay.pressed_index(fence, |r| r.buttons == [SwitchButton::Capture]);
        let start = replay.clock.now_ms();
        // SPEC-LOCK：松开截图键后的第二个中立包模拟 25 ms 串口写入。不能让异步析构抢占保护动作的租约。
        let (sent, received) = mpsc::channel();
        let clock = replay.clock.clone();
        let writes = AtomicUsize::new(0);
        replay.serial.observe_reports(move |r| {
            let _ = sent.send(clock.now_ms());
            if writes.fetch_add(1, Ordering::Relaxed) == 1 && *r == SwitchReport::NEUTRAL {
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        replay.clock.tick_to(start + elapsed);
        let port = replay.core.controller_port();
        assert!(port.output().automation_reserved && port.output().lease_active);
        let replacement = MockEasyConTransport::new();
        if replace {
            // SPEC-LOCK：换代先释放旧端点，不能把旧任务的退桌面动作转发给新手柄。
            let generation = port.output().connection_generation;
            assert_ne!(
                port.connect_with("VIRTUAL-NEXT", Box::new(replacement.clone()))
                    .unwrap(),
                generation
            );
        }
        if cancel {
            replay.request("task.stop", json!({"runId":run["runId"]}));
        } else {
            fault.send(VideoError::SourceLost).unwrap();
        }
        let mut expected = vec![SwitchReport::NEUTRAL];
        let mut times = vec![0u64];
        if !cancel && !replace {
            times.extend(if zoomed {
                &[0, 0, 100, 200, 300, 800, 900][..]
            } else {
                &[0, 0, 100][..]
            });
            // SPEC-06：录像松键、保护归中、每次 HOME 按 100 ms 再松开。双击间隔 100 ms，退出放大后等 500 ms。
            expected.push(SwitchReport::NEUTRAL);
            let mut before = capture + 1;
            for index in 0..if zoomed { 3 } else { 1 } {
                if index != 0 {
                    replay
                        .clock
                        .tick_to(replay.clock.now_ms() + if index == 1 { 100 } else { 500 });
                }
                before = replay.release_after(before, |r| r.buttons == [SwitchButton::Home]);
                expected.push(SwitchReport {
                    buttons: vec![SwitchButton::Home],
                    ..SwitchReport::NEUTRAL
                });
                expected.push(SwitchReport::NEUTRAL);
            }
        }
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["inputsStopped"], true, "{stop}");
        assert_eq!(&replay.reports()[capture + 1..], expected);
        assert_eq!(
            received
                .try_iter()
                .map(|at| at - start - elapsed)
                .collect::<Vec<_>>(),
            times
        );
        assert!(
            replacement
                .reports()
                .iter()
                .all(|r| *r == SwitchReport::NEUTRAL)
        );
        assert!(!port.output().input_locked());
        if !cancel && !replace {
            assert_eq!(stop["report"]["code"], "deviceLost");
            assert_eq!(stop["report"]["controllerNeutral"]["status"], "unconfirmed");
            assert!(
                stop["report"]["detail"]
                    .as_str()
                    .unwrap()
                    .contains("SOURCE_LOST")
            );
        }
        replay.shutdown();
    }
}

#[path = "../../bdsp_automation/tests/support/allocations.rs"]
pub mod allocations;
#[path = "hunt/bench.rs"]
mod bench;
