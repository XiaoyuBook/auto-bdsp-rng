//! SPEC-08/09/26/32/9C：所有请求都经过真实 Gateway，只在独立临时目录中验证提交边界。
use bdsp_automation::hunt::{RoundConfigProvider, StoreRoundConfigProvider};
use bdsp_config_store::{configs::ConfigStore, delay_store::DelayStore};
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
            if case == "hunt_json" {
                "{".into()
            } else {
                stored.to_string()
            },
        )
        .unwrap();
        fs::write(
            &db,
            if case == "sample_json" {
                "[".into()
            } else {
                doc.to_string()
            },
        )
        .unwrap();
        let before = (fs::read(&file).unwrap(), fs::read(&db).unwrap());
        c["shinyThresholdSec"] = json!(7.5);
        for (command, payload) in [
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
                    let mut draft = read(&g);
                    draft["starterAuto"] = json!(true);
                    assert_eq!(preview(&g, &draft)["delay"]["nextEstimate"], n);
                }
            }
        }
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
