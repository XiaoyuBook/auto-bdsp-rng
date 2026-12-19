//! 野生／定点可抓捕闪光策略与目标出闪预校准的按键级回放（FR-14、FR-19、FR-20、FR-26）。
//!
//! 用本应用生成的工程（17、18、20 号库为补丁后的真实文件），在通用脚本运行时上执行真实的
//! `甜甜香气`、`扔球抓捕` 与能力页出闪分支，按标签名给出可控分数，断言最终按键序列与返回值。
//! 同一输入在脚本包原样的库上也跑一遍，留下 0.0.3 原有问题的反例。
//! 需要用户安装的 2.0 脚本包，设置 `FRLG_SCRIPT_PACKAGE` 指向包内 `files` 目录才执行。

use std::{
    fs,
    path::{Path, PathBuf},
};

use ecs_runtime::{
    AdapterError, GamepadSink, LabelEvaluator, ScriptExternal, ScriptInput, ScriptLocation,
    ScriptOutput, ScriptProgress, ScriptRuntime, ScriptValue, VirtualClock, compile_bundle,
};
use frlg_automation::{
    precalibration::{Context, FrameScope, Store},
    project::{Entry, PlanSummary, RunOptions, write_project, write_project_with},
};
use frlg_rng::planner::{PlanRequest, search_best_plan};
use serde_json::json;

fn package() -> Option<PathBuf> {
    std::env::var_os("FRLG_SCRIPT_PACKAGE").map(PathBuf::from)
}

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let path = std::env::temp_dir().join(format!(
            "frlg-shiny-{tag}-{:016X}",
            u64::from_ne_bytes(bytes)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_tree(from: &Path, to: &Path) {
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

fn golbat_plan() -> PlanSummary {
    let request = PlanRequest {
        game: "fr_nx".into(),
        sid: 38448,
        method: "All Wild Methods".into(),
        category: "Grass".into(),
        location: "Cerulean Cave 1F".into(),
        pokemon: "Golbat".into(),
        min_advances: 3000,
        direct_mode: true,
        direct_seed: Some("7422".into()),
        direct_advances: Some(25296),
        ..PlanRequest::default()
    };
    PlanSummary::from_plan(&search_best_plan(&request, &|| false).unwrap()).unwrap()
}

/// 生成的工程（`patched` 为真）或脚本包原样的库，入口换成 `driver`。
fn project(package: &Path, patched: bool, driver: &str) -> Temp {
    let dir = Temp::new(if patched { "patched" } else { "package" });
    if patched {
        write_project(
            package,
            &dir.0,
            Entry::Formal,
            &golbat_plan(),
            &RunOptions::default(),
            json!({}),
        )
        .unwrap();
    } else {
        copy_tree(&package.join("lib"), &dir.0.join("lib"));
        copy_tree(&package.join("ImgLabel"), &dir.0.join("ImgLabel"));
    }
    fs::write(dir.0.join("main.ecs"), driver).unwrap();
    dir
}

struct Pad(Vec<String>);
impl GamepadSink for Pad {
    fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError> {
        if let ScriptInput::Button { key, pressed: true } = input {
            self.0.push(key.clone());
        }
        Ok(())
    }
    fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
        Ok(())
    }
}

struct Out(Vec<String>);
impl ScriptOutput for Out {
    fn print(&mut self, message: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
        self.0.push(message.to_owned());
        Ok(())
    }
    fn alert(&mut self, _: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
        Ok(())
    }
}

/// 按标签名给分；`state` 让一个标签只在指定时机命中。
struct Labels<F: FnMut(&str) -> i32>(F);
impl<F: FnMut(&str) -> i32> LabelEvaluator for Labels<F> {
    fn evaluate(&mut self, label: &str, _: &ScriptLocation) -> Result<i32, AdapterError> {
        Ok((self.0)(label.trim_end_matches(".IL")))
    }
}

/// `OCR` 内建函数固定读出 `name`。
struct Ocr(&'static str);
impl ScriptExternal for Ocr {
    fn call(
        &mut self,
        module: &str,
        function: &str,
        _: &[ScriptValue],
        _: &ScriptLocation,
    ) -> Result<ScriptValue, AdapterError> {
        assert_eq!((module, function), ("@builtin", "OCR"));
        Ok(ScriptValue::Text(self.0.into()))
    }
}

struct Replay {
    keys: Vec<String>,
    out: Vec<String>,
}

impl Replay {
    fn result(&self) -> String {
        self.out
            .iter()
            .find_map(|line| line.strip_prefix("RESULT|"))
            .unwrap_or_else(|| panic!("没有结果行：{:?}", self.out))
            .to_owned()
    }
    fn pressed(&self, key: &str) -> bool {
        self.keys.iter().any(|k| k == key)
    }
    /// 「尝试抓捕」之后、抓获后连按 B 之前的按键，即实际投球时的选球序列。
    fn throw_keys(&self) -> Vec<&str> {
        let throw = self
            .keys
            .windows(6)
            .position(|w| w == ["RIGHT", "UP", "A", "RIGHT", "RIGHT", "DOWN"])
            .or_else(|| {
                self.keys
                    .windows(5)
                    .position(|w| w == ["RIGHT", "UP", "A", "RIGHT", "RIGHT"])
            });
        match throw {
            Some(at) => self.keys[at + 5..]
                .iter()
                .map(String::as_str)
                .take_while(|key| *key != "B")
                .collect(),
            None => Vec::new(),
        }
    }
}

fn replay(dir: &Path, labels: impl FnMut(&str) -> i32, ocr: &'static str) -> Replay {
    let bundle = frlg_automation::package::load_bundle(dir, "main.ecs").unwrap();
    let program = compile_bundle(&bundle).unwrap();
    let mut labels = Labels(labels);
    let mut ocr = Ocr(ocr);
    let (mut pad, mut out, clock) = (Pad(Vec::new()), Out(Vec::new()), VirtualClock::default());
    let mut runtime = ScriptRuntime::new("shiny", program, clock.clone(), &mut pad, &mut labels)
        .with_output(&mut out)
        .with_external(&mut ocr);
    for _ in 0..100_000 {
        match runtime.poll(10_000).unwrap() {
            ScriptProgress::Waiting(ms) => {
                clock.advance(u64::from(ms));
            }
            ScriptProgress::Finished => break,
            _ => {}
        }
    }
    drop(runtime);
    Replay {
        keys: pad.0,
        out: out.0,
    }
}

/// 仅「时差检测」判闪：精灵图普通 68、闪光 0；等待就绪时先命中时差检测，再命中抓捕就绪，投球即抓获。
fn timing_only() -> impl FnMut(&str) -> i32 {
    let mut timing = false;
    move |label| match label {
        "时差检测" if !timing => {
            timing = true;
            100
        }
        "抓捕就绪" if timing => 100,
        "我方HP" | "抓获成功" => 100,
        "042_大嘴蝠" => 68,
        _ => 0,
    }
}

/// 精灵图判闪：普通 68、闪光 100，不出现时差检测；抓捕就绪即投球，投球即抓获。
fn sprite_shiny() -> impl FnMut(&str) -> i32 {
    |label| match label {
        "抓捕就绪" | "我方HP" | "抓获成功" => 100,
        "042_大嘴蝠" => 68,
        "042_大嘴蝠_闪" => 100,
        _ => 0,
    }
}

/// 直接调用 18 号库 `扔球抓捕`：遭遇大嘴蝠（42），初次精灵图判定为 0。
fn capture_driver(target: u16, stop: u8, record: u8, keep: u8) -> String {
    format!(
        "$p = 设置普通闪光策略({target}, {stop}, {record}, 1000)\n$q = 麻痹点到为止配置(0, 0)\n$r = 扔球抓捕(42, {keep}, 0)\n$e = 读取最近出闪检测结果()\nPRINT \"RESULT|\" & $r & \"|\" & $e\n"
    )
}

/// FR-14：时差判闪与精灵图判闪共用停机、录像与选球判断。
#[test]
fn timing_shiny_uses_the_same_stop_video_and_ball_policy() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过闪光策略回放");
        return;
    };
    // 反例（0.0.3 原样）：目标百变怪、遇大嘴蝠、开非目标停机与录像，时差判闪后不录像，继续投球并抓获。
    let original = replay(
        &project(&package, false, &capture_driver(132, 1, 1, 1)).0,
        timing_only(),
        "",
    );
    assert_eq!(original.result(), "1|1");
    assert!(!original.pressed("CAPTURE"));
    // 反例：目标就是大嘴蝠，先 DOWN 选抓捕球又 UP 回到大师球。
    let original = replay(
        &project(&package, false, &capture_driver(42, 1, 1, 1)).0,
        timing_only(),
        "",
    );
    assert_eq!(original.throw_keys(), ["DOWN", "UP", "A", "A"]);
    assert!(original.out.iter().any(|l| l == "移动到大师球"));

    // 修复后，与归档版相同：
    // 非目标、开停机：录像后返回 −1，不再投球。
    let fixed = replay(
        &project(&package, true, &capture_driver(132, 1, 1, 1)).0,
        timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "-1|1");
    assert!(fixed.pressed("CAPTURE"));
    assert!(fixed.throw_keys().is_empty() && !fixed.pressed("A"));
    // 目标闪光、继续抓捕：只按 DOWN 选抓捕球，不回到大师球。
    let fixed = replay(
        &project(&package, true, &capture_driver(42, 1, 1, 1)).0,
        timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "1|1");
    assert_eq!(fixed.throw_keys(), ["DOWN", "A", "A"]);
    assert!(fixed.pressed("CAPTURE"));
    // 目标闪光、不继续抓捕：录像后停机保留闪光个体。
    let fixed = replay(
        &project(&package, true, &capture_driver(42, 1, 1, 0)).0,
        timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "-1|1");
    assert!(!fixed.pressed("A"));
    // 非目标、关停机、关录像、关继续抓捕：当作校准用个体继续抓，用大师球位，不录像。
    let fixed = replay(
        &project(&package, true, &capture_driver(132, 0, 0, 0)).0,
        timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "1|1");
    assert_eq!(fixed.throw_keys(), ["A", "A"]);
    assert!(!fixed.pressed("CAPTURE"));
}

fn mewtwo_plan() -> PlanSummary {
    let request = PlanRequest {
        game: "fr_nx".into(),
        sid: 38448,
        method: "Static 1".into(),
        category: "Legend".into(),
        pokemon: "Mewtwo".into(),
        min_advances: 3000,
        direct_mode: true,
        direct_seed: Some("7422".into()),
        direct_advances: Some(25296),
        ..PlanRequest::default()
    };
    PlanSummary::from_plan(&search_best_plan(&request, &|| false).unwrap()).unwrap()
}

/// 定点超梦（150）的工程：`patched` 为真时由本应用生成，否则是脚本包原样的库。
fn static_project(package: &Path, patched: bool, driver: &str) -> Temp {
    let dir = Temp::new(if patched { "static" } else { "static-package" });
    if patched {
        let project = write_project(
            package,
            &dir.0,
            Entry::Formal,
            &mewtwo_plan(),
            &RunOptions {
                record_shiny_video: true,
                ..RunOptions::default()
            },
            json!({}),
        )
        .unwrap();
        let policy = &project.manifest["runtime_overrides"]["non_target_shiny"];
        assert_eq!(policy["routes"], "static_capture");
        assert!(policy["files"]["lib/17_获取_野生目标.ecs"].is_null());
    } else {
        copy_tree(&package.join("lib"), &dir.0.join("lib"));
        copy_tree(&package.join("ImgLabel"), &dir.0.join("ImgLabel"));
    }
    fs::write(dir.0.join("main.ecs"), driver).unwrap();
    dir
}

/// 仅「时差检测」判闪的超梦：精灵图普通 68、闪光 0。
fn mewtwo_timing_only() -> impl FnMut(&str) -> i32 {
    let mut timing = false;
    move |label| match label {
        "时差检测" if !timing => {
            timing = true;
            100
        }
        "抓捕就绪" if timing => 100,
        "我方HP" | "抓获成功" => 100,
        "150_超梦" => 68,
        _ => 0,
    }
}

/// FR-26：定点可抓捕目标（超梦）开启录像与「出闪后继续抓捕」，精灵图漏判、只有时差检测命中时，
/// 补丁后录像并只按 DOWN 选抓捕球；0.0.3 原样不录像且 DOWN 后立刻 UP 回到大师球。
#[test]
fn static_capture_target_timing_shiny_records_and_keeps_the_capture_ball() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过定点闪光策略回放");
        return;
    };
    let driver = |keep: u8| {
        format!(
            "$p = 设置普通闪光策略(150, 1, 1, 1000)\n$q = 麻痹点到为止配置(0, 0)\n$r = 扔球抓捕(150, {keep}, 0)\n$e = 读取最近出闪检测结果()\nPRINT \"RESULT|\" & $r & \"|\" & $e\n"
        )
    };
    let original = replay(
        &static_project(&package, false, &driver(1)).0,
        mewtwo_timing_only(),
        "",
    );
    assert_eq!(original.result(), "1|1");
    assert_eq!(original.throw_keys(), ["DOWN", "UP", "A", "A"]);
    assert!(!original.pressed("CAPTURE"));

    let fixed = replay(
        &static_project(&package, true, &driver(1)).0,
        mewtwo_timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "1|1");
    assert_eq!(fixed.throw_keys(), ["DOWN", "A", "A"]);
    assert!(fixed.pressed("CAPTURE"));
    // 不继续抓捕：录像后返回 −1 停机，保留闪光个体。
    let fixed = replay(
        &static_project(&package, true, &driver(0)).0,
        mewtwo_timing_only(),
        "",
    );
    assert_eq!(fixed.result(), "-1|1");
    assert!(fixed.pressed("CAPTURE") && !fixed.pressed("A"));
}

/// 17 号库 `甜甜香气` 的真实遭遇流程：OCR 读出名称，精灵图判闪后按两个开关决定是否抓捕。
fn sweet_scent_driver(target: u16, stop: u8, keep: u8) -> String {
    format!(
        "$p = 设置普通闪光策略({target}, {stop}, 0, 1000)\n$q = 麻痹点到为止配置(0, 0)\n$t = 甜甜香气(1000, {target}, 60, 1, {keep})\n$r = 甜甜香气(1000, {target}, 60, 1, {keep})\n$d = 读取获取结果图鉴编号()\n$e = 读取最近出闪检测结果()\nPRINT \"RESULT|\" & $r & \"|\" & $d & \"|\" & $e\n"
    )
}

/// FR-19：关闭「非目标闪光时停止」后，非目标闪光在 17 号库、抓捕与能力页都继续。
#[test]
fn non_target_shiny_continues_through_encounter_capture_and_summary() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过闪光策略回放");
        return;
    };
    // 反例（0.0.3 原样）：目标百变怪、遇闪光大嘴蝠，关停机、关继续抓捕，17 号库直接返回 −1。
    let original = replay(
        &project(&package, false, &sweet_scent_driver(132, 0, 0)).0,
        sprite_shiny(),
        "GOLBAT",
    );
    assert_eq!(original.result(), "-1|42|1");
    // 修复后：关停机即继续抓捕，抓获返回 1，用大师球位。
    let fixed = replay(
        &project(&package, true, &sweet_scent_driver(132, 0, 0)).0,
        sprite_shiny(),
        "GOLBAT",
    );
    assert_eq!(fixed.result(), "1|42|1");
    assert_eq!(fixed.throw_keys(), ["A", "A"]);
    // 开停机：返回 −1，不进入抓捕。
    let fixed = replay(
        &project(&package, true, &sweet_scent_driver(132, 1, 0)).0,
        sprite_shiny(),
        "GOLBAT",
    );
    assert_eq!(fixed.result(), "-1|42|1");
    assert!(fixed.throw_keys().is_empty());
    // 目标闪光、关继续抓捕：仍停机保留。
    let fixed = replay(
        &project(&package, true, &sweet_scent_driver(42, 0, 0)).0,
        sprite_shiny(),
        "GOLBAT",
    );
    assert_eq!(fixed.result(), "-1|42|1");

    // 能力页：取生成入口里真实的出闪分支与 `处理能力页出闪`，按遭遇类型、物种命中与开关回放。
    let dir = Temp::new("summary");
    let main = write_project(
        &package,
        &dir.0,
        Entry::Formal,
        &golbat_plan(),
        &RunOptions::default(),
        json!({}),
    )
    .unwrap()
    .main;
    let main = fs::read_to_string(main).unwrap();
    let branch = summary_branch(&main);
    let action = function(&main, "FUNC 处理能力页出闪");
    let summary = |hit: u8, stop: u8| {
        let driver = format!(
            "$道具乱数模式 = 0\n$识图阈值 = 60\n$遭遇类型 = 2\n$本轮物种命中 = {hit}\n$非目标闪光停止 = {stop}\n$目标全国图鉴编号 = 42\n$p = 设置普通闪光策略(132, {stop}, 1, 1000)\n$r = 能力页()\n$e = 读取最近出闪检测结果()\nPRINT \"RESULT|\" & $r & \"|\" & $e\nFUNC 能力页(): INT\n{branch}    RETURN 1\nENDFUNC\n{action}"
        );
        let dir = project(&package, true, &driver);
        replay(&dir.0, |label| if label == "出闪" { 100 } else { 0 }, "")
    };
    // 非目标、关停机：记录并继续反查校准（返回 1），录像一次。
    let page = summary(0, 0);
    assert_eq!(page.result(), "1|1");
    assert!(
        page.out
            .iter()
            .any(|l| l == "非目标闪光能力页，按配置继续反查校准")
    );
    // 非目标、开停机：停止（返回 0）。
    assert_eq!(summary(0, 1).result(), "0|1");
    // 目标：停止。
    assert_eq!(summary(1, 0).result(), "0|1");
}

/// 入口中普通能力页的出闪分支（第一处），保留原缩进。
fn summary_branch(main: &str) -> String {
    let start = main
        .find("    IF $道具乱数模式 == 0 and @出闪 >= $识图阈值\n")
        .unwrap();
    let end = start + main[start..].find("\n    ENDIF\n").unwrap() + "\n    ENDIF\n".len();
    main[start..end].to_owned()
}

fn function(main: &str, signature: &str) -> String {
    let start = main.find(&format!("\n{signature}")).unwrap() + 1;
    let end = start + main[start..].find("\nENDFUNC").unwrap() + "\nENDFUNC\n".len();
    main[start..end].to_owned()
}

/// FR-20：确认配置目标出闪后提前结束，也保存本轮实际使用的修正；其余情况不写。
#[test]
fn target_shiny_stop_saves_the_round_precalibration() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过目标出闪预校准回放");
        return;
    };
    let mut plan = golbat_plan();
    plan.species_id = 132;
    let options = RunOptions {
        update_precalibration: true,
        ..RunOptions::default()
    };
    let context = Context::for_run(&plan, &options, Entry::Formal).unwrap();
    let scope = FrameScope::for_run(&options).unwrap();
    let dir = Temp::new("precal");
    let generated = write_project_with(
        &package,
        &dir.0.join("project"),
        Entry::Formal,
        &plan,
        &options,
        json!({}),
        Some((&context, &scope, None)),
    )
    .unwrap();
    assert_eq!(
        generated.manifest["precalibration"]["target_shiny_success"],
        json!({"enabled": true, "species_id": 132})
    );
    let main = fs::read_to_string(&generated.main).unwrap();
    // 战斗判闪停止处（`本轮流程结果 == -1`）与能力页出闪处各调用一次。
    assert!(main.contains("        IF $本轮流程结果 == -1\n            $预校准目标出闪写回结果 = 记录目标出闪预校准(0)\n"));
    let record = function(&main, "FUNC 记录目标出闪预校准");
    let action = function(&main, "FUNC 处理能力页出闪");
    assert!(action.contains("    $预校准目标出闪写回结果 = 记录目标出闪预校准(1)\nENDFUNC"));

    // 以本轮实际使用的修正（Seed −3、帧 +12）回放。
    let run = |round: i64, item: u8, observed: u16, stage: u8, hit: u8| {
        let evidence = if stage == 0 {
            format!("$x = 记录最近出闪检测({observed})\n$r = 记录目标出闪预校准(0)\n")
        } else {
            format!("$目标全国图鉴编号 = {observed}\nCALL 处理能力页出闪\n$r = 0\n")
        };
        let driver = format!(
            "$更新预校准 = 1\n$道具乱数模式 = {item}\n$循环计数 = {round}\n$Seed累计修正索引 = -3\n$消耗帧实际执行修正量 = 12\n$本轮物种命中 = {hit}\n$目标全国图鉴编号 = 132\n$p = 设置普通闪光策略(132, 1, 0, 1000)\n{evidence}PRINT \"RESULT|\" & $r\n{record}{action}"
        );
        let dir = project(&package, true, &driver);
        replay(&dir.0, |_| 0, "")
            .out
            .into_iter()
            .find(|line| line.starts_with("PRECALIBRATION_UPDATE"))
    };
    let store = Store::new(dir.0.join("store.json"));
    for stage in [0, 1] {
        let marker = run(1, 0, 132, stage, 1).expect("目标出闪应输出证据");
        assert!(marker.contains(&format!(
            "|EVIDENCE=TARGET_SHINY|GAME=FR|NX=1|MODE={}|",
            context.seed_mode
        )));
        assert!(marker.ends_with(&format!(
            "|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1|TARGET_DEX=132|ROUND=1|SHINY_STAGE={stage}|SHINY_END=1"
        )));
        // 未冻结目标（开关关闭时生成的工程）或目标不同：拒绝，原件不变。
        assert!(
            store
                .update_from_output(&context, &scope, None, &marker)
                .is_err()
        );
        assert!(
            store
                .update_from_output(&context, &scope, Some(42), &marker)
                .is_err()
        );
        assert!(!dir.0.join("store.json").exists());
        let saved = store
            .update_from_output(&context, &scope, Some(132), &marker)
            .unwrap()
            .unwrap();
        assert_eq!((saved.seed_ns1, saved.frame_ns1), (Some(-3), Some(12)));
        fs::remove_file(dir.0.join("store.json")).unwrap();
    }
    // 非目标、道具模式、第 0 轮、能力页物种未命中：都不输出证据。
    assert_eq!(run(1, 0, 42, 0, 1), None);
    assert_eq!(run(1, 0, 42, 1, 1), None);
    assert_eq!(run(1, 1, 132, 0, 1), None);
    assert_eq!(run(0, 0, 132, 0, 1), None);
    assert_eq!(run(1, 0, 132, 1, 0), None);

    // 道具乱数模式或孵蛋时不注入。
    let item = RunOptions {
        item_rng_mode: true,
        party_empty_slots: 2,
        ..options.clone()
    };
    let item_context = Context::for_run(&plan, &item, Entry::Formal).unwrap();
    let generated = write_project_with(
        &package,
        &dir.0.join("item"),
        Entry::Formal,
        &plan,
        &item,
        json!({}),
        Some((&item_context, &scope, None)),
    )
    .unwrap();
    assert_eq!(
        generated.manifest["precalibration"]["target_shiny_success"]["enabled"],
        false
    );
    assert!(
        !fs::read_to_string(&generated.main)
            .unwrap()
            .contains("记录目标出闪预校准")
    );
}

/// FR-39：目标出闪证据在时间轴入口与定点路线也成立：完整工程能编译；定点能力页的
/// `$本轮物种命中` 来自入口的全局初值 1，只有野生识别同步会改成 0；回放得到的证据能按定点上下文保存。
#[test]
fn target_shiny_evidence_compiles_and_saves_for_timeline_and_static_routes() {
    let Some(package) = package() else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过时间轴与定点的目标出闪预校准");
        return;
    };
    let options = RunOptions {
        update_precalibration: true,
        ..RunOptions::default()
    };
    let scope = FrameScope::for_run(&options).unwrap();
    for (entry, plan) in [
        (Entry::Timeline, golbat_plan()),
        (Entry::Formal, mewtwo_plan()),
        (Entry::Timeline, mewtwo_plan()),
    ] {
        let species = plan.species_id;
        let context = Context::for_run(&plan, &options, entry).unwrap();
        let dir = Temp::new("precal-routes");
        let generated = write_project_with(
            &package,
            &dir.0.join("project"),
            entry,
            &plan,
            &options,
            json!({}),
            Some((&context, &scope, None)),
        )
        .unwrap();
        assert_eq!(
            generated.manifest["precalibration"]["target_shiny_success"],
            json!({"enabled": true, "species_id": species}),
            "{entry:?} {species}"
        );
        // 补丁后的完整工程能编译。
        let bundle = frlg_automation::package::load_bundle(&generated.dir, "main.ecs").unwrap();
        compile_bundle(&bundle).unwrap_or_else(|e| panic!("{entry:?} {species}: {e}"));
        let main = fs::read_to_string(&generated.main).unwrap();
        assert!(
            main.contains("\n$本轮物种命中 = 1\n"),
            "{entry:?} 缺少全局初值"
        );
        let sync = function(&main, "FUNC 同步野生目标识别结果");
        assert_eq!(
            main.matches("$本轮物种命中 = 0").count(),
            sync.matches("$本轮物种命中 = 0").count(),
            "{entry:?}：只有野生识别同步会清除命中"
        );
        let record = function(&main, "FUNC 记录目标出闪预校准");
        let action = function(&main, "FUNC 处理能力页出闪");
        let store = Store::new(dir.0.join("store.json"));
        for stage in [0u8, 1] {
            let evidence = if stage == 0 {
                format!("$x = 记录最近出闪检测({species})\n$r = 记录目标出闪预校准(0)\n")
            } else {
                format!("$目标全国图鉴编号 = {species}\nCALL 处理能力页出闪\n$r = 0\n")
            };
            let driver = format!(
                "$更新预校准 = 1\n$道具乱数模式 = 0\n$循环计数 = 2\n$Seed累计修正索引 = 4\n$消耗帧实际执行修正量 = -6\n$本轮物种命中 = 1\n$目标全国图鉴编号 = {species}\n$p = 设置普通闪光策略({species}, 1, 0, 1000)\n{evidence}PRINT \"RESULT|\" & $r\n{record}{action}"
            );
            let project = if plan.is_wild() {
                project(&package, true, &driver)
            } else {
                static_project(&package, true, &driver)
            };
            let marker = replay(&project.0, |_| 0, "")
                .out
                .into_iter()
                .find(|line| line.starts_with("PRECALIBRATION_UPDATE"))
                .unwrap_or_else(|| panic!("{entry:?} {species} {stage}：应输出证据"));
            assert!(
                marker.ends_with(&format!(
                    "|TARGET_DEX={species}|ROUND=2|SHINY_STAGE={stage}|SHINY_END=1"
                )),
                "{marker}"
            );
            let saved = store
                .update_from_output(&context, &scope, Some(species), &marker)
                .unwrap()
                .unwrap();
            assert_eq!(saved.seed_ns1, Some(4), "{entry:?} {species} {stage}");
            fs::remove_file(dir.0.join("store.json")).unwrap();
        }
    }
}
