use std::{fs, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use bdsp_core_gateway::{CoreGateway, GatewayOptions};
use ecs_assets::ScriptRepository;
use serde_json::{Value, json};
use video_hub::{FrameHub, PixelFormat, PlaneLayout, RawFrame};
use vision_ops::{ocr::MockOcrEngine, pixel::decode_image};

fn request(core: &CoreGateway, command: &str, payload: Value) -> Value {
    core.request(command, payload)
        .unwrap_or_else(|error| panic!("{command}: {error:?}"))
}

fn publish(core: &CoreGateway, id: u64, bytes: Vec<u8>) -> String {
    let hub = core.frame_hub();
    let generation = hub.generation();
    hub.publish(Arc::new(RawFrame {
        source_id: "设备名称".into(),
        video_generation: generation,
        frame_id: id,
        frame_seq: id,
        captured_at_ms: id,
        width: 5,
        height: 4,
        pixel_format: PixelFormat::Rgba8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 20,
        }],
        bytes: bytes
            .chunks_exact(3)
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect::<Vec<_>>()
            .into(),
    }))
    .unwrap();
    generation.to_string()
}

fn template_image(label: &Value) -> vision_ops::pixel::RgbaImage {
    let url = label["templateUrl"].as_str().unwrap();
    let bytes = STANDARD
        .decode(url.strip_prefix("data:image/png;base64,").unwrap())
        .unwrap();
    assert!(bytes.starts_with(b"\x89PNG"));
    decode_image(&bytes).unwrap()
}

#[test]
fn label_list_embeds_every_bundled_template_without_preview_requests() {
    let dir = tempfile::tempdir().unwrap();
    let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    let core = CoreGateway::new(GatewayOptions::new(dir.path(), scripts)).unwrap();
    let labels = request(&core, "labels.list", json!({}));
    let labels = labels.as_array().unwrap();
    assert!(labels.len() > 4);
    for label in labels.iter().filter(|label| label["method"] != 107) {
        let img = template_image(label);
        assert_eq!(
            label["templateSize"],
            json!({"w": img.width(), "h": img.height()})
        );
    }
    core.shutdown_drain().unwrap();
}

#[test]
fn pinned_image_label_round_trip_and_script_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let builtin = dir.path().join("script");
    let legacy = builtin.join("ImgLabel");
    fs::create_dir_all(&legacy).unwrap();
    let original = include_bytes!("../../../script/ImgLabel/宝可表.IL");
    fs::write(legacy.join("宝可表.IL"), original).unwrap();
    fs::write(legacy.join("坏文件.IL"), b"{").unwrap();
    let data = dir.path().join("data");
    let core = CoreGateway::new(GatewayOptions::new(&data, &builtin)).unwrap();
    let repo = ScriptRepository::new(&builtin, data.join("script-overrides"));
    let labels = request(&core, "labels.list", json!({}));
    assert_eq!(labels.as_array().unwrap().len(), 1);
    assert_eq!(labels[0]["templateSize"], json!({"w": 31, "h": 76}));
    let img = template_image(&labels[0]);
    assert_eq!((img.width(), img.height()), (31, 76));
    fs::remove_file(legacy.join("坏文件.IL")).unwrap();

    let mut bytes = vec![0; 60];
    bytes[21..27].copy_from_slice(&[25, 50, 75, 90, 100, 110]);
    let source_id = publish(&core, 1, bytes);
    // 标签从画布清单读取已绘原帧，后续新帧不能改变裁剪原图或试匹配位置。
    let hub = core.frame_hub();
    let generation = hub.generation();
    let session = core.begin_frame_edit("main", generation).unwrap();
    core.confirm_frame_edit("main", generation, session, 1, &[])
        .unwrap();
    core.retain_live_frame("main", session, 1, hub.latest(generation).unwrap())
        .unwrap();
    publish(&core, 2, vec![0; 60]);
    let target = json!({"x": 2, "y": 1, "w": 2, "h": 1});
    let draft = request(
        &core,
        "labels.captureTemplate",
        json!({"frameId": "1", "sourceId": source_id, "rect": target}),
    );
    assert_eq!(draft["sourceId"], source_id);
    let draft_id = draft["draftId"].as_str().unwrap();
    let png = core.template_drafts().png(draft_id).unwrap();
    assert_eq!(
        decode_image(&png).unwrap().bytes(),
        &[25, 50, 75, 255, 90, 100, 110, 255]
    );
    let mut label = json!({"name": "画面_1", "method": 1, "range": {"x": 1, "y": 1, "w": 4, "h": 3}, "target": target});
    let test = |label: &Value, draft: Option<&str>| {
        let mut payload = json!({"frameId": 1, "sourceId": source_id, "label": label});
        if let Some(id) = draft {
            payload["templateDraftId"] = json!(id);
        }
        request(&core, "labels.test", payload)
    };
    let found = test(&label, Some(draft_id));
    assert_eq!(found["score"], 100);
    assert_eq!(found["at"], target);
    for method in [6, 14] {
        label["method"] = json!(method);
        let found = test(&label, Some(draft_id));
        assert_eq!(found["score"], 0);
        assert!(found.get("at").is_none());
    }
    label["method"] = json!(1);
    let mut too_small = label.clone();
    too_small["target"]["w"] = json!(1);
    too_small["range"] = too_small["target"].clone();
    assert!(
        test(&too_small, Some(draft_id))["reason"]
            .as_str()
            .unwrap()
            .contains("模板大于")
    );
    assert!(
        core.request(
            "labels.save",
            json!({"mode": "create", "label": too_small, "templateDraftId": draft_id})
        )
        .is_err()
    );
    let save = request(
        &core,
        "labels.save",
        json!({"mode": "create", "label": label, "templateDraftId": draft_id}),
    );
    assert_eq!(save["templateSize"], json!({"w": 2, "h": 1}));
    assert!(core.template_drafts().png(draft_id).is_none());
    assert_eq!(test(&label, None)["at"], target);
    assert_eq!(
        core.request("labels.delete", json!({"name": "../画面_1"}))
            .unwrap_err()
            .code
            .as_deref(),
        Some("LABEL_INVALID")
    );

    let mut rename = labels[0].clone();
    rename["name"] = json!("画面_1");
    assert_eq!(
        core.request(
            "labels.save",
            json!({"mode": "update", "previousName": "宝可表", "label": rename})
        )
        .unwrap_err()
        .code
        .as_deref(),
        Some("LABEL_EXISTS")
    );
    rename["name"] = json!("宝可表_改");
    rename.as_object_mut().unwrap().remove("matchDegree");
    let saved = request(
        &core,
        "labels.save",
        json!({"mode": "update", "previousName": "宝可表", "label": rename}),
    );
    let old_label = ecs_assets::ImageLabel::decode(original).unwrap();
    let new_label = repo.read_label("宝可表_改").unwrap();
    assert_eq!(saved["matchDegree"], old_label.extra["matchDegree"]);
    assert_eq!(new_label.extra, old_label.extra);
    assert_eq!(new_label.image_base64, old_label.image_base64);
    assert_eq!(fs::read(legacy.join("宝可表.IL")).unwrap(), original);
    let bundle = repo
        .bundle_document("test.ecs", ecs_assets::TextDocument::new("WAIT 1"))
        .unwrap();
    assert!(bundle.labels.contains_key("宝可表_改"));
    assert!(!bundle.labels.contains_key("宝可表"));
    request(&core, "labels.delete", json!({"name": "宝可表_改"}));
    assert_eq!(
        core.request("labels.delete", json!({"name": "宝可表_改"}))
            .unwrap_err()
            .code
            .as_deref(),
        Some("LABEL_NOT_FOUND")
    );
    assert!(bundle.labels.contains_key("宝可表_改"));
    assert_eq!(request(&core, "labels.list", json!({})), json!([save]));

    core.frame_hub().advance_generation();
    for (command, payload) in [
        (
            "labels.test",
            json!({"label": label, "frameId": 1, "sourceId": source_id}),
        ),
        (
            "labels.captureTemplate",
            json!({"rect": target, "frameId": 1, "sourceId": source_id}),
        ),
    ] {
        assert_eq!(
            core.request(command, payload).unwrap_err().code.as_deref(),
            Some("FRAME_EXPIRED")
        );
    }
    core.shutdown_drain().unwrap();
}

#[test]
fn text_label_returns_raw_ocr_and_script_score() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path().join("script"));
    options.ocr = Some(Arc::new(MockOcrEngine::fixed(" 宝可蒙 ", 0.75)));
    let core = CoreGateway::new(options).unwrap();
    let source_id = publish(&core, 7, vec![50; 60]);
    let rect = json!({"x": 1, "y": 1, "w": 2, "h": 2});
    let label =
        json!({"name": "对白", "method": 107, "text": "宝可梦", "range": rect, "target": rect});
    let saved = request(
        &core,
        "labels.save",
        json!({"label": label, "mode": "create"}),
    );
    assert_eq!(saved, label);
    let reading = request(
        &core,
        "labels.test",
        json!({"label": label, "frameId": 7, "sourceId": source_id}),
    );
    assert_eq!(reading["text"], " 宝可蒙 ");
    assert_eq!(reading["score"], 50);
    assert!(reading.get("at").is_none());
    core.shutdown_drain().unwrap();
}

#[test]
fn named_label_geometry_preserves_the_saved_object_on_bad_input() {
    // SPEC-30/9C：107 文字标签无需图片。错误的标签、搜索范围或目标框不能借改名覆盖原标签。
    let dir = tempfile::tempdir().unwrap();
    let core =
        CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("script"))).unwrap();
    let source = publish(&core, 7, vec![50; 60]);
    let rect = json!({"x":1,"y":1,"w":2,"h":2});
    let tuple = json!([1, 1, 2, 2]);
    let label = json!({"name":"对白","method":107,"text":"宝可梦","range":rect,"target":rect});
    request(&core, "labels.save", json!({"label":label,"mode":"create"}));
    let file = dir.path().join("script-overrides/ImgLabel/对白.IL");
    let bytes = fs::read(&file).unwrap();
    let mut invalid = vec![];
    for (key, bad) in [
        ("label", json!(["对白", 107, rect, rect, "错误", null])),
        (
            "range",
            json!({"name":"对白","method":107,"text":"错误","range":tuple,"target":rect}),
        ),
        (
            "target",
            json!({"name":"对白","method":107,"text":"错误","range":rect,"target":tuple}),
        ),
    ] {
        for (command, payload) in [
            (
                "labels.test",
                json!({"label":bad,"frameId":7,"sourceId":source}),
            ),
            ("labels.save", json!({"label":bad,"mode":"update"})),
        ] {
            if !core
                .request(command, payload)
                .is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
            {
                invalid.push((key, command));
            }
        }
    }
    if !core
        .request(
            "labels.captureTemplate",
            json!({"frameId":7,"sourceId":source,"rect":tuple}),
        )
        .is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
    {
        invalid.push(("rect", "labels.captureTemplate"));
    }
    // SPEC-30/9C：不能把带 update 键的任意对象当成明确的覆盖方式。
    if !core
        .request("labels.save", json!({"label":label,"mode":{"update":null}}))
        .is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
    {
        invalid.push(("mode", "labels.save"));
    }
    assert!(invalid.is_empty(), "误收位置数组或枚举对象：{invalid:?}");
    assert_eq!(fs::read(file).unwrap(), bytes);
    assert_eq!(request(&core, "labels.list", json!({})), json!([label]));
}
