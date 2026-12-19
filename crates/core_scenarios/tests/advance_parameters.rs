//! SPEC-05/09：通过实际脚本仓库、预检和启动入口核对本轮可注入的整数声明。

#[allow(dead_code)]
#[path = "hunt/replay.rs"]
mod replay;

use replay::{Replay, full_hunt_config};
use serde_json::{Value, json};

// SPEC-05/09/31：网关冻结失败时原因在 detail，按模式检查出的声明问题在 why。
// 两个入口须指向同一槽和同一处错误，拒绝期间不能接管手柄或发测种键。
#[track_caller]
fn assert_script_blocked(replay: &Replay, config: &Value, slot: &str, reason: &str) {
    let before = replay.reports();
    let payload = json!({"config":config});
    let checks = replay.request("hunt.preflight", payload.clone());
    let item = checks["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == slot)
        .unwrap();
    assert_eq!(item["status"], "missing", "{item}");
    let detail = item.get("detail").unwrap_or(&item["why"]).as_str().unwrap();
    assert!(detail.contains(reason), "{detail}，期望含 {reason}");
    let error = replay.core.request("hunt.start", payload).unwrap_err();
    assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
    assert!(error.message.contains(detail), "{error:?}");
    let label = if slot == "advance" {
        "过帧脚本"
    } else {
        "撞闪脚本"
    };
    assert_eq!(item["label"], label);
    assert!(error.message.contains(label));
    assert_eq!(replay.reports(), before);
}

#[test]
fn spec05_and_09_condition_error_stops_before_the_switch_key() {
    use controller_port::{
        SwitchButton::{L, Zl},
        SwitchReport,
    };

    // SPEC-05/09：两个开关写入都是直接数字，普通 IF 的除法在真正换队首时执行。
    // 该组黄金行从非同步表切到同步表的 0，允许测种及保活，禁止发出过帧的 A。
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let text = "_目标帧数=10\n$精灵切换开关=0\nIF 1/0\n    $精灵切换开关=0\nENDIF\nA _目标帧数";
    replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
    let config = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"natures":["冷静"],"height":[0,254]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":250,"maxWait":500,
        "syncMode":"noSync","syncNature":"固执","loop":{"kind":"once"},
        "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},"shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
    }));
    let payload = json!({"config":config});
    let checks = replay.request("hunt.preflight", payload.clone());
    let item = checks["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "advance")
        .unwrap();
    assert_eq!(item["status"], "ok", "{item}");
    replay.request("hunt.start", payload);
    replay.release_after(0, |r| r.buttons == [Zl]);
    replay.capture(1, &replay::corpus());
    let lock = replay.event("target.locked", |_| true);
    assert_eq!(lock["candidate"]["syncSource"], "sync", "{lock}");
    assert_eq!(lock["candidate"]["adv"], 0, "{lock}");
    let stop = replay.event("run.stopped", |_| true);
    assert_eq!(stop["report"]["code"], "scriptError", "{stop}");
    let detail = stop["report"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("advance.txt:3:") && detail.contains("除数不能为 0"),
        "{detail}"
    );
    let reports = replay.reports();
    let keys: Vec<_> = reports.iter().flat_map(|r| &r.buttons).copied().collect();
    assert_eq!(keys, [Zl, L, L, L]);
    assert!(reports.len() > replay.capture_fence);
    assert!(
        reports[replay.capture_fence..]
            .iter()
            .all(|r| *r == SwitchReport::NEUTRAL)
    );
    replay.shutdown();
}

#[test]
fn spec05_preflight_and_start_agree_with_zero_reports() {
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut config = full_hunt_config(json!({
        "target":{"species":481,"groups":[{"height":[1,255]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":60,
        "syncMode":"sync","syncNature":"固执","shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
    }));
    // SPEC-05/09：先编译原文。表达式即使能算出整数，脚本中带按键的调用也必须在测种前拦截。
    let target = "_目标帧数=10\n$精灵切换开关=0";
    let teleport = "_瞬移精灵槽位=1";
    replay.request(
        "scripts.save",
        json!({"path":"lib/params.ecs","text":"FUNC 库内\n_目标帧数=1\n_瞬移精灵槽位=2\nENDFUNC"}),
    );
    for wait in [1, 60] {
        config["maxWait"] = json!(wait);
        replay.request("scripts.save", json!({"path":"shiny.txt","text":teleport}));
        let text =
            "FUNC 初始帧: INT\n    B 1\n    RETURN 10\nENDFUNC\n_目标帧数 = 初始帧()\nA _目标帧数";
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        for mode in ["off", "noSync", "sync"] {
            config["syncMode"] = json!(mode);
            assert_script_blocked(&replay, &config, "advance", "advance.txt:5:");
        }
        for (advance, reason) in [
            ("$精灵切换开关=0", "_目标帧数 = 100"),
            (
                "IMPORT 'params.ecs'\n_目标帧数=10\n$精灵切换开关=0",
                "params.ecs:2:",
            ),
            ("IF 1\n_目标帧数=10\nENDIF", "advance.txt:2:"),
            (
                "IF 1\n_目标帧数=10\nELSE\n_目标帧数=20\nENDIF",
                "advance.txt:4:",
            ),
            ("_目标帧数=10\nIF 0\n_目标帧数=2\nENDIF", "advance.txt:3:"),
            (
                "_目标帧数=10\nFUNC 空\n_目标帧数=10\nENDFUNC",
                "advance.txt:3:",
            ),
            ("_目标帧数=10\n$$精灵切换开关=0", "$精灵切换开关 = 0"),
            (
                "_目标帧数=10\n$精灵切换开关=0\n$精灵切换开关+=1",
                "advance.txt:3:",
            ),
            (
                "_目标帧数=10\n$精灵切换开关=0\nIF 0\n$精灵切换开关=0+2\nENDIF",
                "advance.txt:4:",
            ),
        ] {
            replay.request("scripts.save", json!({"path":"advance.txt","text":advance}));
            assert_script_blocked(&replay, &config, "advance", reason);
        }
        replay.request("scripts.save", json!({"path":"advance.txt","text":target}));
        for (shiny, reason) in [
            ("A 1", "_瞬移精灵槽位 = 1"),
            ("IMPORT 'params.ecs'\n_瞬移精灵槽位=1", "params.ecs:3:"),
            (
                "FUNC 初值: INT\nB 1\nRETURN 1\nENDFUNC\n_瞬移精灵槽位=初值()",
                "shiny.txt:5:",
            ),
            (
                "_瞬移精灵槽位=1\nIF 0\n_瞬移精灵槽位=1\nENDIF",
                "shiny.txt:3:",
            ),
            ("IF 1\n_瞬移精灵槽位=1\nENDIF", "shiny.txt:2:"),
            ("_闪帧=60\nFUNC 另一次\n_闪帧=30+2\nENDFUNC", "shiny.txt:3:"),
        ] {
            replay.request("scripts.save", json!({"path":"shiny.txt","text":shiny}));
            assert_script_blocked(&replay, &config, "shiny", reason);
        }
        for rhs in [
            "2147483648",
            "-2147483649",
            "4294967295",
            "++1", // SPEC-05/09：单个符号后允许留白，重复符号或拆开数字均无效。
            "- 1 0",
            "0x10",
            "100.0",
            "true",
            "\"100\"",
            "1+2",
            "(10)",
            "[10]",
            "[10][0]",
            "$变量",
            "RAND(10)",
        ] {
            let bad_target = format!("_目标帧数={rhs}\n$精灵切换开关=0");
            let bad_slot = format!("_瞬移精灵槽位={rhs}");
            for (slot, advance, shiny) in [
                ("advance", &bad_target[..], teleport),
                ("shiny", target, &bad_slot[..]),
            ] {
                replay.request("scripts.save", json!({"path":"advance.txt","text":advance}));
                replay.request("scripts.save", json!({"path":"shiny.txt","text":shiny}));
                assert_script_blocked(&replay, &config, slot, &format!("{slot}.txt:1:"));
            }
        }
    }
    replay.shutdown();
}

#[test]
fn rejects_invalid_advance_before_any_controller_input() {
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let config = full_hunt_config(json!({
        "target":{"species":483,"groups":[{}]}, "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "start":"script", "range":60, "maxWait":60, "shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt", "advance":"advance.txt", "shiny":"shiny.txt"}
    }));
    // SPEC-05：即使无需过帧，已选脚本也必须在测种脚本首键之前通过声明和类型检查。
    for text in [
        "_目标帧数 = \"100\"",
        "_目标帧数 = 100.0",
        "_目标帧数 = true",
        "_目标帧数 = [100]",
        "_目标帧数 = 1 / 0",
        // SPEC-05：声明只认固定整数，分支内对分母或下标的赋值不影响准入。
        "$参数 = 0\nIF 0\n$参数 = 1\nENDIF\n_目标帧数 = 10 / $参数\nA 1",
        "$参数 = 1\nIF 0\n$参数 = 0\nENDIF\n_目标帧数 = [8][$参数]\nA 1",
        "IF 1\n$参数 = 0\nELSE\n$参数 = 1\nENDIF\n_目标帧数 = 10 / $参数\nA 1",
        "IF 1 / 0\n$参数 = 1\nENDIF\n_目标帧数 = $参数",
        "FOR 1\nBREAK\n_目标帧数 = 1\nNEXT\nA 1",
        // SPEC-05：即使出现 BREAK，也不能用循环内的赋值提供必需声明。
        "FOR 2\n_目标帧数=1\nCONTINUE\nBREAK\nNEXT",
        "FOR $i=1 TO 3\nIF $i>=2\n_目标帧数=1\nENDIF\nNEXT",
        "$x=2\nFOR $i=0 TO 1\nIF $i!=$x\n_目标帧数=1\nENDIF\nNEXT",
        "WHILE 0\n_目标帧数=1\nBREAK\nEND",
        "FOR 2\n$参数 = 0\nNEXT\n_目标帧数 = 10 / $参数",
        "FUNC 计算($值: INT): INT\nRETURN $值\nENDFUNC\n_目标帧数 = 计算('1')",
        // SPEC-05：读下标和数组拼接式均须在测种首键前拦下。
        "_序号 = 1\n_目标帧数 = [4000][_序号]",
        "$序号 = 0\n$序号 += 1\n_目标帧数 = ([1] + ['错'])[$序号]",
        "$页 = [1]\n_目标帧数 = ($页 + [2])[2]",
        // SPEC-05：相同拼接先存入局部变量，仍不满足固定整数约定。
        "$页 = [1]\n$表 = $页 + $页\n_目标帧数 = $表[2]",
        "$页 = [1]\n$页 += $页\n_目标帧数 = LEN($页[0:3])",
        "$页 = [1]\n$表 = $页 + $页\n_目标帧数 = 1 / (LEN($表) - 2)",
        "$页 = [0]\n$表 = $页 + $页\n_目标帧数 = 1 / $表[1]",
        "$页 = [1]\n$后 = ['错']\n$表 = $页 + $后\n_目标帧数 = $表[1]",
        "_目标帧数 = [RAND(10)][1]",
        "_目标帧数 = 1\n_目标帧数 = 2",
        "_目标帧数 = 1\n_目标帧数 += 1",
        "_目标帧数 = 1\n_目标帧数 = \"2\"",
        "$初值 = \"100\"\n_目标帧数 = $初值",
        "FUNC 未调用\n_目标帧数 = 100\nENDFUNC",
        // SPEC-05/09：轮末写 1 后，第二和第三轮都会写只读参数。右侧调用实际清零时则一次也不写。
        "$门=0\nFOR $i=1 TO 3\nIF $i==3\n$门=1\nENDIF\nIF $门\n_目标帧数=100\nA _目标帧数\nENDIF\n$门=1\nNEXT",
        "$$门=1\n$x=0\nFUNC 改(): INT\n$$门=0\nRETURN 1\nENDFUNC\n$y=$x OR 改()\nIF $$门\n_目标帧数=100\nA _目标帧数\nENDIF",
        // SPEC-05：比较命中两次，以及左子树已经短路的 IF，均不允许先发测种按键。
        "$门=0\nFOR 3\nIF $门==1\n_目标帧数=10\nA _目标帧数\nENDIF\n$门=1\nNEXT",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\nIF (1 OR 改()) OR 0\n$y=1\nENDIF\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：等差更新后重复写、末轮清零和短路跳过均不能启动。NOT 不得重读调用前的左值。
        "$门=0\nFOR 3\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门+=1\nNEXT",
        "$门=0\n$开=0\nFOR 2\nIF $门\n$开=0\nELSE\n$开=1\nENDIF\n$门=1\nNEXT\nIF $开\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\n$x=NOT (1 OR 改())\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 0\nENDFUNC\n$x=NOT ($$门 OR 改())\nIF $$门 AND NOT $x\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：第一轮末尾改写第二轮才读的右值。要在测种前同时拦截缺失与重复的声明。
        "$g=1\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=0\nNEXT\nIF $h\n_目标帧数=10\nA _目标帧数\nENDIF\nB 100",
        "$g=0\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=1\nNEXT\n_目标帧数=10\nA _目标帧数\nIF $h\n_目标帧数=10\nENDIF",
        // SPEC-05：首轮写入后在循环中改写比较值，末轮会再次写入。不得先发测种按键。
        "$限=1\nFOR $i=1 TO 7\nIF $i==$限\n_目标帧数=10\nA _目标帧数\nENDIF\n$限=7\nNEXT",
        // SPEC-05：最后一次条件求值会再次写只读参数，或比较类型已知不符，均不能先发测种键。
        "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\n_目标帧数=10\nA _目标帧数\nWHILE 检查()<2\nCONTINUE\nEND\nIF $$g==2\n_目标帧数=10\nENDIF",
        "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE NOT 检查()>=3\nBREAK\nEND\nIF $$g==1\n_目标帧数=10\nENDIF",
        // SPEC-05：调用修改根变量后，不能再按原值判定唯一声明会执行。
        "$$门=1\nFUNC 准备\n$$门=0\nENDFUNC\nCALL 准备\nIF $$门\n_目标帧数=1\nENDIF\nB 1",
        "$门=1\nFUNC 准备\n$门-=1\nENDFUNC\nCALL 准备\nIF $门\n_目标帧数=1\nENDIF\nB 1",
        "IF 0\n_目标帧数 = 100\nENDIF",
        "# _目标帧数 = 100",
        "# _目标帧数 = 100\nA 1",
        "WAIT _目标帧数",
        "A 1",
    ] {
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        assert_script_blocked(&replay, &config, "advance", "_目标帧数");
    }
    replay.shutdown();
}

#[test]
fn spec05_while_calls_block_a_skipped_assignment_before_the_first_seed_key() {
    // SPEC-05：旧版先发 ZL、三次 L 和 B，脚本结束时才发现检查函数已把 g 从 1 改成 2。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let text = "$g=0\nFUNC 检查(): INT\n$g+=1\nRETURN $g\nENDFUNC\nWHILE 检查()<2\n$z=0\nEND\nIF $g==1\n_目标帧数=10\nA _目标帧数\nENDIF\nB 100";
    replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
    let ivs = [31, 22, 31, 25, 27, 31];
    for max_wait in [1, 295] {
        let config = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":295,"maxWait":max_wait,
            "delay":{"strategy":"fixed","base":258,"nextEstimate":258,"window":5},"shinyThresholdSec":0,
            "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
        }));
        let before = replay.reports();
        let payload = json!({"config":config});
        let checks = replay.request("hunt.preflight", payload.clone());
        let item = checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "advance")
            .unwrap();
        assert_eq!(item["status"], "missing", "{item}");
        let error = replay.core.request("hunt.start", payload).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
        assert!(error.message.contains("_目标帧数"));
        assert_eq!(before, replay.reports());
        assert_eq!(
            replay.request("scripts.read", json!({"path":"advance.txt"}))["text"],
            text
        );
    }
    replay.shutdown();
}

// SPEC-05：X56a～p 的原始反例。迁移时只挪动数字声明，循环、条件、调用和按键留在原处。
const X56: &[&str] = &[
    "$门=0\nFOR 2\nIF $门==2\nCONTINUE\nENDIF\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门=1\nNEXT",
    "$门=0\nFOR 2\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门+=1073741824\nNEXT",
    "$开=0\nFOR 3\nIF $开!=1\n$开=1\nELSE\n$开=0\nENDIF\nNEXT\nIF $开\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$$门=0\nFUNC 改(): INT\n$$门=0\nRETURN 0\nENDFUNC\n$x=NOT ($$门 OR 改())\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$a=0\n$b=1\nFOR 2\nIF $a\n_目标帧数=10\nA _目标帧数\nENDIF\n$a=$b\nNEXT",
    "$a=0\n$b=1\nFOR 2\nIF $a OR $b\n_目标帧数=10\nA _目标帧数\nENDIF\n$b=0\nNEXT",
    "$a=1\nFOR $i=1 TO 2\nIF $i==$a\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT",
    "$a=0\nFOR $i=1 TO 3\nIF $i==2\n$a=0\nENDIF\nIF $a\n_目标帧数=10\nA _目标帧数\nENDIF\n$a+=1\nNEXT",
    "$$门=0\n$y=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\nIF $y\n$x=1\nELIF 改()\n$x=2\nENDIF\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$a=0\n$b=1\nFOR $i=1 TO 2\n$a=$b\nIF $a\n_目标帧数=10\nA _目标帧数\nENDIF\nBREAK\nNEXT",
    "$a=0\n$b=1\n$门=0\nFOR $i=1 TO 4\n$a=$b\nIF $a\n$门=1\nELSE\n$门=0\nENDIF\n$b=$a\nNEXT\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$g=0\nFOR $i=1 TO 4\n    $g=$i\n    IF $g==1\n        _目标帧数=10\n        A _目标帧数\n    ENDIF\nNEXT",
    "FUNC f(): INT\nRETURN 0\nENDFUNC\n$v=(1 AND f()) OR 1\nIF $v\n_目标帧数=10\nA _目标帧数\nENDIF",
    "IF 1\n$g=0\nFOR 2\nIF $g\n_目标帧数=10\nA _目标帧数\nENDIF\n$g=1\nNEXT\nENDIF",
    "FOR 1\n$g=0\nFOR 2\nIF $g\n_目标帧数=10\nA _目标帧数\nENDIF\n$g=1\nNEXT\nNEXT",
    "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nFUNC 包装($n: INT): INT\nRETURN 9\nENDFUNC\nWHILE 包装(检查())<3\n$z=0\nEND\nIF $$g==1\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 1 AND 检查()<3\n$z=0\nEND\nIF $$g==3\n_目标帧数=10\nA _目标帧数\nENDIF",
    "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 检查()<3\n$$g=4\nEND\nIF $$g==5\n_目标帧数=10\nA _目标帧数\nENDIF",
];

#[test]
fn spec05_loop_advance_reaches_the_wire_after_gateway_admission() {
    use arbiter::Clock;
    use controller_port::{SwitchButton, SwitchReport};

    // SPEC-05：达克莱伊黄金行 295，Delay 258，无闪帧。测种后应过 37 帧，验证不会按默认 10 松开。
    for text in [
        // SPEC-05：计数器恢复后能在原作用域改写。分支全部返回，实发时长取 37。
        "_目标帧数=10\n$i=0\nFOR $i=1 TO 1\nBREAK\nNEXT\n$i=_目标帧数\nA 时长($i)\nFUNC 时长($i: INT): INT\nIF $i\nRETURN $i\nELSE\nRETURN 1\nENDIF\nENDFUNC",
        // SPEC-05：函数返回的整数和遮蔽布尔变量的 FOR 计数器都能用，覆盖量仍是 37。
        "_目标帧数=10\n$n=true\nFOR $n=次数() TO 1\nA _目标帧数\nNEXT\nFUNC 次数(): INT\nRETURN 1\nENDFUNC",
        "FOR 2\n_目标帧数=10\nA _目标帧数\nBREAK\nNEXT",
        // SPEC-05：条件第二次调用才退出，声明前移后仍由退出时的计数决定按键。
        "$g=0\nFUNC 检查(): INT\n$g+=1\nRETURN $g\nENDFUNC\nWHILE 检查()<2\n$z=0\nEND\nIF $g==2\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：比较使用了包装函数的返回值，只前移常量声明，仍由原分支决定是否按 A。
        "_目标帧数=10\n$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nFUNC 包装($n: INT): INT\nRETURN 9\nENDFUNC\nWHILE 包装(检查())<3\n$z=0\nEND\nIF $$g==1\nA _目标帧数\nENDIF",
        // SPEC-05：循环次数和比较顺序只影响按键位置，前移后仍须注入 37。
        "_首轮=1\n$n=0\nFOR 4\n$n+=1\nIF $n == _首轮\n_目标帧数=100\nA _目标帧数\nENDIF\nNEXT",
        "$末轮=7\nFOR $i=1 TO 7\nIF $末轮 == $i\n_目标帧数=100\nA _目标帧数\nENDIF\nNEXT",
        // SPEC-05：轮末开关只在下一轮生效，最后一轮的写入也可能决定循环外的声明。
        "$门=0\nFOR $i=1 TO 2\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门=1\nNEXT",
        "$门=0\nFOR $i=1 TO 2\nIF $i==0\nBREAK\nENDIF\n$门=1\nNEXT\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：第一轮把 g 写成 1，第二轮才复制给 h，实际按键不能被误拒。
        "$g=0\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=1\nNEXT\nIF $h\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05/09：右侧调用未被短路时，原有条件变量决定是否按 A。
        "$$门=0\n$x=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\n$y=$x OR 改()\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：比较上一轮保留的值、赋值左子树和 IF 条件内的调用都可使第二个判断成立。
        "$门=0\nFOR 2\nIF $门==1\n_目标帧数=10\nA _目标帧数\nENDIF\n$门=1\nNEXT",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\n$y=(0 OR 改()) OR 0\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\nIF 0 OR 改()\n$y=1\nENDIF\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        // SPEC-05：原版注入后这三条路径都只写一次。检查实际 37 毫秒按键，不能只查编译成功。
        "$门=0\nFOR 2\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门+=1\nNEXT",
        "$门=0\n$开=0\nFOR 2\nIF $门\n$开=1\nELSE\n$开=0\nENDIF\n$门=1\nNEXT\nIF $开\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\n$x=NOT (0 OR 改())\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
    ]
    .into_iter()
    .chain(X56.iter().copied())
    {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        let ivs = [31, 22, 31, 25, 27, 31];
        let config = full_hunt_config(json!({
            "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
            "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json", "start":"capture", "range":295, "maxWait":1,
            "delay":{"strategy":"fixed","base":258,"nextEstimate":258,"window":5}, "shinyThresholdSec":0,
            "scripts":{"advance":"advance.txt","shiny":"shiny.txt"}
        }));
        if !text.starts_with("_目标帧数=") {
            assert_script_blocked(&replay, &config, "advance", "主流程最外层");
            let declaration = text
                .lines()
                .find(|line| line.trim_start().starts_with("_目标帧数="))
                .unwrap();
            let body = text.replacen(&format!("{declaration}\n"), "", 1);
            let moved = format!("{declaration}\n{body}");
            replay.request("scripts.save", json!({"path":"advance.txt","text":moved}));
        }
        let checks = replay.request("hunt.preflight", json!({"config":config}));
        assert!(
            checks["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == "advance" && i["status"] == "ok"),
            "{text}: {checks}"
        );
        replay.request("hunt.start", json!({"config":config}));
        replay.capture(1, &replay::corpus());
        assert_eq!(
            replay.event("target.locked", |_| true)["candidate"]["adv"],
            295
        );
        let pressed =
            replay.pressed_index(replay.capture_fence, |r| r.buttons == [SwitchButton::A]);
        let start = replay.clock.now_ms();
        // 在模拟串口回调处取松键时刻。即使后续的校正也能消费时钟推进，提前松开仍会留下证据。
        let clock = replay.clock.clone();
        let (times, received) = std::sync::mpsc::channel();
        replay.serial.observe_reports(move |_| {
            let _ = times.send(clock.now_ms());
        });
        replay.clock.tick_to(start + 36);
        replay.clock.tick_to(start + 37);
        replay.event("phase", |e| e["phase"] == "correction");
        let reports = replay.reports();
        assert_eq!(reports[pressed + 1], SwitchReport::NEUTRAL);
        assert_eq!(reports.last(), Some(&SwitchReport::NEUTRAL));
        let keys: Vec<_> = reports[replay.capture_fence..]
            .iter()
            .flat_map(|r| &r.buttons)
            .copied()
            .collect();
        assert_eq!(keys, [SwitchButton::A], "{text}");
        assert_eq!(received.try_recv().unwrap(), start + 37);
        replay.core.emergency_stop();
        replay.shutdown();
    }
}

#[test]
fn sync_injection_requires_real_main_script_initializers() {
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut config = full_hunt_config(json!({
        "target":{"species":481,"groups":[{"height":[1,255]}]}, "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "start":"capture", "syncMode":"noSync", "syncNature":"固执", "shinyThresholdSec":0,
        "scripts":{"advance":"advance.txt", "shiny":"shiny.txt"}
    }));
    // SPEC-09：局部变量可以排在参数前。仅位于未调用函数或未进入分支中的赋值不能触发切表。
    for (switch, teleport, expected) in [
        (
            "$精灵切换开关 = 0",
            "$标记 = 1\n_瞬移精灵槽位 = 1",
            ["ok", "ok"],
        ),
        (
            "$精灵切换开关=+ 0\n$地下过帧=+ 001",
            "_瞬移精灵槽位=+ 001",
            ["ok", "ok"],
        ),
        (
            "IF 0\n$精灵切换开关 = 0\nENDIF",
            "_瞬移精灵槽位 = 1",
            ["missing", "ok"],
        ),
        // SPEC-09：两个槽都需要最外层声明，条件的终值不能改变准入。
        (
            "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 检查()<2\n$z=0\nEND\nIF $$g==2\n$精灵切换开关=0\nENDIF",
            "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 检查()<3\n$z=0\nEND\nIF $$g==3\n_瞬移精灵槽位=1\nENDIF",
            ["missing", "missing"],
        ),
        // SPEC-09：跨轮条件即使成立也不能替代最外层声明。
        (
            "$g=0\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=1\nNEXT\nIF $h\n$精灵切换开关=0\nENDIF",
            "$g=0\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=1\nNEXT\nIF $h\n_瞬移精灵槽位=1\nENDIF",
            ["missing", "missing"],
        ),
        // SPEC-09：推进副本会改写默认 1，撞闪副本也可能缩短 60。不能用旧值证明开关一定会执行。
        (
            "IF _目标帧数 == 1\n$精灵切换开关 = 0\nENDIF",
            "_闪帧 = 60\nIF _闪帧 == 60\n_瞬移精灵槽位 = 1\nENDIF",
            ["missing", "missing"],
        ),
        (
            "$精灵切换开关 = 0\n$精灵切换开关 = false",
            "_瞬移精灵槽位 = 1\n_瞬移精灵槽位 = 2",
            ["missing", "missing"],
        ),
        // SPEC-09：主流程已经声明过整数时，被调用函数也不能把开关改成字符串。
        (
            "$精灵切换开关=0\nFUNC 准备\n$精灵切换开关='0'\nENDFUNC\nCALL 准备",
            "_瞬移精灵槽位=1",
            ["missing", "ok"],
        ),
        (
            "FUNC 未调用\n$精灵切换开关 = 0\nENDFUNC",
            "_瞬移精灵槽位 = \"2\"",
            ["missing", "missing"],
        ),
    ] {
        replay.request(
            "scripts.save",
            json!({"path":"advance.txt","text":format!("_目标帧数 = 1\n{switch}")}),
        );
        replay.request("scripts.save", json!({"path":"shiny.txt","text":teleport}));
        for mode in ["sync", "noSync", "off"] {
            config["syncMode"] = json!(mode);
            let checks = replay.request("hunt.preflight", json!({"config":config}));
            for (id, status) in ["advance", "shiny"].into_iter().zip(expected) {
                let item = checks["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["id"] == id)
                    .unwrap();
                assert_eq!(
                    item["status"],
                    if mode == "off" { "ok" } else { status },
                    "{mode} {switch} {teleport}: {item}"
                );
            }
        }
    }
    replay.shutdown();
}

#[test]
fn spec31_adjusts_flash_in_the_entry_function_before_home() {
    use arbiter::Clock;
    use controller_port::SwitchButton;

    // SPEC-31：原版按入口全文改写本轮副本。目标 295 扣 Delay 226 和首个声明 60 余 9 帧，
    // 应改成 8 帧。若只在主调用帧覆盖，进入函数后仍会等 60 秒，错过 HOME 时机。
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let text = "FUNC 撞帧\n  _闪帧 = 60 # 固定帧\n  WAIT _闪帧 * 1000\n  HOME\nENDFUNC\nCALL 撞帧";
    replay.request("scripts.save", json!({"path":"shiny.txt","text":text}));
    let ivs = [31, 22, 31, 25, 27, 31];
    let setup = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json", "start":"capture", "range":295, "maxWait":295,
        "delay":{"strategy":"fixed","base":226,"nextEstimate":226,"window":5}, "shinyThresholdSec":0,
        "scripts":{"shiny":"shiny.txt"}
    }));
    replay.request("hunt.start", json!({"config":setup}));
    replay.capture(1, &replay::corpus());
    assert_eq!(
        replay.event("target.locked", |_| true)["candidate"]["adv"],
        295
    );
    replay.event("phase", |e| e["phase"] == "shiny");
    let home = replay.clock.now_ms() + 8_000;
    replay.clock.tick_to(home - 1);
    assert!(
        !replay
            .reports()
            .iter()
            .any(|r| r.buttons == [SwitchButton::Home])
    );
    let fence = replay.reports().len();
    replay.clock.tick_to(home);
    replay.pressed_index(fence, |r| r.buttons == [SwitchButton::Home]);
    replay.clock.tick_to(home + 50);
    assert_eq!(
        replay.event("run.stopped", |_| true)["report"]["code"],
        "completed"
    );
    assert_eq!(
        replay.request("scripts.read", json!({"path":"shiny.txt"}))["text"],
        text
    );
    replay.shutdown();
}

#[test]
fn spec09_called_input_guards_are_rejected_before_the_seed_script() {
    // SPEC-05/09：37 帧跳过开关、100 帧写入开关。尚未测种时不能只按默认 100 放行。
    // 关闭同步无需切换，仍可使用相同脚本。游走槽位与闪帧的依赖走相同检查。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut setup = full_hunt_config(json!({
        "target":{"species":481,"groups":[{"height":[1,255]}]},"wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "start":"script","syncNature":"固执","shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
    }));
    for (advance, shiny, slot, missing) in [
        // SPEC-09：最后一次判断又改写了共享值。两种队首均须拦截，关闭同步无需该声明。
        (
            "_目标帧数=10\n$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 检查()<2\n$z=0\nEND\nIF $$g==1\n$精灵切换开关=0\nENDIF\nB 100",
            "_瞬移精灵槽位=1\nX 1",
            "advance",
            "$精灵切换开关",
        ),
        (
            "_目标帧数=10\n$精灵切换开关=0",
            "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nWHILE 检查()<3\n$z=0\nEND\nIF $$g==1\n_瞬移精灵槽位=1\nENDIF\nX 1",
            "shiny",
            "_瞬移精灵槽位",
        ),
        // SPEC-09：两种复用槽均须在首键前拒绝上一轮末尾清零、实际跳过声明的脚本。
        (
            "_目标帧数=10\n$g=1\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=0\nNEXT\nIF $h\n$精灵切换开关=0\nENDIF\nB 100",
            "_瞬移精灵槽位=1\nX 1",
            "advance",
            "$精灵切换开关",
        ),
        (
            "_目标帧数=1\n$精灵切换开关=0",
            "$g=1\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n$g=0\nNEXT\nIF $h\n_瞬移精灵槽位=1\nENDIF\nX 1",
            "shiny",
            "_瞬移精灵槽位",
        ),
        (
            "_目标帧数=100\n$$允许=1\nFUNC 准备\nIF _目标帧数 < 50\n$$允许=0\nENDIF\nENDFUNC\nCALL 准备\nIF $$允许\n$精灵切换开关=0\nENDIF\nIF $精灵切换开关\nA _目标帧数\nENDIF\nB 1",
            "_瞬移精灵槽位=1\nX 1",
            "advance",
            "$精灵切换开关",
        ),
        (
            "_目标帧数=1\n$精灵切换开关=0",
            "_闪帧=60\n$$允许=1\nFUNC 准备\nIF _闪帧 < 50\n$$允许=0\nENDIF\nENDFUNC\nCALL 准备\nIF $$允许\n_瞬移精灵槽位=1\nENDIF\nX 1",
            "shiny",
            "_瞬移精灵槽位",
        ),
    ] {
        replay.request("scripts.save", json!({"path":"advance.txt","text":advance}));
        replay.request("scripts.save", json!({"path":"shiny.txt","text":shiny}));
        for mode in ["off", "sync", "noSync"] {
            setup["syncMode"] = json!(mode);
            let before = replay.reports();
            let payload = json!({"config":setup});
            let checks = replay.request("hunt.preflight", payload.clone());
            let item = checks["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == slot)
                .unwrap();
            assert_eq!(
                item["status"],
                if mode == "off" { "ok" } else { "missing" },
                "{mode} {item}"
            );
            if mode != "off" {
                let error = replay.core.request("hunt.start", payload).unwrap_err();
                assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
                assert!(error.message.contains(missing), "{error:?}");
            }
            assert_eq!(before, replay.reports());
        }
    }
    replay.shutdown();
}

#[test]
fn spec31_only_the_hit_slot_interprets_the_flash_header() {
    // SPEC-05/09/31：同一脚本文本可放入不同槽位。只有撞闪槽用固定闪帧推算起点，
    // 过帧仍须校验目标帧数，其他槽按普通脚本编译。撞闪拒绝时不得发出测种按键。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let mut config = full_hunt_config(json!({
        "target":{"species":483,"groups":[{}]}, "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "start":"script", "range":60, "maxWait":60, "shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt","reverse":"reverse.txt"}
    }));
    let text = "_闪帧 = 1 + 1\n_目标帧数 = 99\nA _闪帧";
    for slot in [
        "seed",
        "advance",
        "reverse",
        "escape",
        "transition",
        "shiny",
    ] {
        replay.request(
            "scripts.save",
            json!({"path":format!("{slot}.txt"),"text":text}),
        );
    }
    config["scripts"]["escape"] = json!("escape.txt");
    config["scripts"]["transition"] = json!("transition.txt");
    config["transitionReserve"] = json!(10);
    config["escapeContinue"] = json!(true);
    config["shinyThresholdSec"] = json!(4);
    let before = replay.reports();
    let payload = json!({"config":config});
    let checks = replay.request("hunt.preflight", payload.clone());
    for slot in [
        "seed",
        "advance",
        "reverse",
        "escape",
        "transition",
        "shiny",
    ] {
        let item = checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == slot)
            .unwrap_or_else(|| panic!("{slot} {checks}"));
        assert_eq!(
            item["status"],
            if slot == "shiny" { "missing" } else { "ok" },
            "{slot} {item}"
        );
    }
    let err = replay.core.request("hunt.start", payload).unwrap_err();
    assert_eq!(err.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
    assert!(err.message.contains("_闪帧"), "{err:?}");
    assert_eq!(replay.reports(), before);
    replay.shutdown();
}

#[test]
fn spec05_non_integer_actions_block_before_any_seed_or_advance_key() {
    // SPEC-05：原版在编译脚本时拒绝这些类型。旧网关已发出 ZL、三次 L、B 才报错。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let ivs = [31, 22, 31, 25, 27, 31];
    for (line, case) in [
        (7, "FOR 0 AND 改()\n$x=1\nNEXT"),
        (7, "FOR 改()>=1\n$x=1\nNEXT"),
        (7, "FOR $i=true TO 2\n$x=1\nNEXT"),
        (7, "FOR $i=0 TO '2'\n$x=1\nNEXT"),
        (7, "FOR $i=0 TO 2 STEP 1.0\n$x=1\nNEXT"),
        (8, "$n=1 OR 0\nFOR $n\n$x=1\nNEXT"),
        (7, "WAIT 1 OR 0"),
        (7, "A true"),
        (7, "LS LEFT, 1.0"),
    ] {
        let text = format!(
            "$g=0\nFUNC 改(): INT\n$g=1\nRETURN 1\nENDFUNC\nB 100\n{case}\n_目标帧数=10\nA _目标帧数"
        );
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        for max_wait in [1, 295] {
            let config = full_hunt_config(json!({
                "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
                "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":295,"maxWait":max_wait,
                "delay":{"strategy":"fixed","base":258,"nextEstimate":258,"window":5},"shinyThresholdSec":0,
                "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
            }));
            let before = replay.reports();
            let payload = json!({"config":config});
            let checks = replay.request("hunt.preflight", payload.clone());
            let item = checks["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == "advance")
                .unwrap();
            assert_eq!(item["status"], "missing", "{case}: {item}");
            let detail = item["detail"].as_str().unwrap();
            assert!(
                detail.contains(&format!("advance.txt:{line}:")) && detail.contains("整数"),
                "{case}: {detail}"
            );
            let error = replay.core.request("hunt.start", payload).unwrap_err();
            assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
            assert!(error.message.contains("过帧脚本") && error.message.contains(detail));
            assert_eq!(before, replay.reports());
        }
        assert_eq!(
            replay.request("scripts.read", json!({"path":"advance.txt"}))["text"],
            text
        );
    }
    replay.shutdown();
}

#[test]
fn spec05_valid_injection_does_not_hide_operand_or_variable_errors() {
    // SPEC-05：491 锁 129，Delay 92。原先 B 已经按注入值按住 37 ms 并松开才报错。
    // 普通变量类型改变也须在测种前拦截。声明本身正确，错误只能归到相应的源行。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let config = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"height":[72,72],"weight":[124,124]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":160,"maxWait":1,
        "delay":{"strategy":"fixed","base":92,"nextEstimate":92,"window":5},"shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
    }));
    for (body, line, reason) in [
        ("B _目标帧数\nFOR 0 AND 1\nA 100\nNEXT", 3, "整数"),
        ("B 100\n$x=0\n$x=NOT $x", 4, "$x"),
        ("B 100\nWHILE 1\n$n=true\nBREAK\nEND\nWAIT $n", 7, "整数"),
        ("B 100\nWAIT LEN([1,true])", 3, "数组"),
        ("B 100\nFOR RAND(false)\nNEXT", 3, "整数"),
        // SPEC-05：入口赋值合法，后面的只读写入、缺少返回值与分支变量也要在测种首键前拦截。
        ("B _目标帧数\nFOR $i=1 TO 1\n$i=5\nNEXT", 4, "$i"),
        ("B _目标帧数\n_页=1\n_页=2", 4, "_页"),
        ("B _目标帧数\nFUNC 取(): INT\nENDFUNC\nA 取()", 3, "取"),
        ("B _目标帧数\nIF 1\n$a=true\nENDIF\nA $a", 6, "整数"),
        ("B 100\nA ([true]+[false])[1+0]", 3, "整数"),
        ("B 100\n$i=1\n$table=[37]+[true]\nA $table[$i]", 5, "整数"),
        ("B 100\nA [37][WAIT(1)]", 3, "整数"),
        ("B 100\nCALL 指(1)\nFUNC 指($p: PTR)\nENDFUNC", 3, "PTR"),
        // SPEC-05：表经过局部变量或函数返回、条件来自前一条赋值时，也必须在测种前指出时长错误。
        (
            "B _目标帧数\nFUNC 表(): BOOL[]\n$t=[true]\nRETURN $t\nENDFUNC\nA 表()[0]",
            7,
            "整数",
        ),
        (
            "B _目标帧数\nA 取()[0]\nFUNC 表(): BOOL[]\nRETURN [true]\nENDFUNC\nFUNC 取(): BOOL[]\nRETURN 表()\nENDFUNC",
            3,
            "整数",
        ),
        ("B _目标帧数\n_k=1\nIF _k\n$n=true\nENDIF\nA $n", 7, "整数"),
        (
            "B _目标帧数\nFUNC 改\n$$n=true\nENDFUNC\nCALL 改\nA $$n",
            7,
            "整数",
        ),
        (
            "B _目标帧数\nFUNC 取(): INT\nRETURN 1\nENDFUNC\nIF 取()\n$n=true\nENDIF\nA $n",
            9,
            "整数",
        ),
        (
            "B _目标帧数\nFOR $i=0 TO 2\nA ([37]+[true]+[37])[$i]\nNEXT",
            4,
            "整数",
        ),
        (
            "B _目标帧数\n$g=1\nIF $g\n_页=2\nENDIF\n_页=1\nA _页",
            7,
            "_页",
        ),
    ] {
        let text = format!("_目标帧数=10\n{body}");
        replay.request("scripts.save", json!({"path":"advance.txt","text":text}));
        let before = replay.reports();
        let payload = json!({"config":config});
        let checks = replay.request("hunt.preflight", payload.clone());
        let item = checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "advance")
            .unwrap();
        assert_eq!(item["status"], "missing", "{item}");
        let error = replay.core.request("hunt.start", payload).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
        assert!(
            error.message.contains(&format!("advance.txt:{line}:"))
                && error.message.contains(reason),
            "{body}: {error:?}"
        );
        assert_eq!(before, replay.reports());
    }
    replay.shutdown();
}

#[test]
fn spec05_one_based_duration_tables_are_checked_before_the_seed_key() {
    // SPEC-05：491 锁定 295，Delay 258 时注入 37。原先按完 ZL、三次 L 和 A 才碰到第二项。
    // 即使本轮可以原地等，已选的槽仍需检查。正确的整数表和只用整数的一轮不受影响。
    let replay = Replay::new(|_, _, _| String::new(), |_| {});
    let ivs = [31, 22, 31, 25, 27, 31];
    let mut config = full_hunt_config(json!({
        "target":{"species":491,"groups":[{"ivMin":ivs,"ivMax":ivs,"height":[143,143],"weight":[70,70]}]},
        "wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json","start":"script","range":295,"maxWait":1,
        "delay":{"strategy":"fixed","base":258,"nextEstimate":258,"window":5},"shinyThresholdSec":0,
        "scripts":{"seed":"seed.txt","advance":"advance.txt","shiny":"shiny.txt"}
    }));
    let before = replay.reports();
    for max_wait in [1, 295] {
        config["maxWait"] = json!(max_wait);
        let payload = json!({"config":config, "delayUpdates":[{
            "species":491,"starter":false,"delay":config["delay"]
        }]});
        for (end, extra, index, last, bad_line) in [
            (2, "", "$i-1", "71", 0),
            (1, "", "$i-1", "true", 0),
            (2, "", "$i-1", "true", 3),
            (2, "$j=$i-1\n", "$j", "true", 4),
            (2, "$p=17\n", "2-$i", "'错'", 4),
        ] {
            let text = format!(
                "_目标帧数=10\nFOR $i=1 TO {end}\n{extra}A ([_目标帧数]+[{last}])[{index}]\nNEXT"
            );
            replay.request("scripts.save", json!({"path":"advance.txt", "text":text}));
            let checks = replay.request("hunt.preflight", payload.clone());
            let item = checks["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == "advance")
                .unwrap();
            if bad_line == 0 {
                assert_eq!(item["status"], "ok", "{text}: {item}");
            } else {
                assert_eq!(item["status"], "missing", "{text}: {item}");
                let error = replay
                    .core
                    .request("hunt.start", payload.clone())
                    .unwrap_err();
                assert_eq!(error.code.as_deref(), Some("PREFLIGHT_BLOCKED"));
                assert!(
                    error.message.contains(&format!("advance.txt:{bad_line}:"))
                        && error.message.contains("整数"),
                    "{error:?}"
                );
            }
            assert_eq!(replay.reports(), before);
        }
    }
    replay.shutdown();
}
