//! 火红叶绿：自动方案、2.0 工程生成与运行。
//!
//! 流程逻辑是用户安装的原版 2.0 ECS 脚本包，运行在与编辑器脚本相同的交互工具槽里，
//! 由脚本页的暂停、停止和运行态显示控制。这里只补充原版运行器的两项宿主能力：
//! `OCR(x, y, w, h, 模型)` 内建函数与可选的阶段标记监督。

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bdsp_actions::timing::frame_image;
use ecs_runtime::{AdapterError, ScriptExternal, ScriptLocation, ScriptValue, compile_bundle};
use frlg_automation::{
    package::{inspect_package, load_bundle},
    precalibration::{Context, MARKER_PREFIX as PRECALIBRATION_PREFIX, Store},
    project::{Entry, PlanSummary, RunOptions, write_project_with},
    supervisor::StageSupervisor,
};
use frlg_rng::{
    data,
    planner::{
        PlanError, PlanRequest, SUPPORTED_GAMES, search_best_plan, static_categories,
        static_targets,
    },
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use table_and_logs::{LogLevel, LogMessage};
use video_hub::FrameHub;
use vision_ops::{
    ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath},
    pixel::Rect,
};

use crate::{CoreGateway, GatewayError, decode};

/// 火红叶绿流程每次调度执行的字节码上限。2.0 脚本有大段纯计算，逐条调度会被状态发布拖慢；
/// 等待指令仍立即返回，控制消息最多延后这么多条指令。
pub(crate) const POLL_BUDGET: usize = 512;
/// 等待剩余不超过这么多毫秒时改用线程休眠。Windows 的通道和条件变量等待按系统计时器粒度
/// （默认约 15.6 ms）唤醒，标准库的线程休眠使用高精度计时器。
pub(crate) const PRECISE_WAIT_MS: u32 = 16;
/// 保留最近几次生成的运行工程，便于对照日志排查。
const KEPT_RUNS: usize = 3;
/// 设置文件大小上限。
const MAX_SETTINGS_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct FrlgState {
    plan_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

/// 运行火红叶绿工程时的附加能力。
pub(crate) struct FrlgRunHooks {
    supervision: bool,
    /// 开启“命中后更新预校准”时的记录文件与本次上下文。
    precalibration: Option<(Store, Context)>,
}

impl FrlgRunHooks {
    pub(crate) fn session(&self) -> FrlgSession {
        FrlgSession {
            supervisor: StageSupervisor::new(self.supervision),
            precalibration: self.precalibration.clone(),
            marker: None,
        }
    }
}

/// 一次运行中观察到的脚本输出：阶段监督与预校准命中标记。
pub(crate) struct FrlgSession {
    supervisor: StageSupervisor,
    precalibration: Option<(Store, Context)>,
    marker: Option<String>,
}

impl FrlgSession {
    pub(crate) fn observe(&mut self, message: &str, now_ms: u64) {
        self.supervisor.observe(message, now_ms);
        if self.precalibration.is_some()
            && self.marker.is_none()
            && message.contains(PRECALIBRATION_PREFIX)
        {
            self.marker = Some(message.to_owned());
        }
    }

    pub(crate) fn check(&mut self, now_ms: u64) -> Option<String> {
        self.supervisor.check(now_ms)
    }

    /// 运行结束后的收尾。与原版一样，只有脚本正常跑完才保存预校准。
    pub(crate) fn finish(self, gateway: &CoreGateway, completed: bool) {
        let Some((store, context)) = self.precalibration else {
            return;
        };
        if !completed {
            return;
        }
        let (level, text) = match self.marker {
            None => (
                LogLevel::Info,
                "没有完整命中记录，预校准未更新。".to_owned(),
            ),
            Some(marker) => match store.update_from_output(&context, &marker) {
                Ok(Some(_)) => (LogLevel::Info, "预校准已更新。".to_owned()),
                Ok(None) => (
                    LogLevel::Info,
                    "没有完整命中记录，预校准未更新。".to_owned(),
                ),
                Err(reason) => (
                    LogLevel::Warn,
                    format!("预校准更新失败，原记录保留：{reason}"),
                ),
            },
        };
        gateway
            .logs
            .publish(LogMessage::new(crate::wall_ms(), level, "frlg", text));
        gateway.sync_logs();
    }
}

/// 原版伊机控 1.6.4a 的 `OCR` 内建函数：按源画面坐标裁剪最新帧并识别文字。
/// 原版用 Tesseract 读取 `frlg_battle`、`FRLG_EN_ALL` 两套英文模型，这里统一用应用的 OCR 引擎，
/// 与归档版做法相同；脚本的候选纠错和标签兜底保持不变。
pub(crate) struct FrlgBuiltins<'a> {
    hub: &'a dyn FrameHub,
    video_generation: u64,
    ocr: Option<&'a dyn OcrEngine>,
}

impl<'a> FrlgBuiltins<'a> {
    pub(crate) fn new(
        hub: &'a dyn FrameHub,
        video_generation: u64,
        ocr: Option<&'a dyn OcrEngine>,
    ) -> Self {
        Self {
            hub,
            video_generation,
            ocr,
        }
    }

    fn ocr_text(&self, args: &[ScriptValue]) -> Result<String, AdapterError> {
        // 与伊机控相同：参数无效时返回固定文字，由脚本自己处理。
        const ARGS_ERROR: &str = "OCR ARGS ERR!";
        const UNSUPPORTED: &str = "OCR NOT SUPPORT";
        let int = |value: &ScriptValue| match value {
            ScriptValue::Int(n) => u32::try_from(*n).ok(),
            _ => None,
        };
        let [x, y, w, h, ScriptValue::Text(_)] = args else {
            return Ok(ARGS_ERROR.into());
        };
        let (Some(x), Some(y), Some(width), Some(height)) = (int(x), int(y), int(w), int(h)) else {
            return Ok(ARGS_ERROR.into());
        };
        if width == 0 || height == 0 {
            return Ok(ARGS_ERROR.into());
        }
        let Some(ocr) = self.ocr else {
            return Ok(UNSUPPORTED.into());
        };
        let frame = self
            .hub
            .latest(self.video_generation)
            .map_err(|error| AdapterError {
                code: "OCR_VIDEO".into(),
                message: error.to_string(),
            })?;
        let rect = Rect {
            x,
            y,
            width,
            height,
        };
        if !rect.fits(frame.width, frame.height) {
            return Ok(ARGS_ERROR.into());
        }
        let image = frame_image(&frame)
            .map_err(|error| AdapterError {
                code: "INVALID_FRAME".into(),
                message: error.to_string(),
            })?
            .crop_rgba(rect)
            .map_err(|_| AdapterError {
                code: "INVALID_FRAME".into(),
                message: "OCR 区域超出画面".into(),
            })?;
        // OCR 线程忙时短暂重试；脚本本身也在等待画面，不会因此错过时机。
        for _ in 0..40 {
            match ocr.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0) {
                Ok(reading) => return Ok(reading.text),
                Err(OcrError::Unreadable) => return Ok(String::new()),
                Err(OcrError::Busy) => std::thread::sleep(Duration::from_millis(25)),
                Err(error) => {
                    return Err(AdapterError {
                        code: "OCR_FAILED".into(),
                        message: error.to_string(),
                    });
                }
            }
        }
        Err(AdapterError {
            code: "OCR_BUSY".into(),
            message: "OCR 引擎持续繁忙".into(),
        })
    }
}

impl ScriptExternal for FrlgBuiltins<'_> {
    fn call(
        &mut self,
        module: &str,
        function: &str,
        args: &[ScriptValue],
        _location: &ScriptLocation,
    ) -> Result<ScriptValue, AdapterError> {
        if module == "@builtin" && function == "OCR" {
            return self.ocr_text(args).map(ScriptValue::Text);
        }
        Err(AdapterError {
            code: "EXTERN_UNBOUND".into(),
            message: format!("没有绑定外部函数 {module}.{function}"),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanCommand {
    request: PlanRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PackageCommand {
    package_dir: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunCommand {
    package_dir: String,
    #[serde(default)]
    entry: Entry,
    request: PlanRequest,
    #[serde(default)]
    options: RunOptions,
    /// 原版“标签故障保护”，默认关闭。
    #[serde(default)]
    supervision: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsCommand {
    settings: Value,
}

fn plan_error(error: PlanError) -> GatewayError {
    let code = match error {
        PlanError::Cancelled => "CANCELLED",
        PlanError::WorkLimit => "WORK_LIMIT",
        PlanError::NoMatchingTarget(_) => "NO_MATCHING_TARGET",
        PlanError::NoReachablePlan(_) => "NO_REACHABLE_PLAN",
        PlanError::Value(_) => "INVALID_REQUEST",
    };
    GatewayError::coded(code, error.to_string())
}

impl CoreGateway {
    fn frlg_dir(&self) -> PathBuf {
        self.config_dir.join("frlg")
    }

    pub(crate) fn request_frlg(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "frlg.options" => Ok(frlg_options()),
            "frlg.settings" => self.frlg_settings(),
            "frlg.saveSettings" => {
                let request: SettingsCommand = decode(payload)?;
                self.save_frlg_settings(request.settings)?;
                Ok(Value::Null)
            }
            "frlg.package" => {
                let request: PackageCommand = decode(payload)?;
                serde_json::to_value(inspect_package(Path::new(&request.package_dir)))
                    .map_err(GatewayError::from_error)
            }
            "frlg.plan" => {
                let request: PlanCommand = decode(payload)?;
                self.frlg_plan(&request.request)
            }
            "frlg.cancelPlan" => {
                if let Some(flag) = self.frlg.plan_cancel.lock().unwrap().as_ref() {
                    flag.store(true, Ordering::Release);
                }
                Ok(Value::Null)
            }
            "frlg.run" => self.frlg_run(decode(payload)?),
            _ => Err(Self::unknown(command)),
        }
    }

    fn frlg_settings(&self) -> Result<Value, GatewayError> {
        match fs::read(self.frlg_dir().join("settings.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                GatewayError::coded("CONFIG_INVALID", format!("火红叶绿设置无法读取：{error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
            Err(error) => Err(GatewayError::from_error(error)),
        }
    }

    fn save_frlg_settings(&self, settings: Value) -> Result<(), GatewayError> {
        if !settings.is_object() {
            return Err(GatewayError::coded("INVALID_PAYLOAD", "设置必须是对象。"));
        }
        let text = serde_json::to_string_pretty(&settings).map_err(GatewayError::from_error)?;
        if text.len() > MAX_SETTINGS_BYTES {
            return Err(GatewayError::coded("INVALID_PAYLOAD", "设置内容过大。"));
        }
        let dir = self.frlg_dir();
        fs::create_dir_all(&dir).map_err(GatewayError::from_error)?;
        // 先写临时文件再替换，避免中途失败留下半个文件。
        let temp = dir.join("settings.json.tmp");
        fs::write(&temp, text).map_err(GatewayError::from_error)?;
        fs::rename(&temp, dir.join("settings.json")).map_err(GatewayError::from_error)
    }

    fn frlg_plan(&self, request: &PlanRequest) -> Result<Value, GatewayError> {
        let flag = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self.frlg.plan_cancel.lock().unwrap();
            if let Some(previous) = slot.replace(flag.clone()) {
                // 同时只保留一次搜索：新的搜索开始时取消旧的。
                previous.store(true, Ordering::Release);
            }
        }
        let result = search_best_plan(request, &|| flag.load(Ordering::Acquire));
        let mut slot = self.frlg.plan_cancel.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &flag))
        {
            *slot = None;
        }
        drop(slot);
        let plan = result.map_err(plan_error)?;
        let mut value = plan.to_json().map_err(plan_error)?;
        value["seedMode"] = json!(plan.seed_mode());
        Ok(value)
    }

    fn frlg_run(&self, command: RunCommand) -> Result<Value, GatewayError> {
        let package = PathBuf::from(&command.package_dir);
        let info = inspect_package(&package);
        if let Some(problem) = info.problem {
            return Err(GatewayError::coded("PACKAGE_INVALID", problem));
        }
        let plan = search_best_plan(&command.request, &|| false).map_err(plan_error)?;
        let summary = PlanSummary::from_plan(&plan)
            .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
        if !summary.can_start {
            return Err(GatewayError::coded(
                "ROUTE_UNSUPPORTED",
                summary.route_summary.clone(),
            ));
        }
        let plan_json = plan.to_json().map_err(plan_error)?;
        let precalibration = if command.options.update_precalibration {
            let context = Context::for_run(&summary, &command.options, command.entry)
                .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
            let store = Store::new(self.frlg_dir().join("precalibration.json"));
            let loaded = store
                .read(&context)
                .map_err(|reason| GatewayError::coded("PRECALIBRATION_INVALID", reason))?;
            Some((store, context, loaded))
        } else {
            None
        };
        let runs = self.frlg_dir().join("runs");
        let out = runs.join(crate::wall_ms().to_string());
        let project = write_project_with(
            &package,
            &out,
            command.entry,
            &summary,
            &command.options,
            plan_json.clone(),
            precalibration
                .as_ref()
                .map(|(_, context, loaded)| (context, loaded.as_ref())),
        )
        .map_err(|reason| GatewayError::coded("PROJECT_FAILED", reason))?;
        prune_runs(&runs, KEPT_RUNS);
        let bundle = load_bundle(&project.dir, "main.ecs").map_err(GatewayError::from_error)?;
        let program = compile_bundle(&bundle).map_err(GatewayError::from_error)?;
        if let Some(missing) = program
            .label_references()
            .iter()
            .find(|label| !bundle.labels.contains_key(label.as_str()))
        {
            return Err(GatewayError::coded(
                "PACKAGE_INVALID",
                format!("脚本包缺少标签 {missing}"),
            ));
        }
        let mut entry = LogMessage::new(
            crate::wall_ms(),
            LogLevel::Info,
            "frlg",
            format!(
                "火红叶绿工程已生成：Seed {} 帧数 {} 模式 {}",
                summary.seed, summary.advances, summary.seed_mode
            ),
        );
        entry
            .context
            .insert("project".into(), json!(project.dir.display().to_string()));
        self.logs.publish(entry);
        self.sync_logs();
        self.start_script_bundle(
            bundle,
            program,
            Some(FrlgRunHooks {
                supervision: command.supervision,
                precalibration: precalibration.map(|(store, context, _)| (store, context)),
            }),
        )?;
        Ok(json!({
            "project": project.dir.display().to_string(),
            "plan": plan_json,
            "seedMode": summary.seed_mode,
        }))
    }

    pub(crate) fn publish_frlg_fault(&self, reason: &str) {
        let entry = LogMessage::new(
            crate::wall_ms(),
            LogLevel::Warn,
            "frlg",
            format!("标签故障保护已停止运行：{reason}"),
        );
        self.logs.publish(entry);
        self.sync_logs();
    }
}

/// 删除较早的运行工程，只保留最近 `keep` 个。名称为生成时的毫秒时间戳。
fn prune_runs(runs: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    let mut dirs: Vec<(u64, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let stamp = e.file_name().to_str()?.parse().ok()?;
            e.file_type().ok()?.is_dir().then(|| (stamp, e.path()))
        })
        .collect();
    dirs.sort_unstable();
    let excess = dirs.len().saturating_sub(keep);
    for (_, dir) in dirs.into_iter().take(excess) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// 界面需要的固定选项：版本、性格、定点目标、野生地点与中文名称。
fn frlg_options() -> Value {
    let text = data::game_text();
    let mut wild = Map::new();
    for game in ["fr", "lg"] {
        let rows: Vec<Value> = data::encounter_keys(game)
            .into_iter()
            .map(|(location, category)| {
                let species = data::encounter_species(&location, &category, game);
                json!({"location": location, "category": category, "species": species})
            })
            .collect();
        wild.insert(game.into(), Value::Array(rows));
    }
    let mut statics = Map::new();
    for game in ["fr", "lg"] {
        let categories: Map<String, Value> = static_categories()
            .iter()
            .map(|category| {
                (
                    (*category).to_owned(),
                    json!(static_targets(game, category)),
                )
            })
            .collect();
        statics.insert(game.into(), Value::Object(categories));
    }
    let species: Vec<&str> = data::species_names().to_vec();
    json!({
        "games": SUPPORTED_GAMES,
        "methods": ["Static 1", "All Wild Methods", "Wild 1", "Wild 2", "Wild 4"],
        "natures": data::NATURES,
        "shininess": data::SHININESS,
        "genders": data::GENDERS,
        "hiddenTypes": data::TYPES,
        "statics": statics,
        "wild": wild,
        "species": species,
        "speciesZh": text["species_en_to_zh"],
        "locationZh": text["location_en_to_zh"],
        "entries": [
            {"id": "formal", "file": Entry::Formal.file_name()},
            {"id": "timeline", "file": Entry::Timeline.file_name()},
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GatewayOptions;
    use frlg_automation::{precalibration::Kind, project::Entry};

    #[test]
    fn completed_run_saves_the_hit_marker_into_the_precalibration_store() {
        let dir = std::env::temp_dir().join(format!("frlg-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scripts")).unwrap();
        let gateway = CoreGateway::new(GatewayOptions::new(&dir, dir.join("scripts"))).unwrap();
        let context = Context {
            game: "fr",
            nx_model: 1,
            seed_mode: 0,
            entry: Entry::Formal,
            kind: Kind::Wild,
            seed_startup_scheme: 0,
        };
        let store = Store::new(dir.join("precalibration.json"));
        let hooks = FrlgRunHooks {
            supervision: false,
            precalibration: Some((store.clone(), context.clone())),
        };
        let marker = "PRECALIBRATION_UPDATE|V=1|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";

        // 中途停止的运行不保存，即使已经输出过标记。
        let mut stopped = hooks.session();
        stopped.observe(marker, 0);
        stopped.finish(&gateway, false);
        assert_eq!(store.read(&context).unwrap(), None);

        let mut session = hooks.session();
        session.observe("已命中目标，脚本停止", 0);
        session.observe(marker, 1);
        session.finish(&gateway, true);
        let saved = store.read(&context).unwrap().unwrap();
        assert_eq!((saved.seed_ns1, saved.frame_ns1), (Some(-3), Some(12)));
        gateway.shutdown_drain().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ocr_builtin_answers_like_easycon_when_it_cannot_read() {
        let hub = video_hub::LatestFrameHub::new(std::num::NonZeroUsize::new(1).unwrap());
        let mut builtins = FrlgBuiltins::new(&hub, 0, None);
        let at = ScriptLocation {
            file: "main.ecs".into(),
            line: 1,
        };
        let call = |builtins: &mut FrlgBuiltins, args: Vec<ScriptValue>| {
            builtins.call("@builtin", "OCR", &args, &at).unwrap()
        };
        let text = |s: &str| ScriptValue::Text(s.into());
        let model = text("FRLG_EN_ALL");
        // 没有 OCR 引擎时与伊机控相同，脚本据此回退到标签识别。
        assert_eq!(
            call(
                &mut builtins,
                vec![
                    ScriptValue::Int(272),
                    ScriptValue::Int(783),
                    ScriptValue::Int(274),
                    ScriptValue::Int(96),
                    model.clone()
                ]
            ),
            text("OCR NOT SUPPORT")
        );
        assert_eq!(
            call(
                &mut builtins,
                vec![
                    ScriptValue::Int(-1),
                    ScriptValue::Int(0),
                    ScriptValue::Int(1),
                    ScriptValue::Int(1),
                    model.clone()
                ]
            ),
            text("OCR ARGS ERR!")
        );
        assert_eq!(
            call(
                &mut builtins,
                vec![
                    ScriptValue::Int(0),
                    ScriptValue::Int(0),
                    ScriptValue::Int(0),
                    ScriptValue::Int(1),
                    model
                ]
            ),
            text("OCR ARGS ERR!")
        );
        assert!(builtins.call("python", "frlg_x", &[], &at).is_err());
    }
}
