//! SPEC-08/09/26/32/9C：所有请求都经过真实 Gateway，只在独立临时目录中验证提交边界。
use bdsp_automation::hunt::{RoundConfigProvider, StoreRoundConfigProvider};
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig},
    delay_store::DelayStore,
};
use bdsp_core_gateway::{CoreGateway, GatewayOptions};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Mutex};

fn gateway(root: &Path) -> CoreGateway {
    CoreGateway::new(GatewayOptions::new(root, root.join("scripts"))).unwrap()
}
fn policy(n: u32) -> Value {
    json!({"strategy":"fixed","base":n,"nextEstimate":n,"window":5})
}
fn update(species: u32, starter: bool, n: u32) -> Value {
    json!({"species":species,"starter":starter,"delay":policy(n)})
}
fn read(g: &CoreGateway) -> Value {
    g.request("hunt.getConfig", json!({})).unwrap()
}
fn preview(g: &CoreGateway, c: &Value) -> Value {
    let p = g
        .request("hunt.preflight", json!({"config":c,"delayUpdates":[]}))
        .unwrap();
    p["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "delay")
        .unwrap()
        .clone()
}
fn save(g: &CoreGateway, c: &Value) -> Value {
    g.request("hunt.saveConfig", json!({"config":c,"delayUpdates":[]}))
        .unwrap()
}
fn set(g: &CoreGateway, s: u32, m: bool, n: u32) -> Value {
    g.request("hunt.saveConfig", json!({"delayUpdate":update(s,m,n)}))
        .unwrap()
}

#[test]
fn calibration_commits_only_the_threshold_for_the_latest_saved_mode() {
    // SPEC-26/9C：应用建议不提交旧表单。入口按锁内最新模式写入，保留其它字段、普通和托管策略。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/hunt.json");
    set(&g, 387, false, 72);
    set(&g, 387, true, 71);
    for starter in [false, true] {
        let mut cfg = read(&g);
        cfg["target"]["species"] = json!(387);
        cfg["starterAuto"] = json!(starter);
        cfg["scripts"]["reverse"] = json!("reverse.txt");
        cfg["seedConfigId"] = json!("new.json");
        let mut latest = save(&g, &cfg);
        for seconds in [6.0012, 0.0, 300.0] {
            let saved = g
                .request(
                    "hunt.saveConfig",
                    json!({"calibrationThresholdSec":seconds}),
                )
                .unwrap();
            latest[if starter {
                "starterShinyThresholdSec"
            } else {
                "shinyThresholdSec"
            }] = json!(seconds);
            assert_eq!(saved, latest);
            assert_eq!(read(&gateway(dir.path())), latest);
        }
        let original = fs::read(&file).unwrap();
        for invalid in [json!(null), json!("4.8"), json!(-0.1), json!(300.001)] {
            assert!(
                g.request(
                    "hunt.saveConfig",
                    json!({"calibrationThresholdSec":invalid})
                )
                .is_err()
            );
            assert_eq!(fs::read(&file).unwrap(), original);
        }
        for (field, value) in [
            ("config", cfg),
            ("delayUpdate", update(387, true, 70)),
            ("delayUpdates", json!([])),
            ("starterDelayUpdates", json!({})),
        ] {
            assert!(
                g.request(
                    "hunt.saveConfig",
                    json!({"calibrationThresholdSec":4.8, (field):value})
                )
                .is_err()
            );
            assert_eq!(fs::read(&file).unwrap(), original);
        }
    }
}

#[test]
fn tid_drafts_cannot_reset_saved_targets_or_scripts() {
    // SPEC-22/24：首次建档允许旧调用缺省字段。已有配置后，空对象和残缺请求不能覆盖目标池与脚本。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/tid.json");
    g.request("tid.saveConfig", json!({"config":{}})).unwrap();
    let draft = json!({"targets":[123456,456789],"seedConfigId":"custom.json","range":90000,
        "delay":123,"start":"capture","loop":{"kind":"count","count":12},
        "scripts":{"seed":"s.txt","naming":"n.txt"}});
    g.request("tid.saveConfig", json!({"config":draft}))
        .unwrap();
    let before = fs::read(&file).unwrap();
    let saved = g.request("tid.getConfig", json!({})).unwrap();
    let mut cases = vec![
        json!({"config":{}}),
        json!({"config":{"delay":80}}),
        json!({}),
    ];
    for bad in [json!(null), json!([]), json!(42), json!(true), json!("bad")] {
        cases.push(json!({"config":bad}));
    }
    for field in draft.as_object().unwrap().keys() {
        let mut partial = draft.clone();
        partial.as_object_mut().unwrap().remove(field);
        cases.push(json!({"config":partial}));
        partial[field] = Value::Null;
        cases.push(json!({"config":partial}));
    }
    // SPEC-22/9C：与真实字段同名或同序的 JSON 也可能是错误类型，不能让它悄悄改成无限循环。
    for (field, wrong) in [
        ("loop", json!(["once"])),
        ("loop", json!(["count", 2])),
        ("loop", json!(["infinite"])),
        ("start", json!({"capture":null})),
    ] {
        let mut invalid = draft.clone();
        invalid[field] = wrong;
        cases.push(json!({"config":invalid}));
    }
    for payload in cases {
        for command in ["tid.saveConfig", "tid.preflight", "tid.start"] {
            let result = g.request(command, payload.clone());
            assert_eq!(fs::read(&file).unwrap(), before, "{command} {payload}");
            let err = result.unwrap_err();
            assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"), "{err:?}");
            assert!(err.message.contains("原配置未修改"), "{err:?}");
        }
    }
    assert_eq!(
        gateway(dir.path())
            .request("tid.getConfig", json!({}))
            .unwrap(),
        saved
    );
    // SPEC-24：允许明确清空目标、脚本，保留六位字符串归一化、去重和历史 OCR 字段兼容。
    for (targets, expected) in [
        (json!([]), json!([])),
        (json!(["001234", 1234]), json!([1234])),
    ] {
        let mut valid = draft.clone();
        valid["targets"] = targets;
        valid["scripts"] = json!({});
        valid["ocrEnabled"] = json!("legacy");
        g.request("tid.saveConfig", json!({"config":valid}))
            .unwrap();
        let next = g.request("tid.getConfig", json!({})).unwrap();
        assert_eq!(next["targets"], expected);
        assert_eq!(next["scripts"], json!({"seed":null,"naming":null}));
    }
}

#[test]
fn corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work() {
    // SPEC-22/9C：页面已缓存完整草稿后，原文件才损坏。三个入口都要保留原件供备份。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/tid.json");
    g.request("tid.saveConfig", json!({"config":{"targets":[123456]}}))
        .unwrap();
    let cached = g.request("tid.getConfig", json!({})).unwrap();
    let payload = json!({"config":cached});
    for damaged in [
        // SPEC-22/9C：位置数组会被结构体按字段顺序补默认值。即便能解出合法目标，也不能覆盖原件。
        "[]",
        "[[654321]]",
        r#"[[654321],"custom.json",100]"#,
        r#"{"targets":[654321],"targets":[]}"#,
        // SPEC-22/9C：旧版可省略整个脚本表，同一槽位不能被后一个空值静默抹掉。
        r#"{"targets":[654321],"scripts":{"naming":"take.txt","naming":null}}"#,
        r#"{"targets":[654321],"loop":["infinite"]}"#,
        r#"{"start":{"script":null}}"#,
        r#"{"targets":[12"#,
        "null",
        "false",
        "42",
        r#""text""#,
        r#"{"targets":null}"#,
        r#"{"targets":[1000000]}"#,
    ] {
        fs::write(&file, damaged).unwrap();
        for command in ["tid.saveConfig", "tid.preflight", "tid.start"] {
            let result = g.request(command, payload.clone());
            assert_eq!(fs::read_to_string(&file).unwrap(), damaged, "{command}");
            let err = result.unwrap_err();
            assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"), "{command}");
            assert!(
                err.message.contains("备份") && err.message.contains("重新配置"),
                "{command} {err:?}"
            );
        }
        let err = g.request("tid.getConfig", json!({})).unwrap_err();
        assert!(err.message.contains("备份") && err.message.contains("重新配置"));
        assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
    }
    // SPEC-24：能按旧规则读取的稀疏配置仍可编辑，不强制旧文件补齐当前 IPC 必填字段。
    for prefix in ["", "\u{feff} \r\n "] {
        let legacy = r#"{"targets":["001234"],"ocrEnabled":null}"#;
        fs::write(&file, format!("{prefix}{legacy}")).unwrap();
        assert_eq!(
            g.request("tid.getConfig", json!({})).unwrap()["targets"],
            json!([1234])
        );
    }
    g.request("tid.saveConfig", payload).unwrap();
    assert_eq!(g.request("tid.getConfig", json!({})).unwrap(), cached);
}

#[test]
fn prepared_tid_preserves_damage_during_takeover() {
    // SPEC-22/9C：准备与提交之间还要接管设备。模拟在这段时间内原件被另一个程序写坏。
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    let tid = store.save_tid(Default::default()).unwrap();
    let pending = store.prepare_tid(tid).unwrap();
    let file = dir.path().join("automation/tid.json");
    fs::write(&file, "{").unwrap();
    assert!(pending.commit().unwrap_err().to_string().contains("备份"));
    assert_eq!(fs::read(&file).unwrap(), b"{");
}

#[test]
fn prepared_hunt_and_starter_configs_preserve_damage_during_takeover() {
    use bdsp_config_store::configs::DraftDelays;
    // SPEC-08/9C：两种模式共用同一文件。切换到另一模式也要先保护原件。
    for starter in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::new(dir.path());
        let mut draft = store
            .save_hunt(Default::default(), &Default::default())
            .unwrap();
        draft.starter_auto = starter;
        let pending = store
            .prepare_hunt(Some((json!(draft), DraftDelays::Explicit)), [])
            .unwrap();
        let file = dir.path().join("automation/hunt.json");
        fs::write(&file, "{").unwrap();
        assert!(pending.commit().unwrap_err().to_string().contains("备份"));
        assert_eq!(fs::read(&file).unwrap(), b"{");
    }
}

#[test]
fn partial_disk_correction_blocks_even_an_unrelated_delay_edit() {
    // SPEC-9C：只写其他物种的 Delay 也会序列化整份配置，先拒绝内层字段缺失的校正对象。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let complete = save(&g, &read(&g));
    let file = dir.path().join("automation/hunt.json");
    let fields = ["maxAdv", "attempts", "onFail", "reseedAttempts"];
    for mask in 0..15 {
        let mut partial = complete.clone();
        let mut correction = json!({});
        for (i, field) in fields.iter().enumerate() {
            if mask & (1 << i) != 0 {
                correction[*field] = complete["correction"][*field].clone();
            }
        }
        if mask == 1 {
            correction["maxAdv"] = json!(50);
        }
        partial["correction"] = correction;
        let before = serde_json::to_vec(&partial).unwrap();
        fs::write(&file, &before).unwrap();
        for (command, payload) in [
            (
                "hunt.saveConfig",
                json!({"delayUpdate":update(483,false,75)}),
            ),
            ("hunt.getConfig", json!({})),
            ("hunt.saveConfig", json!({"config":complete})),
            ("hunt.preflight", json!({"config":complete})),
            ("hunt.start", json!({"config":complete})),
        ] {
            let result = g.request(command, payload);
            assert_eq!(fs::read(&file).unwrap(), before, "{mask} {command}");
            let err = result.unwrap_err();
            assert!(
                err.message.contains("correction") && err.message.contains("备份"),
                "{err:?}"
            );
        }
    }
    // 旧文件整项缺省仍可读，完整配置保存后再次打开保持原参数。
    let mut legacy = complete.clone();
    legacy.as_object_mut().unwrap().remove("correction");
    fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(read(&g)["correction"], complete["correction"]);
    let mut custom = complete;
    custom["correction"] = json!({"maxAdv":50,"attempts":3,"onFail":"reseed","reseedAttempts":2});
    save(&g, &custom);
    assert_eq!(set(&g, 483, false, 75)["correction"], custom["correction"]);
}

#[test]
fn threshold_edit_must_follow_72_then_74_across_restarts_and_stale_windows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut g = gateway(root);
    for s in [387, 390, 393] {
        let mut c = read(&g);
        c["target"]["species"] = json!(s);
        c["starterAuto"] = json!(true);
        assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], 66);
        c["starterAuto"] = json!(false);
        save(&g, &c);
        let mut c = set(&g, s, false, 72);
        c["starterAuto"] = json!(true);
        let mut c = save(&g, &c);
        assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], 72);
        c["starterShinyThresholdSec"] = json!(6.25);
        c["shinyThresholdSec"] = json!(0);
        c["syncMode"] = json!("noSync");
        c["syncNature"] = json!("固执");
        c["scripts"]["reverse"] = json!("a.ecs");
        let stale = save(&g, &c);
        c["starterAuto"] = json!(false);
        save(&g, &c);
        set(&g, s, false, 74);
        drop(g);
        g = gateway(root);
        let mut c = read(&g);
        c["starterAuto"] = json!(true);
        assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], 74, "{c}");
        assert!(c["starterDelaysBySpecies"][s.to_string()].is_null());
        assert_eq!(c["shinyThresholdSec"], 0.0);
        assert_eq!(c["starterShinyThresholdSec"], 6.25);
        assert_eq!(c["syncMode"], "noSync");
        assert_eq!(c["syncNature"], "固执");
        assert_eq!(c["scripts"]["reverse"], "a.ecs");
        set(&g, s, false, 100);
        let item = preview(&g, &stale);
        assert_eq!(item["delay"]["nextEstimate"], 100);
        assert_eq!(item["status"], "missing");
        let file = root.join("automation/hunt.json");
        let original = fs::read(&file).unwrap();
        assert!(g.request("hunt.start", json!({"config":stale})).is_err());
        assert_eq!(original, fs::read(&file).unwrap());
        set(&g, s, true, 74);
        let mut newer = stale.clone();
        newer["profile"]["tid"] = json!(456);
        newer["scripts"]["seed"] = json!("b.ecs");
        newer["target"]["groups"] = json!([{}, {}]);
        assert_eq!(preview(&g, &save(&g, &newer))["delay"]["nextEstimate"], 74);
        newer["target"]["species"] = json!(493);
        newer["starterAuto"] = json!(false);
        save(&g, &newer);
        set(&g, 493, false, 65);
    }
}

#[test]
fn invalid_documents_cannot_be_hidden_or_replaced_by_any_entry() {
    for case in [
        "duplicate_hunt",
        "duplicate_profile",
        "duplicate_filter",
        "duplicate_strategy",
        "duplicate_species",
        "duplicate_mode",
        "target_array",
        "unknown_nature",
        "unknown_characteristic",
        "loop_array",
        "start_object",
        "on_fail",
        "sync_mode",
        "strategy_object",
        "policy_object",
        "483",
        "ordinary",
        "shadow",
        "managed_target",
        "invalid_strategy",
        "legacy_strategy",
        "legacy_round",
        "retired",
        "hunt_json",
        "version",
        "sample",
        "mode",
        "legacy",
        "sample_json",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = gateway(root);
        let mut c = read(&g);
        c["shinyThresholdSec"] = json!(4.0);
        save(&g, &c);
        drop(g);
        let file = root.join("automation/hunt.json");
        let db = root.join("automation/delay-samples-v1.json");
        let mut stored = c.clone();
        let mut doc = json!({"version":1,"legacy_baselines":{},"modes":{}});
        match case {
            // SPEC-09/10/9C：位置数组、对象形式的字符串枚举、未知策略均不得借单项写回改成另一种设置。
            "target_array" => stored["target"] = json!([387, [{}]]),
            // SPEC-21/9C：原件上的生效名称失效时，单项 Delay、校准和缓存整档也不能改写它。
            "unknown_nature" => {
                stored["target"]["groups"] = json!([{}, {"natures":["不存在的性格"]}])
            }
            "unknown_characteristic" => {
                stored["target"]["groups"] = json!([{}, {"characteristics":["不存在的个性"]}])
            }
            "loop_array" => stored["loop"] = json!(["count", 123]),
            "start_object" => stored["start"] = json!({"capture":null}),
            "on_fail" => stored["correction"]["onFail"] = json!("oops"),
            "sync_mode" => stored["syncMode"] = json!("oops"),
            "strategy_object" => stored["delay"]["strategy"] = json!({"fixed":null}),
            "policy_object" => stored["delay"]["multiCandidatePolicy"] = json!({"ignore":null}),
            "483" => stored["starterDelaysBySpecies"]["483"] = policy(72),
            "ordinary" => stored["delaysBySpecies"]["494"] = policy(77),
            "managed_target" => {
                stored["target"]["species"] = json!(483);
                stored["starterAuto"] = json!(true);
            }
            "invalid_strategy" => {
                stored["delaysBySpecies"]["387"] = policy(77);
                stored["delaysBySpecies"]["387"]["strategy"] = json!("damaged");
            }
            "legacy_strategy" => {
                doc["legacy_baselines"]["387"] = json!({"config":{"window_size":0},"samples":[]})
            }
            "legacy_round" => {
                doc["legacy_baselines"]["387"] = json!({"config":{},"samples":[{"candidates":[71],"round_number":0,"excluded":false}]})
            }
            "shadow" => {
                stored["delaysBySpecies"]["387"] = policy(72);
                stored["delay"]["window"] = json!(0);
            }
            "retired" => stored["starterDelay"] = policy(66),
            "version" => doc["version"] = json!(2),
            "sample" => {
                doc["modes"]["387"]["normal"] =
                    json!([{"candidates":[72],"round_number":0,"excluded":false}])
            }
            "mode" => doc["modes"]["483"]["starter"] = json!([]),
            "legacy" => doc["legacy_baselines"]["494"] = json!({"config":{},"samples":[]}),
            _ => (),
        }
        fs::write(
            &file,
            // SPEC-9C/32：必须手写重复键。先转为 Value 会把前一个档案、条件或策略折叠掉。
            match case {
                "hunt_json" => "{".into(),
                "duplicate_hunt" => format!(r#"{{"profile":{{"version":"SP"}},{}"#, &stored.to_string()[1..]),
                "duplicate_profile" => stored.to_string().replacen(r#""profile":{"#, r#""profile":{"t\u0069d":42,"#, 1),
                "duplicate_filter" => stored.to_string().replacen(r#""groups":[{"#, r#""groups":[{"shiny":"star","#, 1),
                "duplicate_strategy" => stored.to_string().replacen(r#""starterDelaysBySpecies":{}"#, r#""starterDelaysBySpecies":{"387":{},"387":{"strategy":"fixed","base":74,"nextEstimate":74,"window":5}}"#, 1),
                _ => stored.to_string(),
            },
        )
        .unwrap();
        fs::write(
            &db,
            // SPEC-09/9C：同一物种或模式重名时，后一个空桶不能吞掉前面的真实样本。
            match case {
                "sample_json" => "[".into(),
                "duplicate_species" => r#"{"version":1,"legacy_baselines":{},"modes":{"387":{"normal":[{"round_number":1,"candidates":[71],"excluded":false}]},"387":{}}}"#.into(),
                "duplicate_mode" => r#"{"version":1,"legacy_baselines":{},"modes":{"387":{"normal":[{"round_number":1,"candidates":[71],"excluded":false}],"normal":[]}}}"#.into(),
                _ => doc.to_string(),
            },
        )
        .unwrap();
        let before = (fs::read(&file).unwrap(), fs::read(&db).unwrap());
        c["shinyThresholdSec"] = json!(7.5);
        for (command, payload) in [
            ("hunt.saveConfig", json!({"calibrationThresholdSec":6.25})),
            ("hunt.saveConfig", json!({"config":c})),
            ("hunt.getConfig", json!({})),
            (
                "hunt.saveConfig",
                json!({"delayUpdate":update(387,false,70)}),
            ),
            (
                "hunt.saveConfig",
                json!({"config":c,"delayUpdates":[update(390,true,60),update(387,false,72)]}),
            ),
            ("hunt.preflight", json!({"config":c})),
            ("hunt.start", json!({"config":c})),
            (
                "hunt.setDelaySampleExcluded",
                json!({"species":387,"round":1,"excluded":true}),
            ),
            ("hunt.clearDelaySamples", json!({"species":387})),
        ] {
            let result = gateway(root).request(command, payload);
            assert_eq!(
                (fs::read(&file).unwrap(), fs::read(&db).unwrap()),
                before,
                "{case} {command}"
            );
            let e = result.unwrap_err();
            assert!(
                e.message.contains("备份") && e.message.contains("重新配置"),
                "{case} {command} {e:?}"
            );
        }
    }
}

#[test]
fn fixed_and_measured_delays_use_the_actual_200_frame_window() {
    for n in [0, 1, 66, 77, 78, u32::MAX] {
        for strategy in ["fixed", "last", "rolling"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut store = DelayStore::open(root).unwrap();
            store.append(387, "starter", vec![n], None, false).unwrap();
            let g = gateway(root);
            let c = set(&g, 387, true, 72);
            let file = root.join("automation/hunt.json");
            let before = fs::read(&file).unwrap();
            let mut u = update(
                387,
                true,
                if strategy == "fixed" {
                    n
                } else if n < 78 {
                    100
                } else {
                    1
                },
            );
            u["delay"]["strategy"] = json!(strategy);
            u["delay"]["nextEstimate"] = json!(if n < 78 { 999 } else { 1 });
            for payload in [
                json!({"delayUpdate":u}),
                json!({"config":c,"delayUpdates":[update(393,false,100),u]}),
            ] {
                let result = g.request("hunt.saveConfig", payload);
                assert_eq!(result.is_ok(), n < 78, "{strategy} {n} {result:?}");
                if n >= 78 {
                    assert_eq!(fs::read(&file).unwrap(), before);
                } else {
                    // SPEC-08：提交人传入的 nextEstimate 不能伪造真实样本的回执或后续读数。
                    assert_eq!(
                        result.unwrap()["starterDelaysBySpecies"]["387"]["nextEstimate"],
                        n
                    );
                    let mut draft = read(&g);
                    assert_eq!(draft["starterDelaysBySpecies"]["387"]["nextEstimate"], n);
                    draft["starterAuto"] = json!(true);
                    assert_eq!(preview(&g, &draft)["delay"]["nextEstimate"], n);
                }
            }
        }
    }
}

#[test]
fn restored_write_time_cannot_hide_replaced_sample_library() {
    // SPEC-9C：备份工具可以保留最后修改时间。同长度的新版本也必须重新验证。
    for (command, args) in [
        (
            "hunt.saveConfig",
            json!({"delayUpdate":update(387,false,74)}),
        ),
        ("hunt.getConfig", json!({})),
        ("hunt.delaySamples", json!({"species":387})),
        (
            "hunt.setDelaySampleExcluded",
            json!({"species":387,"round":1,"excluded":true}),
        ),
        ("hunt.clearDelaySamples", json!({"species":387})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        DelayStore::open(root)
            .unwrap()
            .append(387, "normal", vec![72], None, false)
            .unwrap();
        let g = gateway(root);
        set(&g, 387, false, 72);
        let file = root.join("automation/hunt.json");
        let db = root.join("automation/delay-samples-v1.json");
        let old = fs::read(&file).unwrap();
        let modified = fs::metadata(&db).unwrap().modified().unwrap();
        let source = fs::read_to_string(&db).unwrap();
        let broken = source.replacen("\"version\": 1", "\"version\": 2", 1);
        assert_ne!(source, broken);
        fs::write(&db, &broken).unwrap();
        fs::File::options()
            .write(true)
            .open(&db)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(fs::metadata(&db).unwrap().modified().unwrap(), modified);
        let result = g.request(command, args);
        assert_eq!(fs::read(&file).unwrap(), old, "{command}");
        assert_eq!(fs::read(&db).unwrap(), broken.as_bytes(), "{command}");
        assert!(result.unwrap_err().message.contains("备份"));
    }
}

#[test]
fn unrelated_edits_preserve_nested_extensions() {
    // SPEC-9C：未知扩展应随其所属策略、只读基线和样本一起保留。
    for starter in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = gateway(root);
        let mut c = set(&g, 387, starter, 72);
        let table = if starter {
            "starterDelaysBySpecies"
        } else {
            "delaysBySpecies"
        };
        c[table]["387"]["extension"] = json!({"keep":[1,2]});
        fs::write(root.join("automation/hunt.json"), c.to_string()).unwrap();
        let db = root.join("automation/delay-samples-v1.json");
        let sample =
            json!({"candidates":[71],"round_number":1,"excluded":false,"extension":"keep"});
        let mut current = sample.clone();
        current["round_number"] = json!(2);
        let legacy = json!({"config":{"extension":"keep"},"samples":[sample],"next_round_number":2,"extension":"keep"});
        fs::write(&db,json!({"version":1,"legacy_baselines":{"387":legacy},"modes":{"387":{"normal":[current]},"390":{"starter":[sample]}}}).to_string()).unwrap();
        set(&g, 387, !starter, 70);
        g.request("hunt.clearDelaySamples", json!({"species":390}))
            .unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(db).unwrap()).unwrap();
        assert_eq!(read(&g)[table]["387"]["extension"], json!({"keep":[1,2]}));
        for path in [
            "/legacy_baselines/387",
            "/legacy_baselines/387/config",
            "/legacy_baselines/387/samples/0",
            "/modes/387/normal/0",
        ] {
            assert_eq!(doc.pointer(path).unwrap()["extension"], "keep", "{path}");
        }
    }
}

#[test]
fn empty_update_lists_never_import_stale_starter_readback() {
    // SPEC-9C：兼容空表和现行空列表均表示仅编辑阈值，不能创建专属槽。
    for s in [387, 390, 393] {
        for updates in [
            json!({"starterDelayUpdates":{}}),
            json!({"delayUpdates":[]}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let g = gateway(dir.path());
            let mut c = set(&g, s, false, 72);
            c["target"]["species"] = json!(s);
            c["starterAuto"] = json!(true);
            c["starterShinyThresholdSec"] = json!(6.0);
            c["starterDelaysBySpecies"][s.to_string()] = policy(72);
            let mut p = updates;
            p["config"] = c;
            g.request("hunt.saveConfig", p).unwrap();
            let result = set(&g, s, false, 74);
            assert_eq!(preview(&g, &result)["delay"]["nextEstimate"], 74);
            assert!(result["starterDelaysBySpecies"][s.to_string()].is_null());
        }
    }
}

#[test]
fn modern_delay_lists_supersede_legacy_starter_updates_in_all_requests() {
    // SPEC-09/9C：判闪校准只改阈值；同传的旧表不能覆盖已存策略、与显式更新冲突或拦截启动。
    for (updates, legacy, estimate) in [
        (json!([]), json!({"387":policy(70)}), 72),
        (
            json!([update(387, true, 74)]),
            json!({"387":policy(70)}),
            74,
        ),
        (json!([]), json!({"390":policy(78)}), 72),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let g = gateway(dir.path());
        let mut c = set(&g, 387, true, 72);
        c["starterAuto"] = json!(true);
        c["starterShinyThresholdSec"] = json!(6.5);
        let payload = json!({"config":c,"delayUpdates":updates,"starterDelayUpdates":legacy});
        let rx = g.subscribe_events();
        let file = dir.path().join("automation/hunt.json");
        let before = fs::read(&file).unwrap();
        let item = preview_with(&g, &payload);
        assert_eq!(item["status"], "ok", "{item}");
        assert_eq!(item["delay"]["nextEstimate"], estimate);
        // 缺设备的合成环境仍由业务预检拦截，预检和未受理的启动不写盘。
        let error = g.request("hunt.start", payload.clone()).unwrap_err();
        assert_eq!(
            error.code.as_deref(),
            Some("PREFLIGHT_BLOCKED"),
            "{error:?}"
        );
        assert_eq!(fs::read(&file).unwrap(), before);
        let saved = g.request("hunt.saveConfig", payload).unwrap();
        assert_eq!(saved["starterShinyThresholdSec"], 6.5);
        assert_eq!(
            saved["starterDelaysBySpecies"],
            json!({"387":policy(estimate)})
        );
        assert_eq!(read(&gateway(dir.path())), saved);
        let events = rx
            .try_iter()
            .filter(|e| e.event["type"] == "delay.estimate");
        assert_eq!(events.count(), updates.as_array().unwrap().len());
    }
}

#[test]
fn delay_events_follow_the_edited_species_and_bucket() {
    // SPEC-09：另一窗口停留在普通 100 时，划除托管 72 后应通知该桶的 66。
    for s in [387, 390, 393] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut store = DelayStore::open(root).unwrap();
        store.append(s, "starter", vec![72], None, false).unwrap();
        let g = gateway(root);
        let mut u = update(s, true, 66);
        u["delay"]["strategy"] = json!("last");
        g.request("hunt.saveConfig", json!({"delayUpdate":u}))
            .unwrap();
        let rx = g.subscribe_events();
        let events = || {
            rx.try_iter()
                .map(|e| e.event)
                .filter(|e| e["type"] == "delay.estimate")
                .map(|e| {
                    (
                        e["species"].clone(),
                        e["starter"].clone(),
                        e["nextEstimate"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for (excluded, next) in [(true, 66), (false, 72)] {
            g.request(
                "hunt.setDelaySampleExcluded",
                json!({"species":s,"starter":true,"round":1,"excluded":excluded}),
            )
            .unwrap();
            assert_eq!(events(), [(json!(s), json!(true), json!(next))]);
        }
        g.request("hunt.clearDelaySamples", json!({"species":s}))
            .unwrap();
        assert_eq!(
            events(),
            [
                (json!(s), json!(false), json!(100)),
                (json!(s), json!(true), json!(66))
            ]
        );
        set(&g, s, true, 73);
        assert_eq!(events(), [(json!(s), json!(true), json!(73))]);
        let other = if s == 387 { 390 } else { 387 };
        set(&g, other, false, 74);
        assert_eq!(
            events(),
            [
                (json!(other), json!(false), json!(74)),
                (json!(other), json!(true), json!(74))
            ]
        );
        // 新窗口重连后需要能恢复两种模式的最新值，不能按图鉴号合并丢失一个桶。
        let snapshots = g
            .snapshot_bundle()
            .events
            .into_iter()
            .filter(|e| e["type"] == "delay.estimate" && e["species"] == s)
            .collect::<Vec<_>>();
        assert_eq!(snapshots.len(), 2);
        assert!(
            snapshots
                .iter()
                .any(|e| e["starter"] == false && e["nextEstimate"] == 100)
        );
        assert!(
            snapshots
                .iter()
                .any(|e| e["starter"] == true && e["nextEstimate"] == 73)
        );
    }
}

#[test]
fn invalid_buckets_do_not_return_a_plausible_empty_page() {
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    for (s, starter) in [(0, false), (494, false), (483, true), (493, true)] {
        assert!(
            g.request("hunt.delaySamples", json!({"species":s,"starter":starter}))
                .is_err()
        );
    }
}

#[test]
fn mixed_or_invalid_requests_are_atomic_even_after_cache_warmup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let g = gateway(root);
    let mut c = set(&g, 387, false, 72);
    let file = root.join("automation/hunt.json");
    let old = fs::read(&file).unwrap();
    c["shinyThresholdSec"] = json!(7.5);
    let u = update(387, false, 74);
    let mut bad = c.clone();
    bad["starterDelay"] = policy(66);
    for p in [
        json!({"config":bad}),
        json!({"config":c,"delayUpdate":u}),
        json!({"delayUpdate":u,"delayUpdates":[]}),
        json!({"config":c,"starterDelayUpdates":null}),
        json!({"config":c,"starterDelayUpdates":[]}),
        json!({"config":c,"delayUpdates":null}),
        json!({"config":c,"delayUpdates":[u,update(483,true,74)]}),
        json!({"config":c,"delayUpdates":[u,update(387,false,77)]}),
        json!({"config":c,"delayUpdates":[update(390,true,78),update(390,true,74)]}),
    ] {
        assert!(g.request("hunt.saveConfig", p.clone()).is_err(), "{p}");
        assert_eq!(fs::read(&file).unwrap(), old);
    }
    fs::write(
        root.join("automation/delay-samples-v1.json"),
        r#"{"version":2,"legacy_baselines":{},"modes":{}}"#,
    )
    .unwrap();
    assert!(g.request("hunt.saveConfig", json!({"config":c})).is_err());
    assert_eq!(fs::read(&file).unwrap(), old);
}

#[test]
fn baseline_exclusions_and_species_clear_only_affect_future_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = ConfigStore::new(root);
    let db = root.join("automation/delay-samples-v1.json");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let legacy = json!({"config":{},"samples":[{"candidates":[67],"round_number":1,"excluded":false}],"next_round_number":2});
    fs::write(
        &db,
        json!({"version":1,"legacy_baselines":{"387":legacy},"modes":{},"extension":"keep"})
            .to_string(),
    )
    .unwrap();
    let mut store = DelayStore::open(root).unwrap();
    for (mode, n) in [("normal", 75), ("starter", 71)] {
        store.append(387, mode, vec![n], None, false).unwrap();
    }
    let g = gateway(root);
    let mut c = read(&g);
    c["starterAuto"] = json!(true);
    c["extraKey"] = json!([1, 2]);
    let mut u = update(387, false, 72);
    u["delay"]["strategy"] = json!("last");
    g.request("hunt.saveConfig", json!({"config":c,"delayUpdates":[u]}))
        .unwrap();
    let delay = Mutex::new(store);
    let provider = StoreRoundConfigProvider::new(&cfg, &delay);
    let first = provider.freeze_first_round(&cfg.hunt().unwrap()).unwrap();
    assert_eq!(first.delay, 71);
    for (command, args) in [
        (
            "hunt.setDelaySampleExcluded",
            json!({"species":387,"round":2,"starter":true,"excluded":true}),
        ),
        ("hunt.clearDelaySamples", json!({"species":387})),
    ] {
        g.request(command, args).unwrap();
        *delay.lock().unwrap() = DelayStore::open(root).unwrap();
        assert_eq!(provider.latest_round_params(387, true).unwrap().delay, 67);
        assert_eq!(first.delay, 71);
        assert_eq!(
            read(&g)["delay"]["nextEstimate"],
            if command == "hunt.clearDelaySamples" {
                67
            } else {
                75
            }
        );
    }
    set(&g, 387, false, 76);
    assert_eq!(provider.latest_round_params(387, true).unwrap().delay, 76);
    assert_eq!(first.delay, 71);
    assert_eq!(read(&g)["extraKey"], json!([1, 2]));
    let doc: Value = serde_json::from_slice(&fs::read(&db).unwrap()).unwrap();
    assert_eq!(doc["extension"], "keep");
    assert_eq!(
        doc["legacy_baselines"]["387"]["samples"][0]["candidates"],
        json!([67])
    );
}

#[cfg(windows)]
#[test]
fn denied_atomic_replace_preserves_cached_and_persisted_values() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    DelayStore::open(root)
        .unwrap()
        .append(387, "normal", vec![72], None, false)
        .unwrap();
    let g = gateway(root);
    let c = set(&g, 387, false, 72);
    for (file, cmd, payload) in [
        (
            "hunt.json",
            "hunt.saveConfig",
            json!({"config":c,"delayUpdates":[update(387,true,74),update(390,false,70)]}),
        ),
        (
            "delay-samples-v1.json",
            "hunt.setDelaySampleExcluded",
            json!({"species":387,"round":1,"excluded":true}),
        ),
        (
            "delay-samples-v1.json",
            "hunt.clearDelaySamples",
            json!({"species":387}),
        ),
    ] {
        let path = root.join("automation").join(file);
        let previous = fs::read(&path).unwrap();
        let handle = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(g.request(cmd, payload).is_err());
        drop(handle);
        assert_eq!(previous, fs::read(&path).unwrap());
        assert_eq!(read(&g), c);
        assert_eq!(
            g.request("hunt.delaySamples", json!({"species":387}))
                .unwrap()["rows"][0]["excluded"],
            false
        );
    }
}

#[test]
fn corrupt_config_during_reverse_does_not_append_a_failed_round() {
    // SPEC-9C：反查保存前配置损坏时，不能一边向玩家报告失败，一边推进校准库轮号。
    for starter in [false, true] {
        for broken in ["{", r#"{"starterDelay":{}}"#] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut samples = DelayStore::open(root).unwrap();
            let mode = if starter { "starter" } else { "normal" };
            samples.append(387, mode, vec![72], None, false).unwrap();
            let file = root.join("automation/delay-samples-v1.json");
            let before = fs::read(&file).unwrap();
            fs::write(root.join("automation/hunt.json"), broken).unwrap();
            let cfg = ConfigStore::new(root);
            let store = Mutex::new(samples);
            assert!(
                StoreRoundConfigProvider::new(&cfg, &store)
                    .record_delay_sample(387, starter, vec![74])
                    .is_err()
            );
            assert_eq!(store.lock().unwrap().mode_samples(387, mode).len(), 1);
            assert_eq!(fs::read(&file).unwrap(), before);
        }
    }
}

/// 固定种子的线性同余生成器。失败信息带种子和序号，可直接重放同一组输入。
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// `frontend/src/contract/types.ts` 中 `HuntConfig` 的必填字段（`autoRecordOnShiny` 由前端兼容补齐，除外）。
const REQUIRED: [&str; 13] = [
    "target",
    "seedConfigId",
    "range",
    "maxWait",
    "start",
    "loop",
    "delay",
    "scripts",
    "starterAuto",
    "shinyThresholdSec",
    "escapeContinue",
    "correction",
    "transitionReserve",
];
/// 后续版本新增、旧客户端可能缺省的字段。已有配置时沿用磁盘值，不能被默认值替换。
const INHERITED: [&str; 6] = [
    "profile",
    "autoRecordOnShiny",
    "starterShinyThresholdSec",
    "reverseWindow",
    "syncMode",
    "syncNature",
];

fn without(config: &Value, fields: &[&str]) -> Value {
    let mut config = config.clone();
    for field in fields {
        config.as_object_mut().unwrap().remove(*field);
    }
    config
}

#[test]
fn empty_or_truncated_full_requests_cannot_reset_saved_player_settings() {
    // SPEC-32/9C：已确认反例 `{"config":{},"delayUpdates":[]}` 曾把 493/SP/444/555/7.5/p.ecs
    // 重置为 387/BD/12345/54321/4.0/空。三个提交入口都必须拒绝，两个文件逐字节不变。
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    DelayStore::open(root)
        .unwrap()
        .append(493, "normal", vec![72], None, false)
        .unwrap();
    let g = gateway(root);
    let mut c = read(&g);
    c["target"]["species"] = json!(493);
    c["profile"] = json!({"version":"SP","tid":444,"sid":555});
    c["shinyThresholdSec"] = json!(7.5);
    c["correction"] = json!({"maxAdv":120_000,"attempts":3,"onFail":"reseed","reseedAttempts":2});
    c["scripts"]["reverse"] = json!("p.ecs");
    c["extraKey"] = json!({"keep":[1,2]});
    let saved = g
        .request(
            "hunt.saveConfig",
            json!({"config":c,"delayUpdates":[update(493,false,72),update(387,true,70)]}),
        )
        .unwrap();
    assert_eq!(
        saved["profile"],
        json!({"version":"SP","tid":444,"sid":555})
    );
    let file = root.join("automation/hunt.json");
    let db = root.join("automation/delay-samples-v1.json");
    let before = (fs::read(&file).unwrap(), fs::read(&db).unwrap());
    let mut bad = vec![
        (
            "原始反例".to_owned(),
            json!({"config":{},"delayUpdates":[]}),
        ),
        ("空对象".into(), json!({"config":{}})),
        ("缺少 config".into(), json!({"delayUpdates":[]})),
        ("null".into(), json!({"config":null,"delayUpdates":[]})),
        ("数组".into(), json!({"config":[]})),
        ("字符串".into(), json!({"config":"493"})),
        ("数字".into(), json!({"config":0})),
        ("布尔".into(), json!({"config":true})),
        (
            "只有目标".into(),
            json!({"config":{"target":saved["target"]},"delayUpdates":[]}),
        ),
    ];
    // SPEC-09/10/9C：畸形的有效枚举、位置参数和未知处理策略也要在提交前拒绝。
    for (field, wrong) in [
        ("/target", json!([387, [{}]])),
        ("/loop", json!(["count", 2])),
        ("/loop", json!(["infinite"])),
        ("/start", json!({"script":null})),
        ("/start", json!({"capture":null})),
        ("/correction/onFail", json!("oops")),
        ("/syncMode", json!("oops")),
        ("/delay/strategy", json!({"fixed":null})),
        (
            "/delay",
            json!({"strategy":"fixed","base":72,"nextEstimate":72,"window":5,"multiCandidatePolicy":{"ignore":null}}),
        ),
    ] {
        let mut typed = saved.clone();
        *typed.pointer_mut(field).unwrap() = wrong.clone();
        bad.push((
            format!("{field}={wrong}"),
            json!({"config":typed,"delayUpdates":[]}),
        ));
    }
    for field in REQUIRED {
        let partial = without(&saved, &[field]);
        bad.push((
            format!("缺 {field}"),
            json!({"config":partial,"delayUpdates":[]}),
        ));
        bad.push((format!("旧调用缺 {field}"), json!({"config":partial})));
        for wrong in [Value::Null, json!([[]])] {
            let mut typed = saved.clone();
            typed[field] = wrong.clone();
            bad.push((
                format!("{field}={wrong}"),
                json!({"config":typed,"delayUpdates":[]}),
            ));
        }
    }
    // SPEC-32：输入框内的非有限数经 JSON 传输会变为 null，不能用缺省 ID 覆盖玩家档案。
    for field in ["tid", "sid"] {
        for value in [json!(-1), json!(65536), json!(0.5), Value::Null] {
            let mut draft = saved.clone();
            draft["profile"][field] = value.clone();
            bad.push((
                format!("profile.{field}={value}"),
                json!({"config":draft,"delayUpdates":[]}),
            ));
        }
    }
    // SPEC-32/9C：穷举两种嵌套对象的非完整子集，不允许任一缺字段的草稿重置玩家值。
    for (name, fields) in [
        ("profile", &["version", "tid", "sid"][..]),
        (
            "correction",
            &["maxAdv", "attempts", "onFail", "reseedAttempts"][..],
        ),
    ] {
        for mask in 1..(1 << fields.len()) {
            let removed: Vec<_> = fields
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(i, f)| (mask & (1 << i) != 0).then_some(f))
                .collect();
            let mut partial = saved.clone();
            partial[name] = without(&saved[name], &removed);
            bad.push((
                format!("{name} 缺 {removed:?}"),
                json!({"config":partial,"delayUpdates":[]}),
            ));
        }
        for wrong in [Value::Null, json!(["SP", 444, 555])] {
            let mut partial = saved.clone();
            partial[name] = wrong;
            bad.push((
                format!("{name} 类型不合法"),
                json!({"config":partial,"delayUpdates":[]}),
            ));
        }
    }
    let seed = 0x5EED_0401;
    let mut rng = Lcg(seed);
    for case in 0..48 {
        let mask = (rng.next() as u32 & 0x1FFF) | 1 << (rng.next() % 13);
        let removed: Vec<_> = REQUIRED
            .iter()
            .enumerate()
            .filter(|(i, _)| mask >> i & 1 == 1)
            .map(|(_, f)| *f)
            .collect();
        bad.push((
            format!("seed={seed:#x} case={case} 缺 {removed:?}"),
            json!({"config":without(&saved, &removed),"delayUpdates":[]}),
        ));
    }
    for (label, payload) in &bad {
        for command in ["hunt.saveConfig", "hunt.preflight", "hunt.start"] {
            let error = g.request(command, payload.clone()).unwrap_err();
            assert!(
                error.message.contains("原配置未修改"),
                "{label} {command}: {error:?}"
            );
            assert_eq!(
                (fs::read(&file).unwrap(), fs::read(&db).unwrap()),
                before,
                "{label} {command}"
            );
        }
    }
    assert_eq!(read(&g), saved);
    assert_eq!(read(&gateway(root)), saved);
    // SPEC-32：旧客户端不认识的后续字段缺省时沿用已保存档案，不回退成默认值。
    for field in INHERITED {
        for payload in [
            json!({"config":without(&saved, &[field]),"delayUpdates":[]}),
            json!({"config":without(&saved, &[field])}),
        ] {
            assert_eq!(
                g.request("hunt.saveConfig", payload).unwrap(),
                saved,
                "{field}"
            );
        }
    }
    assert_eq!(
        g.request(
            "hunt.saveConfig",
            json!({"config":without(&saved, &INHERITED)})
        )
        .unwrap(),
        saved
    );
    assert_eq!(read(&gateway(root)), saved);
    // 合法全量请求与单项 Delay 修改仍然生效。
    let mut edited = saved.clone();
    edited["shinyThresholdSec"] = json!(6.0);
    assert_eq!(save(&g, &edited)["shinyThresholdSec"], 6.0);
    assert_eq!(
        set(&g, 493, false, 74)["delaysBySpecies"]["493"]["base"],
        74
    );
    let restarted = read(&gateway(root));
    assert_eq!(restarted["profile"], saved["profile"]);
    assert_eq!(restarted["scripts"]["reverse"], "p.ecs");
    assert_eq!(restarted["extraKey"], json!({"keep":[1,2]}));
    assert_eq!(restarted["starterDelaysBySpecies"]["387"]["base"], 70);
    // 首次创建时没有可被覆盖的设置，旧调用的残缺草稿仍按默认值初始化（SPEC-32 默认档案）。
    let fresh = tempfile::tempdir().unwrap();
    let created = gateway(fresh.path())
        .request("hunt.saveConfig", json!({"config":{}}))
        .unwrap();
    assert_eq!(
        created["profile"],
        json!({"version":"BD","tid":12345,"sid":54321})
    );
    assert_eq!(read(&gateway(fresh.path())), created);
}

#[test]
fn explicit_update_lists_never_turn_stale_draft_delays_into_slots() {
    // SPEC-09/9C：已确认反例为空槽、托管回退 66，陈旧窗口带普通 100 只改阈值并提交
    // `delayUpdates: []` 后，普通 100 被写成显式槽，重启后托管读到 100 而无法启动。
    const SPECIES: [u32; 5] = [387, 390, 393, 483, 493];
    for s in SPECIES {
        let managed = s != 483 && s != 493;
        for stale in ["table", "top", "starter", "all"] {
            if stale == "starter" && !managed {
                continue; // 普通物种不能出现在托管表，草稿校验会直接拒绝。
            }
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut g = gateway(root);
            let mut c = read(&g);
            c["target"]["species"] = json!(s);
            c["starterAuto"] = json!(managed);
            let fallback = if managed { 66 } else { 100 };
            assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], fallback);
            match stale {
                "table" => c["delaysBySpecies"][s.to_string()] = policy(100),
                "top" => {
                    c["delay"] = policy(100);
                    c["delaySpecies"] = json!(s);
                }
                "starter" => c["starterDelaysBySpecies"][s.to_string()] = policy(100),
                _ => {
                    for other in SPECIES {
                        c["delaysBySpecies"][other.to_string()] = policy(100);
                    }
                    c["delay"] = policy(100);
                    c["delaySpecies"] = json!(s);
                }
            }
            let key = if managed {
                "starterShinyThresholdSec"
            } else {
                "shinyThresholdSec"
            };
            c[key] = json!(6.5);
            // SPEC-09/9C：显式 null 在三个入口均已被 decode_hunt 拒绝，锁住此原始入口，
            // 防止后续重构只按 Option 反序列化而把 null 误当成旧客户端未传更新表。
            for field in ["delayUpdates", "starterDelayUpdates"] {
                let mut invalid = json!({"config":c});
                invalid[field] = Value::Null;
                for command in ["hunt.saveConfig", "hunt.preflight", "hunt.start"] {
                    let error = g.request(command, invalid.clone()).unwrap_err();
                    assert!(
                        error.message.contains("Delay 更新格式无效"),
                        "{command} {field}"
                    );
                    assert!(!root.join("automation/hunt.json").exists());
                    assert!(!root.join("automation/delay-samples-v1.json").exists());
                }
            }
            let saved = save(&g, &c);
            assert_eq!(saved["delaysBySpecies"], json!({}), "{s} {stale}");
            assert_eq!(saved["starterDelaysBySpecies"], json!({}), "{s} {stale}");
            drop(g);
            g = gateway(root);
            let mut c = read(&g);
            assert_eq!(c[key], 6.5);
            assert_eq!(c["delaysBySpecies"], json!({}), "{s} {stale}");
            c["starterAuto"] = json!(managed);
            let item = preview(&g, &c);
            assert_eq!(item["delay"]["nextEstimate"], fallback, "{s} {stale}");
            assert_eq!(item["status"], "ok", "{s} {stale}");
        }
        // 显式普通 100 保留真实语义：托管不回退 66，而是拒绝启动；专属策略优先于普通策略。
        let dir = tempfile::tempdir().unwrap();
        let g = gateway(dir.path());
        let mut c = set(&g, s, false, 100);
        c["target"]["species"] = json!(s);
        c["starterAuto"] = json!(managed);
        let item = preview(&g, &c);
        assert_eq!(item["delay"]["nextEstimate"], 100);
        assert_eq!(item["status"], if managed { "missing" } else { "ok" });
        if managed {
            let mut c = set(&g, s, true, 70);
            c["target"]["species"] = json!(s);
            c["starterAuto"] = json!(true);
            assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], 70);
            // 其他物种互不影响：同批另一只御三家仍按自身空槽回退 66。
            let other = if s == 387 { 390 } else { 387 };
            c["target"]["species"] = json!(other);
            assert_eq!(preview(&g, &c)["delay"]["nextEstimate"], 66);
        }
        let restarted = read(&gateway(dir.path()));
        assert_eq!(restarted["delaysBySpecies"][s.to_string()]["base"], 100);
    }
    // 兼容：未提交更新列表的旧调用仍可首次填入当前物种空槽，已有槽不被草稿改写。
    for legacy in [json!({}), json!({"starterDelayUpdates":{}})] {
        let dir = tempfile::tempdir().unwrap();
        let g = gateway(dir.path());
        let mut c = read(&g);
        c["delaysBySpecies"]["387"] = policy(72);
        let mut payload = legacy.clone();
        payload["config"] = c.clone();
        let saved = g.request("hunt.saveConfig", payload.clone()).unwrap();
        assert_eq!(saved["delaysBySpecies"]["387"]["base"], 72, "{legacy}");
        c["delaysBySpecies"]["387"] = policy(100);
        payload["config"] = c;
        let saved = g.request("hunt.saveConfig", payload).unwrap();
        assert_eq!(saved["delaysBySpecies"]["387"]["base"], 72, "{legacy}");
    }
}

#[test]
fn preflight_save_and_start_reject_the_same_explicit_delay_updates() {
    // SPEC-08：已确认反例为当前托管 387，同时提交 390 的托管 fixed 78：
    // 预检显示 Delay 正常，保存和启动却拒绝。三者必须共用同一判断。
    for strategy in [
        "fixed", "last", "mode", "median", "rolling", "ema", "trimmed", "dense",
    ] {
        for n in [0, 1, 66, 77, 78, u32::MAX] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            DelayStore::open(root)
                .unwrap()
                .append(390, "starter", vec![n], None, false)
                .unwrap();
            let g = gateway(root);
            let mut c = read(&g);
            c["starterAuto"] = json!(true);
            let c = save(&g, &c);
            let file = root.join("automation/hunt.json");
            let db = root.join("automation/delay-samples-v1.json");
            let before = (fs::read(&file).unwrap(), fs::read(&db).unwrap());
            let valid = n < 78;
            // 基准与样本同为 n，使八种策略的真实估算都是 n（EMA 等会混合基准值）。
            let mut u = update(390, true, n);
            u["delay"]["strategy"] = json!(strategy);
            // 伪造的回显不能影响判断，动态策略按 390 托管桶的真实样本估算。
            u["delay"]["nextEstimate"] = json!(if valid { 999 } else { 1 });
            for updates in [
                json!([u]),
                json!([update(393, false, 100), u, update(387, false, 72)]),
            ] {
                let payload = json!({"config":c,"delayUpdates":updates});
                let label = format!("{strategy} {n} {updates}");
                let item = preview_with(&g, &payload);
                assert_eq!(
                    (fs::read(&file).unwrap(), fs::read(&db).unwrap()),
                    before,
                    "{label}"
                );
                assert_eq!(item["status"] == "ok", valid, "{label} {item}");
                let saved = g.request("hunt.saveConfig", payload.clone());
                assert_eq!(saved.is_ok(), valid, "{label} {saved:?}");
                if valid {
                    fs::write(&file, &before.0).unwrap();
                    continue;
                }
                let message = saved.unwrap_err().message;
                assert!(
                    message.contains("390") && message.contains("托管"),
                    "{message}"
                );
                assert_eq!(item["why"], message, "{label}");
                let started = g.request("hunt.start", payload).unwrap_err();
                assert_eq!(started.message, message, "{label}");
                assert_eq!(
                    (fs::read(&file).unwrap(), fs::read(&db).unwrap()),
                    before,
                    "{label}"
                );
            }
        }
    }
}

fn preview_with(g: &CoreGateway, payload: &Value) -> Value {
    let p = g.request("hunt.preflight", payload.clone()).unwrap();
    p["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "delay")
        .unwrap()
        .clone()
}

#[test]
fn spec9c_filter_names_protect_saved_hunt_and_starter_targets() {
    // SPEC-08/21/9C：可以先保存没有脚本的草稿，不能把第二组的错误选项存到下一轮。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/hunt.json");
    for starter in [false, true] {
        let mut config = read(&g);
        config["starterAuto"] = json!(starter);
        config["target"]["groups"] =
            json!([{}, {"natures":[" 胆小 "],"characteristics":[" 喜欢跑步 "],"扩展":23}]);
        let saved = save(&g, &config);
        assert_eq!(read(&g)["target"], config["target"]);
        let before = fs::read(&file).unwrap();
        let events = g.subscribe_events();
        for (field, group) in [
            ("性格", json!({"natures":["固执", "未知"]})),
            ("性格", json!({"natures":["不存在的性格"]})),
            ("个性", json!({"characteristics":["不存在的个性"]})),
            ("个性", json!({"characteristics":[" "]})),
            (
                "性格",
                json!({"natures":["胆小", " "], "characteristicIds":[15]}),
            ),
            (
                "个性",
                json!({"characteristicIds":[], "characteristics":["喜欢跑步", "未知"]}),
            ),
            (
                "个性",
                json!({"characteristicIds":[30], "characteristics":["喜欢跑步"]}),
            ),
            // SPEC-9C：有效编号仅允许忽略不再使用的译名，不能掩盖数组类型损坏。
            (
                "个性",
                json!({"characteristicIds":[15], "characteristics":[1]}),
            ),
        ] {
            let mut draft = saved.clone();
            draft["target"]["groups"][1] = group.clone();
            for updates in [json!([]), json!([update(387, starter, 72)])] {
                for command in ["hunt.saveConfig", "hunt.preflight", "hunt.start"] {
                    let result = g.request(command, json!({"config":draft,"delayUpdates":updates}));
                    assert!(
                        fs::read(&file).unwrap() == before,
                        "{command} 改写原件 {group}"
                    );
                    let err = result.unwrap_err();
                    assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"));
                    assert!(
                        err.message.contains("第 2 组")
                            && err.message.contains(field)
                            && err.message.contains("原配置未修改")
                            && !err.message.contains("备份"),
                        "{err:?}"
                    );
                }
            }
        }
        assert_eq!(read(&g), saved);
        assert!(
            !events
                .try_iter()
                .any(|e| e.event["type"] == "delay.estimate")
        );
    }
}

#[test]
fn spec9c_filter_names_preserve_legacy_labels_and_prefer_nonempty_ids() {
    // SPEC-21：全部标准名称和旧译名都可用。非空编号使残留文字失效，往返时仍保留原文。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let names = json!({"natures": bdsp_rng::species::NATURES, "characteristics": bdsp_rng::species::CHARACTERISTICS});
    let aliases = json!({"characteristics":[" 喜欢跑步 ","冒失","有点轻浮","非常讲究","意志坚强","讨厌输","有一点点爱逞强","很爱面子"]});
    let ids = json!({"characteristicIds":[0,15,29],"characteristics":["不再使用的译名"]});
    let mut config = read(&g);
    config["target"]["groups"] =
        json!([names, aliases, ids, {"natures":[],"characteristics":[],"characteristicIds":[]}]);
    save(&g, &config);
    assert_eq!(read(&g)["target"], config["target"]);
    let preset = json!({"name":"兼容","filter":ids,"groups":[names, aliases]});
    g.request("static.savePreset", preset.clone()).unwrap();
    assert_eq!(
        g.request("static.presets", json!({})).unwrap(),
        json!([preset])
    );
}

#[test]
fn spec9c_filter_names_protect_static_queries_and_stored_presets() {
    // SPEC-21/9C：同一条件在生成、保存及重读预设时都要验证，删除另一项也不能重写坏档。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/static-presets.json");
    let valid = json!({"name":"有效","filter":{"natures":["胆小"]}});
    g.request("static.savePreset", valid.clone()).unwrap();
    let before = fs::read(&file).unwrap();
    for bad in [
        json!({"natures":["不存在的性格"]}),
        json!({"natures":["固执", "未知"]}),
        json!({"natures":["未知"], "characteristicIds":[15]}),
        json!({"characteristics":["喜欢跑步", "未知"], "characteristicIds":[]}),
        json!({"characteristics":[" "]}),
        // SPEC-21：独立表性格沿用精确匹配，不能因自动目标去除空白而放宽预设的校验。
        json!({"natures":[" 胆小 "]}),
        json!({"characteristics":["不存在的个性"]}),
        json!({"characteristicIds":[30],"characteristics":["喜欢跑步"]}),
        json!({"statMax":[0,null,null,null,null,null]}),
    ] {
        for (filter, groups) in [(bad.clone(), json!([])), (json!({}), json!([{}, bad]))] {
            let query = json!({"seed0":"1","seed1":"2","initialAdv":0,"extraAdv":0,"offset":0,"species":387,"lead":"none","filter":filter,"groups":groups});
            assert!(
                g.request("static.generate", json!({"query":query}))
                    .is_err()
            );
            let draft = json!({"name":"有效","filter":filter,"groups":groups});
            assert!(g.request("static.savePreset", draft).is_err());
            assert_eq!(fs::read(&file).unwrap(), before);
            let damaged =
                serde_json::to_vec(&json!([valid,{"name":"损坏","filter":filter,"groups":groups}]))
                    .unwrap();
            fs::write(&file, &damaged).unwrap();
            for (command, payload) in [
                ("static.deletePreset", json!({"name":"有效"})),
                ("static.presets", json!({})),
                ("static.savePreset", json!({"name":"另一项","filter":{}})),
            ] {
                let result = g.request(command, payload);
                assert!(
                    fs::read(&file).unwrap() == damaged,
                    "{command} 改写原件 {bad}"
                );
                let err = result.unwrap_err();
                assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"));
                assert!(err.message.contains("备份"));
            }
            fs::write(&file, &before).unwrap();
        }
    }
}

#[test]
fn spec21_invalid_filter_fields_cannot_replace_a_hunt_or_static_preset() {
    // SPEC-21/9C：第二组中的坏字段不能被第一组掩盖，也不能把越界的体型规范化成不限。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let saved = save(&g, &read(&g));
    let preset = json!({"name":"保留","filter":{"height":[0,254]}});
    g.request("static.savePreset", preset).unwrap();
    let files = || {
        (
            fs::read(dir.path().join("automation/hunt.json")).unwrap(),
            fs::read(dir.path().join("automation/static-presets.json")).unwrap(),
        )
    };
    let before = files();
    let events = g.subscribe_events();
    for bad in [
        json!({"statMin":0}),
        json!({"ivMax":"坏数据"}),
        json!({"height":[0,256]}),
        json!({"weight":[2,1]}),
        json!({"ivMin":[32,0,0,0,0,0]}),
        json!({"natures":[1]}),
        json!({"characteristics":"错"}),
        json!({"characteristicIds":[30]}),
        json!({"ability":3}),
        json!({"ability":"1"}),
        json!({"gender":[]}),
        json!({"shiny":"unknown"}),
    ] {
        let mut draft = saved.clone();
        draft["target"]["groups"] = json!([{}, bad]);
        for command in ["hunt.saveConfig", "hunt.preflight", "hunt.start"] {
            let err = g.request(command, json!({"config":draft})).unwrap_err();
            assert_eq!(err.code.as_deref(), Some("CONFIG_INVALID"), "{bad}");
            assert!(err.message.contains("原配置未修改"), "{err:?}");
            assert_eq!(files(), before, "{command} {bad}");
        }
        let result = g.request("static.savePreset", json!({"name":"保留","filter":bad}));
        assert!(result.is_err(), "{bad}");
        assert_eq!(files(), before, "{bad}");
    }
    assert_eq!(read(&g), saved);
    for event in events.try_iter() {
        assert_ne!(event.event["type"], "run.preparing");
        assert_ne!(event.event["type"], "delay.estimate");
    }
}

#[test]
fn spec9c_stat_bounds_cannot_replace_a_saved_target_or_a_static_preset() {
    // SPEC-9C/21：坏条件既不能覆盖合法配置，也不能通过单项更新把损坏文件悄悄写回。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let mut cfg = read(&g);
    let valid =
        json!({"statMin":[1,null,null,null,null,999],"statMax":[999,null,null,null,null,null]});
    cfg["target"]["groups"] = json!([{}, valid]);
    let saved = save(&g, &cfg);
    let file = dir.path().join("automation/hunt.json");
    let before = fs::read(&file).unwrap();
    let presets = g
        .request("static.savePreset", json!({"name":"边界","filter":valid}))
        .unwrap();
    for bad in [
        json!([0, null, null, null, null, null]),
        json!([null, null, null, null, null, 1000]),
        json!([-1, null, null, null, null, null]),
        json!([12.5, null, null, null, null, null]),
        json!([1]),
        json!([null, null, null, null, null, null, null]),
        json!({}),
    ] {
        for key in ["statMin", "statMax"] {
            let mut draft = saved.clone();
            let group = json!({(key):bad});
            draft["target"]["groups"][1] = group.clone();
            for command in ["hunt.saveConfig", "hunt.preflight", "hunt.start"] {
                let err = g
                    .request(command, json!({"config":draft,"delayUpdates":[]}))
                    .unwrap_err();
                assert_eq!(
                    err.code.as_deref(),
                    Some("CONFIG_INVALID"),
                    "{command} {group}"
                );
                assert!(
                    err.message.contains("能力值") && err.message.contains("原配置未修改"),
                    "{err:?}"
                );
                assert_eq!(fs::read(&file).unwrap(), before);
            }
            for preset in [
                json!({"name":"边界","filter":group}),
                json!({"name":"边界","filter":{},"groups":[{},group]}),
            ] {
                assert!(g.request("static.savePreset", preset).is_err());
                assert_eq!(g.request("static.presets", json!({})).unwrap(), presets);
            }
        }
    }
    let mut damaged = saved;
    damaged["target"]["groups"][1]["statMin"][0] = json!(1000);
    let bytes = serde_json::to_vec(&damaged).unwrap();
    fs::write(&file, &bytes).unwrap();
    for (command, payload) in [
        ("hunt.getConfig", json!({})),
        (
            "hunt.saveConfig",
            json!({"delayUpdate":update(483,false,70)}),
        ),
    ] {
        let err = g.request(command, payload).unwrap_err();
        assert!(
            err.message.contains("备份") && err.message.contains("能力值"),
            "{err:?}"
        );
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
}

#[test]
fn static_stat_bounds_reject_out_of_range_in_common_and_additional_filters() {
    // SPEC-21、接口 5a：静态查询与自动定点共用实际能力值，不能在独立表中将越界当成空结果。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    for (field, value) in [
        ("statMax", 0),
        ("statMin", 1000),
        ("statMin", 0),
        ("statMax", 1000),
    ] {
        let bad = json!({(field):[null,null,null,null,null,value]});
        for (common, group) in [(bad.clone(), json!({})), (json!({}), bad)] {
            let query = json!({"seed0":"1","seed1":"2","initialAdv":0,"extraAdv":0,"offset":0,"species":387,"lead":"none","filter":common,"groups":[{},group]});
            let err = g
                .request("static.generate", json!({"query":query}))
                .unwrap_err();
            assert!(err.message.contains("能力值"), "{err:?}");
        }
    }
}

#[test]
fn positional_command_payloads_cannot_change_samples_or_other_files() {
    // SPEC-09/9C：宿主已要求对象。无界面网关的同名命令也不能从位置数组推断要清空的物种。
    let dir = tempfile::tempdir().unwrap();
    let mut store = DelayStore::open(dir.path()).unwrap();
    for mode in ["normal", "starter"] {
        store.append(387, mode, vec![72], None, false).unwrap();
    }
    let g = gateway(dir.path());
    let db = dir.path().join("automation/delay-samples-v1.json");
    let before = fs::read(&db).unwrap();
    let presets = g
        .request("static.savePreset", json!({"name":"边界","filter":{}}))
        .unwrap();
    let events = g.subscribe_events();
    let mut accepted = vec![];
    for (cmd, payload) in [
        ("hunt.setDelaySampleExcluded", json!([387, 1, true, false])),
        ("hunt.clearDelaySamples", json!([387])),
        ("static.deletePreset", json!(["边界"])),
        ("scripts.save", json!(["x.txt", ""])),
        ("labels.delete", json!(["对白"])),
        ("logs.saveSettings", json!([false])),
        ("app.activity", json!(true)),
        ("app.activity", json!("")),
    ] {
        if !g
            .request(cmd, payload)
            .is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
        {
            accepted.push(cmd);
        }
    }
    assert!(accepted.is_empty(), "未拦截：{accepted:?}");
    assert_eq!(fs::read(db).unwrap(), before);
    assert_eq!(g.request("static.presets", Value::Null).unwrap(), presets);
    assert!(
        !events
            .try_iter()
            .any(|e| e.event["type"] == "delay.estimate")
    );
}

#[test]
fn named_delay_updates_reject_tuples_before_any_commit_or_broadcast() {
    // SPEC-09/9C：未损坏的原件不应收到备份提示。批量中合法的第一项也不能提前改动另一个桶。
    let dir = tempfile::tempdir().unwrap();
    let mut store = DelayStore::open(dir.path()).unwrap();
    store.append(387, "starter", vec![72], None, false).unwrap();
    let g = gateway(dir.path());
    let cfg = set(&g, 387, true, 72);
    let bytes = || {
        (
            fs::read(dir.path().join("automation/hunt.json")).unwrap(),
            fs::read(dir.path().join("automation/delay-samples-v1.json")).unwrap(),
        )
    };
    let before = bytes();
    let events = g.subscribe_events();
    let mut failures = vec![];
    for (label, payload) in [
        ("单项", json!({"delayUpdate":[387,true,policy(74)]})),
        (
            "批量",
            json!({"config":cfg,"delayUpdates":[update(387,false,75),[390,true,policy(74)]]}),
        ),
        (
            "合法托管首项与位置数组",
            json!({"config":cfg,"delayUpdates":[update(387,true,74),[390,true,policy(74)]]}),
        ),
        (
            "空数组策略",
            json!({"config":cfg,"delayUpdates":[{"species":387,"starter":true,"delay":[]}]}),
        ),
        (
            "位置策略",
            json!({"config":cfg,"delayUpdates":[{"species":390,"starter":true,"delay":["fixed",74,74,5]}]}),
        ),
        (
            "旧表",
            json!({"config":cfg,"starterDelayUpdates":{"390":["fixed",74,74,5]}}),
        ),
        (
            "混用",
            json!({"config":cfg,"delayUpdate":update(390,true,74)}),
        ),
    ] {
        for command in ["hunt.preflight", "hunt.start", "hunt.saveConfig"] {
            let result = g.request(command, payload.clone());
            let unchanged = bytes() == before;
            if !unchanged
                || !matches!(&result, Err(e) if e.code.as_deref()==Some("CONFIG_INVALID") && !e.message.contains("备份") && e.message.contains("原配置未修改"))
            {
                failures.push((label, command, result.is_ok(), unchanged));
                // SPEC-9C：每个反例从同样的合成原件开始，避免旧实现的第一次写入污染后续证据。
                if !unchanged {
                    fs::write(dir.path().join("automation/hunt.json"), &before.0).unwrap();
                    fs::write(
                        dir.path().join("automation/delay-samples-v1.json"),
                        &before.1,
                    )
                    .unwrap();
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "请求、入口、是否成功、原件是否保留：{failures:?}"
    );
    for event in events.try_iter() {
        assert_ne!(event.event["type"], "delay.estimate");
        assert_ne!(event.event["type"], "run.preparing");
    }
    assert_eq!(read(&gateway(dir.path())), cfg);
}

#[test]
fn named_static_filters_reject_tuples_in_queries_and_persisted_presets() {
    // SPEC-21/9C：合法的能力值数组嵌在条件对象里，不能把整个条件、档案或预设当作有序元组。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let valid = json!({"name":"边界","filter":{"height":[1,2]},"groups":[{}]});
    let presets = g.request("static.savePreset", valid.clone()).unwrap();
    let path = dir.path().join("automation/static-presets.json");
    let before = fs::read(&path).unwrap();
    let tuple = json!([
        "star",
        [],
        [],
        [],
        null,
        null,
        null,
        null,
        null,
        null,
        null,
        null
    ]);
    let mut invalid = Vec::new();
    for (key, value) in [
        ("filter", tuple.clone()),
        ("filter", json!({"shiny":{"star":null}})),
        ("groups", json!([{}, {"gender":{"male":null}}])),
        ("profile", json!({"version":{"BD":null}})),
        ("groups", json!([{}, tuple])),
        ("profile", json!(["BD", 1, 2])),
    ] {
        let mut query = json!({"seed0":"1","seed1":"2","initialAdv":0,"extraAdv":0,"offset":0,"species":387,"lead":"none"});
        query[key] = value.clone();
        if g.request("static.generate", json!({"query":query})).is_ok() {
            invalid.push(format!("生成 {key}={value}"));
        }
        if key != "profile" {
            let mut draft = valid.clone();
            draft[key] = value;
            if g.request("static.savePreset", draft.clone()).is_ok() {
                invalid.push(format!("保存 {key}={draft}"));
            }
        }
    }
    let query = json!(["1", "2", 0, 0, 0, 387, {}, null, "none", null, null, {}, []]);
    if g.request("static.generate", json!({"query":query})).is_ok() {
        invalid.push("查询对象".to_string());
    }
    if fs::read(&path).unwrap() != before
        || g.request("static.presets", json!({})).unwrap() != presets
    {
        invalid.push("原件被改写".to_string());
    }
    for bad in [
        json!(["旧预设", {}, []]),
        json!({"name":"旧预设","filter":tuple}),
        json!({"name":"旧预设","filter":{},"groups":[tuple]}),
    ] {
        // SPEC-9C：删除或覆盖另一项不能顺带重写磁盘中形状错误的旧预设。
        let damaged = serde_json::to_vec(&json!([valid, bad])).unwrap();
        for (cmd, payload) in [
            ("static.presets", json!({})),
            ("static.savePreset", valid.clone()),
            ("static.deletePreset", json!({"name":"边界"})),
        ] {
            fs::write(&path, &damaged).unwrap();
            if !g
                .request(cmd, payload)
                .is_err_and(|e| e.message.contains("备份"))
                || fs::read(&path).unwrap() != damaged
            {
                invalid.push(format!("原件 {cmd}"));
            }
        }
    }
    assert!(invalid.is_empty(), "误收位置数组：{invalid:?}");
}

#[test]
fn spec9c_preset_updates_require_an_unambiguous_valid_list() {
    // SPEC-21/9C：按名称只操作一个方案。重名会一次删除两项，旧档也必须满足原有的名称和组数条件。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/static-presets.json");
    let valid = json!({"name":"可用","filter":{}});
    let limit = json!({"name":"名".repeat(80),"filter":{},"groups":vec![json!({});32]});
    g.request("static.savePreset", valid.clone()).unwrap();
    g.request("static.savePreset", limit.clone()).unwrap();
    assert_eq!(
        g.request("static.presets", json!({})).unwrap(),
        json!([valid, limit])
    );
    // SPEC-21：名称去空白后原位替换，越界的新请求不能把合法方案变成随后无法读取的原件。
    let edited = json!({"name":"可用","filter":{"natures":["固执"]}});
    let mut padded = edited.clone();
    padded["name"] = json!(" 可用 ");
    assert_eq!(
        g.request("static.savePreset", padded).unwrap(),
        json!([edited, limit])
    );
    let before = fs::read(&file).unwrap();
    for bad in [
        json!({"name":" ","filter":{}}),
        json!({"name":"名".repeat(81),"filter":{}}),
        json!({"name":"可用","filter":{},"groups":vec![json!({});33]}),
    ] {
        let result = g.request("static.savePreset", bad.clone());
        assert!(result.is_err(), "{bad}");
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    let mut missed = Vec::new();
    for (case, bad) in [
        ("重名", json!({"name":"可用","filter":{"shiny":"star"}})),
        ("空名", json!({"name":"  ","filter":{}})),
        ("长名", json!({"name":"名".repeat(81),"filter":{}})),
        (
            "组数",
            json!({"name":"另一项","filter":{},"groups":vec![json!({});33]}),
        ),
    ] {
        let data = serde_json::to_vec(&json!([valid, bad])).unwrap();
        for (cmd, payload) in [
            ("static.presets", json!({})),
            ("static.savePreset", limit.clone()),
            ("static.deletePreset", json!({"name":"可用"})),
        ] {
            fs::write(&file, &data).unwrap();
            let result = g.request(cmd, payload);
            let after = fs::read(&file).unwrap();
            if !result.is_err_and(|e| {
                e.code.as_deref() == Some("CONFIG_INVALID") && e.message.contains("备份")
            }) || after != data
            {
                let rows: Value = serde_json::from_slice(&after).unwrap();
                missed.push((case, cmd, rows.as_array().unwrap().len()));
            }
        }
    }
    assert!(missed.is_empty(), "漏拦或改写后的方案数 {missed:?}");
}

#[test]
fn spec9c_editing_one_preset_preserves_other_raw_filters() {
    // SPEC-9C：旧客户端只能解析自己认识的字段，增删其它方案时不能丢弃未操作条目的扩展。
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let file = dir.path().join("automation/static-presets.json");
    let saved = json!({"name":"保留","filter":{"ability":1,"扩展":1},"groups":[{"体型标记":"旧"}],"备注":"旧"});
    let view = json!({"name":"保留","filter":{"ability":1},"groups":[{}]});
    let other = json!({"name":"可改","filter":{}});
    g.request("static.savePreset", other.clone()).unwrap();
    fs::write(&file, serde_json::to_vec(&json!([saved, other])).unwrap()).unwrap();
    for (cmd, payload) in [
        (
            "static.savePreset",
            json!({"name":"可改","filter":{"ability":0}}),
        ),
        ("static.savePreset", json!({"name":"新增","filter":{}})),
        ("static.deletePreset", json!({"name":"可改"})),
    ] {
        let wire = g.request(cmd, payload).unwrap();
        let disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(wire[0], view);
        assert_eq!(disk[0], saved, "{cmd}");
        assert_eq!(g.request("static.presets", json!({})).unwrap(), wire);
    }
}

#[test]
fn trainer_saves_gateway_roundtrip_and_rejection_preserve_file() {
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let initial = g.request("saves.get", json!({})).unwrap();
    assert_eq!(initial["active"], "1");
    assert_eq!(initial["saves"][0]["version"], "BD");

    let saved = g
        .request(
            "saves.save",
            json!({
                "saves": {
                    "active": " main ",
                    "saves": [{"id":" main ","name":" 主存档 ","version":"SP","tid":0,"sid":65535,"layout":{}}]
                }
            }),
        )
        .unwrap();
    assert_eq!(
        saved,
        json!({
            "active":"main",
            "saves":[{"id":"main","name":"主存档","version":"SP","tid":0,"sid":65535,"layout":{}}]
        })
    );
    assert_eq!(g.request("saves.get", json!({})).unwrap(), saved);

    let path = dir.path().join("automation/trainer-saves.json");
    let before = fs::read(&path).unwrap();
    for payload in [
        json!({"saves":{"active":"missing","saves":[{"id":"main","name":"主存档","version":"SP","tid":0,"sid":65535,"layout":{}}]}}),
        json!({"saves":{"active":"main","saves":[{"id":"main","name":"主存档","version":"BDSP","tid":0,"sid":65535,"layout":{}}]}}),
        json!({"saves":{"active":"main","saves":[{"id":"main","name":"主存档","version":"SP","tid":0,"sid":65535}]}}),
        json!({"saves":{"active":"main","saves":[{"id":"main","name":"主存档","version":"SP","tid":0,"sid":65535,"layout":null}]}}),
        json!({"saves":{"active":"main","saves":[{"id":"main","name":"主存档","version":"SP","tid":0,"sid":65535,"layout":{"masterBall":31}}]}}),
        json!({"saves":[]}),
        json!({"unexpected":{}}),
    ] {
        let error = g.request("saves.save", payload).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("CONFIG_INVALID"));
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let error = g.request("saves.get", json!({"extra":true})).unwrap_err();
    assert_eq!(error.code.as_deref(), Some("CONFIG_INVALID"));
}

#[test]
fn saved_hunt_errors_do_not_duplicate_reconfigure_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let g = gateway(dir.path());
    let path = dir.path().join("automation/hunt.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let valid = serde_json::to_value(HuntConfig::default()).unwrap();
    let mut invalid_version = valid.clone();
    invalid_version["profile"]["version"] = json!("XY");
    let mut missing_field = valid;
    missing_field
        .as_object_mut()
        .unwrap()
        .remove("starterShinyThresholdSec");
    let cases = [
        ("损坏 JSON", b"{\"profile\":".to_vec()),
        ("非法版本", serde_json::to_vec(&invalid_version).unwrap()),
        ("缺少必填字段", serde_json::to_vec(&missing_field).unwrap()),
    ];
    for (label, bytes) in cases {
        fs::write(&path, bytes).unwrap();
        let error = g.request("hunt.getConfig", json!({})).unwrap_err();
        assert_eq!(error.code.as_deref(), Some("CONFIG_INVALID"), "{label}");
        assert!(
            error.message.contains("备份") && error.message.contains("重新配置"),
            "{label}: {error:?}"
        );
        let combined = format!(
            "{}{}",
            error.message,
            error.guidance.as_deref().unwrap_or_default()
        );
        assert_eq!(
            combined.matches("重新配置").count(),
            1,
            "{label}: {combined}"
        );
    }
}
