//! FR-05：与原版 frlg-auto-rng `c99cba4` 的预校准记录互通。
//!
//! `fixtures/precalibration-v2-python.json` 由该提交的 `automation/precalibration.py` 生成：
//! `store` 是它写出的 schema 2 文件，`reads` 是它按各上下文与帧作用域读出的值，`marker` 是它的
//! `build_marker` 输出。

use frlg_automation::{
    precalibration::{Context, FrameScope, Kind, Store},
    project::Entry,
};
use serde_json::Value;

fn context(value: &Value) -> Context {
    Context {
        game: if value["game"] == "fr" { "fr" } else { "lg" },
        nx_model: value["nx_model"].as_u64().unwrap() as u8,
        seed_mode: value["seed_mode"].as_u64().unwrap() as u8,
        entry: if value["entry"] == "FORMAL" {
            Entry::Formal
        } else {
            Entry::Timeline
        },
        kind: if value["kind"] == "WILD" {
            Kind::Wild
        } else {
            Kind::Static
        },
        seed_startup_scheme: value["seed_startup_scheme"].as_u64().unwrap() as u8,
    }
}

fn scope(value: &Value) -> FrameScope {
    FrameScope {
        effective_parity_scheme: value["parity"].as_u64().unwrap() as u8,
        mystery_gift_enabled: value["gift"].as_bool().unwrap(),
    }
}

#[test]
fn files_written_by_the_python_store_read_the_same_in_rust() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/precalibration-v2-python.json")).unwrap();
    let dir = std::env::temp_dir().join(format!("frlg-precal-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("precalibration.json");
    std::fs::write(&path, fixture["store"].to_string()).unwrap();
    let store = Store::new(&path);
    let reads = fixture["reads"].as_array().unwrap();
    assert!(reads.len() >= 6);
    let check = |store: &Store| {
        for read in reads {
            let record = store
                .read(&context(&read["context"]), &scope(&read["scope"]))
                .unwrap();
            let expected = &read["record"];
            match record {
                None => assert!(expected.is_null(), "{read}"),
                Some(record) => {
                    let as_json = |v: Option<i64>| v.map_or(Value::Null, Value::from);
                    assert_eq!(as_json(record.seed_ns1), expected["seed_ns1"], "{read}");
                    assert_eq!(as_json(record.seed_ns2), expected["seed_ns2"], "{read}");
                    assert_eq!(as_json(record.frame_ns1), expected["frame_ns1"], "{read}");
                    assert_eq!(as_json(record.frame_ns2), expected["frame_ns2"], "{read}");
                }
            }
        }
    };
    check(&store);

    // Rust 写回（同一份值）后，各作用域读出的结果不变，格式仍是 schema 2。
    let wild = context(&reads[0]["context"]);
    let menu = FrameScope {
        effective_parity_scheme: 1,
        mystery_gift_enabled: false,
    };
    let marker = fixture["marker"].as_str().unwrap();
    store
        .update_from_output(&wild, &menu, None, &format!("x\n{marker}\n已命中目标"))
        .unwrap()
        .unwrap();
    check(&store);
    // 本地对拍时把 Rust 写出的文件交给原版读取。
    if let Some(export) = std::env::var_os("FRLG_PRECALIBRATION_EXPORT") {
        std::fs::copy(&path, export).unwrap();
    }
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["schema"], 2);
    assert_eq!(
        written["records"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        fixture["store"]["records"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>()
    );
    // 标记的作用域与本次生成不一致时不写。
    let f1f2 = FrameScope {
        effective_parity_scheme: 0,
        mystery_gift_enabled: false,
    };
    let before = std::fs::read(&path).unwrap();
    assert!(
        store
            .update_from_output(&wild, &f1f2, None, marker)
            .unwrap_err()
            .contains("帧作用域")
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}
