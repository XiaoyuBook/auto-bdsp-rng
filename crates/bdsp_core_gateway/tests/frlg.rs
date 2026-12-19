//! 火红叶绿命令：选项、设置、方案、脚本包检查与运行。
//! 运行用例需要用户安装的 2.0 脚本包，设置 `FRLG_SCRIPT_PACKAGE` 指向包内 `files` 目录才执行。

use std::{
    fs,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use bdsp_core_gateway::{
    CoreGateway, GatewayEventEnvelope, GatewayOptions, SYNTHETIC_VIDEO_ID, VIRTUAL_EASYCON_PORT,
};
use serde_json::{Value, json};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let path =
            std::env::temp_dir().join(format!("frlg-gateway-{:016X}", u64::from_ne_bytes(bytes)));
        fs::create_dir_all(path.join("scripts")).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(core: &CoreGateway, name: &str, payload: Value) -> Value {
    core.request(name, payload)
        .unwrap_or_else(|error| panic!("{name}: {error:?}"))
}

fn error_code(core: &CoreGateway, name: &str, payload: Value) -> String {
    let error = core.request(name, payload).expect_err(name);
    serde_json::to_value(&error).unwrap()["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn golbat() -> Value {
    json!({
        "game": "fr_nx",
        "sid": 38448,
        "method": "All Wild Methods",
        "category": "Grass",
        "location": "Cerulean Cave 1F",
        "pokemon": "Golbat",
        "minAdvances": 3000,
        "directMode": true,
        "directSeed": "7422",
        "directAdvances": 25296,
    })
}

#[test]
fn options_settings_plan_and_package_checks() {
    let dir = Temp::new();
    let core = CoreGateway::new(GatewayOptions::new(&dir.0, dir.0.join("scripts"))).unwrap();

    let options = request(&core, "frlg.options", json!({}));
    assert_eq!(options["games"].as_array().unwrap().len(), 8);
    assert_eq!(options["natures"].as_array().unwrap().len(), 25);
    assert_eq!(options["statics"]["fr"]["Starter"][1], "Charmander");
    assert!(
        options["wild"]["fr"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["location"] == "Cerulean Cave 1F" && row["category"] == "Grass")
    );
    assert_eq!(options["speciesZh"]["Golbat"], "大嘴蝠");

    assert_eq!(request(&core, "frlg.settings", json!({})), json!({}));
    let settings = json!({"packageDir":"D:/2.0", "request":{"game":"lg_nx2"}});
    request(&core, "frlg.saveSettings", json!({"settings":settings}));
    assert_eq!(request(&core, "frlg.settings", json!({})), settings);
    assert_eq!(
        error_code(&core, "frlg.saveSettings", json!({"settings":[1]})),
        "INVALID_PAYLOAD"
    );

    let plan = request(&core, "frlg.plan", json!({"request":golbat()}));
    assert_eq!(plan["initial_seed"]["seed"], "7422", "{plan}");
    assert_eq!(plan["initial_seed"]["advances"], 25296);
    assert_eq!(plan["route_support"]["can_start"], true);
    assert!(plan["seedMode"].is_u64());

    let mut bad = golbat();
    bad["game"] = json!("emerald");
    assert_eq!(
        error_code(&core, "frlg.plan", json!({"request":bad})),
        "INVALID_REQUEST"
    );
    // 未知字段说明前后端契约不一致，直接拒绝而不是静默忽略。
    assert_eq!(
        error_code(&core, "frlg.plan", json!({"request":golbat(), "extra":1})),
        "INVALID_PAYLOAD"
    );
    request(&core, "frlg.cancelPlan", json!({}));

    let empty = dir.0.join("empty-package");
    fs::create_dir_all(&empty).unwrap();
    let info = request(
        &core,
        "frlg.package",
        json!({"packageDir": empty.display().to_string()}),
    );
    assert_eq!(info["formal"], false);
    assert_eq!(info["problem"], "目录中没有 2.0 入口脚本");
    assert_eq!(
        error_code(
            &core,
            "frlg.run",
            json!({"packageDir": empty.display().to_string(), "request": golbat()})
        ),
        "PACKAGE_INVALID"
    );
    core.shutdown_drain().unwrap();
}

#[track_caller]
fn wait_for(
    rx: &mpsc::Receiver<GatewayEventEnvelope>,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let event = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("等待网关事件超时")
            .event;
        if predicate(&event) {
            return event;
        }
    }
}

#[test]
fn installed_package_runs_on_the_script_runtime_until_stopped() {
    let Some(package) = std::env::var_os("FRLG_SCRIPT_PACKAGE") else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过 2.0 工程运行");
        return;
    };
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    let rx = core.subscribe_events();
    request(
        &core,
        "devices.connectEasyCon",
        json!({"port":VIRTUAL_EASYCON_PORT}),
    );
    request(
        &core,
        "devices.connectVideo",
        json!({"api":"auto", "device":SYNTHETIC_VIDEO_ID}),
    );
    let started = request(
        &core,
        "frlg.run",
        json!({
            "packageDir": PathBuf::from(&package).display().to_string(),
            "entry": "formal",
            "request": golbat(),
            "options": {"debugLogOutput": 1},
        }),
    );
    let project = PathBuf::from(started["project"].as_str().unwrap());
    assert!(project.join("main.ecs").is_file());
    assert!(project.join("plan.json").is_file());
    wait_for(&rx, |event| {
        event["type"] == "script.state" && event["state"]["status"] == "running"
    });
    // 运行前检查和 Seed 表查找都在库函数里完成，能打印出目标 SeedMS 说明库全局量与入口已连通。
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let logs = request(&core, "logs.query", json!({"limit":500, "q":"目标SeedMS"}));
        if logs
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["text"].as_str().unwrap_or("").contains("67503 ms"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "脚本没有输出目标 SeedMS");
        thread::sleep(Duration::from_millis(200));
    }
    request(&core, "scripts.stop", json!({}));
    wait_for(&rx, |event| {
        event["type"] == "script.state" && event["state"]["status"] == "idle"
    });
    core.shutdown_drain().unwrap();
}

/// FR-01：0.0.3 包中全部方法 14 标签回贴到 1080p 黑底帧，本标签与普通／闪光配对标签的分数
/// 和原版 `label_matcher.py`（OpenCV 4.12）逐个一致。夹具只含分数，标签图像来自用户安装的脚本包。
#[test]
fn installed_method_14_labels_score_like_the_original_matcher() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use bdsp_actions::script_bridge::VisionLabelEvaluator;
    use ecs_runtime::{ImageLabel, LabelEvaluator, ScriptLocation};
    use std::{collections::BTreeMap, num::NonZeroUsize, sync::Arc};
    use video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame};
    use vision_ops::{image_label::LabelDialect, pixel::decode_image};

    let Some(package) = std::env::var_os("FRLG_SCRIPT_PACKAGE") else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过方法 14 标签对拍");
        return;
    };
    let fixture: Value = serde_json::from_str(include_str!("fixtures/frlg-method14-original.json"))
        .unwrap();
    let dir = PathBuf::from(package).join("ImgLabel");
    let mut labels = BTreeMap::new();
    for row in fixture["rows"].as_array().unwrap() {
        let name = row["label"].as_str().unwrap();
        let mut label = ImageLabel::read(dir.join(format!("{name}.IL"))).unwrap();
        label.name = name.to_owned();
        labels.insert(name.to_owned(), label);
    }
    let hub = LatestFrameHub::new(NonZeroUsize::MIN);
    let at = ScriptLocation {
        file: "lib/20.ecs".into(),
        line: 1,
    };
    let (mut checked, mut swapped) = (0, 0);
    for (index, row) in fixture["rows"].as_array().unwrap().iter().enumerate() {
        let name = row["label"].as_str().unwrap();
        let label = &labels[name];
        let template = decode_image(&STANDARD.decode(&label.image_base64).unwrap()).unwrap();
        // 原图连同透明处的颜色一起贴回，其余为黑色。
        let mut bytes = vec![0u8; 1920 * 1080 * 4];
        bytes.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        for y in 0..template.height() as usize {
            for x in 0..template.width() as usize {
                let s = ((label.target_y as usize + y) * 1920 + label.target_x as usize + x) * 4;
                let t = (y * template.width() as usize + x) * 4;
                bytes[s..s + 3].copy_from_slice(&template.bytes()[t..t + 3]);
            }
        }
        hub.publish(Arc::new(RawFrame {
            source_id: "method14".into(),
            frame_id: index as u64 + 1,
            frame_seq: index as u64 + 1,
            video_generation: hub.generation(),
            captured_at_ms: index as u64,
            width: 1920,
            height: 1080,
            pixel_format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 1920 * 4,
            }],
            bytes: Arc::new(bytes),
        }))
        .unwrap();
        let mut evaluator = VisionLabelEvaluator::new(&hub, hub.generation(), &labels)
            .with_dialect(LabelDialect::EasyCon164a);
        let own = evaluator.evaluate(name, &at).unwrap();
        let expected = row["self"].as_f64().unwrap();
        // OpenCV 单精度累加会把完全吻合算成 100.000003 再向上取整为 101；整数精确求值恰为 100。
        assert!(
            own == expected.ceil() as i32 || (own == 100 && expected > 99.99),
            "{name}: {own} 对原版 {expected}"
        );
        checked += 1;
        if let Some(pair) = row["pair"].as_str() {
            let score = evaluator.evaluate(pair, &at).unwrap();
            let expected = row["pair_score"].as_f64().unwrap();
            assert!(
                (f64::from(score) - expected.ceil()).abs() <= 1.0 && score <= own,
                "{name} 的配对 {pair}: {score} 对原版 {expected}"
            );
            swapped += 1;
        }
        // 经典编号保持零分，证明 1.6.4a 语义只由运行器选择开启。
        let mut classic = VisionLabelEvaluator::new(&hub, hub.generation(), &labels);
        assert_eq!(classic.evaluate(name, &at).unwrap(), 0);
    }
    assert_eq!(checked, 354);
    assert!(swapped > 300, "配对标签 {swapped}");
}

/// FR-01：原版 20 号库的名称确认与判闪函数在回贴的普通／闪光大嘴蝠帧上走对分支：
/// 闪光时记录出闪、按配置长按截图录像并对非目标闪光返回停止；普通个体不录像、不判闪。
#[test]
fn installed_shiny_check_records_and_stops_on_a_non_target_shiny() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use bdsp_actions::script_bridge::VisionLabelEvaluator;
    use ecs_runtime::{
        AdapterError, GamepadSink, ScriptInput, ScriptLocation, ScriptOutput, ScriptProgress,
        ScriptRuntime, VirtualClock, compile_bundle,
    };
    use std::{num::NonZeroUsize, sync::Arc};
    use video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame};
    use vision_ops::{image_label::LabelDialect, pixel::decode_image};

    let Some(package) = std::env::var_os("FRLG_SCRIPT_PACKAGE") else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过判闪分支");
        return;
    };
    let package = PathBuf::from(package);
    let dir = Temp::new();
    for sub in ["lib", "ImgLabel"] {
        fs::create_dir_all(dir.0.join(sub)).unwrap();
        for entry in fs::read_dir(package.join(sub)).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.0.join(sub).join(entry.file_name())).unwrap();
        }
    }
    struct Pad(Vec<ScriptInput>);
    impl GamepadSink for Pad {
        fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError> {
            self.0.push(input.clone());
            Ok(())
        }
        fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
            Ok(())
        }
        fn release_after_run(&mut self, _: bool, _: bool) -> Result<(), AdapterError> {
            Ok(())
        }
    }
    struct Out(Vec<String>);
    impl ScriptOutput for Out {
        fn print(&mut self, m: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
            self.0.push(m.to_owned());
            Ok(())
        }
        fn alert(&mut self, _: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
            Ok(())
        }
    }
    let run = |label: &str, target: i32, stop: i32, record: i32| {
        fs::write(
            dir.0.join("main.ecs"),
            format!(
                "$p = 设置普通闪光策略({target}, {stop}, {record}, 1000)\n$c = OCR名称闪光匹配度确认(42, 95)\n$s = CheckCaptureShiny(42, 95)\nPRINT \"RESULT|\" & $c & \"|\" & $s\n"
            ),
        )
        .unwrap();
        let bundle = frlg_automation::package::load_bundle(&dir.0, "main.ecs").unwrap();
        let program = compile_bundle(&bundle).unwrap();
        let il = &bundle.labels[label];
        let template = decode_image(&STANDARD.decode(&il.image_base64).unwrap()).unwrap();
        let mut bytes = vec![0u8; 1920 * 1080 * 4];
        for y in 0..template.height() as usize {
            for x in 0..template.width() as usize {
                let s = ((il.target_y as usize + y) * 1920 + il.target_x as usize + x) * 4;
                let t = (y * template.width() as usize + x) * 4;
                bytes[s..s + 3].copy_from_slice(&template.bytes()[t..t + 3]);
            }
        }
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        hub.publish(Arc::new(RawFrame {
            source_id: "shiny".into(),
            frame_id: 1,
            frame_seq: 1,
            video_generation: hub.generation(),
            captured_at_ms: 0,
            width: 1920,
            height: 1080,
            pixel_format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 1920 * 4,
            }],
            bytes: Arc::new(bytes),
        }))
        .unwrap();
        let mut labels = VisionLabelEvaluator::new(&hub, hub.generation(), &bundle.labels)
            .with_dialect(LabelDialect::EasyCon164a);
        let (mut pad, mut out, clock) = (Pad(Vec::new()), Out(Vec::new()), VirtualClock::default());
        let mut runtime = ScriptRuntime::new("shiny", program, clock.clone(), &mut pad, &mut labels)
            .with_output(&mut out);
        loop {
            match runtime.poll(10_000).unwrap() {
                ScriptProgress::Waiting(ms) => {
                    clock.advance(u64::from(ms));
                }
                ScriptProgress::Finished => break,
                _ => {}
            }
        }
        drop(runtime);
        let result = out.0.iter().find(|l| l.starts_with("RESULT|")).unwrap().clone();
        let captured = pad
            .0
            .iter()
            .any(|i| matches!(i, ScriptInput::Button { key, pressed: true } if key == "CAPTURE"));
        (result, captured)
    };
    // 闪光、目标是超梦：非目标闪光，录像后返回 2（停机）。
    assert_eq!(run("042_大嘴蝠_闪", 150, 1, 1), ("RESULT|1|2".into(), true));
    // 关闭非目标停止即继续捕获，返回 1；关闭录像不发截图键。
    assert_eq!(run("042_大嘴蝠_闪", 150, 0, 0), ("RESULT|1|1".into(), false));
    // 目标就是大嘴蝠时同样返回 1。
    assert_eq!(run("042_大嘴蝠_闪", 42, 1, 1), ("RESULT|1|1".into(), true));
    // 普通个体：名称确认通过，不判闪、不录像。
    assert_eq!(run("042_大嘴蝠", 150, 1, 1), ("RESULT|1|0".into(), false));
}
