//! Project_Xs、当前配置格式和桌面设置文件的回归测试。

use bdsp_config_store::{
    Rect, StoreError,
    configs::{ConfigStore, HuntConfig, OcrRegion},
    delay_store::DelayStore,
    seed_config::{PixelFormat, STARTER_ID, SaveMode, SeedKind, SeedLock, SeedStore, SourceFrame},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Cursor, path::Path};

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../test_corpus/config/legacy_config_and_delay_qsettings.json"
    ))
    .unwrap()
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

#[test]
fn spec_9c_retired_and_partial_hunt_files_are_rejected_without_rewrite() {
    let cases = [
        json!({"starterAuto": false, "shinyThresholdSec": 3.5}),
        json!({"starterAuto": true, "shinyThresholdSec": 4.0, "starterShinyThresholdSec": 5.0}),
        json!({}),
    ];
    for original in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automation/hunt.json");
        write_json(&path, &original);
        let before = fs::read(&path).unwrap();
        let error = ConfigStore::new(dir.path()).hunt().unwrap_err().to_string();
        assert!(
            error.contains("备份") && error.contains("重新配置"),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn spec_9c_rejects_json_field_type_variants_and_preserves_bytes() {
    let fields = [
        "starterAuto",
        "shinyThresholdSec",
        "starterShinyThresholdSec",
        "starterDelaysBySpecies",
    ];
    let bad_values = [json!("bad"), json!([]), json!(null)];
    for field in fields {
        for bad in &bad_values {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("automation/hunt.json");
            let mut original = json!({
                "starterAuto": false,
                "shinyThresholdSec": 4.0,
                "starterShinyThresholdSec": 5.0,
                "starterDelaysBySpecies": {}
            });
            original[field] = bad.clone();
            write_json(&path, &original);
            let before = fs::read(&path).unwrap();
            let error = ConfigStore::new(dir.path()).hunt().unwrap_err().to_string();
            assert!(
                error.contains("备份") && error.contains("重新配置"),
                "{field}={bad}: {error}"
            );
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }
}

#[test]
fn spec_9c_rejects_unsupported_starter_species_without_filtering_or_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    let mut original = json!({
        "target": {"species": 387, "groups": [{"shiny": "either"}]},
        "starterAuto": true,
        "shinyThresholdSec": 4.0,
        "starterShinyThresholdSec": 5.0,
        "starterDelaysBySpecies": {
            "483": {"strategy": "fixed", "base": 72, "nextEstimate": 72, "window": 5}
        }
    });
    // SPEC-9C：先复现 483，再枚举全图鉴和边界。只有三种托管槽可用，读取不能改写原件。
    let delay = original["starterDelaysBySpecies"]["483"].clone();
    for species in [483, u32::MAX].into_iter().chain(0..=494) {
        original["starterDelaysBySpecies"] = json!({(species.to_string()): delay});
        write_json(&path, &original);
        let before = fs::read(&path).unwrap();
        let result = ConfigStore::new(dir.path()).hunt();
        assert_eq!(fs::read(&path).unwrap(), before);
        if matches!(species, 387 | 390 | 393) {
            assert_eq!(result.unwrap().starter_delays_by_species[&species].base, 72);
        } else {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("备份") && error.contains("重新配置"),
                "{error}"
            );
            assert!(error.contains("物种"), "{error}");
        }
    }
}

#[test]
fn hunt_profile_defaults_round_trips_and_rejects_invalid_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    write_json(
        &path,
        &json!({"target":{"species":483,"groups":[{}]}, "starterShinyThresholdSec": 5.0, "starterDelaysBySpecies": {}}),
    );
    let mut store = ConfigStore::new(dir.path());
    let old = serde_json::to_value(store.hunt().unwrap()).unwrap();
    assert_eq!(
        old["profile"],
        json!({"version":"BD","tid":12345,"sid":54321})
    );

    // SPEC-32: 配置存储接受 BD/SP 以及 TID/SID 的 16 位边界值，重载后等于保存值。
    let mut config = old;
    for version in ["BD", "SP"] {
        for (tid, sid) in [(0, 65535), (65535, 0), (17, 519)] {
            let profile = json!({"version":version,"tid":tid,"sid":sid});
            config["profile"] = profile.clone();
            store
                .save_hunt(
                    serde_json::from_value(config.clone()).unwrap(),
                    &BTreeMap::new(),
                )
                .unwrap();
            let reloaded = ConfigStore::new(dir.path()).hunt().unwrap();
            assert_eq!(serde_json::to_value(reloaded).unwrap()["profile"], profile);
        }
    }
    let before = fs::read(&path).unwrap();
    for invalid in ["", "bd", "BDSP", "Platinum"] {
        config["profile"]["version"] = json!(invalid);
        let parsed = serde_json::from_value::<HuntConfig>(config.clone()).unwrap();
        assert!(store.save_hunt(parsed, &BTreeMap::new()).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    for field in ["tid", "sid"] {
        for bad in [json!(-1), json!(65536), json!(0.5)] {
            let mut invalid = config.clone();
            invalid["profile"]["version"] = json!("BD");
            invalid["profile"][field] = bad;
            assert!(serde_json::from_value::<HuntConfig>(invalid).is_err());
        }
    }
}

#[test]
fn persisted_hunt_profile_migrates_only_legacy_bdsp_without_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    let versions = ["BDSP", "BD", "SP", "bdsp", "BDSP ", "XY", ""];
    for version in versions {
        for (tid, sid) in [(0, 65535), (65535, 0), (12345, 54321)] {
            let mut raw = serde_json::to_value(HuntConfig::default()).unwrap();
            raw["profile"] = json!({"version": version, "tid": tid, "sid": sid});
            write_json(&path, &raw);
            let before = fs::read(&path).unwrap();
            let result = ConfigStore::new(dir.path()).hunt();
            assert_eq!(fs::read(&path).unwrap(), before, "{version}/{tid}/{sid}");
            match version {
                // 原始反例：旧版完整文件使用 BDSP/12345/54321，读取迁移为 BD 且不回写。
                "BDSP" => {
                    let profile = result.unwrap().profile;
                    assert_eq!(profile.version, "BD");
                    assert_eq!((profile.tid, profile.sid), (tid, sid));
                }
                "BD" | "SP" => {
                    let profile = result.unwrap().profile;
                    assert_eq!(profile.version, version);
                    assert_eq!((profile.tid, profile.sid), (tid, sid));
                }
                _ => {
                    let error = result.unwrap_err().to_string();
                    assert!(error.contains("玩家档案版本须为 BD 或 SP"), "{error}");
                }
            }
        }
    }
}

#[test]
fn trainer_saves_property_roundtrip_and_rejects_each_rule_without_rewrite() {
    use bdsp_config_store::configs::{SaveLayout, SaveLayoutDirection, TrainerSave, TrainerSaves};

    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    assert_eq!(store.trainer_saves().unwrap(), TrainerSaves::default());

    // 固定种子生成多组合法列表，覆盖规范化后的 Unicode 名称和 BD/SP 版本。
    let mut seed = 0x4D595DF4D0F33173_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed
    };
    for case in 0..64 {
        let count = (next() as usize % 20) + 1;
        let saves = (0..count)
            .map(|index| TrainerSave {
                id: format!(" id-{case}-{index} "),
                name: format!(" 存档 {case}-{index} "),
                version: if next() & 1 == 0 { "BD" } else { "SP" }.into(),
                tid: next() as u16,
                sid: next() as u16,
                layout: SaveLayout {
                    rod: [
                        None,
                        Some(SaveLayoutDirection::Up),
                        Some(SaveLayoutDirection::Right),
                        Some(SaveLayoutDirection::Down),
                        Some(SaveLayoutDirection::Left),
                    ][(next() as usize) % 5],
                    bike: [
                        None,
                        Some(SaveLayoutDirection::Up),
                        Some(SaveLayoutDirection::Right),
                        Some(SaveLayoutDirection::Down),
                        Some(SaveLayoutDirection::Left),
                    ][(next() as usize) % 5],
                    master_ball: if next() & 1 == 0 {
                        None
                    } else {
                        Some((next() as u8 % 30) + 1)
                    },
                },
            })
            .collect::<Vec<_>>();
        let active = saves[count / 2].id.trim().to_owned();
        let saved = store
            .save_trainer_saves(TrainerSaves { active, saves })
            .unwrap();
        assert_eq!(store.trainer_saves().unwrap(), saved, "seed={seed}");
    }

    let path = dir.path().join("automation/trainer-saves.json");
    let before = fs::read(&path).unwrap();
    let valid = store.trainer_saves().unwrap();
    let mut invalid_cases = Vec::new();
    let mut empty = valid.clone();
    empty.saves.clear();
    invalid_cases.push(("empty saves", empty));
    let mut too_many = valid.clone();
    too_many.saves = (0..21)
        .map(|index| TrainerSave {
            id: index.to_string(),
            name: index.to_string(),
            version: "BD".into(),
            tid: 0,
            sid: 0,
            layout: SaveLayout::default(),
        })
        .collect();
    too_many.active = "0".into();
    invalid_cases.push(("too many saves", too_many));
    for (label, bad) in [
        ("blank id", {
            let mut x = valid.clone();
            x.saves[0].id = "  ".into();
            x
        }),
        ("long id", {
            let mut x = valid.clone();
            x.saves[0].id = "x".repeat(41);
            x
        }),
        ("blank name", {
            let mut x = valid.clone();
            x.saves[0].name = "  ".into();
            x
        }),
        ("long name", {
            let mut x = valid.clone();
            x.saves[0].name = "名".repeat(21);
            x
        }),
        ("bad version", {
            let mut x = valid.clone();
            x.saves[0].version = "BDSP".into();
            x
        }),
        ("duplicate id", {
            let mut x = valid.clone();
            if x.saves.len() == 1 {
                let duplicate = x.saves[0].clone();
                x.saves.push(duplicate);
            } else {
                x.saves[1].id = x.saves[0].id.clone();
            }
            x
        }),
    ] {
        invalid_cases.push((label, bad));
    }
    let mut bad_active = valid;
    bad_active.active = "missing".into();
    invalid_cases.push(("missing active", bad_active));
    for (label, bad) in invalid_cases {
        let error = store.save_trainer_saves(bad).unwrap_err();
        assert!(!error.to_string().is_empty(), "{label}");
        assert_eq!(fs::read(&path).unwrap(), before, "{label}");
    }

    fs::write(&path, b"{\"active\":\"1\",\"saves\":[").unwrap();
    let damaged = fs::read(&path).unwrap();
    let error = store.trainer_saves().unwrap_err().to_string();
    assert!(error.contains("备份") && error.contains("重新配置"));
    assert_eq!(fs::read(&path).unwrap(), damaged);
    let error = store
        .save_trainer_saves(TrainerSaves::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("备份") && error.contains("重新配置"));
    assert_eq!(fs::read(&path).unwrap(), damaged);

    // 旧版文件缺少 layout 时按空布局读取，不把默认值写回磁盘。
    fs::write(
        &path,
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2}]}"#
            .as_bytes(),
    )
    .unwrap();
    assert_eq!(
        store.trainer_saves().unwrap().saves[0].layout,
        SaveLayout::default()
    );

    let valid_json = r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":{"rod":null}}]}"#;
    fs::write(&path, valid_json).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(store.trainer_saves().is_err());
    assert_eq!(fs::read(&path).unwrap(), before);

    for raw in [
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":{"rod":"side"}}]}"#,
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":[]}]}"#,
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":{"masterBall":0}}]}"#,
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":{"masterBall":31}}]}"#,
        r#"{"active":"1","saves":[{"id":"1","name":"旧版","version":"BD","tid":1,"sid":2,"layout":{"rod":"up","rod":"right"}}]}"#,
    ] {
        fs::write(&path, raw).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(store.trainer_saves().is_err(), "{raw}");
        assert_eq!(fs::read(&path).unwrap(), before, "{raw}");
    }
}

#[test]
fn spec32_persisted_partial_profiles_never_use_default_ids() {
    // SPEC-32/9C：整个历史档案字段缺省允许，但现行磁盘文件里的残缺对象不能用默认 TID/SID 覆盖。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    let store = ConfigStore::new(dir.path());
    let fields = [
        ("version", json!("SP")),
        ("tid", json!(444)),
        ("sid", json!(555)),
    ];
    let mut original = json!({"starterShinyThresholdSec":5.0,"starterDelaysBySpecies":{}});
    write_json(&path, &original);
    assert_eq!(store.hunt().unwrap().profile.tid, 12345);
    for mask in 0..(1 << fields.len()) {
        let profile = fields
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << *i) != 0)
            .map(|(_, (key, value))| ((*key).to_owned(), value.clone()))
            .collect();
        original["profile"] = Value::Object(profile);
        write_json(&path, &original);
        let before = fs::read(&path).unwrap();
        if mask == (1 << fields.len()) - 1 {
            assert_eq!(store.hunt().unwrap().profile.tid, 444);
        } else {
            let error = store.hunt().unwrap_err().to_string();
            assert!(
                error.contains("profile") && error.contains("备份"),
                "{error}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn seed_delay_only_saves_nonnegative_finite_seconds() {
    for (index, kind) in [SeedKind::Normal, SeedKind::Transition]
        .into_iter()
        .enumerate()
    {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SeedStore::new(dir.path(), None);
        let mut config = store.get(STARTER_ID).unwrap().unwrap();
        config.id = format!("config_delay_{index}.json");
        config.kind = kind;
        config.locked.clear();
        config.roi = CROP;
        config.advanced.timeline_npc = -1;
        config.advanced.time_delay = 0.25;
        let saved = store
            .save_seed(&config, SaveMode::Create, None, None)
            .unwrap();
        assert_eq!(saved.advanced.timeline_npc, -1);

        // SPEC-03: 配置里的延迟以秒为单位，兼容 -1 号 NPC 哨兵。拒绝无效延迟时保留旧值。
        let mut previous = 0.25;
        for delay in [
            -1.0,
            0.0,
            -0.0,
            0.25,
            -0.001,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1.125,
        ] {
            config.advanced.time_delay = delay;
            let result = store.save_seed(&config, SaveMode::Update, None, None);
            if delay.is_finite() && delay >= 0.0 {
                assert_eq!(result.unwrap().advanced.time_delay, delay);
                previous = delay;
            } else {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("时间延迟必须为非负有限秒数"));
            }
            let loaded = SeedStore::new(dir.path(), None)
                .get(&config.id)
                .unwrap()
                .unwrap();
            assert_eq!(loaded.advanced.time_delay, previous);
            assert_eq!(loaded.advanced.timeline_npc, -1);
        }
    }
}

#[test]
fn project_xs_golden_roundtrips_unknown_fields_and_recognition_values() {
    let fixture = &golden()["projectXs"];
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("旧 项目");
    let user_data = dir.path().join("用户 目录");
    let id = "config_munchlax.json";
    write_json(&legacy.join("configs").join(id), &fixture["input"]);
    let mut store = SeedStore::new(&user_data, Some(&legacy));
    let original = store.get(id).unwrap().unwrap();
    assert_eq!(original.kind, SeedKind::Tid);
    assert_eq!(
        json!([
            original.roi.x,
            original.roi.y,
            original.roi.w,
            original.roi.h
        ]),
        fixture["roi"]
    );
    assert_eq!(json!(original.threshold), fixture["threshold"]);
    assert!(!original.one_pk_npc);
    assert!(!user_data.exists());
    assert_eq!(
        store
            .save_seed(&original, SaveMode::Update, None, None)
            .unwrap(),
        original
    );
    let on_disk: Value =
        serde_json::from_slice(&fs::read(user_data.join("seed-config/configs").join(id)).unwrap())
            .unwrap();
    assert_eq!(on_disk, fixture["saved"]);
    assert_eq!(store.get(id).unwrap(), Some(original));
}

const CROP: Rect = Rect {
    x: 1,
    y: 0,
    w: 2,
    h: 2,
};
const BGR: [u8; 20] = [
    255, 255, 255, 7, 8, 9, 10, 11, 12, 0, 255, 255, 255, 17, 18, 19, 20, 21, 22, 0,
];

fn frame(pixels: &[u8]) -> SourceFrame<'_> {
    SourceFrame {
        frame_id: 42,
        source_id: "采集源 A",
        width: 3,
        height: 2,
        stride: 10,
        format: PixelFormat::Bgr24,
        pixels,
    }
}

#[test]
fn starter_capture_is_memory_only_and_locked_fields_are_authoritative() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("旧版");
    let user_data = dir.path().join("用户 数据");
    write_json(
        &legacy.join("configs").join(STARTER_ID),
        &json!({"view": [1, 0, 2, 2], "thresh": 0.7}),
    );
    let mut store = SeedStore::new(&user_data, Some(&legacy));
    let mut config = store.get("CONFIG_STARTER.JSON").unwrap().unwrap();
    assert!(config.needs_template_capture);
    assert!(!config.has_template);
    assert_eq!(
        config.locked,
        [SeedLock::Npc, SeedLock::Advanced, SeedLock::OnePkNpc]
    );
    assert_eq!(
        serde_json::to_value(&config).unwrap()["needsTemplateCapture"],
        true
    );
    let old_draft = store
        .capture_template(STARTER_ID, &frame(&BGR), CROP)
        .unwrap();
    assert!(!user_data.exists());
    store.select_config(Some("config_other.json")).unwrap();
    assert!(store.drafts().png(&old_draft.draft_id).is_none());
    assert!(
        store
            .save_seed(&config, SaveMode::Update, Some(&old_draft.draft_id), None)
            .is_err()
    );
    assert!(!user_data.exists());
    let draft = store
        .capture_template(STARTER_ID, &frame(&BGR), CROP)
        .unwrap();
    assert_eq!(
        (draft.frame_id, draft.source_id.as_str(), draft.rect),
        (42, "采集源 A", CROP)
    );
    let png = store.drafts().png(&draft.draft_id).unwrap().to_vec();
    let mut decoder = png::Decoder::new(Cursor::new(&png)).read_info().unwrap();
    let mut rgb = [0; 12];
    decoder.next_frame(&mut rgb).unwrap();
    assert_eq!(rgb, [9, 8, 7, 12, 11, 10, 19, 18, 17, 22, 21, 20]);
    assert!(!user_data.exists());
    config.id = "CoNfIg_StArTeR.JsOn".into();
    config.kind = SeedKind::Normal;
    config.locked.clear();
    config.npc = 213;
    config.one_pk_npc = true;
    config.advanced.advance_delay = 312;
    config.advanced.time_delay = f64::NAN;
    config.roi = Rect {
        x: 0,
        y: 0,
        w: 3,
        h: 2,
    };
    config.threshold = 0.62;
    let saved = store
        .save_seed(
            &config,
            SaveMode::Update,
            Some(&draft.draft_id),
            Some("ignored-invalid"),
        )
        .unwrap();
    assert_eq!(saved.kind, SeedKind::Starter);
    assert_eq!(
        (saved.npc, saved.advanced.advance_delay, saved.one_pk_npc),
        (1, 41, false)
    );
    assert_eq!((saved.roi, saved.threshold), (config.roi, config.threshold));
    assert!(!saved.needs_template_capture);
    assert_eq!(saved.template_url, Some(draft.url));
    assert!(store.drafts().png(&draft.draft_id).is_none());
    let sha: String = Sha256::digest(&png)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let seed = user_data.join("seed-config");
    assert_eq!(
        fs::read(seed.join("images").join(format!("{sha}.png"))).unwrap(),
        png
    );
    let on_disk: Value =
        serde_json::from_slice(&fs::read(seed.join("configs").join(STARTER_ID)).unwrap()).unwrap();
    assert_eq!(
        on_disk,
        json!({"view": [0, 0, 3, 2], "thresh": 0.62, "image": format!("../images/{sha}.png")})
    );
    let mut store = SeedStore::new(&user_data, Some(&legacy));
    assert_eq!(store.get(STARTER_ID).unwrap(), Some(saved.clone()));
    assert!(
        matches!(store.save_seed(&saved, SaveMode::Create, None, None), Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    let mut alias = saved;
    alias.id = "config_custom.json".into();
    assert!(
        store
            .save_seed(&alias, SaveMode::Create, None, None)
            .is_err()
    );
}

#[test]
fn template_copy_beats_previous_and_cancel_preserves_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SeedStore::new(dir.path(), None);
    let starter = store.get(STARTER_ID).unwrap().unwrap();
    let starter_draft = store
        .capture_template(STARTER_ID, &frame(&BGR), CROP)
        .unwrap();
    let starter = store
        .save_seed(
            &starter,
            SaveMode::Update,
            Some(&starter_draft.draft_id),
            None,
        )
        .unwrap();
    let mut custom = starter.clone();
    custom.id = "config_用户.json".into();
    custom.kind = SeedKind::Normal;
    custom.one_pk_npc = true;
    let created = store
        .save_seed(&custom, SaveMode::Create, None, Some(STARTER_ID))
        .unwrap();
    assert_eq!(created.template_url, starter.template_url);
    assert!(created.one_pk_npc);
    assert!(created.locked.is_empty());
    let mut changed = BGR;
    changed[3] = 72;
    let draft = store
        .capture_template(&custom.id, &frame(&changed), CROP)
        .unwrap();
    let updated = store
        .save_seed(&custom, SaveMode::Update, Some(&draft.draft_id), None)
        .unwrap();
    assert_ne!(updated.template_url, starter.template_url);
    let retained = store
        .save_seed(&custom, SaveMode::Update, None, None)
        .unwrap();
    assert_eq!(retained.template_url, updated.template_url);
    let replacement = store
        .save_seed(&custom, SaveMode::Update, None, Some(STARTER_ID))
        .unwrap();
    assert_eq!(replacement.template_url, starter.template_url);
    assert_eq!(
        fs::read_dir(dir.path().join("seed-config/images"))
            .unwrap()
            .count(),
        2
    );
    let abandoned = store
        .capture_template(&custom.id, &frame(&changed), CROP)
        .unwrap();
    store.select_config(None).unwrap();
    assert!(store.drafts().png(&abandoned.draft_id).is_none());
    assert_eq!(store.get(&custom.id).unwrap(), Some(replacement));
}

#[test]
fn mode_buckets_append_independently_and_ignore_runtime_history_lifecycle() {
    let fixture = &golden()["qsettings"];
    let dir = tempfile::tempdir().unwrap();
    write_json(
        &dir.path().join("automation/delay-samples-v1.json"),
        &json!({"version":1,"legacy_baselines":{"487": fixture["payload"]["profiles"]["487"],"493": fixture["payload"]["profiles"]["493"]},"modes":{}}),
    );
    let mut store = DelayStore::open(dir.path()).unwrap();
    let new = store
        .append(
            487,
            "hunt",
            vec![111, 111],
            Some("2026-12-06T01:25:11+08:00".into()),
            false,
        )
        .unwrap();
    assert_eq!((new.round_number, new.candidates), (4, vec![111]));
    assert_eq!(
        store.mode_samples(487, "hunt").last().unwrap().candidates,
        [111]
    );
    // SPEC-09：普通定点样本不能出现在同一物种的托管样本里。
    assert!(store.mode_samples(487, "bdsp-starter").is_empty());
    assert_eq!(
        store
            .append(487, "bdsp-starter", vec![92], None, false)
            .unwrap()
            .round_number,
        4
    );
    assert_eq!(
        store
            .append(493, "hunt", vec![101, 103], None, false)
            .unwrap()
            .round_number,
        12
    );
    assert_eq!(
        store
            .append(487, "hunt", vec![92], None, true)
            .unwrap()
            .round_number,
        5
    );
    let history = dir.path().join("session-history.json");
    fs::write(&history, "[]").unwrap();
    fs::remove_file(history).unwrap();
    let mut restarted = DelayStore::open(dir.path()).unwrap();
    assert_eq!(restarted.mode_samples(487, "hunt").len(), 2);
    assert_eq!(restarted.mode_samples(487, "bdsp-starter").len(), 1);
    assert_eq!(restarted.mode_samples(493, "hunt")[0].round_number, 12);
    assert_eq!(restarted.legacy_baseline(487).unwrap().samples.len(), 1);
    assert_eq!(
        restarted
            .append(487, "hunt", vec![], None, false)
            .unwrap()
            .round_number,
        6
    );
}

#[test]
fn positional_ocr_data_cannot_be_rewritten_as_named_regions() {
    // SPEC-9C/24：区域文档、单个区域和矩形都按名字标定。错误的坐标结构必须原样保留，
    // 不能因刚好可以按字段顺序解码而在删除另一个框时重写整份文件。
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ocr/regions-v1.json");
    let mut store = ConfigStore::new(dir.path());
    for raw in [
        json!([1, {}]),
        // SPEC-9C：不支持的版本或真实画面容不下的矩形也应说明如何保护原件。
        json!({"version":2,"regions":{}}),
        json!({"version":1,"regions":{"nature":{"width":2,"height":2,"rect":{"x":1,"y":1,"w":2,"h":2}}}}),
        json!({"version":1,"regions":{"nature":[1920,1080,{"x":1,"y":2,"w":3,"h":4}]}}),
        json!({"version":1,"regions":{"nature":{"width":1920,"height":1080,"rect":[1,2,3,4]}}}),
    ] {
        write_json(&file, &raw);
        let before = fs::read(&file).unwrap();
        assert!(
            store
                .ocr_regions(None)
                .unwrap_err()
                .to_string()
                .contains("备份")
        );
        assert!(store.set_ocr_region("shinyDialog", None).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}

#[test]
fn ocr_regions_use_legacy_defaults_and_source_pixel_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    let defaults = store.ocr_regions(None).unwrap();
    assert_eq!(
        defaults["nature"].rect,
        Rect {
            x: 112,
            y: 203,
            w: 230,
            h: 64
        }
    );
    assert!(defaults["nature"].is_default);
    let region = OcrRegion {
        width: 1920,
        height: 1080,
        rect: Rect {
            x: 1000,
            y: 500,
            w: 50,
            h: 40,
        },
    };
    // SPEC-24: 历史 OCR 区域即使已损坏也不会阻塞其他框读取或保存。
    for legacy in [json!(region), json!(null), json!("old-region")] {
        write_json(
            &dir.path().join("ocr/regions-v1.json"),
            &json!({"version":1,"regions":{"displayTid":legacy}}),
        );
        assert!(!store.ocr_regions(None).unwrap().contains_key("displayTid"));
        assert!(store.set_ocr_region("displayTid", Some(region)).is_err());
    }
    store.set_ocr_region("nature", Some(region)).unwrap();
    let small = store.ocr_regions(Some((640, 480))).unwrap();
    assert_eq!(small["nature"].rect, Rect::default());
    assert!(!small.contains_key("displayTid"));
    assert_eq!(
        small["shinyDialog"].rect,
        Rect {
            x: 0,
            y: 240,
            w: 640,
            h: 240
        }
    );
    store.set_ocr_region("nature", None).unwrap();
    assert_eq!(
        store.ocr_regions(None).unwrap()["nature"],
        defaults["nature"]
    );
}

#[test]
fn retired_hunt_fields_are_rejected_without_overwriting_original() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    let old = json!({"starterAuto": true, "shinyThresholdSec": 3.5, "starterShinyThresholdSec": 5.0, "starterDelay": {"strategy": "rolling", "base": 66, "nextEstimate": 66, "window": 5}});
    write_json(&path, &old);
    let store = ConfigStore::new(dir.path());
    let error = store.hunt().unwrap_err().to_string();
    assert!(error.contains("starterDelay"));
    assert_eq!(fs::read(&path).unwrap(), serde_json::to_vec(&old).unwrap());
}

#[test]
fn tid_ignores_legacy_ocr_fields_and_other_desktop_configs_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    // SPEC-24: 不论废弃值的类型，历史配置仍加载并在保存后只保留生效字段。
    let path = dir.path().join("automation/tid.json");
    for legacy in [
        json!(true),
        json!(false),
        json!(null),
        json!({"bad": "type"}),
    ] {
        write_json(
            &path,
            &json!({"targets": ["001234", 1234, 987654], "ocrEnabled": legacy, "displayTid": legacy}),
        );
        let tid = store.tid().unwrap();
        assert_eq!(tid.targets, [1234, 987654]);
        assert_eq!(store.save_tid(tid.clone()).unwrap(), tid);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.get("ocrEnabled").is_none());
        assert!(saved.get("displayTid").is_none());
    }
    let prefs = json!({"port": "COM3", "capture": "采集设备 A"});
    let notify = json!({"enabled": true});
    let presets = json!([{"name": "普通定点"}]);
    store
        .save_device_preferences(prefs.as_object().unwrap())
        .unwrap();
    store
        .save_notifications(false, notify.as_object().unwrap())
        .unwrap();
    store.save_static_presets(&presets).unwrap();
    assert_eq!(
        store.device_preferences().unwrap().as_ref(),
        prefs.as_object()
    );
    assert_eq!(
        store.notifications(false).unwrap().as_ref(),
        notify.as_object()
    );
    assert!(store.notifications(true).unwrap().is_none());
    assert_eq!(store.static_presets().unwrap(), Some(presets));
}

#[test]
fn spec9c_malformed_target_arrays_never_reach_the_editor_or_replace_settings() {
    // SPEC-9C/21：目标编辑器会调用数组的 some、join 和 map。标量或错误元素不能先落盘、
    // 到启动预检才报错，也不能被当作缺字段重置为默认值。
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    let saved = store
        .save_hunt(HuntConfig::default(), &BTreeMap::new())
        .unwrap();
    let file = dir.path().join("automation/hunt.json");
    let before = fs::read(&file).unwrap();
    for key in [
        "statMin",
        "statMax",
        "ivMin",
        "ivMax",
        "natures",
        "characteristics",
        "characteristicIds",
        "height",
        "weight",
    ] {
        for value in [json!(0), json!("错"), json!({}), json!([{}])] {
            let mut draft = saved.clone();
            draft.target.groups[0].insert(key.to_owned(), value.clone());
            assert!(
                store.save_hunt(draft, &BTreeMap::new()).is_err(),
                "{key} {value}"
            );
            assert_eq!(fs::read(&file).unwrap(), before);
        }
    }
    // SPEC-21：六项 IV 与体型也不能用倒置、越界值覆盖已有目标。未知扩展及可选空值保持原样。
    for bad in [
        json!({"ivMin":[32,0,0,0,0,0]}),
        json!({"ivMax":[31,31,31,31,31,32]}),
        json!({"ivMin":[0,0,0,0,1,0],"ivMax":[31,31,31,31,0,31]}),
        json!({"height":[20,19]}),
        json!({"weight":[0,256]}),
        json!({"natures":["不存在的性格"]}),
        json!({"characteristics":["不存在的个性"]}),
        json!({"characteristicIds":[30]}),
        json!({"ability":3}),
        json!({"ability":"1"}),
        json!({"gender":[]}),
        json!({"shiny":"unknown"}),
    ] {
        let mut draft = saved.clone();
        draft.target.groups[0] = bad.as_object().unwrap().clone();
        assert!(store.save_hunt(draft, &BTreeMap::new()).is_err(), "{bad}");
        assert_eq!(fs::read(&file).unwrap(), before);
    }
    for ability in [json!(0), json!(1), json!(2), json!("any"), json!(null)] {
        for shiny in ["any", "none", "either", "star", "square"] {
            for gender in ["any", "male", "female", "genderless"] {
                let mut config = saved.clone();
                config.target.groups[0] = json!({"ability":ability,"shiny":shiny,"gender":gender})
                    .as_object()
                    .unwrap()
                    .clone();
                assert!(HuntConfig::normalize(serde_json::to_value(config).unwrap()).is_ok());
            }
        }
    }
    let mut valid = saved;
    let group = json!({"ivMin":null,"ivMax":[0,31,0,31,0,31],"statMin":null,"statMax":[null,1,999,null,null,null],"height":null,"weight":[0,255],"characteristicIds":[0,29],"characteristics":["旧版名称"],"扩展":{"原样":true}});
    valid.target.groups[0] = group.as_object().unwrap().clone();
    store.save_hunt(valid, &BTreeMap::new()).unwrap();
    assert_eq!(
        store.hunt().unwrap().target.groups[0],
        *group.as_object().unwrap()
    );
}

#[test]
fn spec9c_filter_names_are_checked_again_after_takeover() {
    // SPEC-08/21/9C：接管期间原件即使仍是合法 JSON，也不能用已准备好的配置盖掉损坏的筛选项。
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let file = dir.path().join("automation/hunt.json");
    for starter in [false, true] {
        let mut config = serde_json::to_value(HuntConfig::default()).unwrap();
        config["starterAuto"] = json!(starter);
        for group in [
            json!({"natures":["胆小", " "]}),
            json!({"characteristicIds":[],"characteristics":["喜欢跑步","未知"]}),
        ] {
            write_json(&file, &config);
            let pending = store.prepare_hunt(None, []).unwrap();
            let mut broken = config.clone();
            broken["target"]["groups"] = json!([{}, group]);
            write_json(&file, &broken);
            let before = fs::read(&file).unwrap();
            let result = pending.commit();
            assert_eq!(fs::read(&file).unwrap(), before, "{group}");
            assert!(result.unwrap_err().to_string().contains("备份"));
        }
    }
}

#[test]
fn duplicate_active_fields_abort_writes_but_retired_fields_stay_ignored() {
    // SPEC-9C/24：区域表、单框和坐标都可能重名。去改另一个框也不应吞掉原来的值。
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    let file = dir.path().join("ocr/regions-v1.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let hp = r#"{"width":1920,"height":1080,"rect":{"x":1,"y":3,"w":4,"h":5}}"#;
    for body in [
        format!(r#""hp":null,"hp":{hp}"#),
        format!(
            r#""hp":{}"#,
            hp.replace(r#""width":1920"#, r#""width":1280,"width":1920"#)
        ),
        format!(r#""hp":{}"#, hp.replace(r#""x":1"#, r#""x":7,"\u0078":1"#)),
    ] {
        let damaged = format!("\u{feff}{{\"version\":1,\"regions\":{{{body}}}}}");
        fs::write(&file, &damaged).unwrap();
        assert!(
            store
                .ocr_regions(None)
                .unwrap_err()
                .to_string()
                .contains("备份")
        );
        assert!(store.set_ocr_region("atk", None).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
    }
    // SPEC-20/24：退役入口的内容已不解析，旧文件里的损坏值不得连累仍在使用的配置。
    fs::write(
        &file,
        format!(r#"{{"version":1,"regions":{{"displayTid":{{"x":1,"x":2}},"hp":{hp}}}}}"#),
    )
    .unwrap();
    assert_eq!(store.ocr_regions(None).unwrap()["hp"].rect.x, 1);
    let automation = dir.path().join("automation");
    fs::create_dir_all(&automation).unwrap();
    fs::write(
        automation.join("tid.json"),
        r#"{"targets":[123456],"ocrEnabled":{"old":1,"old":2}}"#,
    )
    .unwrap();
    assert_eq!(store.tid().unwrap().targets, [123456]);
    fs::write(
        automation.join("hunt.json"),
        r#"{"starterShinyThresholdSec":5,"starterDelaysBySpecies":{},
            "scripts":{"record":{"old":1,"old":2},"shiny":"go.txt"}}"#,
    )
    .unwrap();
    assert_eq!(
        store.hunt().unwrap().scripts["shiny"].as_deref(),
        Some("go.txt")
    );
}

#[test]
fn duplicate_fields_in_presets_preferences_and_switches_keep_the_original() {
    // SPEC-9C/16：只读写测试目录的合成设置，既不连设备也不启动任何通知通道。
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    fs::create_dir_all(dir.path().join("automation")).unwrap();
    let settings = json!({"enabled":true});
    let settings = settings.as_object().unwrap();
    for name in [
        "automation/static-presets.json",
        "automation/desktop-preferences.json",
        "notifications.json",
        "qq-notifications.json",
    ] {
        let path = dir.path().join(name);
        let raw = if name.contains("presets") {
            r#"[{"name":"边界","filter":{"shiny":"star","shiny":"none"}}]"#
        } else {
            r#"{"enabled":false,"enabled":true}"#
        };
        fs::write(&path, raw).unwrap();
        let (read, save) = match name {
            "automation/static-presets.json" => (
                store.static_presets().map(|_| ()),
                store.save_static_presets(&json!([])),
            ),
            "automation/desktop-preferences.json" => (
                store.device_preferences().map(|_| ()),
                store.save_device_preferences(settings),
            ),
            _ => {
                let qq = name.starts_with("qq-");
                (
                    store.notifications(qq).map(|_| ()),
                    store.save_notifications(qq, settings),
                )
            }
        };
        assert_eq!(fs::read_to_string(&path).unwrap(), raw, "{name}");
        for result in [read, save] {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("备份") && error.contains("重新配置"),
                "{name} {error}"
            );
        }
    }
}
