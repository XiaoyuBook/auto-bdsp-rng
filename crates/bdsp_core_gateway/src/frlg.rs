//! 火红叶绿：自动方案、2.0 工程生成与运行。
//!
//! 流程逻辑是用户安装的原版 2.0 ECS 脚本包，运行在与编辑器脚本相同的交互工具槽里，
//! 由脚本页的停止和运行态显示控制（按毫秒定 Seed，不能暂停）。这里只补充原版运行器的两项宿主能力：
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

use arbiter::CancelToken;
use bdsp_actions::timing::frame_image;
use ecs_runtime::{
    AdapterError, LabelEvaluator, ScriptExternal, ScriptLocation, ScriptValue, compile_bundle,
};
use frlg_automation::{
    package::{
        EXPECTED_SCRIPT_FILE_COUNT, PackageInfo, ScriptCorpus, inspect_package, load_bundle,
        script_corpus,
    },
    precalibration::{Context, FrameScope, MARKER_PREFIX as PRECALIBRATION_PREFIX, Store},
    project::{
        Entry, PlanSummary, ProjectTexts, RunOptions, configure_template, project_texts,
        run_support, write_project_with,
    },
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

/// 保留最近几次搜索出的方案，供运行按编号取用。
const KEPT_PLANS: usize = 16;

#[derive(Default)]
pub(crate) struct FrlgState {
    plan_cancel: Mutex<Option<Arc<AtomicBool>>>,
    plans: Mutex<PlanStore>,
    /// 串行化设置文件的读改写。
    settings: Mutex<()>,
    /// 测试用：工程写好、交接之前调用一次，模拟准备期间的停止与换源。
    #[cfg(test)]
    pub(crate) prepared_hook: Mutex<Option<PreparedHook>>,
}

#[cfg(test)]
pub(crate) type PreparedHook = Box<dyn FnOnce(&CoreGateway) + Send>;

/// 搜索结果按编号保存，内容不再改变。运行时按编号取出并核对请求，避免把自动结果改写成
/// 手工指定后重新规划而丢失目标个体（FR-09）。
#[derive(Default)]
struct PlanStore {
    next: u64,
    kept: std::collections::VecDeque<(u64, PlanRequest, frlg_rng::planner::PlanResult)>,
}

impl PlanStore {
    fn insert(&mut self, request: PlanRequest, plan: frlg_rng::planner::PlanResult) -> u64 {
        self.next += 1;
        self.kept.push_back((self.next, request, plan));
        while self.kept.len() > KEPT_PLANS {
            self.kept.pop_front();
        }
        self.next
    }

    fn get(
        &self,
        id: u64,
        request: &PlanRequest,
    ) -> Result<frlg_rng::planner::PlanResult, GatewayError> {
        let (_, stored, plan) = self
            .kept
            .iter()
            .find(|(kept, _, _)| *kept == id)
            .ok_or_else(|| GatewayError::coded("PLAN_EXPIRED", "方案已过期，请重新搜索。"))?;
        if stored != request {
            return Err(GatewayError::coded(
                "PLAN_STALE",
                "搜索条件已改变，与所选方案不一致，请重新搜索。",
            ));
        }
        Ok(plan.clone())
    }
}

/// 运行火红叶绿工程时的附加能力。
pub(crate) struct FrlgRunHooks {
    supervision: bool,
    /// 开启“命中后更新预校准”时的记录文件与本次上下文。
    precalibration: Option<Precalibration>,
}

/// 一次运行冻结的预校准保存条件：记录文件、上下文、帧作用域，以及目标出闪也保存时的配置目标（FR-20）。
#[derive(Clone)]
pub(crate) struct Precalibration {
    pub(crate) store: Store,
    pub(crate) context: Context,
    pub(crate) scope: FrameScope,
    pub(crate) target_shiny: Option<u16>,
}

impl FrlgRunHooks {
    pub(crate) fn session(&self) -> FrlgSession {
        FrlgSession {
            supervisor: StageSupervisor::new(self.supervision),
            precalibration: self.precalibration.clone(),
            marker: None,
            marker_conflict: false,
            first: None,
        }
    }
}

/// 一次运行中观察到的脚本输出：阶段监督与预校准命中标记。
pub(crate) struct FrlgSession {
    supervisor: StageSupervisor,
    precalibration: Option<Precalibration>,
    marker: Option<String>,
    /// 运行中出现过与首条不同的完整命中标记。
    marker_conflict: bool,
    /// 首个登记的停止原因（阶段故障或视频问题），之后不再改变。
    first: Option<FrlgEnd>,
}

/// 一次运行的唯一结束原因。只有 `Completed` 会保存预校准命中。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FrlgEnd {
    /// 脚本自然结束，未取消、未出错、无故障。
    Completed,
    /// 阶段监督登记的故障（脚本 FAIL 或阶段超时）。
    Fault(String),
    /// 视频失效或不再是 1920×1080。
    Video(String),
    /// 玩家停止、控制器断开或脚本报错。
    Stopped,
}

impl FrlgSession {
    /// 处理一条脚本输出。返回 `false` 表示已登记故障（脚本 FAIL，或输出时刻当前阶段已超出预算），
    /// 调用方应在这条输出处中断本批指令（FR-17）。故障之后的输出不再记作命中标记。
    pub(crate) fn observe(&mut self, message: &str, now_ms: u64) -> bool {
        self.supervisor.observe(message, now_ms);
        if self.supervisor.faulted() {
            self.fault(now_ms);
            return false;
        }
        // FR-39：只采纳完整的命中标记；前面的调试或截断行不能占位。多条完整标记不一致时不保存。
        if self.precalibration.is_some()
            && message.contains(PRECALIBRATION_PREFIX)
            && frlg_automation::precalibration::parse_marker(message).is_some()
        {
            match &self.marker {
                None => self.marker = Some(message.to_owned()),
                Some(first) if first != message => self.marker_conflict = true,
                Some(_) => {}
            }
        }
        true
    }

    /// 已登记的阶段故障；阶段超时在此登记。
    pub(crate) fn fault(&mut self, now_ms: u64) -> Option<String> {
        let reason = self.supervisor.fault(now_ms)?.to_owned();
        self.first.get_or_insert(FrlgEnd::Fault(reason.clone()));
        Some(reason)
    }

    /// 记录视频问题。只有先于阶段故障发生时才成为结束原因。
    pub(crate) fn video_lost(&mut self, reason: String) {
        self.first.get_or_insert(FrlgEnd::Video(reason));
    }

    /// 唯一结束原因：先登记的阶段故障或视频问题；都没有时看脚本是否正常跑完。
    /// 有故障时即使脚本随后自然结束也不算完成，避免保存失败尝试的命中。
    /// `cancelled`：玩家停止或控制器断开。此时只沿用已登记的故障，不再按收尾时刻补判超时，
    /// 否则停止后的归中耗时会把手动停止误报为阶段超时（FR-40）。
    pub(crate) fn end(&mut self, finished_cleanly: bool, cancelled: bool, now_ms: u64) -> FrlgEnd {
        if !cancelled {
            self.fault(now_ms);
        }
        match &self.first {
            Some(end) => end.clone(),
            None if finished_cleanly => FrlgEnd::Completed,
            None => FrlgEnd::Stopped,
        }
    }

    /// 运行结束后的收尾：故障只在这里报告一次；与原版一样只有正常跑完才保存预校准。
    pub(crate) fn finish(self, gateway: &CoreGateway, end: &FrlgEnd) {
        match end {
            FrlgEnd::Fault(reason) => {
                gateway.publish_frlg_warning(format!("标签故障保护已停止运行：{reason}"))
            }
            FrlgEnd::Video(reason) => {
                gateway.publish_frlg_warning(format!("视频不可用，已停止运行：{reason}"))
            }
            FrlgEnd::Completed | FrlgEnd::Stopped => {}
        }
        let Some(precalibration) = self.precalibration else {
            return;
        };
        if *end != FrlgEnd::Completed {
            return;
        }
        let (level, text) = match self.marker {
            Some(_) if self.marker_conflict => (
                LogLevel::Warn,
                "预校准更新失败，原记录保留：本次运行输出了多条不一致的命中标记".to_owned(),
            ),
            None => (
                LogLevel::Info,
                "没有完整命中记录，预校准未更新。".to_owned(),
            ),
            Some(marker) => match precalibration.store.update_from_output(
                &precalibration.context,
                &precalibration.scope,
                precalibration.target_shiny,
                &marker,
            ) {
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

/// 火红叶绿脚本包的识图和 OCR 坐标都按 1920×1080 画面编写（原版匹配器把 16:9 输入缩放到这个尺寸）。
pub(crate) const FRAME_WIDTH: u32 = 1920;
pub(crate) const FRAME_HEIGHT: u32 = 1080;

/// 检查视频的当前代仍有 1920×1080 的帧。运行前准入与运行中每次发键前都用它。
pub(crate) fn check_video(hub: &dyn FrameHub, generation: u64) -> Result<(), String> {
    if let Some(error) = hub.hard_fault(generation) {
        return Err(format!("视频故障：{error}"));
    }
    match hub.latest_meta(generation) {
        Ok(meta) if (meta.width, meta.height) == (FRAME_WIDTH, FRAME_HEIGHT) => Ok(()),
        Ok(meta) => Err(format!(
            "画面为 {}×{}，火红叶绿脚本只支持 {FRAME_WIDTH}×{FRAME_HEIGHT} 采集",
            meta.width, meta.height
        )),
        Err(video_hub::VideoError::NoFrames) => Err("视频还没有画面".into()),
        Err(video_hub::VideoError::FrameExpired | video_hub::VideoError::SourceLost) => {
            Err("视频已断开或换源".into())
        }
        Err(error) => Err(format!("视频不可用：{error}")),
    }
}

/// 火红叶绿运行在每次识图与 OCR 前后的关卡（FR-30）：已停止时立即以错误中断当前这批指令，
/// 否则复核阶段故障与视频（当前代、仍是 1920×1080，失败时登记视频问题）。
pub(crate) struct RunGate<'a> {
    cancel: &'a CancelToken,
    guard: &'a dyn Fn() -> Result<(), AdapterError>,
    interrupted: std::cell::Cell<bool>,
}

impl<'a> RunGate<'a> {
    pub(crate) fn new(
        cancel: &'a CancelToken,
        guard: &'a dyn Fn() -> Result<(), AdapterError>,
    ) -> Self {
        Self {
            cancel,
            guard,
            interrupted: std::cell::Cell::new(false),
        }
    }

    pub(crate) fn pass(&self) -> Result<(), AdapterError> {
        if self.cancel.is_cancelled() {
            self.interrupted.set(true);
            return Err(AdapterError {
                code: "SCRIPT_STOPPED".into(),
                message: "已停止".into(),
            });
        }
        (self.guard)()
    }

    /// 是否因停止而中断过脚本。中断产生的运行错误在收尾时按停止处理。
    pub(crate) fn interrupted(&self) -> bool {
        self.interrupted.get()
    }
}

/// 识图标签求值前后都过 [`RunGate`]：读帧失败时也先复核视频，换源或分辨率改变会被登记。
pub(crate) struct GatedLabels<'a, E> {
    pub(crate) inner: E,
    pub(crate) gate: &'a RunGate<'a>,
}

impl<E: LabelEvaluator> LabelEvaluator for GatedLabels<'_, E> {
    fn evaluate(&mut self, label: &str, location: &ScriptLocation) -> Result<i32, AdapterError> {
        self.gate.pass()?;
        let score = self.inner.evaluate(label, location);
        self.gate.pass()?;
        score
    }
}

/// 原版伊机控 1.6.4a 的 `OCR` 内建函数：按源画面坐标裁剪最新帧并识别文字。
/// 原版用 Tesseract 读取 `frlg_battle`、`FRLG_EN_ALL` 两套英文模型，这里统一用应用的 OCR 引擎，
/// 与归档版做法相同；脚本的候选纠错和标签兜底保持不变。
pub(crate) struct FrlgBuiltins<'a> {
    hub: &'a dyn FrameHub,
    video_generation: u64,
    ocr: Option<&'a dyn OcrEngine>,
    gate: &'a RunGate<'a>,
}

impl<'a> FrlgBuiltins<'a> {
    pub(crate) fn new(
        hub: &'a dyn FrameHub,
        video_generation: u64,
        ocr: Option<&'a dyn OcrEngine>,
        gate: &'a RunGate<'a>,
    ) -> Self {
        Self {
            hub,
            video_generation,
            ocr,
            gate,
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
        // FR-30：取帧前后都复核停止与视频；读帧失败多半是视频断开，先让关卡登记原因。
        self.gate.pass()?;
        let frame = match self.hub.latest(self.video_generation) {
            Ok(frame) => frame,
            Err(error) => {
                self.gate.pass()?;
                return Err(AdapterError {
                    code: "OCR_VIDEO".into(),
                    message: error.to_string(),
                });
            }
        };
        // 同一视频代内也可能改成别的分辨率，坐标按 1920×1080 写死，不能在错位的像素上识别。
        if (frame.width, frame.height) != (FRAME_WIDTH, FRAME_HEIGHT) {
            self.gate.pass()?;
            return Err(AdapterError {
                code: "VIDEO_UNAVAILABLE".into(),
                message: format!(
                    "画面为 {}×{}，火红叶绿脚本只支持 {FRAME_WIDTH}×{FRAME_HEIGHT} 采集",
                    frame.width, frame.height
                ),
            });
        }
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
            let result = ocr.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0);
            // 识别期间可能已停止或断开视频：结果不再交给脚本。
            self.gate.pass()?;
            match result {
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

/// 脚本包兼容性检查，`frlg.package` 与 `frlg.run` 共用同一判定（R.3）。
pub(crate) struct PackageReport {
    info: PackageInfo,
    corpus: Option<ScriptCorpus>,
    warnings: Vec<String>,
}

impl PackageReport {
    fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(&self.info).expect("检查结果可序列化");
        value["fingerprint"] = json!(self.corpus.as_ref().map(|c| c.sha256.clone()));
        value["version"] = json!(self.corpus.as_ref().and_then(|c| c.version));
        value["warnings"] = json!(self.warnings);
        value
    }
}

/// 检查入口引用的一个标签能否在 1920×1080 画面上按伊机控 1.6.4a 规则匹配：
/// 方法已知、范围在画面内、模板可解码且不大于范围、方法 14 的模板带透明通道。
fn check_label(name: &str, label: &ecs_assets::ImageLabel) -> Result<(), String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let known = u16::try_from(label.search_method)
        .ok()
        .and_then(|method| vision_ops::image_label::SearchMethod::try_from(method).ok());
    if known.is_none() {
        return Err(format!("标签 {name} 使用未知方法 {}", label.search_method));
    }
    // 与运行时同一判定（FR-23）：按伊机控 1.6.4a 编号、运行时的兼容模式和 1920×1080 画面，
    // 方法须有算子，实际读取的区域（图像方法为搜索范围，方法 107 为目标矩形）须在画面内。
    bdsp_actions::script_bridge::check_label_executable(
        label,
        vision_ops::image_label::LabelDialect::EasyCon164a,
        vision_ops::image_label::ExtendedMode::Compatible,
        FRAME_WIDTH,
        FRAME_HEIGHT,
    )
    .map_err(|reason| format!("标签 {name} 的{reason}"))?;
    if label.search_method == 107 {
        // OCR 标签的模板字段保存的是待匹配原文。
        return Ok(());
    }
    let range = label.range_rect();
    let encoded: String = label
        .image_base64
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| format!("标签 {name} 的模板不是有效的 Base64"))?;
    // 解码一次，同时得到是否带透明通道（FR-43）。
    let (template, alpha) = vision_ops::pixel::decode_image_with_alpha(&bytes)
        .map_err(|error| format!("标签 {name} 的模板无法读取：{error}"))?;
    if label.search_method == 14 && !alpha {
        return Err(format!("标签 {name} 使用方法 14，但模板缺少透明通道"));
    }
    if i64::from(template.width()) > i64::from(range.width)
        || i64::from(template.height()) > i64::from(range.height)
    {
        return Err(format!("标签 {name} 的模板大于搜索范围"));
    }
    Ok(())
}

/// 生成前确认入口里的用户参数与进阶参数都只出现一次（用一份示例方案试写，不落盘）。
fn sample_summary() -> PlanSummary {
    PlanSummary {
        game: "fr_nx".into(),
        method: "All Wild Methods".into(),
        category: "Grass".into(),
        location: "Cerulean Cave 1F".into(),
        species_id: 42,
        seed: "7422".into(),
        advances: 25296,
        seed_mode: 0,
        can_start: true,
        route_summary: String::new(),
    }
}

/// 包检用的定点可抓捕方案（超梦），覆盖定点路线的抓捕补丁。
fn sample_static_capture() -> PlanSummary {
    PlanSummary {
        method: "Static 1".into(),
        category: "Legend".into(),
        location: String::new(),
        species_id: 150,
        ..sample_summary()
    }
}

fn check_package_deeply(dir: &Path, info: &PackageInfo) -> Result<ScriptCorpus, String> {
    let corpus = script_corpus(dir).map_err(|error| format!("无法读取脚本包：{error}"))?;
    if corpus.count != EXPECTED_SCRIPT_FILE_COUNT {
        return Err(format!(
            "主脚本与 lib 共有 {} 个文件，2.0 脚本包应为 {EXPECTED_SCRIPT_FILE_COUNT} 个",
            corpus.count
        ));
    }
    let mut checked = std::collections::BTreeSet::new();
    for (entry, present) in [
        (Entry::Formal, info.formal),
        (Entry::Timeline, info.timeline),
    ] {
        if !present {
            continue;
        }
        let file = entry.file_name();
        let template = fs::read_to_string(dir.join(file))
            .map_err(|error| format!("无法读取入口 {file}：{error}"))?;
        configure_template(
            template.trim_start_matches('\u{feff}'),
            &sample_summary(),
            &RunOptions::default(),
        )
        .map_err(|reason| format!("入口 {file} 与生成器不匹配：{reason}"))?;
        // FR-37：野生与定点可抓捕两类方案、开启预校准时的全部补丁锚点都要在，补丁后还能编译。
        // 定点可抓捕改写的 18、20 号库与野生相同，只需核对锚点；编译与标签检查用野生工程。
        let mut compiled = None;
        for summary in [sample_summary(), sample_static_capture()] {
            let options = RunOptions {
                update_precalibration: true,
                ..RunOptions::default()
            };
            let context = Context::for_run(&summary, &options, entry)
                .map_err(|reason| format!("入口 {file} 无法生成预校准上下文：{reason}"))?;
            let scope = FrameScope::for_run(&options)
                .map_err(|reason| format!("入口 {file} 无法生成预校准作用域：{reason}"))?;
            let texts = project_texts(
                dir,
                entry,
                &summary,
                &options,
                Some((&context, &scope, None)),
            )
            .map_err(|reason| format!("入口 {file} 与本应用的补丁不匹配：{reason}"))?;
            if compiled.is_none() {
                compiled = Some(
                    compile_project(dir, entry, &texts)
                        .map_err(|reason| format!("入口 {file}：{reason}"))?,
                );
            }
        }
        let (bundle, program) = compiled.expect("野生样例已编译");
        for name in program.label_references() {
            if !checked.insert(name.clone()) {
                continue;
            }
            let label = bundle
                .labels
                .get(name.as_str())
                .ok_or_else(|| format!("脚本包缺少标签 {name}"))?;
            check_label(name, label)?;
        }
    }
    Ok(corpus)
}

/// 检查脚本包：文件齐全、文件数、入口参数、引用标签的方法与坐标，并给出指纹。
pub(crate) fn check_package(dir: &Path) -> PackageReport {
    let mut info = inspect_package(dir);
    let mut corpus = None;
    let mut warnings = Vec::new();
    if info.problem.is_none() {
        match check_package_deeply(dir, &info) {
            Ok(found) => {
                if found.version.is_none() {
                    warnings.push(format!(
                        "脚本指纹未登记（{}），与已核对的 0.0.3 不同，仍可运行",
                        &found.sha256[..12]
                    ));
                }
                corpus = Some(found);
            }
            Err(problem) => info.problem = Some(problem),
        }
    }
    PackageReport {
        info,
        corpus,
        warnings,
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

/// 通过首键前检查的一次请求。
struct Admission {
    plan: frlg_rng::planner::PlanResult,
    package: PathBuf,
    report: PackageReport,
    summary: PlanSummary,
    options: RunOptions,
    /// 开启“命中后更新预校准”时的记录文件、上下文、作用域与已存记录。
    precalibration: Option<LoadedPrecalibration>,
}

type LoadedPrecalibration = (
    Store,
    Context,
    FrameScope,
    Option<frlg_automation::precalibration::Record>,
);

/// 在内存里组装生成后的工程（入口与改写过的库，库与标签取自脚本包）并编译（FR-37）。
fn compile_project(
    package: &Path,
    entry: Entry,
    texts: &ProjectTexts,
) -> Result<(ecs_runtime::ScriptBundle, ecs_runtime::ScriptProgram), String> {
    let mut bundle = load_bundle(package, entry.file_name())
        .map_err(|error| format!("无法读取脚本包：{error}"))?;
    bundle.main = ecs_assets::TextDocument::new(texts.main.clone());
    for (name, text) in &texts.overrides {
        let library = bundle
            .libraries
            .iter_mut()
            .find(|(path, _)| path == name)
            .ok_or_else(|| format!("脚本包缺少 {name}"))?;
        library.1 = ecs_assets::TextDocument::new(text.clone());
    }
    let program =
        compile_bundle(&bundle).map_err(|error| format!("补丁后的工程无法编译：{error}"))?;
    Ok((bundle, program))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunCommand {
    package_dir: String,
    #[serde(default)]
    entry: Entry,
    request: PlanRequest,
    /// `frlg.plan` 返回的方案编号。缺省时按请求重新规划（仅用于玩家明确选择的指定模式与测试）。
    #[serde(default)]
    plan_id: Option<u64>,
    #[serde(default)]
    options: RunOptions,
    /// 原版“标签故障保护”，默认关闭。
    #[serde(default)]
    supervision: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsCommand {
    settings: Map<String, Value>,
}

/// 设置文件中由本应用解释的字段。其他字段原样保留（CFG.4）。
const SETTINGS_FIELDS: [&str; 5] = ["packageDir", "request", "options", "entry", "supervision"];

/// 界面的最小帧数缺省值（原版 GUI/CLI 显式使用的 3000，见 FR-04）。设置里还没有搜索条件时，
/// 局部保存以它为底，而不是 API 缺省的 0。
const GUI_MIN_ADVANCES: i64 = 3000;

/// 设置值的来源：界面提交的补丁必须完全符合当前契约；磁盘原件可能由更新的版本写入，
/// 其中本版不认识的嵌套字段原样保留、不参与校验（CFG.4）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Client,
    Disk,
}

/// `request` / `options` 的字段模板：顶层与嵌套对象的已知键。
fn template(name: &str) -> Value {
    match name {
        "request" => serde_json::to_value(PlanRequest::default()).expect("可序列化"),
        _ => serde_json::to_value(RunOptions {
            reverse_expansion: Some(frlg_automation::project::ReverseExpansion {
                layers: 0,
                seed_tolerances: [0; 3],
                frame_half_widths: [0; 3],
            }),
            ..RunOptions::default()
        })
        .expect("可序列化"),
    }
}

/// 模板没有的一个键：顶层键、嵌套键（顶层时为 `None`）与原值。
type Unknown = (String, Option<String>, Value);

/// 拆出模板没有的键（含嵌套对象里的），返回去掉它们后的对象与被拆出的部分。
fn split_unknown(
    fields: &Map<String, Value>,
    template: &Value,
) -> (Map<String, Value>, Vec<Unknown>) {
    let mut known = Map::new();
    let mut unknown = Vec::new();
    for (key, value) in fields {
        let Some(slot) = template.get(key) else {
            unknown.push((key.clone(), None, value.clone()));
            continue;
        };
        if let (Some(object), Some(_)) = (value.as_object(), slot.as_object()) {
            let mut inner = Map::new();
            for (k, v) in object {
                if slot.get(k).is_some() {
                    inner.insert(k.clone(), v.clone());
                } else {
                    unknown.push((key.clone(), Some(k.clone()), v.clone()));
                }
            }
            known.insert(key.clone(), Value::Object(inner));
        } else {
            known.insert(key.clone(), value.clone());
        }
    }
    (known, unknown)
}

/// 按字段名解析一项设置；类型不符、为 `null` 或超出范围时返回原因（CFG.3）。返回规范化后的值。
///
/// `request`、`options` 是对象：先把请求里出现的字段并入 `base`（已保存的同名对象），
/// 再整体校验合并结果，未提交的字段保持原值（FR-21）。校验与规划、生成共用
/// （`PlanRequest::validate_basic`、`RunOptions::validate`）；嵌套对象只按字段名读取，枚举只收文字。
/// 界面提交的未知字段（含嵌套）一律拒绝；原件里本版不认识的字段保留（FR-38、CFG.4）。
fn settings_field(
    name: &str,
    value: &Value,
    base: Option<&Value>,
    origin: Origin,
) -> Result<Value, String> {
    fn merged(value: &Value, base: Option<&Value>) -> Result<Map<String, Value>, String> {
        let Some(patch) = value.as_object() else {
            return Err("应为对象".into());
        };
        let mut merged = base.and_then(Value::as_object).cloned().unwrap_or_default();
        merged.extend(patch.clone());
        Ok(merged)
    }
    fn strict<T: serde::de::DeserializeOwned + serde::Serialize>(
        name: &str,
        value: &Value,
        fields: &Map<String, Value>,
        origin: Origin,
    ) -> Result<(T, Value), String> {
        let template = template(name);
        // serde 允许按位置用数组表示结构体，这里要求嵌套结构按字段名写。
        for (key, slot) in template.as_object().expect("模板是对象") {
            if slot.is_object()
                && let Some(nested) = fields.get(key)
                && !(nested.is_null() || nested.is_object())
            {
                return Err(format!("{key} 应为对象或 null"));
            }
        }
        if origin == Origin::Client
            && let Some(patch) = value.as_object()
            && let Some((key, nested, _)) = split_unknown(patch, &template).1.first()
        {
            // 未知字段说明前后端契约不一致，拒绝而不是静默丢弃。
            return Err(match nested {
                Some(nested) => format!("未知字段 {key}.{nested}"),
                None => format!("未知字段 {key}"),
            });
        }
        let (known, unknown) = split_unknown(fields, &template);
        let parsed: T = serde_json::from_value(Value::Object(known)).map_err(|e| e.to_string())?;
        let mut normalized = serde_json::to_value(&parsed).expect("可序列化");
        for (key, nested, value) in unknown {
            match nested {
                None => {
                    normalized[key.as_str()] = value;
                }
                Some(nested) if normalized[key.as_str()].is_object() => {
                    normalized[key.as_str()][nested.as_str()] = value;
                }
                Some(_) => {}
            }
        }
        Ok((parsed, normalized))
    }
    let result = match name {
        "packageDir" => value
            .as_str()
            .map(|_| value.clone())
            .ok_or_else(|| "应为文字".to_owned()),
        "supervision" => value
            .as_bool()
            .map(|_| value.clone())
            .ok_or_else(|| "应为开关".to_owned()),
        // serde 也接受 `{"timeline": null}` 这类外部标记写法，这里只收文字。
        "entry" => match value.as_str() {
            Some("formal" | "timeline") => Ok(value.clone()),
            _ => Err("应为 formal 或 timeline".to_owned()),
        },
        "request" => {
            let gui = json!({"minAdvances": GUI_MIN_ADVANCES});
            merged(value, base.or(Some(&gui))).and_then(|fields| {
                let (request, normalized) = strict::<PlanRequest>(name, value, &fields, origin)?;
                request
                    .validate_basic()
                    .map_err(|error| error.to_string())?;
                Ok(normalized)
            })
        }
        "options" => merged(value, base).and_then(|fields| {
            let (options, normalized) = strict::<RunOptions>(name, value, &fields, origin)?;
            options.validate()?;
            // 日版御三家模式 10 尚未接入：保存后也无法运行，界面提交时不接受开启。
            if origin == Origin::Client && options.japanese_starter {
                return Err("日版御三家临时模式 10 尚未接入，不能开启".into());
            }
            Ok(normalized)
        }),
        _ => unreachable!("只解析已知字段"),
    };
    result.map_err(|reason| format!("{name}：{reason}"))
}

/// `frlg.plan` / `frlg.eligibility` / `frlg.run` 的请求形状（FR-38）：serde 会接受按位置写的结构体
/// 和 `{"timeline": null}` 式的枚举，这里先要求具名对象与纯文字枚举；未知键由结构体自身拒绝。
fn check_command_shape(payload: &Value) -> Result<(), GatewayError> {
    let invalid = |reason: &str| GatewayError::coded("INVALID_PAYLOAD", reason.to_owned());
    if let Some(entry) = payload.get("entry")
        && !matches!(entry.as_str(), Some("formal" | "timeline"))
    {
        return Err(invalid("entry 应为 formal 或 timeline"));
    }
    if payload.get("request").is_some_and(|v| !v.is_object()) {
        return Err(invalid("request 应为对象"));
    }
    if let Some(options) = payload.get("options") {
        if !options.is_object() {
            return Err(invalid("options 应为对象"));
        }
        if options
            .get("reverseExpansion")
            .is_some_and(|v| !(v.is_null() || v.is_object()))
        {
            return Err(invalid("options.reverseExpansion 应为对象或 null"));
        }
    }
    Ok(())
}

/// 自动搜索按启动等待最短选路线，之后才要求它能对应 2.0 的 Seed 模式 0–9（原版共有的行为，
/// 例如叶绿英文版的 stereo / R=A / 无附加键没有对应模式）。保持原版排序，给出准确原因和改法（FR-10）。
fn check_seed_mode(plan: &frlg_rng::planner::PlanResult) -> Result<(), GatewayError> {
    if plan.seed_mode().is_some() {
        return Ok(());
    }
    let settings = &plan.initial_seed.settings;
    let mut message = format!(
        "自动搜索选中的启动设置（声音 {}、按键模式 {}、Seed 按键 {}、附加键 {}，Seed {} 帧数 {}）没有对应的 2.0 Seed 模式，脚本无法执行。",
        settings.sound,
        settings.button_mode,
        settings.seed_button,
        settings.extra_button,
        plan.initial_seed.seed,
        plan.initial_seed.advances
    );
    if plan.request.seed_mode.is_none() {
        message.push_str(
            "这是原版自动搜索也有的限制。请在“Seed 模式”里手动选择 0–9 中的一个模式后重新搜索。",
        );
    }
    Err(GatewayError::coded("SEED_MODE_UNSUPPORTED", message))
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
                Ok(check_package(Path::new(&request.package_dir)).to_json())
            }
            "frlg.plan" => {
                check_command_shape(&payload)?;
                let request: PlanCommand = decode(payload)?;
                self.frlg_plan(&request.request)
            }
            "frlg.cancelPlan" => {
                if let Some(flag) = self.frlg.plan_cancel.lock().unwrap().as_ref() {
                    flag.store(true, Ordering::Release);
                }
                Ok(Value::Null)
            }
            "frlg.eligibility" => {
                check_command_shape(&payload)?;
                self.frlg_eligibility(decode(payload)?)
            }
            "frlg.run" => {
                check_command_shape(&payload)?;
                self.frlg_run(decode(payload)?)
            }
            _ => Err(Self::unknown(command)),
        }
    }

    /// 读取并校验设置原件。文件不存在返回空对象；损坏、重复字段或已知字段类型不符时拒绝（CFG.1、CFG.3）。
    fn read_frlg_settings(&self) -> Result<Map<String, Value>, GatewayError> {
        let invalid = |reason: String| {
            GatewayError::coded(
                "CONFIG_INVALID",
                format!(
                    "火红叶绿设置文件无效（{reason}）。请先备份 frlg/settings.json，再删除或修复后重新保存。"
                ),
            )
        };
        let bytes = match fs::read(self.frlg_dir().join("settings.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(GatewayError::from_error(error)),
        };
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        frlg_automation::json::reject_duplicate_keys(bytes).map_err(invalid)?;
        let Value::Object(settings) =
            serde_json::from_slice(bytes).map_err(|error| invalid(error.to_string()))?
        else {
            return Err(invalid("不是对象".into()));
        };
        for name in SETTINGS_FIELDS {
            if let Some(value) = settings.get(name) {
                settings_field(name, value, None, Origin::Disk).map_err(invalid)?;
            }
        }
        Ok(settings)
    }

    fn frlg_settings(&self) -> Result<Value, GatewayError> {
        let _guard = self.frlg.settings.lock().unwrap();
        self.read_frlg_settings().map(Value::Object)
    }

    /// 合并保存：只改请求里出现的已知字段，原件中的其他字段原样保留；原件无效时拒绝且不改动。
    /// 串行执行、写独立临时文件后原子替换（CFG.1–CFG.4）。
    fn save_frlg_settings(&self, patch: Map<String, Value>) -> Result<(), GatewayError> {
        if let Some(name) = patch
            .keys()
            .find(|name| !SETTINGS_FIELDS.contains(&name.as_str()))
        {
            return Err(GatewayError::coded(
                "INVALID_PAYLOAD",
                format!("未知的设置字段 {name}，请刷新页面后重试。"),
            ));
        }
        let _guard = self.frlg.settings.lock().unwrap();
        let mut settings = self.read_frlg_settings()?;
        // 对象字段按字段合并到原值后整体校验；任一项无效则整次不写（FR-21）。
        let mut normalized = Map::new();
        for (name, value) in &patch {
            let value = settings_field(name, value, settings.get(name), Origin::Client).map_err(
                |reason| GatewayError::coded("INVALID_PAYLOAD", format!("设置无效：{reason}")),
            )?;
            normalized.insert(name.clone(), value);
        }
        settings.extend(normalized);
        let mut text = serde_json::to_string_pretty(&Value::Object(settings))
            .map_err(GatewayError::from_error)?;
        text.push('\n');
        if text.len() > MAX_SETTINGS_BYTES {
            return Err(GatewayError::coded("INVALID_PAYLOAD", "设置内容过大。"));
        }
        let dir = self.frlg_dir();
        fs::create_dir_all(&dir).map_err(GatewayError::from_error)?;
        ecs_assets::atomic_write_bytes(dir.join("settings.json"), text.as_bytes())
            .map_err(GatewayError::from_error)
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
        check_seed_mode(&plan)?;
        let mut value = plan.to_json().map_err(plan_error)?;
        value["seedMode"] = json!(plan.seed_mode());
        let summary = PlanSummary::from_plan(&plan)
            .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
        value["runSupport"] = json!(run_support(&summary));
        value["planId"] = json!(
            self.frlg
                .plans
                .lock()
                .unwrap()
                .insert(request.clone(), plan)
        );
        Ok(value)
    }

    /// 首键前的全部检查：脚本包兼容性、所选入口、方案可启动、所选脚本包能执行该方案。
    /// `frlg.eligibility` 与 `frlg.run` 共用，任一失败都不写盘、不占手柄。
    fn frlg_admission(&self, command: &RunCommand) -> Result<Admission, GatewayError> {
        let plan = match command.plan_id {
            Some(id) => self.frlg.plans.lock().unwrap().get(id, &command.request)?,
            // FR-33：没有 planId 时不能跑不可取消的完整搜索，只接受直接指定 Seed 与帧数的方案。
            None if command.request.direct_mode => {
                search_best_plan(&command.request, &|| false).map_err(plan_error)?
            }
            None => {
                return Err(GatewayError::coded(
                    "INVALID_REQUEST",
                    "缺少 planId：请先用 frlg.plan 搜索方案，或使用直接指定模式。",
                ));
            }
        };
        check_seed_mode(&plan)?;
        let package = PathBuf::from(&command.package_dir);
        let report = check_package(&package);
        if let Some(problem) = report.info.problem.clone() {
            return Err(GatewayError::coded("PACKAGE_INVALID", problem));
        }
        let present = match command.entry {
            Entry::Formal => report.info.formal,
            Entry::Timeline => report.info.timeline,
        };
        if !present {
            return Err(GatewayError::coded(
                "PACKAGE_INVALID",
                format!("脚本包缺少所选入口 {}", command.entry.file_name()),
            ));
        }
        let summary = PlanSummary::from_plan(&plan)
            .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
        let support = run_support(&summary);
        if let Some(reason) = support.reason.clone() {
            return Err(GatewayError::coded("ROUTE_UNSUPPORTED", reason));
        }
        // 界面隐藏的选项不参与生成（FR-11）。
        let options = command.options.applicable(&support);
        let precalibration = if options.update_precalibration {
            let context = Context::for_run(&summary, &options, command.entry)
                .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
            let scope = FrameScope::for_run(&options)
                .map_err(|reason| GatewayError::coded("INVALID_REQUEST", reason))?;
            let store = Store::new(self.frlg_dir().join("precalibration.json"));
            let loaded = store
                .read(&context, &scope)
                .map_err(|reason| GatewayError::coded("PRECALIBRATION_INVALID", reason))?;
            Some((store, context, scope, loaded))
        } else {
            None
        };
        // 所选脚本包对该方案的运行资格（FR-37）：按运行时完全相同的步骤在内存里生成工程
        // （参数、搜索下界、预校准与闪光策略的全部锚点），再编译补丁后的工程，不写盘。
        let texts = project_texts(
            &package,
            command.entry,
            &summary,
            &options,
            precalibration
                .as_ref()
                .map(|(_, context, scope, loaded)| (context, scope, loaded.as_ref())),
        )
        .map_err(|reason| GatewayError::coded("PROJECT_FAILED", reason))?;
        compile_project(&package, command.entry, &texts)
            .map_err(|reason| GatewayError::coded("PROJECT_FAILED", reason))?;
        Ok(Admission {
            plan,
            package,
            report,
            summary,
            options,
            precalibration,
        })
    }

    /// 方案在所选脚本包、入口和选项下能否运行。路线支持见 `frlg.plan` 的 `runSupport`。
    fn frlg_eligibility(&self, command: RunCommand) -> Result<Value, GatewayError> {
        Ok(match self.frlg_admission(&command) {
            Ok(_) => json!({"canRun": true, "reason": null}),
            Err(error) => {
                let wire = serde_json::to_value(&error).unwrap_or_default();
                json!({"canRun": false, "code": wire["code"], "reason": wire["message"]})
            }
        })
    }

    fn frlg_run(&self, command: RunCommand) -> Result<Value, GatewayError> {
        let Admission {
            plan,
            package,
            report,
            summary,
            options,
            precalibration,
        } = self.frlg_admission(&command)?;
        let plan_json = plan.to_json().map_err(plan_error)?;
        // 登记准备阶段：视频代、取消标志保留到交接，准备期间可停止（FR-16）。
        let ticket = self.begin_frlg_run()?;
        let runs = self.frlg_dir().join("runs");
        let out = create_run_dir(&runs).map_err(GatewayError::from_error)?;
        let started = (|| {
            let project = write_project_with(
                &package,
                &out,
                command.entry,
                &summary,
                &options,
                plan_json.clone(),
                precalibration
                    .as_ref()
                    .map(|(_, context, scope, loaded)| (context, scope, loaded.as_ref())),
            )
            .map_err(|reason| GatewayError::coded("PROJECT_FAILED", reason))?;
            #[cfg(test)]
            if let Some(hook) = self.frlg.prepared_hook.lock().unwrap().take() {
                hook(self);
            }
            ticket.check()?;
            let bundle = load_bundle(&project.dir, "main.ecs").map_err(GatewayError::from_error)?;
            let program = compile_bundle(&bundle).map_err(GatewayError::from_error)?;
            let hooks = FrlgRunHooks {
                supervision: command.supervision,
                precalibration: precalibration.clone().map(|(store, context, scope, _)| {
                    Precalibration {
                        store,
                        context,
                        scope,
                        // 与生成清单一致：只在工程注入了目标出闪证据时接受该证据。
                        target_shiny:
                            project.manifest["precalibration"]["target_shiny_success"]["enabled"]
                                .as_bool()
                                .unwrap_or(false)
                                .then_some(summary.species_id),
                    }
                }),
            };
            self.start_script_bundle(bundle, program, Some((hooks, ticket)))?;
            Ok(project)
        })();
        let project = match started {
            Ok(project) => project,
            Err(error) => {
                // 未能启动的尝试不留工程，也不挤掉历史运行。
                let _ = fs::remove_dir_all(&out);
                return Err(error);
            }
        };
        prune_runs(&runs, KEPT_RUNS, &out);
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
        if let Some(corpus) = &report.corpus {
            entry
                .context
                .insert("packageFingerprint".into(), json!(corpus.sha256));
        }
        self.logs.publish(entry);
        for warning in report.warnings {
            self.publish_frlg_warning(warning);
        }
        self.sync_logs();
        Ok(json!({
            "project": project.dir.display().to_string(),
            "plan": plan_json,
            "seedMode": summary.seed_mode,
        }))
    }

    pub(crate) fn publish_frlg_warning(&self, text: String) {
        let entry = LogMessage::new(crate::wall_ms(), LogLevel::Warn, "frlg", text);
        self.logs.publish(entry);
        self.sync_logs();
    }
}

/// 独占创建本次运行的工程目录，名称为毫秒时间戳，同一毫秒再追加序号。
fn create_run_dir(runs: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(runs)?;
    let stamp = crate::wall_ms();
    for attempt in 0u32.. {
        let name = if attempt == 0 {
            stamp.to_string()
        } else {
            format!("{stamp}-{attempt}")
        };
        let dir = runs.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!("序号不会耗尽")
}

/// 运行工程目录名中的时间戳与序号。不是本模块创建的目录返回 `None`，不会被清理。
fn run_dir_order(name: &str) -> Option<(u64, u32)> {
    match name.split_once('-') {
        Some((stamp, attempt)) => Some((stamp.parse().ok()?, attempt.parse().ok()?)),
        None => Some((name.parse().ok()?, 0)),
    }
}

/// 删除较早的运行工程，连同正在运行的 `current` 在内只保留 `keep` 个。只在新运行成功启动后调用。
/// 系统时间回拨时新目录的时间戳可能比旧的小，所以按名字排序之外始终保住 `current`（FR-42）。
fn prune_runs(runs: &Path, keep: usize, current: &Path) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    let mut dirs: Vec<((u64, u32), PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let order = run_dir_order(e.file_name().to_str()?)?;
            e.file_type().ok()?.is_dir().then(|| (order, e.path()))
        })
        .filter(|(_, path)| path.as_path() != current)
        .collect();
    dirs.sort_unstable();
    let excess = dirs.len().saturating_sub(keep.saturating_sub(1));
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
    // 按图鉴编号排列，与 `species` 对齐。
    let abilities: Vec<Vec<String>> = (0..species.len())
        .map(|id| data::species_abilities(id as u16))
        .collect();
    json!({
        "games": SUPPORTED_GAMES,
        "methods": ["Static 1", "All Wild Methods", "Wild 1", "Wild 2", "Wild 4"],
        "natures": data::NATURES,
        // 闪光筛选与原版界面相同：不限、星形、方形、星形或方形。个体结果的分类另见 `shininess`（FR-12）。
        "shinyFilters": ["Any", "Star", "Square", "Star/Square"],
        "shininess": data::SHININESS,
        "abilities": abilities,
        "abilityZh": data::ability_text(),
        "captureSpecies": frlg_automation::project::CAPTURE_REQUIREMENT_SPECIES,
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
    /// FR-42：系统时间回拨后新目录的时间戳更小，清理也不能删掉正在运行的工程；性质：任意已有目录与任意新目录，
    /// 清理后新目录仍在、总数不超过上限，留下的旧目录是名字最新的那几个，非本模块的目录不动。
    #[test]
    fn fr42_pruning_keeps_the_current_run_even_after_the_clock_goes_back() {
        let root = std::env::temp_dir().join(format!("frlg-prune-{}", std::process::id()));
        let mut seed = 0x2545_f491_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for trial in 0..200 {
            let runs = root.join(trial.to_string());
            fs::create_dir_all(runs.join("用户的笔记")).unwrap();
            // 最小反例（第 0 次）：已有 3 个旧目录时时间回拨，新目录名比它们都小。
            let (mut names, current): (Vec<String>, _) = if trial == 0 {
                (
                    vec!["9001".into(), "9002".into(), "9003".into()],
                    runs.join("5"),
                )
            } else {
                let old = (next() % 6) as usize;
                let names = (0..old)
                    .map(|_| format!("{}", 9_000 + next() % 100))
                    .collect();
                (names, runs.join(format!("{}-1", next() % 9_200)))
            };
            names.sort();
            names.dedup();
            for name in &names {
                fs::create_dir_all(runs.join(name)).unwrap();
            }
            fs::create_dir_all(&current).unwrap();
            prune_runs(&runs, 3, &current);
            assert!(current.is_dir(), "{trial}: 正在运行的工程被删");
            assert!(runs.join("用户的笔记").is_dir());
            let mut others: Vec<_> = names
                .iter()
                .filter(|name| runs.join(name) != current)
                .map(|name| (run_dir_order(name).unwrap(), name.clone()))
                .collect();
            others.sort();
            let kept = others.len().min(2);
            for (index, (_, name)) in others.iter().enumerate() {
                assert_eq!(
                    runs.join(name).is_dir(),
                    index >= others.len() - kept,
                    "{trial}: {name}"
                );
            }
        }
        let _ = fs::remove_dir_all(root);
    }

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
        let scope = FrameScope::for_run(&RunOptions::default()).unwrap();
        let hooks = FrlgRunHooks {
            supervision: false,
            precalibration: Some(Precalibration {
                store: store.clone(),
                context: context.clone(),
                scope,
                target_shiny: None,
            }),
        };
        let marker = "PRECALIBRATION_UPDATE|V=2|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|PARITY=1|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";

        // 中途停止的运行不保存，即使已经输出过标记。
        let mut stopped = hooks.session();
        assert!(stopped.observe(marker, 0));
        let end = stopped.end(false, true, 0);
        assert_eq!(end, FrlgEnd::Stopped);
        stopped.finish(&gateway, &end);
        assert_eq!(store.read(&context, &scope).unwrap(), None);

        let mut session = hooks.session();
        session.observe("已命中目标，脚本停止", 0);
        session.observe(marker, 1);
        let end = session.end(true, false, 2);
        assert_eq!(end, FrlgEnd::Completed);
        session.finish(&gateway, &end);
        let saved = store.read(&context, &scope).unwrap().unwrap();
        assert_eq!((saved.seed_ns1, saved.frame_ns1), (Some(-3), Some(12)));
        gateway.shutdown_drain().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// FR-03：结束原因唯一，先登记的阶段故障或视频问题优先于“脚本自然结束”，都不保存命中。
    #[test]
    fn end_reason_prefers_faults_over_a_clean_finish() {
        const BEGIN: &str = "FRLG_STAGE|BEGIN|s|g|1000|f|d|p|q|OR;x.IL:>=:90|!";
        for fail in [false, true] {
            for timeout in [false, true] {
                for video in [false, true] {
                    for clean in [false, true] {
                        for cancelled in [false, true] {
                            let hooks = FrlgRunHooks {
                                supervision: true,
                                precalibration: None,
                            };
                            let mut session = hooks.session();
                            session.observe(BEGIN, 0);
                            if fail {
                                assert!(!session.observe("FRLG_STAGE|FAIL|s|坏了|!", 1));
                            }
                            if video {
                                session.video_lost("断开".into());
                                session.video_lost("第二次".into());
                            }
                            let now = if timeout { 1000 } else { 999 };
                            let end = session.end(clean, cancelled, now);
                            // 先登记的原因胜出：FAIL（时刻 1）→ 视频（随后）→ 收尾时才发现的超时。
                            // 玩家停止时不再补判收尾时刻的超时（FR-40）。
                            let expected = if fail {
                                FrlgEnd::Fault("坏了".into())
                            } else if video {
                                FrlgEnd::Video("断开".into())
                            } else if timeout && !cancelled {
                                FrlgEnd::Fault("阶段 s（d）超过 1000 ms 未推进".into())
                            } else if clean {
                                FrlgEnd::Completed
                            } else {
                                FrlgEnd::Stopped
                            };
                            assert_eq!(
                                end, expected,
                                "{fail} {timeout} {video} {clean} {cancelled}"
                            );
                            // 已登记的故障与视频问题不随时间改变，收尾时再问仍是同一原因。
                            if matches!(end, FrlgEnd::Fault(_) | FrlgEnd::Video(_)) {
                                assert_eq!(session.end(clean, cancelled, now + 5000), end);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 带虚拟伊机控（及可选视频）的网关，用来以火红叶绿附加能力运行最小脚本。
    struct Rig {
        dir: PathBuf,
        gateway: CoreGateway,
    }

    impl Rig {
        /// `video`：`None` 不连视频；`Some(None)` 连 1080p 合成画面；`Some(Some((w, h)))` 连该尺寸的回放画面。
        fn new(name: &str, video: Option<Option<(u32, u32)>>) -> Self {
            Self::with(name, video, |_| {})
        }

        /// 同 [`Rig::new`]，`configure` 可再注入时钟或 OCR。
        fn with(
            name: &str,
            video: Option<Option<(u32, u32)>>,
            configure: impl FnOnce(&mut GatewayOptions),
        ) -> Self {
            let mut bytes = [0; 8];
            getrandom::fill(&mut bytes).unwrap();
            let dir = std::env::temp_dir().join(format!(
                "frlg-rig-{name}-{:016X}",
                u64::from_ne_bytes(bytes)
            ));
            fs::create_dir_all(dir.join("scripts")).unwrap();
            let mut options = GatewayOptions::new(&dir, dir.join("scripts"));
            options.synthetic.enabled = true;
            if let Some(Some((width, height))) = video {
                fs::write(
                    dir.join("frame.raw"),
                    vec![0u8; (width * height * 4) as usize],
                )
                .unwrap();
                let manifest = json!({"fps": 30, "frames": [{"path": "frame.raw", "raw": {
                    "width": width, "height": height, "pixelFormat": "bgra8",
                    "planes": [{"offset": 0, "stride": width * 4}]}}]});
                fs::write(dir.join("replay.json"), manifest.to_string()).unwrap();
                options.synthetic.replay_manifest = Some(dir.join("replay.json"));
            }
            configure(&mut options);
            let gateway = CoreGateway::new(options).unwrap();
            gateway
                .request(
                    "devices.connectEasyCon",
                    json!({"port": crate::VIRTUAL_EASYCON_PORT}),
                )
                .unwrap();
            if video.is_some() {
                gateway
                    .request(
                        "devices.connectVideo",
                        json!({"api": "auto", "device": crate::SYNTHETIC_VIDEO_ID}),
                    )
                    .unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while gateway
                    .frames
                    .latest_meta(gateway.frames.generation())
                    .is_err()
                {
                    assert!(std::time::Instant::now() < deadline, "视频没有画面");
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Self { dir, gateway }
        }

        fn start(&self, text: &str, hooks: FrlgRunHooks) -> Result<(), GatewayError> {
            let project = self.dir.join(format!("p{}", crate::wall_ms()));
            fs::create_dir_all(project.join("lib")).unwrap();
            fs::write(project.join("main.ecs"), text).unwrap();
            let bundle = load_bundle(&project, "main.ecs").unwrap();
            let program = compile_bundle(&bundle).unwrap();
            let ticket = self.gateway.begin_frlg_run()?;
            self.gateway
                .start_script_bundle(bundle, program, Some((hooks, ticket)))
        }

        /// 等工作线程收尾完毕，返回最终运行态（正常结束为 idle，出错为 error）。
        fn wait_idle(&self) -> Value {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let state = self.gateway.script_snapshot_event()["state"].clone();
                if !self.gateway.script_active() {
                    return state;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "脚本没有结束：{state}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// 按时间顺序的串口报告与脚本输出、火红叶绿告警。
        fn trail(&self) -> Vec<String> {
            let logs = self
                .gateway
                .request(
                    "logs.query",
                    json!({"sources": ["easycon", "script", "frlg"], "limit": 2000}),
                )
                .unwrap();
            let mut rows: Vec<(u64, String)> = logs
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["id"].as_u64().unwrap(),
                        row["text"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            rows.sort_unstable();
            rows.into_iter().map(|(_, text)| text).collect()
        }

        /// 非归中的串口报告数，即实际写出的按键。
        fn presses(&self) -> usize {
            self.trail()
                .iter()
                .filter(|row| row.starts_with("VIRTUAL-EASYCON:") && !row.ends_with(NEUTRAL))
                .count()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = self.gateway.shutdown_drain();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn hooks(supervision: bool) -> FrlgRunHooks {
        FrlgRunHooks {
            supervision,
            precalibration: None,
        }
    }

    const NEUTRAL: &str = "00 00 01 08 04 02 01 80";

    /// FR-02 / FR-07：没有视频、或画面不是 1920×1080 时在首键前拒绝；纯编辑器脚本不受影响。
    #[test]
    fn frlg_runs_need_1080p_video_before_the_first_key() {
        let script = "A 30\nWAIT 30\n";
        for (name, video, rejected) in [
            ("none", None, Some("视频还没有画面")),
            ("720p", Some(Some((1280, 720))), Some("1280×720")),
            ("1080p", Some(None), None),
        ] {
            let rig = Rig::new(name, video);
            match (rig.start(script, hooks(false)), rejected) {
                (Err(error), Some(reason)) => {
                    let wire = serde_json::to_value(&error).unwrap();
                    assert_eq!(wire["code"], "VIDEO_UNAVAILABLE", "{name}");
                    assert!(wire["message"].as_str().unwrap().contains(reason), "{wire}");
                    assert_eq!(rig.presses(), 0, "{name}");
                    // 同样的脚本走编辑器不要求视频。
                    rig.gateway
                        .request("scripts.run", json!({"path": "probe.ecs", "text": script}))
                        .unwrap();
                    rig.wait_idle();
                    assert_eq!(rig.presses(), 1, "{name}");
                }
                (Ok(()), None) => {
                    rig.wait_idle();
                    assert_eq!(rig.presses(), 1);
                }
                (result, _) => panic!("{name}: {:?}", result.err()),
            }
        }
    }

    /// FR-02：运行中视频断开或换源，下一次发键前停止，只留归中，并报告一次原因。
    #[test]
    fn video_loss_stops_the_run_before_the_next_key() {
        for command in ["devices.disconnectVideo", "devices.reconnectVideo"] {
            let rig = Rig::new("loss", Some(None));
            rig.start("A 30\nWAIT 600\nX 30\nWAIT 600\nY 30\n", hooks(false))
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while rig.presses() == 0 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            let payload = if command == "devices.reconnectVideo" {
                json!({"api": "auto", "device": crate::SYNTHETIC_VIDEO_ID})
            } else {
                json!({})
            };
            rig.gateway.request(command, payload).unwrap();
            let state = rig.wait_idle();
            assert_eq!(rig.presses(), 1, "{command}: {:?}", rig.trail());
            assert!(
                state["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("视频"),
                "{command}: {state}"
            );
            // FR-28：故障收尾的状态是 error，不是带错误的 idle。
            assert_eq!(state["status"], "error", "{command}: {state}");
            let trail = rig.trail();
            assert_eq!(
                trail
                    .iter()
                    .filter(|row| row.starts_with("视频不可用，已停止运行"))
                    .count(),
                1,
                "{command}: {trail:?}"
            );
            // 停止后最后一份串口报告是归中。
            let last = trail
                .iter()
                .rev()
                .find(|row| row.starts_with("VIRTUAL-EASYCON:"))
                .unwrap();
            assert!(last.ends_with(NEUTRAL), "{command}: {last}");
        }
    }

    /// FR-40：按住键时阶段故障停机，清理松键不被同一故障拦下：错误信息只有故障原因，
    /// 不再拼入“释放失败”，按住的键确实松开（最后一帧是中立）。
    #[test]
    fn fault_while_holding_a_key_releases_it_without_a_release_error() {
        const BEGIN: &str = "FRLG_STAGE|BEGIN|s|g|0|f|d|p|q|OR;x.IL:>=:90|!";
        for (hold, release) in [("A DOWN", "A UP"), ("LS DOWN", "LS RESET")] {
            let rig = Rig::new("fr40-hold", Some(None));
            rig.start(
                &format!(
                    "PRINT {BEGIN}\n{hold}\nWAIT 30\nPRINT FRLG_STAGE|FAIL|s|快捷登记失败|!\n{release}\n"
                ),
                hooks(true),
            )
            .unwrap();
            let state = rig.wait_idle();
            assert_eq!(state["status"], "error", "{hold}: {state}");
            let message = state["error"]["message"].as_str().unwrap();
            assert!(message.ends_with("快捷登记失败"), "{hold}: {message}");
            assert!(!message.contains("释放"), "{hold}: {message}");
            let trail = rig.trail();
            let last = trail
                .iter()
                .rev()
                .find(|row| row.starts_with("VIRTUAL-EASYCON:"))
                .unwrap();
            assert!(last.ends_with(NEUTRAL), "{hold}: {trail:?}");
        }
    }

    /// FR-03 属性：FAIL 之后同批或后续的发键、成功标记、RETURN 都不执行；故障恰好报告一次；
    /// FAIL 之前出现的预校准命中不保存。
    #[test]
    fn stage_fail_stops_at_the_print_whatever_follows() {
        const BEGIN: &str = "FRLG_STAGE|BEGIN|s|g|0|f|d|p|q|OR;x.IL:>=:90|!";
        const MARKER: &str = "PRECALIBRATION_UPDATE|V=2|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|PARITY=1|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % n
        };
        let rig = Rig::new("fail", Some(None));
        let context = Context {
            game: "fr",
            nx_model: 1,
            seed_mode: 0,
            entry: Entry::Formal,
            kind: Kind::Wild,
            seed_startup_scheme: 0,
        };
        let store = Store::new(rig.dir.join("precalibration.json"));
        let scope = FrameScope::for_run(&RunOptions::default()).unwrap();
        for case in 0..16 {
            let mut lines = Vec::new();
            let mut expected = 0;
            for _ in 0..next(3) {
                lines.push("A 20".to_owned());
                lines.push(format!("WAIT {}", next(20)));
                expected += 1;
            }
            lines.push(format!("PRINT {MARKER}"));
            lines.push(format!("PRINT {BEGIN}"));
            for _ in 0..next(4) {
                match next(4) {
                    0 => lines.push(format!("WAIT {}", next(30))),
                    1 => lines.push("PRINT FRLG_STAGE|PROGRESS|g|!".into()),
                    2 => {
                        lines.push("LCLICK 20".into());
                        expected += 1;
                    }
                    _ => lines.push("PRINT 进行中".into()),
                }
            }
            lines.push(match next(2) {
                0 => "PRINT FRLG_STAGE|FAIL|s|快捷登记失败|!".into(),
                _ => "PRINT 前缀 FRLG_STAGE|FAIL|s|快捷登记失败|! 后缀".into(),
            });
            for _ in 0..1 + next(4) {
                lines.push(
                    match next(5) {
                        0 => "B 30",
                        1 => "WAIT 0",
                        2 => "PRINT FRLG_STAGE|END|s|!",
                        3 => "RETURN",
                        _ => "X 30",
                    }
                    .into(),
                );
            }
            lines.push("Y 30".into());
            let text = lines.join("\n") + "\n";
            let before = rig.presses();
            let before_faults = rig
                .trail()
                .iter()
                .filter(|row| row.starts_with("标签故障保护已停止运行"))
                .count();
            rig.start(
                &text,
                FrlgRunHooks {
                    supervision: true,
                    precalibration: Some(Precalibration {
                        store: store.clone(),
                        context: context.clone(),
                        scope,
                        target_shiny: None,
                    }),
                },
            )
            .unwrap();
            let state = rig.wait_idle();
            let trail = rig.trail();
            assert_eq!(
                rig.presses() - before,
                expected,
                "case {case}:\n{text}\n{trail:?}"
            );
            assert_eq!(
                trail
                    .iter()
                    .filter(|row| row.starts_with("标签故障保护已停止运行"))
                    .count()
                    - before_faults,
                1,
                "case {case}"
            );
            assert!(
                state["error"]["message"]
                    .as_str()
                    .unwrap()
                    .ends_with("快捷登记失败"),
                "case {case}: {state}"
            );
            assert_eq!(state["status"], "error", "case {case}: {state}");
            assert_eq!(store.read(&context, &scope).unwrap(), None, "case {case}");
        }
    }

    /// FR-13：火红叶绿运行不可暂停，界面据此隐藏暂停按钮；监督计时因此不会在“暂停”中误判超时。
    #[test]
    fn frlg_runs_cannot_be_paused() {
        let rig = Rig::new("pause", Some(None));
        rig.start("WAIT 5000\n", hooks(true)).unwrap();
        assert_eq!(
            rig.gateway.script_snapshot_event()["state"]["canPause"],
            false
        );
        let error = rig.gateway.request("scripts.pause", json!({})).unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap()["code"],
            "NOT_PAUSABLE"
        );
        assert_eq!(
            rig.gateway.script_snapshot_event()["state"]["status"],
            "running"
        );
        rig.gateway.request("scripts.stop", json!({})).unwrap();
        rig.wait_idle();
        // 编辑器脚本仍可暂停。
        rig.gateway
            .request(
                "scripts.run",
                json!({"path": "p.ecs", "text": "WAIT 5000\n"}),
            )
            .unwrap();
        assert_eq!(
            rig.gateway.script_snapshot_event()["state"]["canPause"],
            true
        );
        rig.gateway.request("scripts.pause", json!({})).unwrap();
        rig.gateway.request("scripts.stop", json!({})).unwrap();
        rig.wait_idle();
    }

    #[test]
    fn ocr_builtin_answers_like_easycon_when_it_cannot_read() {
        let hub = video_hub::LatestFrameHub::new(std::num::NonZeroUsize::new(1).unwrap());
        let cancel = arbiter::CancelSource::new().token();
        let pass = || Ok(());
        let gate = RunGate::new(&cancel, &pass);
        let mut builtins = FrlgBuiltins::new(&hub, 0, None, &gate);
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

    /// 真实单调时间加上测试注入的偏移；`OCR` 每次调用把偏移推进 `step` 毫秒，模拟一次耗时的识别。
    struct SlowOcr {
        offset: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl arbiter::Clock for SlowOcr {
        fn now_ms(&self) -> u64 {
            bdsp_actions::video_hub::monotonic_ms()
                + self.offset.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn slow_ocr_rig(name: &str, step: u64) -> Rig {
        let offset = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock = SlowOcr {
            offset: offset.clone(),
        };
        Rig::with(name, Some(None), move |options| {
            options.clock = Some(std::sync::Arc::new(clock));
            options.ocr = Some(std::sync::Arc::new(vision_ops::ocr::MockOcrEngine::new(
                move |_, _| {
                    offset.fetch_add(step, std::sync::atomic::Ordering::SeqCst);
                    Ok(("GOLBAT".into(), 1.0))
                },
            )));
        })
    }

    fn precalibration_hooks(rig: &Rig, supervision: bool) -> (FrlgRunHooks, Store) {
        let store = Store::new(rig.dir.join("precalibration.json"));
        let context = Context {
            game: "fr",
            nx_model: 1,
            seed_mode: 0,
            entry: Entry::Formal,
            kind: Kind::Wild,
            seed_startup_scheme: 0,
        };
        let hooks = FrlgRunHooks {
            supervision,
            precalibration: Some(Precalibration {
                store: store.clone(),
                context,
                scope: FrameScope::for_run(&RunOptions::default()).unwrap(),
                target_shiny: None,
            }),
        };
        (hooks, store)
    }

    const HIT: &str = "PRECALIBRATION_UPDATE|V=2|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|PARITY=1|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";

    /// FR-39：前面含前缀的调试或截断行不能占住命中标记；多条完整标记不一致时不保存。
    /// 属性：在合法标记前插入任意条不完整的前缀行，结果都与只输出合法标记相同。
    #[test]
    fn only_complete_markers_are_kept_and_conflicting_ones_are_not_saved() {
        let rig = Rig::new("fr39-marker", None);
        let junk = [
            "PRECALIBRATION_UPDATE|调试",
            "PRECALIBRATION_UPDATE|V=2|GAME=FR",
            "前缀 PRECALIBRATION_UPDATE|V=9|x",
        ];
        for count in 0..=junk.len() {
            let _ = fs::remove_file(rig.dir.join("precalibration.json"));
            let (hooks, store) = precalibration_hooks(&rig, false);
            let mut session = hooks.session();
            for line in &junk[..count] {
                assert!(session.observe(line, 0));
            }
            assert!(session.observe(HIT, 1));
            let end = session.end(true, false, 2);
            session.finish(&rig.gateway, &end);
            let context = hooks.precalibration.as_ref().unwrap();
            let saved = store
                .read(&context.context, &context.scope)
                .unwrap()
                .unwrap_or_else(|| panic!("前置 {count} 条不完整行后应保存"));
            assert_eq!(saved.seed_ns1, Some(-3), "{count}");
        }
        // 两条完整但不一致的标记：不保存，给出警告。
        let _ = fs::remove_file(rig.dir.join("precalibration.json"));
        let (hooks, store) = precalibration_hooks(&rig, false);
        let mut session = hooks.session();
        session.observe(HIT, 0);
        session.observe(&HIT.replace("SEED_INDEX=-3", "SEED_INDEX=5"), 1);
        let end = session.end(true, false, 2);
        session.finish(&rig.gateway, &end);
        let context = hooks.precalibration.as_ref().unwrap();
        assert_eq!(store.read(&context.context, &context.scope).unwrap(), None);
        assert!(
            rig.trail()
                .iter()
                .any(|row| row.contains("多条不一致的命中标记")),
            "{:?}",
            rig.trail()
        );
    }

    /// FR-17：识图让时钟越过 15 000 ms 预算后，同一批里迟到的 END／PROGRESS／新 BEGIN 不能清除超时；
    /// 之后的 B、命中标记与 RETURN 都不执行，故障报告一次，不保存。预算前 1 ms 照常完成并保存。
    #[test]
    fn late_stage_markers_cannot_rescue_an_expired_budget() {
        const BEGIN: &str = "FRLG_STAGE|BEGIN|s|g|15000|f|d|p|q|OR;x.IL:>:95|!";
        for late in [
            "FRLG_STAGE|END|s|!",
            "FRLG_STAGE|PROGRESS|g|!",
            "FRLG_STAGE|BEGIN|t|h|15000|f|e|p|q|OR;y.IL:>:95|!",
        ] {
            for (step, expired) in [(14_990, false), (15_001, true)] {
                let rig = slow_ocr_rig("late", step);
                let (hooks, store) = precalibration_hooks(&rig, true);
                let script = format!(
                    "PRINT {BEGIN}\n$n = OCR(310, 141, 360, 53, \"frlg_battle\")\nPRINT {late}\nB 30\nPRINT {HIT}\nRETURN\n"
                );
                rig.start(&script, hooks).unwrap();
                let state = rig.wait_idle();
                let trail = rig.trail();
                let faults = trail
                    .iter()
                    .filter(|row| row.starts_with("标签故障保护已停止运行"))
                    .count();
                if expired {
                    assert_eq!(rig.presses(), 0, "{late}: {trail:?}");
                    assert_eq!(faults, 1, "{late}: {trail:?}");
                    assert!(
                        state["error"]["message"]
                            .as_str()
                            .unwrap()
                            .contains("阶段 s")
                    );
                    assert_eq!(state["status"], "error", "{late}: {state}");
                    assert!(
                        !trail
                            .iter()
                            .any(|row| row.starts_with("PRECALIBRATION_UPDATE"))
                    );
                    assert!(!rig.dir.join("precalibration.json").exists());
                } else {
                    assert_eq!(rig.presses(), 1, "{late}: {trail:?}");
                    assert_eq!(faults, 0, "{late}: {trail:?}");
                    assert!(
                        store
                            .read(
                                &Context {
                                    game: "fr",
                                    nx_model: 1,
                                    seed_mode: 0,
                                    entry: Entry::Formal,
                                    kind: Kind::Wild,
                                    seed_startup_scheme: 0,
                                },
                                &FrameScope::for_run(&RunOptions::default()).unwrap()
                            )
                            .unwrap()
                            .is_some()
                    );
                }
            }
        }
    }

    /// FR-18：最后一批识图期间断开视频，之后不发键直接输出命中标记并 RETURN，也不算正常结束：
    /// 报告一次视频原因，不保存预校准。对照组在同样位置多一条 B，由发键保护拦下，结果相同。
    #[test]
    fn video_lost_during_the_last_batch_is_not_a_completed_run() {
        for (name, tail) in [("return", ""), ("press", "B 30\n")] {
            let (seen_tx, seen_rx) = std::sync::mpsc::channel::<()>();
            let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
            let gate = std::sync::Mutex::new((seen_tx, go_rx));
            let rig = Rig::with(name, Some(None), move |options| {
                options.ocr = Some(std::sync::Arc::new(vision_ops::ocr::MockOcrEngine::new(
                    move |_, _| {
                        let gate = gate.lock().unwrap();
                        gate.0.send(()).unwrap();
                        gate.1.recv().unwrap();
                        Ok(("GOLBAT".into(), 1.0))
                    },
                )));
            });
            let (hooks, _) = precalibration_hooks(&rig, false);
            let script = format!(
                "$n = OCR(310, 141, 360, 53, \"frlg_battle\")\n{tail}PRINT {HIT}\nRETURN\n"
            );
            let events = rig.gateway.subscribe_events();
            rig.start(&script, hooks).unwrap();
            seen_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            rig.gateway
                .request("devices.disconnectVideo", json!({}))
                .unwrap();
            go_tx.send(()).unwrap();
            let state = rig.wait_idle();
            let trail = rig.trail();
            assert_eq!(rig.presses(), 0, "{name}: {trail:?}");
            assert!(
                state["error"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("视频"),
                "{name}: {state}"
            );
            // FR-28：故障收尾的状态是 error，不是带错误的 idle。
            assert_eq!(state["status"], "error", "{name}: {state}");
            assert_eq!(
                trail
                    .iter()
                    .filter(|row| row.starts_with("视频不可用，已停止运行"))
                    .count(),
                1,
                "{name}: {trail:?}"
            );
            assert!(!trail.iter().any(|row| row == "预校准已更新。"), "{name}");
            assert!(!rig.dir.join("precalibration.json").exists(), "{name}");
            // FR-28：收尾前不发布无错的空闲态（否则界面会先解锁启动按钮）。
            let states: Vec<_> = events
                .try_iter()
                .map(|envelope| envelope.event)
                .filter(|event| event["type"] == "script.state")
                .map(|event| event["state"].clone())
                .collect();
            assert!(
                !states
                    .iter()
                    .any(|state| state["status"] == "idle" && state["error"].is_null()),
                "{name}: {states:?}"
            );
            assert_eq!(states.last().unwrap()["status"], "error", "{name}");
        }
    }

    /// 串口写出的全部报告（含归中），用来确认被拒绝的交接没有碰串口。
    fn serial_writes(rig: &Rig) -> usize {
        rig.trail()
            .iter()
            .filter(|row| row.starts_with("VIRTUAL-EASYCON:"))
            .count()
    }

    fn prepared_bundle(
        rig: &Rig,
        text: &str,
    ) -> (ecs_runtime::ScriptBundle, ecs_runtime::ScriptProgram) {
        let project = rig.dir.join(format!("prepared-{}", crate::wall_ms()));
        fs::create_dir_all(project.join("lib")).unwrap();
        fs::write(project.join("main.ecs"), text).unwrap();
        let bundle = load_bundle(&project, "main.ecs").unwrap();
        let program = compile_bundle(&bundle).unwrap();
        (bundle, program)
    }

    /// FR-27：准备期占住交互工具槽并预留控制器：编辑器脚本与录制被拒，手动串口被封住
    /// （宿主据此让 Esc 紧停生效）；紧停后交接被拒且不写串口，撤销后一切恢复。
    #[test]
    fn fr27_preparation_excludes_other_tools_and_esc_cancels_without_serial_writes() {
        let rig = Rig::new("fr27-mutex", Some(None));
        let ticket = rig.gateway.begin_frlg_run().unwrap();
        assert!(
            rig.gateway.controller.output().input_locked(),
            "Esc 依赖的锁定"
        );
        assert_eq!(rig.gateway.frlg_busy(), Some("preparing"));
        // FR-34：前端凭这一项在准备期锁住游戏切换。
        let activity = rig.gateway.request("app.activity", json!({})).unwrap();
        assert!(
            activity["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "script"
                    && item["stage"] == "preparing"
                    && item["cancellable"] == true),
            "{activity}"
        );
        assert!(
            rig.gateway
                .request("scripts.run", json!({"path": "p.ecs", "text": "A 30\n"}))
                .is_err()
        );
        assert!(
            rig.gateway
                .request("scripts.record", json!({"action": "start"}))
                .is_err()
        );
        assert!(rig.gateway.begin_frlg_run().is_err(), "同时只能准备一次");
        // 宿主 Esc 走 emergency_stop。
        rig.gateway.emergency_stop();
        let writes = serial_writes(&rig);
        let (bundle, program) = prepared_bundle(&rig, "A 30\n");
        let error = rig
            .gateway
            .start_script_bundle(bundle, program, Some((hooks(false), ticket)))
            .unwrap_err();
        assert_eq!(serde_json::to_value(&error).unwrap()["code"], "STOPPED");
        assert_eq!(serial_writes(&rig), writes, "{:?}", rig.trail());
        assert!(!rig.gateway.controller.output().input_locked());
        assert_eq!(rig.gateway.frlg_busy(), None);
        rig.gateway
            .request("scripts.run", json!({"path": "p.ecs", "text": "A 30\n"}))
            .unwrap();
        rig.wait_idle();
        assert_eq!(rig.presses(), 1);
    }

    /// FR-27：准备期间断开、重连伊机控（连接代变化）或关窗排空，交接都被拒绝，零按键。
    #[test]
    fn fr27_controller_change_or_shutdown_during_preparation_never_starts() {
        for command in [
            "devices.reconnectEasyCon",
            "devices.disconnectEasyCon",
            "shutdown",
        ] {
            let rig = Rig::new("fr27-gen", Some(None));
            let ticket = rig.gateway.begin_frlg_run().unwrap();
            let shutdown = if command == "shutdown" {
                let gateway = rig.gateway.clone();
                let handle = std::thread::spawn(move || gateway.shutdown_drain());
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !rig.gateway.closing() {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Some(handle)
            } else {
                rig.gateway
                    .request(command, json!({"port": crate::VIRTUAL_EASYCON_PORT}))
                    .unwrap();
                None
            };
            let (bundle, program) = prepared_bundle(&rig, "A 30\nB 30\n");
            let error = rig
                .gateway
                .start_script_bundle(bundle, program, Some((hooks(false), ticket)))
                .unwrap_err();
            let code = serde_json::to_value(&error).unwrap()["code"].clone();
            assert!(
                code == "STOPPED" || code == "CONTROLLER_LOST",
                "{command}: {code}"
            );
            if let Some(handle) = shutdown {
                // 凭据交还后排空能在预算内结束（排空后日志查询关闭，串口由排空自己归中）。
                handle.join().unwrap().unwrap();
                assert!(!rig.gateway.controller.output().input_locked());
            } else {
                assert_eq!(rig.presses(), 0, "{command}: {:?}", rig.trail());
            }
        }
        // 连接代不同但未经取消（例如重连事件尚未传到）时，复核本身也拒绝。
        let rig = Rig::new("fr27-check", Some(None));
        let mut ticket = rig.gateway.begin_frlg_run().unwrap();
        ticket.controller_generation += 1;
        let (bundle, program) = prepared_bundle(&rig, "A 30\n");
        let error = rig
            .gateway
            .start_script_bundle(bundle, program, Some((hooks(false), ticket)))
            .unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap()["code"],
            "CONTROLLER_LOST"
        );
        assert_eq!(rig.presses(), 0);
    }

    /// FR-30：识图阻塞时停止，放行后同一批后续的 OCR、标签与 PRINT 都不再执行，按停止收尾。
    #[test]
    fn fr30_stop_interrupts_the_rest_of_the_batch_after_a_blocked_ocr() {
        let (rig, seen, go) = blocking_ocr_rig("fr30-batch");
        rig.start(
            "$a = OCR(310, 141, 360, 53, \"frlg_battle\")\nPRINT 第二次之前\n\
             $b = OCR(310, 141, 360, 53, \"frlg_battle\")\nPRINT 不应出现\nA 30\n",
            hooks(false),
        )
        .unwrap();
        seen.recv_timeout(Duration::from_secs(10)).unwrap();
        rig.gateway.request("scripts.stop", json!({})).unwrap();
        go.send(()).unwrap();
        let state = rig.wait_idle();
        let trail = rig.trail();
        assert!(
            !trail.iter().any(|row| row.contains("第二次之前")),
            "{trail:?}"
        );
        assert!(
            !trail.iter().any(|row| row.contains("不应出现")),
            "{trail:?}"
        );
        assert_eq!(rig.presses(), 0);
        // 停止不是错误。
        assert_eq!(state["status"], "idle", "{state}");
        assert!(state["error"].is_null(), "{state}");
    }

    /// FR-30：同一视频代改成 1280×720 时，OCR 与识图都按视频问题停止并登记，不在错位像素上识别。
    #[test]
    fn fr30_same_generation_resolution_change_stops_ocr_and_labels() {
        for line in [
            "$a = OCR(310, 141, 360, 53, \"frlg_battle\")",
            "IF @闪光 > 90\nA 30\nENDIF",
        ] {
            let rig = Rig::new("fr30-720", Some(Some((1280, 720))));
            let video_generation = rig.gateway.frames.generation();
            let hub = rig.gateway.frames.as_ref();
            // 同一视频代里的画面是 720p（WGC 同代改分辨率时的情形）。
            assert!(check_video(hub, video_generation).is_err());
            let cancel = arbiter::CancelSource::new().token();
            let lost = std::cell::RefCell::new(Vec::new());
            let guard = || {
                check_video(hub, video_generation).map_err(|reason| {
                    lost.borrow_mut().push(reason.clone());
                    AdapterError {
                        code: "VIDEO_UNAVAILABLE".into(),
                        message: reason,
                    }
                })
            };
            let gate = RunGate::new(&cancel, &guard);
            let at = ScriptLocation {
                file: "main.ecs".into(),
                line: 1,
            };
            if line.starts_with("$a") {
                let ocr = vision_ops::ocr::MockOcrEngine::new(|_, _| Ok(("X".into(), 1.0)));
                let mut builtins = FrlgBuiltins::new(hub, video_generation, Some(&ocr), &gate);
                let args = [310, 141, 360, 53]
                    .map(ScriptValue::Int)
                    .into_iter()
                    .chain([ScriptValue::Text("frlg_battle".into())])
                    .collect::<Vec<_>>();
                let error = builtins.call("@builtin", "OCR", &args, &at).unwrap_err();
                assert_eq!(error.code, "VIDEO_UNAVAILABLE", "{line}");
            } else {
                struct Never;
                impl LabelEvaluator for Never {
                    fn evaluate(
                        &mut self,
                        _: &str,
                        _: &ScriptLocation,
                    ) -> Result<i32, AdapterError> {
                        panic!("不应在 720p 画面上识图");
                    }
                }
                let mut labels = GatedLabels {
                    inner: Never,
                    gate: &gate,
                };
                let error = labels.evaluate("闪光", &at).unwrap_err();
                assert_eq!(error.code, "VIDEO_UNAVAILABLE", "{line}");
            }
            assert!(lost.borrow()[0].contains("1280×720"), "{line}");
        }
    }

    /// FR-33：没有 planId 的非直接指定请求不跑不可取消的完整搜索，立即拒绝。
    #[test]
    fn requests_without_a_plan_id_must_use_direct_mode() {
        let rig = Rig::new("fr33", None);
        let command = |direct: bool| {
            json!({
                "packageDir": rig.dir.join("无包").to_string_lossy(),
                "entry": "formal",
                "request": {
                    "game": "fr_nx", "sid": 38448, "method": "Static 1", "category": "Legend",
                    "pokemon": "Mewtwo", "shiny": "Any", "minAdvances": 0, "maxAdvances": 2000,
                    "directMode": direct, "directSeed": "7422", "directAdvances": 25296,
                },
                "options": {},
            })
        };
        let started = std::time::Instant::now();
        let eligibility = rig
            .gateway
            .request("frlg.eligibility", command(false))
            .unwrap();
        assert_eq!(eligibility["canRun"], false);
        assert_eq!(eligibility["code"], "INVALID_REQUEST");
        let error = rig.gateway.request("frlg.run", command(false)).unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap()["code"],
            "INVALID_REQUEST"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "不应先跑完整搜索"
        );
        // 直接指定模式照常通过方案这一步（这里停在缺少脚本包）。
        let eligibility = rig
            .gateway
            .request("frlg.eligibility", command(true))
            .unwrap();
        assert_eq!(eligibility["code"], "PACKAGE_INVALID", "{eligibility}");
    }

    /// 识图时阻塞在屏障上的网关：返回「已进入」接收端和「放行」发送端。
    fn blocking_ocr_rig(
        name: &str,
    ) -> (
        Rig,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (seen_tx, seen_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new((seen_tx, go_rx));
        let rig = Rig::with(name, Some(None), move |options| {
            options.ocr = Some(std::sync::Arc::new(vision_ops::ocr::MockOcrEngine::new(
                move |_, _| {
                    let gate = gate.lock().unwrap();
                    let _ = gate.0.send(());
                    let _ = gate.1.recv();
                    Ok(("GOLBAT".into(), 1.0))
                },
            )));
        });
        (rig, seen_rx, go_tx)
    }

    /// FR-15：宿主紧停（与 Esc 同一入口 `emergency_stop`）取消发起时的火红叶绿运行：
    /// 阻塞识图后不再发 B、不保存命中；准备中的请求不再启动；运行中的下一键不再发出。
    /// 旧会话的停止不影响随后的新运行。
    #[test]
    fn emergency_stop_cancels_the_frlg_run_it_finds() {
        // 阻塞识图：放行后 B 与命中标记都不生效。
        let (rig, seen, go) = blocking_ocr_rig("esc-ocr");
        let (precal, _) = precalibration_hooks(&rig, false);
        rig.start(
            &format!("$n = OCR(310, 141, 360, 53, \"frlg_battle\")\nB 30\nPRINT {HIT}\nRETURN\n"),
            precal,
        )
        .unwrap();
        seen.recv_timeout(Duration::from_secs(10)).unwrap();
        rig.gateway.emergency_stop();
        go.send(()).unwrap();
        rig.wait_idle();
        assert_eq!(rig.presses(), 0, "{:?}", rig.trail());
        assert!(!rig.dir.join("precalibration.json").exists());
        // 同一网关上的下一次运行不受旧停止影响。
        let _ = go.send(());
        rig.start("A 30\nWAIT 30\n", hooks(false)).unwrap();
        rig.wait_idle();
        assert_eq!(rig.presses(), 1);

        // 准备中：紧停之后交接被拒绝，零按键；准备登记撤销后可以重新开始。
        let rig = Rig::new("esc-prepare", Some(None));
        let ticket = rig.gateway.begin_frlg_run().unwrap();
        rig.gateway.emergency_stop();
        let project = rig.dir.join("prepared");
        fs::create_dir_all(project.join("lib")).unwrap();
        fs::write(project.join("main.ecs"), "A 30\n").unwrap();
        let bundle = load_bundle(&project, "main.ecs").unwrap();
        let program = compile_bundle(&bundle).unwrap();
        let error = rig
            .gateway
            .start_script_bundle(bundle, program, Some((hooks(false), ticket)))
            .unwrap_err();
        assert_eq!(serde_json::to_value(&error).unwrap()["code"], "STOPPED");
        assert_eq!(rig.presses(), 0);
        rig.start("A 30\nWAIT 30\n", hooks(false)).unwrap();
        rig.wait_idle();
        assert_eq!(rig.presses(), 1);

        // 运行中：第一键之后紧停，第二键不再发出。
        let rig = Rig::new("esc-run", Some(None));
        rig.start("A 30\nWAIT 600\nB 30\n", hooks(false)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while rig.presses() == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        rig.gateway.emergency_stop();
        rig.wait_idle();
        assert_eq!(rig.presses(), 1, "{:?}", rig.trail());
    }

    /// FR-16：工程已写好、`frlg.run` 尚未返回时停止或换源：零按键、回收未启动的工程目录，
    /// 之后的新请求仍可启动。没有设置 `FRLG_SCRIPT_PACKAGE` 时用合成脚本包（FR-45）。
    #[test]
    fn stop_or_new_video_during_preparation_never_starts_the_run() {
        let synthetic =
            std::env::temp_dir().join(format!("frlg-prepare-pkg-{}", std::process::id()));
        let package = match std::env::var_os("FRLG_SCRIPT_PACKAGE") {
            Some(package) => PathBuf::from(package),
            None => {
                let _ = fs::remove_dir_all(&synthetic);
                frlg_automation::testkit::write_synthetic_package(&synthetic).unwrap();
                synthetic.clone()
            }
        };
        let run = |rig: &Rig| {
            rig.gateway.request(
                "frlg.run",
                json!({
                    "packageDir": package.to_string_lossy(),
                    "entry": "formal",
                    "request": {
                        "game": "fr_nx", "sid": 38448, "method": "All Wild Methods",
                        "category": "Grass", "location": "Cerulean Cave 1F", "pokemon": "Golbat",
                        "minAdvances": 3000, "directMode": true, "directSeed": "7422",
                        "directAdvances": 25296,
                    },
                    "options": {},
                }),
            )
        };
        let projects = |rig: &Rig| {
            fs::read_dir(rig.dir.join("frlg").join("runs"))
                .map(|entries| entries.count())
                .unwrap_or(0)
        };
        for (command, code) in [
            ("scripts.stop", "STOPPED"),
            ("devices.reconnectVideo", "VIDEO_UNAVAILABLE"),
        ] {
            let rig = Rig::new("prepare", Some(None));
            let observed = std::sync::Arc::new(std::sync::Mutex::new(false));
            let seen = observed.clone();
            *rig.gateway.frlg.prepared_hook.lock().unwrap() =
                Some(Box::new(move |gateway: &CoreGateway| {
                    // 工程已写好：停止或换源都要得到成功响应。
                    let payload = if command == "devices.reconnectVideo" {
                        json!({"api": "auto", "device": crate::SYNTHETIC_VIDEO_ID})
                    } else {
                        json!({})
                    };
                    gateway.request(command, payload).unwrap();
                    *seen.lock().unwrap() = true;
                }));
            let error = run(&rig).unwrap_err();
            assert!(*observed.lock().unwrap(), "{command}");
            assert_eq!(
                serde_json::to_value(&error).unwrap()["code"],
                code,
                "{command}"
            );
            assert_eq!(rig.presses(), 0, "{command}: {:?}", rig.trail());
            assert_eq!(projects(&rig), 0, "{command}：未启动的工程应回收");
            assert!(!rig.gateway.script_active());
            // 换源后等新一代出画面，再发起新请求。
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while rig
                .gateway
                .frames
                .latest_meta(rig.gateway.frames.generation())
                .is_err()
            {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            run(&rig).unwrap();
            assert_eq!(projects(&rig), 1, "{command}");
            rig.gateway.request("scripts.stop", json!({})).unwrap();
            rig.wait_idle();
        }
        let _ = fs::remove_dir_all(&synthetic);
    }
}
