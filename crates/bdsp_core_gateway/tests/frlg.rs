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
