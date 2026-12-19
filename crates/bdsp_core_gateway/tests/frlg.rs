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
    let saved = request(&core, "frlg.settings", json!({}));
    assert_eq!(saved["packageDir"], "D:/2.0");
    // 请求按字段解析后保存完整形式。
    assert_eq!(saved["request"]["game"], "lg_nx2");
    assert_eq!(saved["request"]["maxAdvances"], 100000);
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

/// 用户安装的脚本包；没有设置 `FRLG_SCRIPT_PACKAGE` 时在 `dir` 下写一份合成包（FR-45），
/// 第二项表示是否为真实包。只核对原版行为的断言（版本、指纹、具体标签）才需要真实包。
fn package_or_synthetic(dir: &std::path::Path) -> (PathBuf, bool) {
    match std::env::var_os("FRLG_SCRIPT_PACKAGE") {
        Some(package) => (PathBuf::from(package), true),
        None => {
            let package = dir.join("synthetic-package");
            frlg_automation::testkit::write_synthetic_package(&package).unwrap();
            (package, false)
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
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/frlg-method14-original.json")).unwrap();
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
        let dex: i32 = label[..3].parse().unwrap();
        fs::write(
            dir.0.join("main.ecs"),
            format!(
                "$p = 设置普通闪光策略({target}, {stop}, {record}, 1000)\n$c = OCR名称闪光匹配度确认({dex}, 95)\n$s = CheckCaptureShiny({dex}, 95)\nPRINT \"RESULT|\" & $c & \"|\" & $s\n"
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
        let mut runtime =
            ScriptRuntime::new("shiny", program, clock.clone(), &mut pad, &mut labels)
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
        let result = out
            .0
            .iter()
            .find(|l| l.starts_with("RESULT|"))
            .unwrap()
            .clone();
        let captured = pad
            .0
            .iter()
            .any(|i| matches!(i, ScriptInput::Button { key, pressed: true } if key == "CAPTURE"));
        (result, captured)
    };
    // 闪光、目标是超梦：非目标闪光，录像后返回 2（停机）。
    assert_eq!(run("042_大嘴蝠_闪", 150, 1, 1), ("RESULT|1|2".into(), true));
    // 关闭非目标停止：20 号库只报告「闪光、按策略不停机」（返回 1），是否继续抓捕由调用方决定。
    // 0.0.3 的调用方还要求「出闪后继续抓捕」开启，非目标闪光仍会退出；生成的工程用
    // `普通闪光继续抓捕` 补上这一判断，完整流程见 `tests/frlg_shiny_replay.rs`（FR-19）。关闭录像不发截图键。
    assert_eq!(
        run("042_大嘴蝠_闪", 150, 0, 0),
        ("RESULT|1|1".into(), false)
    );
    // 目标就是大嘴蝠时同样返回 1。
    assert_eq!(run("042_大嘴蝠_闪", 42, 1, 1), ("RESULT|1|1".into(), true));
    // 普通个体：名称确认通过，不判闪、不录像。
    assert_eq!(run("042_大嘴蝠", 150, 1, 1), ("RESULT|1|0".into(), false));
    // 保留样本：嘎啦嘎啦普通与闪光模板对彼此的帧都得 100 分（原版 Python 约 99.02 / 100.00，取整后同分）。
    // 两套参考都用严格大于判闪，同分判为普通、不误报普通个体；这里保持原版行为，不改为大于等于。
    // 精灵图漏判的闪光仍由 18 号库的时差检测与能力页「出闪」标签复核（见 HARDWARE_VALIDATION FRLG-01）。
    assert_eq!(run("105_嘎啦嘎啦", 150, 1, 1), ("RESULT|1|0".into(), false));
    assert_eq!(
        run("105_嘎啦嘎啦_闪", 150, 1, 1),
        ("RESULT|1|0".into(), false)
    );
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// 架构（R.3）：脚本包检查与启动共用一套兼容性判定。已安装的 0.0.3 包通过且指纹已登记；
/// 逐项破坏后两者给出同一个原因，启动在首键前拒绝且不留工程目录。
#[test]
fn installed_package_check_and_run_share_one_compatibility_rule() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let dir = Temp::new();
    let (package, real) = package_or_synthetic(&dir.0);
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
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
    let began = Instant::now();
    let info = request(
        &core,
        "frlg.package",
        json!({"packageDir": package.display().to_string()}),
    );
    eprintln!("脚本包检查耗时 {:?}", began.elapsed());
    assert_eq!(info["problem"], Value::Null, "{info}");
    if real {
        assert_eq!(info["version"], "0.0.3");
        assert_eq!(
            info["fingerprint"],
            "b4bef3a3fe178bb37eb6b66adada6bd1113a8f81d4efb8248143b1a62062f2e7"
        );
        assert_eq!(info["warnings"], json!([]));
    } else {
        // 合成包的指纹没有登记，与原版一样只警告、仍可运行。
        assert_eq!(info["version"], Value::Null);
        assert!(
            info["warnings"][0].as_str().unwrap().contains("指纹未登记"),
            "{info}"
        );
    }

    // 取一个被引用的方法 14 标签来破坏。
    let masked = if real {
        "042_大嘴蝠_闪"
    } else {
        "出闪遮罩"
    };
    let original: Value = {
        let text =
            fs::read_to_string(package.join("ImgLabel").join(format!("{masked}.IL"))).unwrap();
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap()
    };
    assert_eq!(original["searchMethod"], 14);
    let read = move |_: &str| original.clone();
    let opaque_png = {
        let bytes = STANDARD
            .decode(read(masked)["ImgBase64"].as_str().unwrap())
            .unwrap();
        let image = vision_ops::pixel::decode_image(&bytes).unwrap();
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgb);
        let rgb: Vec<u8> = image
            .bytes()
            .chunks(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&rgb)
            .unwrap();
        STANDARD.encode(out)
    };
    let formal = "NS火叶全自动一键乱数2.0.ecs";
    let write_label = |root: &std::path::Path, label: &Value| {
        fs::write(
            root.join("ImgLabel").join(format!("{masked}.IL")),
            label.to_string(),
        )
        .unwrap();
    };
    let mutate = |name: &str, root: &std::path::Path| match name {
        "缺透明通道" => {
            let mut label = read(masked);
            label["ImgBase64"] = json!(opaque_png);
            write_label(root, &label);
        }
        "坐标越界" => {
            let mut label = read(masked);
            label["RangeX"] = json!(1900);
            write_label(root, &label);
        }
        "无算子方法" => {
            // 方法 6 在运行时的兼容模式下恒为零分（FR-23）。
            let mut label = read(masked);
            label["searchMethod"] = json!(6);
            write_label(root, &label);
        }
        "OCR目标越界" => {
            // 方法 107 按目标矩形裁剪；搜索范围合法，目标从 1919 起越出画面。
            let mut label = read(masked);
            label["searchMethod"] = json!(107);
            label["TargetX"] = json!(1919);
            write_label(root, &label);
        }
        "缺标签" => {
            fs::remove_file(root.join("ImgLabel").join(format!("{masked}.IL"))).unwrap();
        }
        "参数重复" => {
            let path = root.join(formal);
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, text.replacen("$麻痹 = 0", "$麻痹 = 0\n$麻痹 = 0", 1)).unwrap();
        }
        "文件数不符" => {
            fs::write(root.join("lib").join("99_多余.ecs"), "# 空\n").unwrap();
        }
        "补丁锚点" => {
            // FR-37：语义不变地改写 18 号库的选球判断，未登记指纹仍“可运行”，但本应用的补丁锚点不在了。
            let path = root.join("lib").join("18_获取_抓捕流程.ecs");
            let text = fs::read_to_string(&path).unwrap();
            let changed = text.replacen(
                "IF $移动到抓捕球种 == 1 and $出闪检测结果 == 0",
                "IF $移动到抓捕球种 == 1 and $出闪检测结果 != 1",
                1,
            );
            assert_ne!(changed, text);
            fs::write(&path, changed).unwrap();
        }
        _ => unreachable!(),
    };
    let cases = [
        ("缺透明通道", "模板缺少透明通道"),
        ("坐标越界", "超出 1920×1080"),
        ("无算子方法", "方法 6 在当前运行器中没有算子"),
        ("OCR目标越界", "OCR 目标"),
        ("缺标签", "缺少标签"),
        ("参数重复", "应出现 1 次"),
        ("文件数不符", "应为 33 个"),
        ("补丁锚点", "与本应用的补丁不匹配"),
    ];
    for (name, reason) in cases {
        let copy = dir.0.join(format!("pkg-{name}"));
        copy_tree(&package, &copy);
        mutate(name, &copy);
        let info = request(
            &core,
            "frlg.package",
            json!({"packageDir": copy.display().to_string()}),
        );
        let problem = info["problem"].as_str().unwrap_or_default().to_owned();
        assert!(problem.contains(reason), "{name}: {info}");
        let error = core
            .request(
                "frlg.run",
                json!({"packageDir": copy.display().to_string(), "request": golbat()}),
            )
            .expect_err(name);
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["code"], "PACKAGE_INVALID", "{name}");
        assert_eq!(wire["message"], problem.as_str(), "{name}");
    }
    // FR-37：开启预校准而记录文件损坏时，运行资格与启动给出同一原因，不再先报“可运行”。
    fs::create_dir_all(dir.0.join("frlg")).unwrap();
    fs::write(
        dir.0.join("frlg").join("precalibration.json"),
        b"{\"schema\":",
    )
    .unwrap();
    let command = json!({"packageDir": package.display().to_string(), "request": golbat(),
                         "options": {"updatePrecalibration": true}});
    let eligibility = request(&core, "frlg.eligibility", command.clone());
    assert_eq!(eligibility["canRun"], false, "{eligibility}");
    assert_eq!(
        eligibility["code"], "PRECALIBRATION_INVALID",
        "{eligibility}"
    );
    assert_eq!(
        error_code(&core, "frlg.run", command),
        "PRECALIBRATION_INVALID"
    );
    fs::remove_file(dir.0.join("frlg").join("precalibration.json")).unwrap();
    // 只改注释：仍可运行，但指纹未登记，给出警告。
    let edited = dir.0.join("pkg-edited");
    copy_tree(&package, &edited);
    let lib = fs::read_dir(edited.join("lib"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, format!("{text}\n# 本地注释\n")).unwrap();
    let info = request(
        &core,
        "frlg.package",
        json!({"packageDir": edited.display().to_string()}),
    );
    assert_eq!(info["problem"], Value::Null, "{info}");
    assert_eq!(info["version"], Value::Null);
    assert!(
        info["warnings"][0].as_str().unwrap().contains("指纹未登记"),
        "{info}"
    );
    // 所有被拒绝的启动都没有留下运行工程。
    let runs = dir.0.join("frlg").join("runs");
    assert!(!runs.exists() || fs::read_dir(&runs).unwrap().next().is_none());
    core.shutdown_drain().unwrap();
}

/// FR-04：下限 0 时自动方案选出 19 帧，启动在首键前以具体原因拒绝；默认下限 3000 与原版一致选 F478 / 32325 / 模式 2。
#[test]
fn low_advance_plans_are_rejected_before_the_first_key() {
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    let mewtwo = |min: i64| {
        json!({"game":"fr_nx","tid":0,"sid":368,"method":"Static 1","category":"Legend",
               "pokemon":"Mewtwo","minAdvances":min,"maxAdvances":100000})
    };
    let low = request(&core, "frlg.plan", json!({"request": mewtwo(0)}));
    assert_eq!(
        (
            &low["initial_seed"]["seed"],
            &low["initial_seed"]["advances"],
            &low["seedMode"]
        ),
        (&json!("06FF"), &json!(19), &json!(8)),
        "{low}"
    );
    // 路线本身可启动；所选脚本包能否执行由 `frlg.eligibility` 另行给出（见下方）。
    assert_eq!(low["runSupport"]["canRun"], true, "{low}");
    let default = request(&core, "frlg.plan", json!({"request": mewtwo(3000)}));
    assert_eq!(
        (
            &default["initial_seed"]["seed"],
            &default["initial_seed"]["advances"],
            &default["seedMode"]
        ),
        (&json!("F478"), &json!(32325), &json!(2)),
        "{default}"
    );
    let (package, _) = package_or_synthetic(&dir.0);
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
    let package = package.display().to_string();
    for entry in ["formal", "timeline"] {
        // 运行资格与启动用同一判定，页面据此在点击前显示原因。
        let eligibility = request(
            &core,
            "frlg.eligibility",
            json!({"packageDir": package, "entry": entry, "request": mewtwo(0), "planId": low["planId"]}),
        );
        assert_eq!(eligibility["canRun"], false, "{eligibility}");
        assert_eq!(eligibility["code"], "PROJECT_FAILED", "{eligibility}");
        assert!(
            eligibility["reason"]
                .as_str()
                .unwrap()
                .contains("目标帧数 19 小于 100"),
            "{eligibility}"
        );
        let fine = request(
            &core,
            "frlg.eligibility",
            json!({"packageDir": package, "entry": entry, "request": mewtwo(3000), "planId": default["planId"]}),
        );
        assert_eq!(fine, json!({"canRun": true, "reason": null}));
        let error = core
            .request(
                "frlg.run",
                json!({"packageDir": package, "entry": entry, "request": mewtwo(0), "planId": low["planId"]}),
            )
            .expect_err(entry);
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["code"], "PROJECT_FAILED", "{wire}");
        assert!(
            wire["message"]
                .as_str()
                .unwrap()
                .contains("目标帧数 19 小于 100"),
            "{wire}"
        );
    }
    let runs = dir.0.join("frlg").join("runs");
    assert!(!runs.exists() || fs::read_dir(&runs).unwrap().next().is_none());
    let presses = request(&core, "logs.query", json!({"sources":["easycon"]}));
    assert!(
        presses.as_array().unwrap().iter().all(|row| row["text"]
            .as_str()
            .unwrap_or("")
            .ends_with("00 00 01 08 04 02 01 80")),
        "{presses}"
    );
    core.shutdown_drain().unwrap();
}

/// FR-09：运行按方案编号取用搜索结果，清单里的目标个体与页面所见一致；条件改动或编号失效时拒绝。
#[test]
fn runs_use_the_searched_plan_by_id() {
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    let bulbasaur = json!({"game":"fr_nx","tid":0,"sid":38448,"method":"Static 1",
        "category":"Starter","pokemon":"Bulbasaur","minAdvances":3000,"maxAdvances":100000});
    let plan = request(&core, "frlg.plan", json!({"request": bulbasaur}));
    assert_eq!(plan["initial_seed"]["seed"], "7422", "{plan}");
    assert_eq!(plan["initial_seed"]["advances"], 25359);
    assert_eq!(plan["target"]["pid"], "EE2F781E");
    let id = plan["planId"].as_u64().unwrap();
    let empty = dir.0.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let mut changed = bulbasaur.clone();
    changed["sid"] = json!(38449);
    assert_eq!(
        error_code(
            &core,
            "frlg.run",
            json!({"packageDir": empty.display().to_string(), "request": changed, "planId": id})
        ),
        "PLAN_STALE"
    );
    assert_eq!(
        error_code(
            &core,
            "frlg.run",
            json!({"packageDir": empty.display().to_string(), "request": bulbasaur, "planId": id + 99})
        ),
        "PLAN_EXPIRED"
    );
    // 编号有效时进入后续检查（这里是空目录）。
    assert_eq!(
        error_code(
            &core,
            "frlg.run",
            json!({"packageDir": empty.display().to_string(), "request": bulbasaur, "planId": id})
        ),
        "PACKAGE_INVALID"
    );
    let (package, _) = package_or_synthetic(&dir.0);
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
        json!({"packageDir": package.display().to_string(),
               "request": bulbasaur, "planId": id}),
    );
    request(&core, "scripts.stop", json!({}));
    wait_for(&rx, |event| {
        event["type"] == "script.state"
            && (event["state"]["status"] == "idle" || event["state"]["status"] == "error")
    });
    let project = PathBuf::from(started["project"].as_str().unwrap());
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(project.join("plan.json")).unwrap()).unwrap();
    for (field, value) in [
        ("pid", plan["target"]["pid"].clone()),
        ("ivs", plan["target"]["ivs"].clone()),
        ("target_seed", plan["target"]["target_seed"].clone()),
    ] {
        // FR-45：键名写错时两边都是 null，断言形同虚设；先确认搜索结果里真有这一项。
        assert!(!value.is_null(), "{field}");
        assert_eq!(manifest["plan"]["target"][field], value, "{field}");
    }
    assert_eq!(manifest["plan"]["target"]["pid"], "EE2F781E");
    assert_eq!(manifest["plan"]["initial_seed"], plan["initial_seed"]);
    assert_eq!(started["plan"]["target"], plan["target"]);
    core.shutdown_drain().unwrap();
}

/// FR-06 / CFG.1–4：原件损坏、重复字段或类型错误时，读取和保存都拒绝，原件逐字节不变；
/// 保存只改请求里的已知字段，其他字段（含未知扩展）原样保留；并发保存串行合并，不留临时文件。
#[test]
fn settings_saves_merge_by_field_and_never_overwrite_a_broken_original() {
    let dir = Temp::new();
    let core = CoreGateway::new(GatewayOptions::new(&dir.0, dir.0.join("scripts"))).unwrap();
    let path = dir.0.join("frlg").join("settings.json");
    request(
        &core,
        "frlg.saveSettings",
        json!({"settings": {"packageDir": "D:/2.0", "entry": "timeline", "supervision": true}}),
    );
    // 原件带未知扩展字段：保存另一项后保留。
    let mut original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    original["future"] = json!({"nested": [1, {"x": null}]});
    fs::write(&path, original.to_string()).unwrap();
    request(
        &core,
        "frlg.saveSettings",
        json!({"settings": {"packageDir": "E:/pkg"}}),
    );
    let saved = request(&core, "frlg.settings", json!({}));
    assert_eq!(saved["packageDir"], "E:/pkg");
    assert_eq!(saved["entry"], "timeline");
    assert_eq!(saved["supervision"], true);
    assert_eq!(saved["future"], json!({"nested": [1, {"x": null}]}));

    let broken: [&[u8]; 9] = [
        b"{\"packageDir\":",
        b"[1,2]",
        b"{\"entry\":\"formal\",\"entry\":\"timeline\"}",
        b"{\"request\":{\"sid\":1,\"sid\":2}}",
        b"{\"packageDir\":1}",
        b"{\"supervision\":\"yes\"}",
        b"{\"entry\":\"other\"}",
        b"{\"request\":[\"fr_nx\"]}",
        b"{\"options\":{\"paralysis\":\"yes\"}}",
    ];
    for bytes in broken {
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            error_code(&core, "frlg.settings", json!({})),
            "CONFIG_INVALID",
            "{}",
            String::from_utf8_lossy(bytes)
        );
        for patch in [json!({}), json!({"packageDir": "F:/x"})] {
            assert_eq!(
                error_code(&core, "frlg.saveSettings", json!({"settings": patch})),
                "CONFIG_INVALID",
                "{}",
                String::from_utf8_lossy(bytes)
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    // 请求本身无效：未知字段、null、类型错误都拒绝，原件不变。
    fs::write(&path, b"{\"packageDir\":\"D:/2.0\"}").unwrap();
    for patch in [
        json!({"unknown": 1}),
        json!({"packageDir": null}),
        json!({"entry": 3}),
        json!({"request": {"game": "fr_nx", "extra": 1}}),
        json!({"options": {"partyEmptySlots": "two"}}),
    ] {
        assert_eq!(
            error_code(&core, "frlg.saveSettings", json!({"settings": patch})),
            "INVALID_PAYLOAD",
            "{patch}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"{\"packageDir\":\"D:/2.0\"}");
    }

    // FR-21：对象字段只改提交的子字段，合并后整体校验。叶绿 Switch 2、SID 38448、最小帧 3000、
    // 录像开、非目标停机关；只提交 TID 与点到为止，其余保持原值。空对象不改动任何子字段。
    fs::write(&path, b"{}").unwrap();
    request(
        &core,
        "frlg.saveSettings",
        json!({"settings": {
            "request": {"game": "lg_nx2", "sid": 38448, "minAdvances": 3000},
            "options": {"recordShinyVideo": true, "stopOnNonTargetShiny": false},
        }}),
    );
    for patch in [
        json!({"request": {"tid": 17}, "options": {"falseSwipe": true}}),
        json!({"request": {}, "options": {}}),
    ] {
        request(&core, "frlg.saveSettings", json!({"settings": patch}));
        let saved = request(&core, "frlg.settings", json!({}));
        let (request_, options) = (&saved["request"], &saved["options"]);
        assert_eq!(
            (
                &request_["game"],
                &request_["sid"],
                &request_["minAdvances"],
                &request_["tid"]
            ),
            (&json!("lg_nx2"), &json!(38448), &json!(3000), &json!(17)),
            "{patch}"
        );
        assert_eq!(
            (
                &options["recordShinyVideo"],
                &options["stopOnNonTargetShiny"],
                &options["falseSwipe"]
            ),
            (&json!(true), &json!(false), &json!(true)),
            "{patch}"
        );
    }
    // 只收文字的枚举、按字段名的嵌套对象、与规划相同的范围：违反任一项整次拒绝，原件逐字节不变。
    let before = fs::read(&path).unwrap();
    for patch in [
        json!({"entry": {"timeline": null}}),
        json!({"options": {"reverseExpansion": [2, [1, 2, 3], [10, 20, 30]]}}),
        json!({"options": {"reverseExpansion": {"layers": 4, "seedTolerances": [1, 2, 3], "frameHalfWidths": [1, 2, 3]}}}),
        json!({"options": {"nxModel": 3}}),
        json!({"options": {"framParityScheme": 1}}),
        json!({"request": {"sid": 65536}}),
        json!({"request": {"ivMin": [0]}}),
        json!({"request": {"ivMax": [31, 31, 31, 31, 31, 32]}}),
        json!({"request": {"seedMode": 10}}),
        json!({"packageDir": "G:/ok", "request": {"tid": -1}}),
    ] {
        assert_eq!(
            error_code(&core, "frlg.saveSettings", json!({"settings": patch})),
            "INVALID_PAYLOAD",
            "{patch}"
        );
        assert_eq!(fs::read(&path).unwrap(), before, "{patch}");
    }

    // 并发保存不同字段：全部合并进最终文件，目录里只剩设置文件。
    std::thread::scope(|scope| {
        for index in 0..8 {
            let core = &core;
            scope.spawn(move || {
                let patch = match index % 4 {
                    0 => json!({"packageDir": format!("P{index}")}),
                    1 => json!({"entry": "formal"}),
                    2 => json!({"supervision": false}),
                    _ => json!({"options": {"paralysis": true}}),
                };
                request(core, "frlg.saveSettings", json!({"settings": patch}));
            });
        }
    });
    let saved = request(&core, "frlg.settings", json!({}));
    assert!(saved["packageDir"].as_str().unwrap().starts_with('P'));
    assert_eq!(saved["entry"], "formal");
    assert_eq!(saved["supervision"], false);
    assert_eq!(saved["options"]["paralysis"], true);
    let files: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["settings.json"]);
    core.shutdown_drain().unwrap();
}

/// FR-10：叶绿英文 Switch、超梦、TID 0 / SID 257、0–100000 帧，自动搜索得到 AF80 / 1249，
/// 这组启动设置没有对应的 Seed 模式。保持原版排序，搜索直接给出原因与改法；手选模式 2 可得 9F12 / 46493。
#[test]
fn unmappable_auto_settings_explain_how_to_pick_a_mode() {
    let dir = Temp::new();
    let core = CoreGateway::new(GatewayOptions::new(&dir.0, dir.0.join("scripts"))).unwrap();
    let mewtwo = json!({"game":"lg_nx","tid":0,"sid":257,"method":"Static 1","category":"Legend",
        "pokemon":"Mewtwo","minAdvances":0,"maxAdvances":100000});
    let error = core
        .request("frlg.plan", json!({"request": mewtwo}))
        .expect_err("自动模式");
    let wire = serde_json::to_value(&error).unwrap();
    assert_eq!(wire["code"], "SEED_MODE_UNSUPPORTED");
    let message = wire["message"].as_str().unwrap();
    assert!(message.contains("Seed AF80 帧数 1249"), "{message}");
    assert!(message.contains("手动选择"), "{message}");
    let mut manual = mewtwo.clone();
    manual["seedMode"] = json!(2);
    let plan = request(&core, "frlg.plan", json!({"request": manual}));
    assert_eq!(
        (
            &plan["initial_seed"]["seed"],
            &plan["initial_seed"]["advances"]
        ),
        (&json!("9F12"), &json!(46493))
    );
    assert_eq!(plan["seedMode"], 2);
    core.shutdown_drain().unwrap();
}

/// FR-11 / FR-12：方案带出有效选项与能否运行；隐藏的旧选项不写进脚本；闪光筛选给出原版的四项。
#[test]
fn plans_report_run_support_and_hidden_options_never_reach_the_script() {
    let dir = Temp::new();
    let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
    options.synthetic.enabled = true;
    let core = CoreGateway::new(options).unwrap();
    let catalog = request(&core, "frlg.options", json!({}));
    assert_eq!(
        catalog["shinyFilters"],
        json!(["Any", "Star", "Square", "Star/Square"])
    );
    assert_eq!(catalog["abilities"][42], json!(["Inner Focus"]));
    assert_eq!(catalog["abilityZh"]["Inner Focus"], "精神力");
    assert_eq!(catalog["captureSpecies"][3], 150);

    let support =
        |req: Value| request(&core, "frlg.plan", json!({"request": req}))["runSupport"].clone();
    let wild = support(golbat());
    assert_eq!(
        wild,
        json!({"canRun": true, "reason": null, "captureOptions": true, "itemRngMode": true})
    );
    let starter = json!({"game":"fr_nx","sid":38448,"method":"Static 1","category":"Starter",
        "pokemon":"Charmander","minAdvances":3000,"directMode":true,"directSeed":"7422","directAdvances":25296});
    assert_eq!(
        support(starter.clone()),
        json!({"canRun": true, "reason": null, "captureOptions": false, "itemRngMode": false})
    );
    let mewtwo = json!({"game":"fr_nx","sid":38448,"method":"Static 1","category":"Legend",
        "pokemon":"Mewtwo","minAdvances":3000,"directMode":true,"directSeed":"7422","directAdvances":25296});
    assert_eq!(support(mewtwo)["captureOptions"], true);
    let japanese = json!({"game":"fr_jpn_nx","sid":38448,"method":"Static 1","category":"Starter",
        "pokemon":"Bulbasaur","minAdvances":3000,"maxAdvances":100000});
    let jp_plan = request(&core, "frlg.plan", json!({"request": japanese.clone()}));
    let jp = jp_plan["runSupport"].clone();
    assert_eq!(jp["canRun"], false);
    assert!(
        jp["reason"]
            .as_str()
            .unwrap()
            .contains("日版目前只支持搜索")
    );

    let (package, _) = package_or_synthetic(&dir.0);
    let package = package.display().to_string();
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
    assert_eq!(
        error_code(
            &core,
            "frlg.run",
            json!({"packageDir": package, "request": japanese, "planId": jp_plan["planId"]})
        ),
        "ROUTE_UNSUPPORTED"
    );
    // 从野生切到御三家后，页面隐藏的麻痹、点到为止和道具乱数仍是开的。
    let started = request(
        &core,
        "frlg.run",
        json!({"packageDir": package, "request": starter,
               "options": {"paralysis": true, "falseSwipe": true, "itemRngMode": true, "partyEmptySlots": 3}}),
    );
    request(&core, "scripts.stop", json!({}));
    wait_for(&rx, |event| {
        event["type"] == "script.state"
            && (event["state"]["status"] == "idle" || event["state"]["status"] == "error")
    });
    let main =
        fs::read_to_string(PathBuf::from(started["project"].as_str().unwrap()).join("main.ecs"))
            .unwrap();
    for line in [
        "$麻痹 = 0",
        "$点到为止 = 0",
        "$道具乱数模式 = 0",
        "$队伍空位数量 = 1",
    ] {
        assert!(main.lines().any(|l| l == line), "{line}");
    }
    core.shutdown_drain().unwrap();
}

/// FR-38：界面提交的设置与 `frlg.*` 命令统一校验未知键（含嵌套）、纯文字枚举、具名对象与取值范围；
/// 空设置局部保存搜索条件时以界面缺省的最小帧 3000 为底；原件里新版本写入的嵌套扩展字段可读且保留。
#[test]
fn settings_and_commands_validate_nested_keys_enums_and_ranges() {
    let dir = Temp::new();
    let core = CoreGateway::new(GatewayOptions::new(&dir.0, dir.0.join("scripts"))).unwrap();
    let path = dir.0.join("frlg").join("settings.json");

    // 空设置只提交 TID：最小帧取界面缺省 3000，而不是 API 缺省 0。
    request(
        &core,
        "frlg.saveSettings",
        json!({"settings": {"request": {"tid": 1}}}),
    );
    assert_eq!(
        request(&core, "frlg.settings", json!({}))["request"]["minAdvances"],
        3000
    );

    let before = fs::read(&path).unwrap();
    for patch in [
        json!({"options": {"reverseExpansion": {"layers": 1, "seedTolerances": [1, 2, 3], "frameHalfWidths": [1, 2, 3], "extra": 1}}}),
        json!({"request": {"game": "ruby"}}),
        json!({"request": {"method": "Fishing"}}),
        json!({"request": {"shiny": "Rainbow"}}),
        json!({"request": {"nature": "Brave!"}}),
        json!({"request": {"gender": "X"}}),
        json!({"request": {"hiddenType": "Sound"}}),
        json!({"request": {"directSeed": "GGGG"}}),
        json!({"request": {"directSeed": "10000"}}),
        json!({"request": {"directAdvances": -1}}),
        json!({"request": {"directMode": true}}),
        json!({"request": {"maxIvCombinations": 25_000_001}}),
        json!({"options": {"partyEmptySlots": 9}}),
        json!({"options": {"japaneseStarter": true}}),
    ] {
        assert_eq!(
            error_code(&core, "frlg.saveSettings", json!({"settings": patch})),
            "INVALID_PAYLOAD",
            "{patch}"
        );
        assert_eq!(fs::read(&path).unwrap(), before, "{patch}");
    }

    // 原件里本版不认识的嵌套字段：读取不报错，保存其他子字段时原样保留（CFG.4）。
    let mut original: Value = serde_json::from_slice(&before).unwrap();
    original["options"] = json!({
        "falseSwipe": false,
        "future": {"x": 1},
        "reverseExpansion": {"layers": 1, "seedTolerances": [1, 2, 3], "frameHalfWidths": [4, 5, 6], "future": true},
    });
    original["request"]["future"] = json!("v2");
    fs::write(&path, original.to_string()).unwrap();
    let read = request(&core, "frlg.settings", json!({}));
    assert_eq!(read["options"]["future"], json!({"x": 1}));
    request(
        &core,
        "frlg.saveSettings",
        json!({"settings": {"options": {"falseSwipe": true}, "request": {"tid": 2}}}),
    );
    let saved = request(&core, "frlg.settings", json!({}));
    assert_eq!(saved["options"]["falseSwipe"], true);
    assert_eq!(saved["options"]["future"], json!({"x": 1}));
    assert_eq!(saved["options"]["reverseExpansion"]["future"], true);
    assert_eq!(
        saved["options"]["reverseExpansion"]["frameHalfWidths"],
        json!([4, 5, 6])
    );
    assert_eq!(saved["request"]["future"], "v2");
    assert_eq!(saved["request"]["tid"], 2);

    // 命令：外部标记枚举、按位置写的结构体、子对象未知键都拒绝。
    let mut golbat = golbat();
    golbat["directMode"] = json!(true);
    golbat["directSeed"] = json!("7422");
    golbat["directAdvances"] = json!(25296);
    let command = |patch: Value| {
        let mut command = json!({"packageDir": dir.0.join("无包").to_string_lossy(), "entry": "formal", "request": golbat.clone(), "options": {}});
        for (key, value) in patch.as_object().unwrap() {
            command[key] = value.clone();
        }
        command
    };
    for name in ["frlg.eligibility", "frlg.run"] {
        for patch in [
            json!({"entry": {"timeline": null}}),
            json!({"request": ["fr_nx", 0, 38448]}),
            json!({"options": [false, true]}),
            json!({"options": {"reverseExpansion": [1, [1, 2, 3], [1, 2, 3]]}}),
            json!({"options": {"reverseExpansion": {"layers": 1, "seedTolerances": [1, 2, 3], "frameHalfWidths": [1, 2, 3], "x": 0}}}),
            json!({"options": {"unknownOption": 1}}),
        ] {
            assert_eq!(
                error_code(&core, name, command(patch.clone())),
                "INVALID_PAYLOAD",
                "{name} {patch}"
            );
        }
    }
    let mut extra = golbat.clone();
    extra["unknownKey"] = json!(1);
    assert_eq!(
        error_code(&core, "frlg.plan", json!({"request": extra})),
        "INVALID_PAYLOAD"
    );
    assert_eq!(
        error_code(&core, "frlg.plan", json!({"request": ["fr_nx"]})),
        "INVALID_PAYLOAD"
    );

    // validate()：特性名不属于该物种、直接指定的野生遭遇不存在，都在规划时拒绝，不会写进脚本。
    let mut wrong = golbat.clone();
    wrong["ability"] = json!("Levitate");
    assert_eq!(
        error_code(&core, "frlg.plan", json!({"request": wrong})),
        "INVALID_REQUEST"
    );
    let mut ability = golbat.clone();
    ability["ability"] = json!(" Inner Focus ");
    request(&core, "frlg.plan", json!({"request": ability}));
    for (location, category) in [
        ("x\n$出闪录像 = 1", "Grass"),
        ("Cerulean Cave 1F", "Surfing"),
        ("Pallet Town", "Grass"),
    ] {
        let mut wild = golbat.clone();
        wild["location"] = json!(location);
        wild["category"] = json!(category);
        assert_eq!(
            error_code(&core, "frlg.plan", json!({"request": wild})),
            "INVALID_REQUEST",
            "{location} {category}"
        );
    }
}
