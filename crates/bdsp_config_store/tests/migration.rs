//! Project_Xs、旧 QSettings 和桌面设置文件的迁移回归测试。

use bdsp_config_store::{
    Rect, StoreError,
    configs::{ConfigStore, HuntConfig, HuntDelay, HuntDelayUpdate, OcrRegion},
    delay_store::{
        DelaySample, DelayStore, DelayStrategy, DelayStrategyConfig, MultiCandidatePolicy,
    },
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
fn hunt_profile_defaults_round_trips_and_rejects_invalid_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/hunt.json");
    write_json(&path, &json!({"target":{"species":483,"groups":[{}]}}));
    let mut store = ConfigStore::new(dir.path());
    let old = serde_json::to_value(store.hunt().unwrap()).unwrap();
    assert_eq!(
        old["profile"],
        json!({"version":"BDSP","tid":12345,"sid":54321})
    );

    // SPEC-32: 配置存储接受所有版本以及 TID/SID 的 16 位边界值，重载后等于保存值。
    let mut config = old;
    for version in ["BD", "SP", "BDSP"] {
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
    for invalid in ["", "bd", "Platinum"] {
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
fn golden_delay_values_and_metadata_survive_import_for_every_mode() {
    let fixture = &golden()["qsettings"];
    let dir = tempfile::tempdir().unwrap();
    let mut store = DelayStore::open(dir.path()).unwrap();
    let payload = &fixture["payload"];
    let report = store.import_qsettings_text(&payload.to_string()).unwrap();
    assert_eq!(json!(report.imported), fixture["validSpecies"]);
    assert!(report.diagnostics.is_empty());
    for id in report.imported {
        let raw = &payload["profiles"][id.to_string()];
        let legacy_first = fixture["firstDelay"][id.to_string()].as_u64().unwrap() as u32;
        let baseline = store.legacy_baseline(id).unwrap();
        assert_eq!(serde_json::to_value(baseline).unwrap(), *raw);
        for mode in ["hunt", "bdsp-starter", "custom"] {
            assert_eq!(store.estimate(id, mode, None).unwrap(), legacy_first);
            assert!(store.mode_samples(id, mode).is_empty());
        }
    }
    let retry = store.import_qsettings_json(payload).unwrap();
    assert!(retry.imported.is_empty());
    assert_eq!(json!(retry.already_present), fixture["validSpecies"]);
    assert!(retry.diagnostics.is_empty());
}

#[test]
fn import_handles_corrupt_species_and_retry_after_a_failed_atomic_commit() {
    let fixture = &golden()["qsettings"];
    let dir = tempfile::tempdir().unwrap();
    let automation = dir.path().join("automation");
    let file = automation.join("delay-samples-v1.json");
    let mut store = DelayStore::open(dir.path()).unwrap();
    fs::create_dir_all(&file).unwrap();
    assert!(store.import_qsettings_json(&fixture["payload"]).is_err());
    assert!(store.legacy_baseline(487).is_none());
    assert_eq!(fs::read_dir(&automation).unwrap().count(), 1);
    fs::remove_dir(&file).unwrap();
    let partial = store
        .import_qsettings_json(&fixture["corruptPayload"])
        .unwrap();
    assert_eq!(
        json!(partial.imported),
        fixture["validSpeciesAfterCorruption"]
    );
    assert_eq!(partial.diagnostics.len(), 1);
    assert_eq!(partial.diagnostics[0].species_key, "493");
    assert!(!partial.diagnostics[0].message.is_empty());
    assert_eq!(store.estimate(487, "hunt", None).unwrap(), 99);
    assert!(store.legacy_baseline(493).is_none());
    let mut reopened = DelayStore::open(dir.path()).unwrap();
    let retry = reopened.import_qsettings_json(&fixture["payload"]).unwrap();
    assert_eq!(retry.imported, [493]);
    assert_eq!(retry.already_present, [487]);
    assert_eq!(reopened.legacy_baseline(487).unwrap().samples.len(), 1);
    assert_eq!(reopened.legacy_baseline(493).unwrap().samples.len(), 9);
}

#[test]
fn mode_buckets_append_independently_and_ignore_runtime_history_lifecycle() {
    let fixture = &golden()["qsettings"];
    let dir = tempfile::tempdir().unwrap();
    let mut store = DelayStore::open(dir.path()).unwrap();
    store.import_qsettings_json(&fixture["payload"]).unwrap();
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
    assert_eq!(store.estimate(487, "hunt", None).unwrap(), 111);
    assert_eq!(store.estimate(487, "bdsp-starter", None).unwrap(), 99);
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
fn weighted_legacy_strategies_keep_exact_ties_and_half_frame_rounding() {
    let mut config = DelayStrategyConfig {
        baseline_delay: 101,
        window_size: 5,
        multi_candidate_policy: MultiCandidatePolicy::Weighted,
        ..Default::default()
    };
    let samples: Vec<_> = [vec![100, 102], vec![101, 103]]
        .into_iter()
        .enumerate()
        .map(|(round, candidates)| DelaySample {
            candidates,
            round_number: round as u64 + 1,
            observed_at: None,
            excluded: false,
        })
        .collect();
    for (strategy, expected) in [
        (DelayStrategy::Fixed, 101),
        (DelayStrategy::Last, 101),
        (DelayStrategy::Mode, 101),
        (DelayStrategy::Median, 102),
        (DelayStrategy::Mean, 102),
        (DelayStrategy::Ema, 102),
        (DelayStrategy::TrimmedMean, 102),
        (DelayStrategy::DenseInterval, 101),
    ] {
        config.strategy = strategy;
        assert_eq!(
            config.estimate(&samples, None).unwrap(),
            expected,
            "{strategy:?}"
        );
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
fn hunt_threshold_and_species_strategy_migrations_preserve_other_updates() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ConfigStore::new(dir.path());
    let old = json!({"starterAuto": true, "shinyThresholdSec": 3.5, "starterDelay": {"strategy": "rolling", "base": 66, "nextEstimate": 66, "window": 5}});
    write_json(&dir.path().join("automation/hunt.json"), &old);
    let stale = store.hunt().unwrap();
    assert_eq!(stale.shiny_threshold_sec, 4.0);
    assert_eq!(stale.starter_shiny_threshold_sec, 3.5);
    assert_eq!(
        stale.starter_delays_by_species[&387].strategy,
        DelayStrategy::Mean
    );
    assert!(!stale.extra.contains_key("starterDelay"));
    let changed = HuntDelay {
        base: 70,
        ..HuntDelay::default()
    };
    store
        .update_hunt_delay(HuntDelayUpdate {
            species: 387,
            starter: true,
            delay: changed.clone(),
        })
        .unwrap();
    let new_species = HuntDelay {
        base: 61,
        ..HuntDelay::default()
    };
    let saved = store
        .save_hunt(
            HuntConfig {
                shiny_threshold_sec: 0.0,
                ..stale
            },
            &BTreeMap::from([(390, new_species.clone())]),
        )
        .unwrap();
    assert_eq!(saved.shiny_threshold_sec, 0.0);
    assert_eq!(
        saved.starter_delays_by_species,
        BTreeMap::from([(387, changed), (390, new_species)])
    );
    assert_eq!(store.hunt().unwrap(), saved);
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
