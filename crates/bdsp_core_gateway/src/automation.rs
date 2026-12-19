//! 定点及 TID 网关入口。自动化执行、时钟复核与硬件租约由运行器负责。

use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use arbiter::{ReadinessCheckItem, ReadinessCheckStatus, ReadinessDecision, RunPermit, StopPlan};
use bdsp_actions::{
    blink::{BlinkCaptureConfig, BlinkEntryMode, BlinkSample},
    ocr_panels::{NotesRegions, SummaryRegions, TextInk, TextRegion},
};
use bdsp_automation::{
    hunt::{
        HuntOcrRegions, HuntPreparation, HuntRecipe, HuntRunFrozen, HuntRunner, HuntSeedTemplate,
        StoreRoundConfigProvider, delay_bucket_for_species, delay_policy, estimate_delay,
    },
    ports::{
        AutomationContext, AutomationLogLevel, AutomationSink, CaptureWireMode, NamingStatus,
        RunInfo, SearchSnapshotKind, WorkflowEvent, WorkflowFailure,
    },
    preflight::{
        self, DeviceGeneration, HuntPreflight, PreflightDevices, PreflightRequest, PreflightResult,
        TemplateReadiness, TidPreflight,
    },
    scripts::{FrozenScript, FrozenScripts},
    starter::ManagedRecipe,
    tid::{TidRunFrozen, TidRunner},
};
use bdsp_config_store::{
    configs::{
        ConfigStore, DraftDelays, HUNT_REQUEST_REJECTED, HuntConfig, HuntDelay, HuntDelayUpdate,
        PendingHunt, SaveLayoutDirection, TidConfig, TrainerSaves, validate_hunt_species,
    },
    delay_store::DelayStore,
    seed_config::SeedKind,
};
use bdsp_ledger::{Phase, RoundKey, RoundOutcome, StopCode, StopReport, TaskKind};
use bdsp_rng::{
    SeedPair64, blink::TimelineConfig, generator::TrainerProfile, species::GameVersion,
};
use controller_port::ControllerPort;
use ecs_assets::ScriptBundle;
use serde::Deserialize;
use serde_json::{Value, json};
use table_and_logs::{LogLevel, LogMessage};
use video_hub::{FrameHub, RectPx};
use vision_ops::pixel::Rect;

use crate::data::{
    candidate_wire, progress_wire, round_summary_wire, stop_report_wire, timeline_wire,
};
use crate::{CoreGateway, GatewayError, decode, encode, wall_ms};

const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct AutomationState {
    edit: Mutex<()>,
    delay: OnceLock<Mutex<DelayStore>>,
    delay_init: Mutex<()>,
    active: Mutex<Option<(RunPermit, TaskKind)>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Correlation {
    request_id: Option<String>,
    config_revision: Option<u64>,
    device_generation: Option<GenerationWire>,
}

#[derive(Deserialize)]
struct GenerationWire {
    video: u64,
    controller: u64,
}

impl Correlation {
    fn request(&self, current: DeviceGeneration) -> PreflightRequest {
        PreflightRequest {
            request_id: self.request_id.clone(),
            config_revision: self.config_revision,
            device_generation: Some(
                self.device_generation
                    .as_ref()
                    .map_or(current, |requested| DeviceGeneration {
                        video: requested.video,
                        controller: requested.controller,
                    }),
            ),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HuntRequest {
    /// SPEC-32/9C：保留原始 JSON，由配置仓库在补默认值之前核对必填结构。缺省视为 `null` 并拒绝。
    #[serde(default)]
    config: Value,
    #[serde(default)]
    starter_delay_updates: Option<BTreeMap<u32, HuntDelay>>,
    #[serde(default)]
    delay_updates: Option<Vec<HuntDelayUpdate>>,
    #[serde(flatten)]
    correlation: Correlation,
}

#[derive(Deserialize)]
struct TidRequest {
    // SPEC-22/24：保留原始字段，防止空配置先被 Serde 补成默认目标池和脚本。
    #[serde(default)]
    config: Value,
    #[serde(flatten)]
    correlation: Correlation,
}

#[derive(Deserialize)]
struct DelayPageRequest {
    species: u32,
    #[serde(default)]
    starter: bool,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
    delay: Option<HuntDelay>,
}

#[derive(Deserialize)]
struct DelayExclusionRequest {
    species: u32,
    round: u64,
    excluded: bool,
    starter: Option<bool>,
}

#[derive(Deserialize)]
struct DelayClearRequest {
    species: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveTrainerSavesRequest {
    saves: TrainerSaves,
}

struct HuntAssets {
    scripts: FrozenScripts,
    script_errors: BTreeMap<String, String>,
    seed: Option<(SeedKind, HuntSeedTemplate)>,
    transition: Option<(SeedKind, HuntSeedTemplate)>,
    delay: Option<HuntDelay>,
    regions: HuntOcrRegions,
    existing_seed: Option<(SeedPair64, u64)>,
}

/// 自动测种超时预算（毫秒）：40 眨玩家/宝可梦通常 2–4 分钟，取 10 分钟兜底；
/// 小卡比兽 64 眨（每眨 100–370 帧 @30fps）可达 13 分钟以上，取 20 分钟避免正常测种被误判超时。
const AUTOMATED_CAPTURE_TIMEOUT_MS: u64 = 600_000;
const AUTOMATED_TID_CAPTURE_TIMEOUT_MS: u64 = 1_200_000;

fn automated_capture_timeout_ms(kind: SeedKind) -> u64 {
    if matches!(kind, SeedKind::Tid) {
        AUTOMATED_TID_CAPTURE_TIMEOUT_MS
    } else {
        AUTOMATED_CAPTURE_TIMEOUT_MS
    }
}

impl CoreGateway {
    pub(crate) fn request_automation(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "saves.get" => {
                let _edit = self.automation.edit.lock().unwrap();
                if !payload.as_object().is_some_and(|object| object.is_empty()) {
                    return Err(GatewayError::coded(
                        "CONFIG_INVALID",
                        "saves.get 不接受请求参数。",
                    ));
                }
                self.config
                    .trainer_saves()
                    .map_err(|error| {
                        GatewayError::coded("CONFIG_INVALID", format!("读取玩家存档失败：{error}"))
                    })
                    .and_then(encode)
            }
            "saves.save" => {
                let _edit = self.automation.edit.lock().unwrap();
                validate_trainer_save_layout_request(&payload).map_err(|error| {
                    GatewayError::coded(
                        "CONFIG_INVALID",
                        format!("玩家存档提交失败，原配置未修改。{error}"),
                    )
                })?;
                let request: SaveTrainerSavesRequest = decode(payload).map_err(|error| {
                    GatewayError::coded(
                        "CONFIG_INVALID",
                        format!("玩家存档提交失败，原配置未修改。{error}"),
                    )
                })?;
                self.config
                    .save_trainer_saves(request.saves)
                    .map_err(|error| {
                        GatewayError::coded(
                            "CONFIG_INVALID",
                            format!("玩家存档提交失败，原配置未修改。{error}"),
                        )
                    })
                    .and_then(encode)
            }
            // SPEC-9C: 配置文件拒绝时透出备份与重配提示，前端不得看到裸 Serde 错误。
            "hunt.getConfig" => {
                let _edit = self.automation.edit.lock().unwrap();
                let mut pending = self.config.prepare_hunt(None, []).map_err(config_error)?;
                let store = self.delay_store()?.lock().unwrap();
                Self::resolve_estimates(&mut pending, &store)?;
                encode(pending.config())
            }
            "hunt.saveConfig" => {
                let _edit = self.automation.edit.lock().unwrap();
                let mut pending = if let Some(seconds) = payload.get("calibrationThresholdSec") {
                    // SPEC-26/9C：读取模式与应用阈值共用编辑锁。跨页校准只提交秒数，不能重放旧脚本或旧物种。
                    if [
                        "config",
                        "delayUpdate",
                        "delayUpdates",
                        "starterDelayUpdates",
                    ]
                    .iter()
                    .any(|key| payload.get(key).is_some())
                    {
                        return Err(GatewayError::coded(
                            "CONFIG_INVALID",
                            "校准阈值不能与其他配置更新混用",
                        ));
                    }
                    let seconds = seconds
                        .as_f64()
                        .ok_or_else(|| GatewayError::coded("CONFIG_INVALID", "校准阈值须为秒数"))?;
                    self.config
                        .prepare_hunt(None, [])
                        .and_then(|pending| pending.apply_calibration(seconds))
                        .map_err(config_error)?
                } else if let Some(single) = payload.get("delayUpdate") {
                    if ["config", "delayUpdates", "starterDelayUpdates"]
                        .iter()
                        .any(|k| payload.get(k).is_some())
                    {
                        return Err(config_payload_error(GatewayError::new(
                            "单项 Delay 更新不能混用全量或批量请求",
                        )));
                    }
                    // SPEC-09/9C：物种、模式与策略须按名称提交，不能按数组下标推断要修改的桶。
                    if !single.is_object() {
                        return Err(config_payload_error(GatewayError::new(
                            "定点 Delay 更新格式无效",
                        )));
                    }
                    let update: HuntDelayUpdate =
                        decode(single.clone()).map_err(config_payload_error)?;
                    self.config
                        .prepare_hunt(None, [update])
                        .map_err(config_error)?
                } else {
                    self.hunt_draft(decode_hunt(payload)?)?
                };
                let mut store = self.delay_store()?.lock().unwrap();
                // SPEC-9C/09：先完成所有可能失败的操作，再原子保存。保存与分配估算修订号
                // 不可越过冻结的仓库锁边界；广播本身可在锁外，接收端按修订号识别迟到事件。
                Self::resolve_estimates(&mut pending, &store)?;
                let response = encode(pending.config())?;
                let events = Self::strategy_events(&pending, &store)?;
                pending.commit().map_err(error)?;
                let revision = if events.is_empty() {
                    store.revision()
                } else {
                    store.note_strategy_commit()
                };
                drop(store);
                for mut event in events {
                    event["delayRevision"] = json!(revision);
                    self.emit(event);
                }
                Ok(response)
            }
            "hunt.delaySamples" => self.delay_samples(decode(payload)?),
            "hunt.setDelaySampleExcluded" => self.set_delay_excluded(decode(payload)?),
            "hunt.clearDelaySamples" => self.clear_delay_samples(decode(payload)?),
            "hunt.preflight" => self.hunt_preflight_route(decode_hunt(payload)?, false),
            "hunt.start" => self.hunt_preflight_route(decode_hunt(payload)?, true),
            "tid.getConfig" => encode(self.config.tid().map_err(error)?),
            "tid.saveConfig" | "tid.preflight" | "tid.start" => {
                // SPEC-22/24：在同一编辑锁内判断是否首次建档，三个入口共用全量草稿检查。
                let _edit = self.automation.edit.lock().unwrap();
                let request: TidRequest = decode(payload)?;
                let config = self
                    .config
                    .tid_from_request(request.config)
                    .map_err(|err| {
                        GatewayError::coded(
                            "CONFIG_INVALID",
                            format!("TID 配置提交失败，原配置未修改。{err}"),
                        )
                    })?;
                if command == "tid.saveConfig" {
                    ConfigStore::new(&self.config_dir)
                        .save_tid(config)
                        .map_err(error)?;
                    Ok(Value::Null)
                } else {
                    self.tid_preflight_route(config, request.correlation, command == "tid.start")
                }
            }
            "task.stop" => {
                let id = payload
                    .get("runId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| GatewayError::new("缺少运行编号"))?;
                self.stop_automation(Some(id));
                Ok(Value::Null)
            }
            _ => Err(GatewayError::coded("UNKNOWN_COMMAND", command)),
        }
    }

    fn delay_store(&self) -> Result<&Mutex<DelayStore>, GatewayError> {
        if let Some(store) = self.automation.delay.get() {
            store.lock().unwrap().refresh().map_err(config_error)?;
            return Ok(store);
        }
        let _init = self.automation.delay_init.lock().unwrap();
        if let Some(store) = self.automation.delay.get() {
            store.lock().unwrap().refresh().map_err(config_error)?;
            return Ok(store);
        }
        let store = DelayStore::open(&self.config_dir).map_err(config_error)?;
        Ok(self.automation.delay.get_or_init(|| Mutex::new(store)))
    }

    fn hunt_draft(&self, request: HuntRequest) -> Result<PendingHunt, GatewayError> {
        // SPEC-09/9C：只要带 delayUpdates（含校准阈值时的空列表）就仅使用该列表，
        // 避免同传的旧表覆盖玩家已保存的策略。仅有旧表时仍可首次填入普通空槽。
        let (delays, updates) = match (request.delay_updates, request.starter_delay_updates) {
            (Some(updates), _) => (DraftDelays::Explicit, updates),
            (None, Some(table)) => (
                DraftDelays::LegacyOrdinary,
                table
                    .into_iter()
                    .map(|(species, delay)| HuntDelayUpdate {
                        species,
                        delay,
                        starter: true,
                    })
                    .collect(),
            ),
            (None, None) => (DraftDelays::Legacy, Vec::new()),
        };
        self.config
            .prepare_hunt(Some((request.config, delays)), updates)
            .map_err(config_error)
    }

    fn resolve_estimates(
        pending: &mut PendingHunt,
        store: &DelayStore,
    ) -> Result<(), GatewayError> {
        HuntRecipe::resolve(pending.config()).map_err(error)?;
        pending.refresh_estimates(|species, starter, policy| {
            estimate_delay(store, policy, species, starter).map_err(error)
        })?;
        // 刷新后的 nextEstimate 已是各物种托管桶的真实估算，与预检单独估算的结果一致。
        match Self::starter_update_issue(pending, |_, policy| Ok(policy.next_estimate))? {
            Some(issue) => Err(GatewayError::new(issue)),
            None => Ok(()),
        }
    }

    /// SPEC-08：预检、保存与启动共用的显式托管 Delay 校验，返回首个问题的中文说明。
    /// 只核对玩家本次主动提交的托管槽，按该物种托管桶的真实估算判断 200 帧窗口，
    /// 不信任客户端回显的 nextEstimate。普通策略（包括显式 100）照常保存，
    /// 当前托管目标能否启动由预检的 Delay 检查项另行判断。历史值或普通回退只在启动时拦截。
    fn starter_update_issue(
        pending: &PendingHunt,
        estimate: impl Fn(u32, &HuntDelay) -> Result<u32, GatewayError>,
    ) -> Result<Option<String>, GatewayError> {
        for &(species, starter) in &pending.updated {
            if !starter {
                continue;
            }
            let policy = &pending.config().starter_delays_by_species[&species];
            let recipe = ManagedRecipe::from_species(species)
                .ok_or_else(|| GatewayError::new("当前物种没有可用的托管配方"))?;
            if let Err(failure) = recipe.validate_delay(i64::from(estimate(species, policy)?)) {
                return Ok(Some(format!(
                    "图鉴 {species} 的御三家托管 Delay 更新无效：{}",
                    failure.message
                )));
            }
        }
        Ok(None)
    }

    fn strategy_events(
        pending: &PendingHunt,
        store: &DelayStore,
    ) -> Result<Vec<Value>, GatewayError> {
        let config = pending.config();
        let mut events = Vec::new();
        // SPEC-09：运行物种可能不同于编辑窗口。普通策略还影响没有专属槽的同物种托管任务，
        // 但估算只能读托管桶，不能复制普通样本的结果或把回退写回配置。
        for &(species, starter) in &pending.updated {
            let table = if starter {
                &config.starter_delays_by_species
            } else {
                &config.delays_by_species
            };
            let policy = &table[&species];
            events.push(json!({"type":"delay.estimate","species":species,"starter":starter,"nextEstimate":policy.next_estimate,"reason":"strategy"}));
            if !starter
                && ManagedRecipe::from_species(species).is_some()
                && !config.starter_delays_by_species.contains_key(&species)
            {
                let estimate = estimate_delay(store, policy, species, true).map_err(error)?;
                events.push(json!({"type":"delay.estimate","species":species,"starter":true,"nextEstimate":estimate,"reason":"strategy"}));
            }
        }
        Ok(events)
    }

    fn delay_samples(&self, request: DelayPageRequest) -> Result<Value, GatewayError> {
        validate_hunt_species(request.species, request.starter).map_err(error)?;
        let config = self.config.hunt().map_err(config_error)?;
        let mut delay = request
            .delay
            .unwrap_or_else(|| delay_policy(&config, request.species, request.starter));
        let store = self.delay_store()?.lock().unwrap();
        // SPEC-09：估算和分页观察同一快照。跨页也必须扣除前页用过的有效轮次。
        delay.next_estimate =
            estimate_delay(&store, &delay, request.species, request.starter).map_err(error)?;
        let (total, samples) =
            bdsp_automation::delay::delay_samples(&store, &delay, request.species, request.starter);
        let rows: Vec<_> = samples.skip(request.offset).take(request.limit.unwrap_or(100).clamp(1, 500))
            .map(|(sample,status)| json!({"round":sample.round_number,"observedAt":sample.observed_at.as_deref().unwrap_or_default(),"candidates":sample.candidates,"excluded":sample.excluded,"status":status})).collect();
        Ok(json!({"rows":rows,"total":total,"delay":delay}))
    }

    fn set_delay_excluded(&self, request: DelayExclusionRequest) -> Result<Value, GatewayError> {
        let _edit = self.automation.edit.lock().unwrap();
        let config = self.config.hunt().map_err(config_error)?;
        let active_mode = config.target.species == request.species && config.starter_auto;
        let starter = {
            let mut store = self.delay_store()?.lock().unwrap();
            // 早期前端只有物种和轮号。两桶都有该轮时使用已保存的配方，
            // 若仅一桶存在该轮则使用该桶。新调用方可明确指定模式。
            let starter = request.starter.unwrap_or_else(|| {
                let contains = |starter| {
                    store
                        .mode_samples(
                            request.species,
                            delay_bucket_for_species(request.species, starter),
                        )
                        .iter()
                        .any(|sample| sample.round_number == request.round)
                };
                match (contains(false), contains(true)) {
                    (true, false) => false,
                    (false, true) => true,
                    _ => active_mode,
                }
            });
            if !store
                .set_sample_excluded(
                    request.species,
                    delay_bucket_for_species(request.species, starter),
                    request.round,
                    request.excluded,
                )
                .map_err(error)?
            {
                return Err(GatewayError::coded(
                    "DELAY_SAMPLE_NOT_EDITABLE",
                    "该轮样本已清除或属于只读旧版基线",
                ));
            }
            starter
        };
        self.emit_current_delay(&config, request.species, starter, "excluded");
        Ok(json!({"ok": true}))
    }

    fn clear_delay_samples(&self, request: DelayClearRequest) -> Result<Value, GatewayError> {
        let _edit = self.automation.edit.lock().unwrap();
        let config = self.config.hunt().map_err(config_error)?;
        self.delay_store()?
            .lock()
            .unwrap()
            .clear_species_samples(request.species)
            .map_err(error)?;
        // SPEC-09：按物种清空会同时影响普通和托管两个桶。
        self.emit_current_delay(&config, request.species, false, "cleared");
        if ManagedRecipe::from_species(request.species).is_some() {
            self.emit_current_delay(&config, request.species, true, "cleared");
        }
        Ok(json!({"ok": true}))
    }

    fn emit_current_delay(&self, config: &HuntConfig, species: u32, starter: bool, reason: &str) {
        // SPEC-9C：排除或清空已原子提交，旁路通知失败只能记日志，不能诱导玩家重复提交。
        let result = self.delay_store().and_then(|store| {
            let store = store.lock().unwrap();
            let next = estimate_delay(
                &store,
                &delay_policy(config, species, starter),
                species,
                starter,
            )
            .map_err(error)?;
            Ok((next, store.revision()))
        });
        match result {
            Ok((next, revision))=>self.emit(json!({"type":"delay.estimate","species":species,"starter":starter,"nextEstimate":next,"reason":reason,"delayRevision":revision})),
            Err(e)=>{self.logs.publish(LogMessage::new(wall_ms(),LogLevel::Warn,"app",format!("样本已保存，刷新 Delay 估算失败：{e}")));}
        }
    }

    fn automation_devices(&self) -> PreflightDevices {
        let video = self.frames.generation();
        let controller = self.controller.output();
        PreflightDevices {
            generation: DeviceGeneration {
                video,
                controller: controller.connection_generation,
            },
            video_size: self
                .frames
                .latest(video)
                .ok()
                .map(|frame| (frame.width, frame.height)),
            controller_ready: controller.baud_rate.is_some(),
            ocr_ready: self.ocr.is_some(),
        }
    }

    fn freeze_scripts(
        &self,
        paths: &BTreeMap<String, Option<String>>,
    ) -> (FrozenScripts, BTreeMap<String, String>) {
        let _labels = self.labels.lock_files();
        let repo = self.script_repository();
        let mut scripts = FrozenScripts::new();
        let mut errors = BTreeMap::new();
        let mut layout = None;
        for (slot, path) in paths.iter().filter_map(|(slot, path)| {
            path.as_deref()
                .filter(|path| !path.is_empty())
                .map(|path| (slot, path))
        }) {
            // SPEC-14/31：按实际用途校验，同一文件也可由测种、取名和撞闪分别引用。
            match repo
                .bundle(path)
                .map_err(|err| {
                    // SPEC-05: 跨平台统一缺失脚本提示，避免裸露各系统不同语种的 os error 文案。
                    if err.kind() == std::io::ErrorKind::NotFound {
                        let detail = err.to_string();
                        if detail.contains("找不到") && !detail.contains("os error") {
                            GatewayError::new(detail)
                        } else {
                            GatewayError::new(format!("脚本文件不存在：{path}"))
                        }
                    } else {
                        error(err)
                    }
                })
                .and_then(|bundle| FrozenScript::compile_for_slot(&bundle, slot).map_err(error))
            {
                Ok(script) => {
                    if script.uses_save_layout() {
                        let values = layout.get_or_insert_with(|| {
                            self.active_save_layout()
                                .map_err(|error| error.message.clone())
                        });
                        match values {
                            Ok(values) => {
                                scripts.insert(slot.clone(), script.with_save_layout(values));
                            }
                            Err(reason) => {
                                errors.insert(slot.clone(), reason.clone());
                            }
                        }
                    } else {
                        scripts.insert(slot.clone(), script);
                    }
                }
                Err(reason) => {
                    errors.insert(slot.clone(), reason.message);
                }
            }
        }
        (scripts, errors)
    }

    /// 读取当前活动玩家存档并映射为脚本入口整数。读取在脚本冻结时完成。
    /// SPEC-05：存档损坏只影响声明布局参数的脚本，未声明参数的脚本继续冻结。
    pub(crate) fn active_save_layout(&self) -> Result<Vec<(&'static str, i32)>, GatewayError> {
        let saves = self
            .config
            .trainer_saves()
            .map_err(|error| GatewayError::new(format!("读取玩家存档失败：{error}")))?;
        let active = saves
            .saves
            .iter()
            .find(|save| save.id == saves.active)
            .ok_or_else(|| GatewayError::new("读取玩家存档失败：当前存档不存在。"))?;
        let mut values = Vec::new();
        let direction = |value: SaveLayoutDirection| match value {
            SaveLayoutDirection::Up => 1,
            SaveLayoutDirection::Right => 2,
            SaveLayoutDirection::Down => 3,
            SaveLayoutDirection::Left => 4,
        };
        if let Some(value) = active.layout.rod {
            values.push(("_钓竿方向", direction(value)));
        }
        if let Some(value) = active.layout.bike {
            values.push(("_单车方向", direction(value)));
        }
        if let Some(value) = active.layout.master_ball {
            values.push(("_大师球位置", i32::from(value)));
        }
        Ok(values)
    }

    fn freeze_hunt_scripts(
        &self,
        config: &HuntConfig,
    ) -> (FrozenScripts, BTreeMap<String, String>) {
        let mut paths = config.scripts.clone();
        // SPEC-09: 同步复用过帧和撞闪槽。已删除的历史路径仍可随配置读取，跳过冻结。
        // SPEC-02: 预留为零时不进过场，即使保存过过场脚本也不读取。
        paths.retain(|slot, _| match slot.as_str() {
            "seed" | "advance" | "shiny" | "reverse" | "escape" => true,
            "transition" => config.transition_reserve > 0,
            _ => false,
        });
        self.freeze_scripts(&paths)
    }

    fn freeze_seed(&self, id: &str) -> Result<(SeedKind, HuntSeedTemplate), GatewayError> {
        let resolved = self.resolve_seed(id, false)?;
        let config = resolved.config;
        let region = Rect {
            x: config.roi.x,
            y: config.roi.y,
            width: config.roi.w,
            height: config.roi.h,
        };
        let npc = u8::try_from(config.npc).map_err(error)?;
        let advanced = config.advanced;
        // SPEC-03: 过场后按启动时保存的完整 Timeline 等待，不能重读编辑中的模板。
        // 历史托管的 -1 哨兵只表示禁用固定 NPC 事件，托管走独立时钟。
        let timeline = TimelineConfig {
            npc: u8::try_from(advanced.timeline_npc.max(0)).map_err(error)?,
            pokemon_npc: u8::try_from(advanced.pokemon_npc.max(0)).map_err(error)?,
            white_delay_sec: advanced.time_delay,
            advance_delay: u64::try_from(advanced.advance_delay.max(0)).map_err(error)?,
            advance_delay_2: u64::try_from(advanced.advance_delay2.max(0)).map_err(error)?,
        };
        Ok((
            config.kind,
            HuntSeedTemplate {
                template: resolved.template,
                capture: BlinkCaptureConfig {
                    region,
                    threshold: config.threshold,
                    entry: BlinkEntryMode::Automated,
                    timeout_ms: automated_capture_timeout_ms(config.kind),
                },
                npc,
                one_pk_npc: config.one_pk_npc,
                timeline,
            },
        ))
    }

    fn hunt_preflight_route(
        &self,
        payload: HuntRequest,
        start: bool,
    ) -> Result<Value, GatewayError> {
        let _edit = self.automation.edit.lock().unwrap();
        let devices = self.automation_devices();
        let request = payload.correlation.request(devices.generation);
        let mut pending = self.hunt_draft(payload)?;
        // SPEC-08：预检、资产冻结与实际运行使用一致的配方，不能静默降级。
        let recipe = HuntRecipe::resolve(pending.config()).map_err(error)?;
        let mut effective = pending.config().clone();
        if let Some(managed) = recipe.managed() {
            managed.configure(&mut effective);
        }
        let config = &effective;
        let managed = recipe.is_managed();
        let seed_id = recipe
            .managed()
            .map_or(config.seed_config_id.as_str(), |r| r.spec().seed.0);
        // SPEC-02: 预留为零时走普通过帧，残留过场脚本和模板不读取也不校验。
        let transition_id = (!managed
            && config.transition_reserve > 0
            && config
                .scripts
                .get("transition")
                .and_then(Option::as_deref)
                .is_some_and(|path| !path.trim().is_empty()))
        .then(|| {
            config
                .extra
                .get("transitionConfigId")
                .and_then(Value::as_str)
        })
        .flatten()
        .filter(|id| !id.is_empty());
        let (scripts, script_errors) = if let Some(managed) = recipe.managed() {
            // SPEC-20: 托管和定点共用冻结配置内的录像开关，录像无需加载脚本。
            let mut scripts = FrozenScripts::new();
            let mut failures = BTreeMap::new();
            for (slot, script) in managed_scripts(managed) {
                match script {
                    Ok(script) => {
                        scripts.insert(slot.into(), script);
                    }
                    Err(error) => {
                        failures.insert(slot.into(), error.message);
                    }
                }
            }
            (scripts, failures)
        } else {
            self.freeze_hunt_scripts(config)
        };
        let (delay, delay_update_issue) = {
            let store = self.delay_store()?.lock().unwrap();
            // SPEC-08：启动与保存同样拒绝非法显式更新；预检只估算本次提交的托管槽，
            // 用同一判断标记 Delay 检查项，不刷新无关物种，也不产生任何写入。
            let issue = if start {
                Self::resolve_estimates(&mut pending, &store)?;
                None
            } else {
                Self::starter_update_issue(&pending, |species, policy| {
                    estimate_delay(&store, policy, species, true).map_err(error)
                })?
            };
            let mut delay = delay_policy(config, config.target.species, managed);
            delay.next_estimate =
                estimate_delay(&store, &delay, config.target.species, managed).map_err(error)?;
            (delay, issue)
        };
        let assets = HuntAssets {
            scripts,
            script_errors,
            seed: self.freeze_seed(seed_id).ok(),
            transition: transition_id.and_then(|id| self.freeze_seed(id).ok()),
            delay: Some(delay),
            regions: self.hunt_regions(devices.video_size)?,
            existing_seed: existing_seed(config),
        };
        // SPEC-32: 用同一份提交档案校验独占目标并冻结本次运行，后续保存设置不改本轮候选。
        let profile = TrainerProfile {
            version: match config.profile.version.as_str() {
                "BD" => GameVersion::Bd,
                "SP" => GameVersion::Sp,
                _ => return Err(GatewayError::new("玩家档案版本须为 BD 或 SP。")),
            },
            tid: config.profile.tid,
            sid: config.profile.sid,
        };
        let context = HuntPreflight {
            request: &request,
            devices,
            config,
            version: profile.version,
            template: assets.seed.as_ref().map(template_readiness),
            transition_template: assets.transition.as_ref().map(template_readiness),
            scripts: &assets.scripts,
            estimated_delay: assets
                .delay
                .as_ref()
                .map(|delay| i64::from(delay.next_estimate)),
            delay_update_issue,
            existing_seed: assets.existing_seed,
        };
        let mut result = preflight::hunt_preflight(&context);
        if (assets.scripts.contains_key("reverse")
            || recipe.managed().is_some_and(|r| r.spec().requires_summary))
            && assets.regions.summary.is_none()
        {
            result.items.push(ReadinessCheckItem {
                id: "reverseOcr".into(),
                label: "反查 OCR".into(),
                required: true,
                status: ReadinessCheckStatus::Missing,
                why: "请标定性格、个性和六项能力区域".into(),
                fix: Some("openOcr".into()),
            });
        }
        let wire = preflight_wire(
            &result,
            Some(config),
            None,
            assets.delay.as_ref(),
            &assets.script_errors,
        );
        if !start {
            return Ok(wire);
        }
        require_ready(&result, &assets.script_errors)?;
        self.require_idle_automation()?;
        // SPEC-9C：点击启动只提交一次。回执与保存复用同一候选配置，前端无需先写盘再发起准入。
        let response = encode(pending.config())?;
        // SPEC-LOCK: 在准入前封住手动串口入口，配置冻结等准备步骤也属于控制器独占窗口。
        let controller = self.reserve_automation_controller(devices.generation.controller)?;
        let permit = admission(preflight::prepare_hunt(
            &context,
            &self.arbiter,
            StopPlan::default(),
        ))?;
        let info = RunInfo {
            kind: recipe.kind(),
            start_point: config.start,
            loop_mode: config.loop_mode,
            started_at: wall_ms(),
        };
        let prepared = (|| {
            let rounds = StoreRoundConfigProvider::new(&self.config, self.delay_store()?);
            let first_round = rounds.freeze_first_round(config).map_err(error)?;
            let prepared = HuntPreparation {
                scripts: admitted_scripts(assets.scripts, &result),
                seed: assets
                    .seed
                    .ok_or_else(|| GatewayError::new("缺少测种模板"))?
                    .1,
                transition: assets.transition.map(|(_, template)| template),
                profile,
                first_round,
                existing_seed: assets.existing_seed,
                video_generation: devices.generation.video,
                controller_generation: devices.generation.controller,
                ocr_regions: assets.regions,
            };
            HuntRunFrozen::new(config, prepared).map_err(error)
        })();
        match prepared {
            Ok(frozen) => self.launch_automation(
                permit,
                devices.generation,
                controller,
                info,
                move || pending.commit().map(|_| Some(response)).map_err(error),
                move |gateway, context| {
                    let store = gateway.delay_store().map_err(WorkflowFailure::script)?;
                    let provider = StoreRoundConfigProvider::new(&gateway.config, store);
                    // SPEC-06：准备阶段失败也交给 automation_failed，保护和报告只结算一次。
                    HuntRunner::new(frozen, &provider)
                        .run_admitted(context)
                        .map(|_| ())
                },
            ),
            Err(err) => {
                self.drain_automation_permit(&permit);
                Err(err)
            }
        }
    }

    // SPEC-22：调用方在预检和启动落盘期间持有编辑锁，配置已经完成结构校验。
    fn tid_preflight_route(
        &self,
        config: TidConfig,
        correlation: Correlation,
        start: bool,
    ) -> Result<Value, GatewayError> {
        let devices = self.automation_devices();
        let request = correlation.request(devices.generation);
        let seed = self.freeze_seed(&config.seed_config_id).ok();
        let (scripts, failures) = self.freeze_scripts(&config.scripts);
        // SPEC-24: 启动时只冻结 64 眨测种与取名资产，结果由玩家核对。
        let context = TidPreflight {
            request: &request,
            devices,
            config: &config,
            template: seed.as_ref().map(template_readiness),
            scripts: &scripts,
        };
        let result = preflight::tid_preflight(&context);
        if !start {
            return Ok(preflight_wire(
                &result,
                None,
                Some(&config),
                None,
                &failures,
            ));
        }
        require_ready(&result, &failures)?;
        self.require_idle_automation()?;
        // SPEC-LOCK: 在准入前封住手动串口入口，配置冻结等准备步骤也属于控制器独占窗口。
        let controller = self.reserve_automation_controller(devices.generation.controller)?;
        let permit = admission(preflight::prepare_tid(
            &context,
            &self.arbiter,
            StopPlan::default(),
        ))?;
        let info = RunInfo {
            kind: TaskKind::Tid,
            start_point: config.start,
            loop_mode: config.loop_mode,
            started_at: wall_ms(),
        };
        let prepared = (|| {
            // SPEC-22：冻结和写盘共用去重后的目标池与规范化脚本槽，接管失败时丢弃候选。
            let pending = self.config.prepare_tid(config).map_err(error)?;
            let (_, seed) = seed.ok_or_else(|| GatewayError::new("缺少 TID 测种模板"))?;
            let mut scripts = admitted_scripts(scripts, &result);
            let naming = scripts
                .remove("naming")
                .ok_or_else(|| GatewayError::new("缺少取名脚本"))?;
            let frozen = TidRunFrozen::new(
                pending.config().clone(),
                seed.template,
                seed.capture,
                scripts.remove("seed"),
                naming,
            )
            .map_err(error)?;
            Ok((pending, frozen))
        })();
        match prepared {
            Ok((pending, frozen)) => self.launch_automation(
                permit,
                devices.generation,
                controller,
                info,
                // SPEC-22/9C：与主动保存共用规范化和原子替换，TID 启动回执仍只含 runId。
                move || pending.commit().map(|_| None).map_err(error),
                move |_, context| TidRunner.run_admitted(context, &frozen).map(|_| ()),
            ),
            Err(err) => {
                self.drain_automation_permit(&permit);
                Err(err)
            }
        }
    }

    fn ocr_pixels(
        &self,
        size: Option<(u32, u32)>,
    ) -> Result<BTreeMap<String, RectPx>, GatewayError> {
        let Some((width, height)) = size else {
            return Ok(BTreeMap::new());
        };
        Ok(self
            .config
            .ocr_regions(Some((width, height)))
            .map_err(error)?
            .into_iter()
            .filter_map(|(name, region)| {
                let r = region.rect;
                (r.w > 0 && r.h > 0).then_some((
                    name,
                    RectPx {
                        x: r.x,
                        y: r.y,
                        w: r.w,
                        h: r.h,
                    },
                ))
            })
            .collect())
    }

    fn hunt_regions(&self, size: Option<(u32, u32)>) -> Result<HuntOcrRegions, GatewayError> {
        let pixels = self.ocr_pixels(size)?;
        let summary = (|| {
            let line = |name| {
                pixels.get(name).copied().map(|region| TextRegion {
                    region,
                    ink: TextInk::Red,
                })
            };
            let notes = NotesRegions {
                panel: None,
                nature: Some(line("nature")?),
                characteristic: Some(line("characteristic")?),
            };
            Some(SummaryRegions {
                notes,
                stats: [
                    *pixels.get("hp")?,
                    *pixels.get("atk")?,
                    *pixels.get("def")?,
                    *pixels.get("spa")?,
                    *pixels.get("spd")?,
                    *pixels.get("spe")?,
                ],
                ability: None,
                gender: None,
                shiny_mark: None,
            })
        })();
        Ok(HuntOcrRegions {
            dialog: pixels.get("shinyDialog").copied(),
            starter_battle: pixels.get("starterBattle").copied(),
            summary,
        })
    }

    fn require_idle_automation(&self) -> Result<(), GatewayError> {
        if self.automation.active.lock().unwrap().is_some() || self.stopping() {
            return Err(GatewayError::coded("RUN_BUSY", "自动化仍在运行或收尾"));
        }
        Ok(())
    }

    fn launch_automation(
        &self,
        permit: RunPermit,
        generation: DeviceGeneration,
        controller: ControllerPort,
        info: RunInfo,
        commit: impl FnOnce() -> Result<Option<Value>, GatewayError>,
        run: impl FnOnce(&CoreGateway, &AutomationContext<'_>) -> Result<(), WorkflowFailure>
        + Send
        + 'static,
    ) -> Result<Value, GatewayError> {
        if let Err(err) = self.takeover() {
            self.drain_automation_permit(&permit);
            return Err(err);
        }
        let id = permit.run_id().to_owned();
        let gateway = self.clone();
        let worker_permit = permit.clone();
        let (begin, starting) = std::sync::mpsc::sync_channel(1);
        if let Err(err) = self.spawn("automation-run", move || {
            // SPEC-LOCK：提交后才移交控制器，写盘失败时线程不持有预留，也不能发键。
            let Ok(worker_controller) = starting.recv() else {
                return;
            };
            let generation_now = || gateway.frames.generation();
            let frames: Arc<dyn FrameHub> = gateway.frames.clone();
            let context = AutomationContext {
                permit: &worker_permit,
                slot: &gateway.arbiter,
                clock: &gateway.clock,
                wall_now_ms: &wall_ms,
                frame_hub: &frames,
                video_generation: &generation_now,
                expected_video_gen: generation.video,
                controller: &worker_controller,
                expected_controller_gen: generation.controller,
                ocr: gateway.ocr.as_ref(),
                ledger: &gateway.ledger,
                sink: &gateway,
                // SPEC-03: 回放需在业务建立等待期限后推进虚拟时钟。正式宿主保留原可取消等待。
                sleeper: gateway.automation_sleeper.as_deref(),
            };
            match catch_unwind(AssertUnwindSafe(|| run(&gateway, &context))) {
                Ok(Ok(())) => {}
                Ok(Err(err)) => gateway.automation_failed(&context, err),
                Err(_) => gateway
                    .automation_failed(&context, WorkflowFailure::script("自动化工作线程异常终止")),
            }
            gateway.drain_automation_permit(&worker_permit);
            // SPEC-LOCK: 保活、保护和停机排空均已完成，才能允许玩家重新接管。
            drop(worker_controller);
            gateway.automation.active.lock().unwrap().take();
            gateway.sync_activity();
        }) {
            self.drain_automation_permit(&permit);
            // SPEC-LOCK：由 request 在本函数返回、局部控制器预留释放后统一广播空闲状态。
            return Err(err);
        }
        // SPEC-LOCK/22/9C：接管期间可能紧停、关窗或更换设备。与紧停共用提交边界，
        // 在此之前取消则保留原件，此后紧停按已获准的任务处理，不能撤回已保存的设置。
        let mut active = self.automation.active.lock().unwrap();
        // SPEC-06：这里只拦截设备换代和控制器断线。同代采集卡硬故障必须由运行器
        // 在准备阶段执行归中、退 HOME 和通知，不能把取不到新帧当成普通预检失败。
        let output = controller.output();
        let result = if self.closing() {
            Err(GatewayError::coded("SHUTTING_DOWN", "业务入口正在排空"))
        } else if permit.cancel_token().is_cancelled() {
            Err(GatewayError::new("已取消自动任务启动，原配置未修改"))
        } else if self.frames.generation() != generation.video
            || output.connection_generation != generation.controller
            || output.baud_rate.is_none()
        {
            Err(GatewayError::coded(
                "PREFLIGHT_BLOCKED",
                "启动时设备已断开或切换，原配置未修改",
            ))
        } else {
            commit()
        };
        let mut receipt = json!({"runId":id});
        match result {
            Ok(Some(config)) => receipt["config"] = config,
            Ok(None) => {}
            Err(err) => {
                drop(active);
                drop(begin);
                self.drain_automation_permit(&permit);
                return Err(err);
            }
        }
        *active = Some((permit, info.kind));
        self.on_event(WorkflowEvent::RunPreparing {
            run_id: id,
            kind: info.kind,
            start_point: info.start_point,
            loop_mode: info.loop_mode,
            started_at: info.started_at,
            video_gen: generation.video,
            controller_gen: generation.controller,
        });
        drop(active);
        let _ = begin.send(controller);
        Ok(receipt)
    }

    fn drain_automation_permit(&self, permit: &RunPermit) {
        let deadline = Instant::now() + STOP_TIMEOUT;
        // 运行器与脚本租约自身归中。这里的兜底排空不追加串口报文，避免覆盖保护停机现场。
        if let Some(ticket) = self.arbiter.request_stop(permit, deadline) {
            ticket.wait_until(deadline);
        }
    }

    fn automation_failed(&self, context: &AutomationContext<'_>, failure: WorkflowFailure) {
        let run_id = context.permit.run_id();
        let snapshot = self.ledger.snapshot();
        if snapshot
            .last_terminal()
            .is_some_and(|event| event.report.key.run_id == run_id)
        {
            return;
        }
        let stopped = matches!(failure.code, StopCode::User | StopCode::UserStopped);
        if !stopped {
            self.logs.publish(LogMessage::new(
                wall_ms(),
                LogLevel::Error,
                "app",
                failure.to_string(),
            ));
            self.emit(json!({"type":"notice", "tone":"error", "text":failure.to_string()}));
        }
        let active = snapshot
            .active()
            .filter(|round| round.summary.key.run_id == run_id);
        let key = active.map_or_else(
            || RoundKey::new(run_id, 0),
            |round| round.summary.key.clone(),
        );
        let mut report = StopReport {
            key: key.clone(),
            phase: active.map_or(Phase::Idle, |round| round.phase),
            code: failure.code,
            title: if stopped {
                "运行已停止"
            } else {
                "运行异常结束"
            }
            .into(),
            detail: failure.message,
            evidence: Vec::new(),
            candidate_ids: Vec::new(),
            suggestions: Vec::new(),
            outcome: None,
            inputs_stopped: None,
            controller_neutral: None,
            candidate_refs: Vec::new(),
            frame_preserved: None,
            frame_path: None,
        };
        if active.is_some() {
            let outcome = match failure.code {
                StopCode::User | StopCode::UserStopped => RoundOutcome::UserStopped,
                StopCode::DeviceLost => RoundOutcome::DeviceLost,
                _ => RoundOutcome::ScriptError,
            };
            if context.finish_run(&key, outcome, report.clone()).is_ok() {
                return;
            }
        }
        // SPEC-06：第 0 轮没有账本终态。先完成一次保护，再由同一份报告生成通知和弹窗。
        context.abort_with_report(&mut report);
        if report.code == StopCode::DeviceLost {
            self.dispatch_preparation_device_fault(&report);
        }
        self.on_event(WorkflowEvent::RunStopped {
            report: Arc::new(report),
        });
    }

    pub(crate) fn automation_kind(&self) -> Option<TaskKind> {
        self.automation
            .active
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, kind)| *kind)
    }

    pub(crate) fn automation_active(&self) -> bool {
        self.automation.active.lock().unwrap().is_some()
    }

    pub(crate) fn stop_automation_current(&self) {
        self.stop_automation(None);
    }

    fn stop_automation(&self, id: Option<&str>) {
        let active = self.automation.active.lock().unwrap();
        // SPEC-LOCK：接管期间运行槽已经进入 Preparing，前端还没有 runId。仅无编号的
        // 紧停或设备断开可取消该槽，迟到的某次 task.stop 不得取消下一次启动。
        if active.is_none() && id.is_none() {
            self.arbiter
                .request_stop_current(Instant::now() + STOP_TIMEOUT);
            return;
        }
        let permit = active.as_ref().map(|(permit, _)| permit.clone());
        drop(active);
        if let Some(permit) = permit.filter(|permit| id.is_none_or(|id| permit.run_id() == id)) {
            self.on_event(WorkflowEvent::RunStopping {
                run_id: permit.run_id().to_owned(),
                by_user: true,
            });
            self.arbiter
                .request_stop(&permit, Instant::now() + STOP_TIMEOUT);
            self.sync_activity();
        }
    }
}

fn validate_trainer_save_layout_request(payload: &Value) -> Result<(), GatewayError> {
    let Some(saves) = payload.get("saves").and_then(Value::as_object) else {
        return Ok(());
    };
    let Some(entries) = saves.get("saves").and_then(Value::as_array) else {
        return Ok(());
    };
    for entry in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        match entry.get("layout") {
            Some(Value::Object(_)) => {}
            Some(_) => return Err(GatewayError::new("每个玩家存档的 layout 必须是对象。")),
            None => return Err(GatewayError::new("每个玩家存档都必须提供 layout。")),
        }
    }
    Ok(())
}

fn decode_hunt(payload: Value) -> Result<HuntRequest, GatewayError> {
    // SPEC-9C：显式空数组表示没有编辑，null 和混用的单项载荷均不能当成缺省兼容请求。
    if payload.get("delayUpdate").is_some()
        // SPEC-09：批量列表中任一更新形状错误，整次请求都在冻结和修订号分配之前拒绝。
        || payload.get("delayUpdates").is_some_and(|u| {
            !u.as_array().is_some_and(|items| items.iter().all(Value::is_object))
        })
        || payload
            .get("starterDelayUpdates")
            .is_some_and(|u| !u.is_object())
    {
        return Err(config_payload_error(GatewayError::new(
            "定点 Delay 更新格式无效",
        )));
    }
    decode(payload).map_err(config_payload_error)
}

fn error(cause: impl std::fmt::Display) -> GatewayError {
    GatewayError::from_error(cause)
}

fn config_error(cause: impl std::fmt::Display) -> GatewayError {
    let message = cause.to_string();
    // SPEC-9C：残缺或类型错误的请求草稿与磁盘文件无关，不能提示玩家备份并重建原配置。
    if message.contains(HUNT_REQUEST_REJECTED) {
        return GatewayError {
            message,
            code: Some("CONFIG_INVALID".into()),
            limit: None,
            view_total: None,
            guidance: Some("请重新打开定点页面读取当前配置后再提交。".into()),
        };
    }
    GatewayError {
        message: if message.contains("备份") && message.contains("重新配置") {
            message
        } else {
            format!("定点配置读取失败，请先备份原文件后重新配置：{message}")
        },
        code: Some("CONFIG_INVALID".into()),
        limit: None,
        view_total: None,
        guidance: None,
    }
}

fn config_payload_error(cause: GatewayError) -> GatewayError {
    // SPEC-9C：请求在读取原件前已被拒绝。不能误报文件损坏，诱导玩家重建可用配置。
    config_error(format!("{}，{HUNT_REQUEST_REJECTED}。", cause.message))
}

fn managed_scripts(
    recipe: ManagedRecipe,
) -> impl Iterator<Item = (&'static str, Result<FrozenScript, WorkflowFailure>)> {
    // SPEC-08/31：按配方的实际槽位冻结随包资源，用户脚本目录里的同名文件不能覆盖内置动作。
    recipe.spec().scripts.iter().map(move |&(slot, text)| {
        let bundle = ScriptBundle::standalone(
            format!("__builtin__/{}/{slot}.ecs", recipe.spec().resource_dir),
            text,
        );
        (slot, FrozenScript::compile_for_slot(&bundle, slot))
    })
}

fn existing_seed(config: &HuntConfig) -> Option<(SeedPair64, u64)> {
    let seed = config.extra.get("existingSeed")?;
    let word = |name| {
        let text = seed.get(name)?.as_str()?.trim();
        u64::from_str_radix(
            text.strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text),
            16,
        )
        .ok()
    };
    let (s0, s1) = (word("seed0")?, word("seed1")?);
    (s0 != 0 || s1 != 0).then_some((SeedPair64(s0, s1), seed.get("adv")?.as_u64()?))
}

fn template_readiness((kind, template): &(SeedKind, HuntSeedTemplate)) -> TemplateReadiness<'_> {
    TemplateReadiness {
        kind: *kind,
        template: &template.template,
        capture: template.capture,
    }
}

fn script_asset_slot(id: &str) -> &str {
    match id {
        "tidSeed" => "seed",
        "tidNaming" => "naming",
        _ => id,
    }
}

// SPEC-01/10/13：两种运行器均根据冻结副本中是否有测种脚本决定能否重开。
// 可选槽缺少 OCR 时保留首轮和磁盘选择，不能在下一轮先发脚本按键再报错。
fn admitted_scripts(mut scripts: FrozenScripts, result: &PreflightResult) -> FrozenScripts {
    if result.items.iter().any(|item| {
        script_asset_slot(&item.id) == "seed" && item.status == ReadinessCheckStatus::Warn
    }) {
        scripts.remove("seed");
    }
    scripts
}

fn require_ready(
    result: &PreflightResult,
    failures: &BTreeMap<String, String>,
) -> Result<(), GatewayError> {
    if result.ready() {
        Ok(())
    } else {
        Err(missing_required(&result.items, failures))
    }
}

fn missing_required(
    items: &[ReadinessCheckItem],
    failures: &BTreeMap<String, String>,
) -> GatewayError {
    let details = items
        .iter()
        .filter(|item| item.required && item.status == ReadinessCheckStatus::Missing)
        .map(|item| {
            // SPEC-24 / 实机审查 #7: 启动门禁复用脚本预检的具体资源错误，玩家可直接定位坏标签。
            let reason = failures
                .get(script_asset_slot(&item.id))
                .unwrap_or(&item.why);
            format!("{}：{reason}", item.label)
        })
        .collect::<Vec<_>>()
        .join("；");
    GatewayError::coded("PREFLIGHT_BLOCKED", details)
}

fn admission(decision: ReadinessDecision) -> Result<RunPermit, GatewayError> {
    decision.admission.map_err(|rejection| match rejection {
        arbiter::ReadinessRejection::MissingRequired => {
            missing_required(&decision.items, &BTreeMap::new())
        }
        arbiter::ReadinessRejection::Admission(err) => {
            GatewayError::coded("RUN_BUSY", format!("无法取得自动化槽位：{err:?}"))
        }
    })
}

fn preflight_wire(
    result: &PreflightResult,
    hunt: Option<&HuntConfig>,
    tid: Option<&TidConfig>,
    delay: Option<&HuntDelay>,
    failures: &BTreeMap<String, String>,
) -> Value {
    let spec = hunt
        .and_then(|config| HuntRecipe::resolve(config).ok())
        .and_then(HuntRecipe::managed)
        .map(|r| r.spec());
    let items: Vec<_> = result.items.iter().map(|item| {
        let id = item.id.as_str();
        let group = match id {
            "video" | "easycon" | "deviceGeneration" => "device",
            "seedConfig" | "transitionConfig" | "existingSeed" => "seed",
            "ocr" | "reverseOcr" => "ocr",
            "seed" | "tidSeed" | "tidNaming" | "advance" | "shiny" | "reverse" | "transition" | "escape" => "script",
            id if spec.is_some_and(|r|r.script_check.0==id)=>"script",
            _ => "target",
        };
        let mut row = json!({"id": id, "group": group, "label": item.label, "required": item.required, "status": item.status, "why": item.why});
        if let Some(reason) = failures.get(script_asset_slot(id)) { row["detail"] = json!(reason); }
        if id == "delay" && let Some(delay) = delay { row["delay"] = json!(delay); }
        let fix = match id {
            "video" => Some(json!({"kind": "connectVideo"})),
            "easycon" => Some(json!({"kind": "connectEasyCon"})),
            "seedConfig" => hunt.map(|config| spec.map_or(config.seed_config_id.as_str(),|spec|spec.seed.0)).or_else(|| tid.map(|config| config.seed_config_id.as_str())).map(|id| json!({"kind":"editSeedConfig", "configId": id})),
            "transitionConfig" => hunt.and_then(|config| config.extra.get("transitionConfigId")).map(|id| json!({"kind":"editSeedConfig", "configId": id})),
            "existingSeed" => Some(json!({"kind":"enterSeed"})),
            "target" | "targets" => Some(json!({"kind":"addTarget"})),
            "ocr" | "reverseOcr" => Some(json!({"kind":"openOcr"})),
            id if spec.is_some_and(|r|r.script_check.0==id)=>None,
            slot if spec.is_some_and(|spec|spec.scripts.iter().any(|(key,_)|*key==slot))=>None,
            slot if group == "script" => Some(json!({"kind":"pickScript", "slot":slot})),
            _ => None,
        };
        if item.status != ReadinessCheckStatus::Ok && let Some(fix) = fix { row["fix"] = fix; }
        row
    }).collect();
    let mut projection = json!({"items": items});
    if let Some(id) = &result.request_id {
        projection["requestId"] = json!(id);
    }
    if let Some(revision) = result.config_revision {
        projection["configRevision"] = json!(revision);
    }
    if let Some(generation) = result.device_generation {
        projection["deviceGeneration"] =
            json!({"video": generation.video, "controller": generation.controller});
    }
    projection
}

impl AutomationSink for CoreGateway {
    fn on_seed_captured(&self, seed: SeedPair64, kind: TaskKind) {
        // SPEC-15: 三个自动入口与手动测种、试测共享同一个存储和广播事件。
        let source = match kind {
            TaskKind::Hunt => "hunt",
            TaskKind::Starter => "starter",
            TaskKind::Tid => "tid",
        };
        self.record_last_successful_seed(seed, source);
    }

    fn on_blink_sample(&self, video_gen: u64, sample: Option<BlinkSample>) {
        match sample {
            Some(sample) => self.publish_blink_sample(video_gen, None, sample),
            None => self.clear_blink_sample(Some(video_gen)),
        }
    }

    fn on_event(&self, event: WorkflowEvent) {
        let wire = match event {
            WorkflowEvent::RunPreparing {
                run_id,
                kind,
                start_point,
                loop_mode,
                started_at,
                video_gen,
                controller_gen,
            } => {
                json!({"type":"run.preparing", "runId":run_id, "kind":kind, "startPoint":start_point, "loop":loop_mode, "startedAt":started_at, "deviceGeneration":{"video":video_gen,"controller":controller_gen}})
            }
            WorkflowEvent::RunStarted {
                run_id,
                kind,
                start_point,
                loop_mode,
                started_at,
            } => {
                json!({"type":"run.started", "runId":run_id, "kind":kind, "startPoint":start_point, "loop":loop_mode, "startedAt":started_at})
            }
            WorkflowEvent::RoundStarted { summary } => {
                json!({"type":"round.started", "summary":round_summary_wire(&summary)})
            }
            WorkflowEvent::RoundUpdated { summary } => {
                json!({"type":"round.updated", "summary":round_summary_wire(&summary)})
            }
            WorkflowEvent::PhaseChanged {
                key,
                phase,
                label,
                attempt,
                of,
            } => {
                let mut event = json!({"type":"phase", "runId":key.run_id, "round":key.round, "phase":phase, "label":label});
                if let Some(attempt) = attempt {
                    event["attempt"] = json!(attempt);
                }
                if let Some(of) = of {
                    event["of"] = json!(of);
                }
                event
            }
            WorkflowEvent::CaptureProgress {
                key,
                done,
                total,
                mode,
            } => {
                json!({"type":"capture.progress", "runId":key.run_id, "round":key.round, "done":done, "total":total, "mode":match mode { CaptureWireMode::Seed=>"seed", CaptureWireMode::Tid=>"tid", CaptureWireMode::Correction=>"correction" }})
            }
            WorkflowEvent::SearchSnapshotPublished { snapshot } => {
                // 保持与前端 SearchSnapshot 契约及 legacy 回退同构：始终携带 seed 对象与 searchId，
                // 同时保留顶层 seed0/seed1 兼容已有消费者，避免轮次记录读取 snapshot.seed.seed0 崩溃。
                let mut seed_obj = json!({});
                let mut wire = json!({"runId":snapshot.run_id, "round":snapshot.round, "snapshotId":snapshot.snapshot_id, "searchId":snapshot.snapshot_id, "seedEpoch":snapshot.seed_epoch,
                    "kind":match snapshot.kind { SearchSnapshotKind::Initial=>"initial", SearchSnapshotKind::Refilter=>"refilter", SearchSnapshotKind::Reseed=>"reseed", SearchSnapshotKind::Legacy=>"legacy" },
                    "createdAt":snapshot.created_at, "status":snapshot.status, "rawCount":snapshot.raw_count, "reachableCount":snapshot.reachable_count});
                if let Some(reason) = snapshot.reason {
                    wire["reason"] = json!(reason);
                }
                if let Some(parent) = snapshot.parent_snapshot_id {
                    wire["parentSnapshotId"] = json!(parent);
                }
                for (field, input) in [("seed0", snapshot.seed0), ("seed1", snapshot.seed1)] {
                    if let Some(raw) = input {
                        let normalized = u64::from_str_radix(&raw, 16)
                            .map(|value| format!("{value:016X}"))
                            .unwrap_or(raw);
                        wire[field] = json!(normalized);
                        seed_obj[field] = json!(normalized);
                    }
                }
                wire["seed"] = seed_obj;
                if let Some(id) = snapshot.locked_row_id {
                    wire["lockedRowId"] = json!(id);
                }
                if let Some(adv) = snapshot.locked_adv {
                    wire["lockedAdv"] = json!(adv);
                }
                self.remember_search(
                    &snapshot.snapshot_id,
                    &snapshot.run_id,
                    snapshot.round,
                    wire.clone(),
                );
                json!({"type":"search.snapshot", "snapshot":wire})
            }
            WorkflowEvent::TargetLocked {
                key,
                candidate,
                researched,
                snapshot_id,
            } => {
                json!({"type":"target.locked", "runId":key.run_id, "round":key.round, "candidate":candidate_wire(&candidate), "researched":researched, "snapshotId":snapshot_id})
            }
            WorkflowEvent::TargetCleared { key } => {
                json!({"type":"target.cleared", "runId":key.run_id, "round":key.round})
            }
            WorkflowEvent::ProgressUpdated { progress } => {
                json!({"type":"progress", "progress":progress_wire(&progress)})
            }
            WorkflowEvent::ProgressCleared { run_id } => {
                json!({"type":"progress.clear", "runId":run_id})
            }
            WorkflowEvent::TimelineAppended { item } => {
                json!({"type":"timeline", "item":timeline_wire(&item)})
            }
            WorkflowEvent::NamingFinished { result } => {
                let wire = json!({"runId":result.run_id, "round":result.round, "targetTid":result.target_tid, "targetAdv":result.target_adv,
                    "triggerAdv":result.trigger_adv, "actualAdv":result.actual_adv, "waitedMs":result.waited_ms,
                    "status":match result.status { NamingStatus::Done=>"done", NamingStatus::SkippedLate=>"skippedLate", NamingStatus::Failed=>"failed" }});
                json!({"type":"naming.result", "result":wire})
            }
            WorkflowEvent::TidRowsPublished {
                key,
                total,
                matches,
            } => {
                self.remember_tid_targets(&key, &matches);
                json!({"type":"tid.rows", "runId":key.run_id, "round":key.round, "total":total, "matches":matches})
            }
            WorkflowEvent::DelayEstimateChanged {
                species,
                starter,
                next_estimate,
                delay_revision,
                reason,
            } => {
                json!({"type":"delay.estimate", "species":species, "starter":starter, "nextEstimate":next_estimate, "reason":reason, "delayRevision":delay_revision})
            }
            WorkflowEvent::RunStopping { run_id, by_user } => {
                json!({"type":"run.stopping", "runId":run_id, "by":if by_user {"user"} else {"system"}})
            }
            WorkflowEvent::RunReleasing { run_id } => {
                json!({"type":"run.releasing", "runId":run_id})
            }
            WorkflowEvent::RunStopped { report } => {
                // 任意停机路径兜底清理自动测种/校正覆盖层，防止画面残留识别框。
                self.clear_blink_sample(None);
                json!({"type":"run.stopped", "report":stop_report_wire(&report)})
            }
        };
        let activity = matches!(
            wire["type"].as_str(),
            Some(
                "run.preparing" | "run.started" | "run.stopping" | "run.releasing" | "run.stopped"
            )
        );
        self.emit(wire);
        if activity {
            self.sync_activity();
        }
    }

    fn on_script_output(
        &self,
        alert: bool,
        message: &str,
        location: &ecs_runtime::ScriptLocation,
        key: Option<&RoundKey>,
    ) {
        self.publish_script_output(alert, message, location, key);
    }

    fn on_log(
        &self,
        _phase: Phase,
        source: &'static str,
        key: Option<&RoundKey>,
        level: AutomationLogLevel,
        text: String,
    ) {
        let level = match level {
            AutomationLogLevel::Debug => LogLevel::Debug,
            AutomationLogLevel::Info => LogLevel::Info,
            AutomationLogLevel::Warn => LogLevel::Warn,
        };
        let mut message = LogMessage::new(wall_ms(), level, source, text);
        if let Some(key) = key {
            message.run_id = Some(key.run_id.clone());
            message.round = Some(key.round);
        }
        self.logs.publish(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparation_failure_and_cancel_publish_round_zero_before_reconnect() {
        // SPEC-LOCK/LOOP：准备事件已发、尚无轮次时，玩家取消和工作线程失败都要结束页面忙碌态。
        // 直接在网关放行的工作线程内触发，避免在启动回执后抢时间而误测到第一轮。
        for cancel in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let core =
                CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
            let serial = controller_port::MockEasyConTransport::new();
            core.controller_port()
                .connect_with("COM17", Box::new(serial.clone()))
                .unwrap();
            let rx = core.subscribe_events();
            let generation = core.automation_devices().generation;
            let controller = core
                .reserve_automation_controller(generation.controller)
                .unwrap();
            let permit = arbiter::ReadinessChecker::default()
                .check_and_prepare(&(), &core.arbiter, StopPlan::default())
                .admission
                .unwrap();
            let config = TidConfig::default();
            let receipt = core
                .launch_automation(
                    permit,
                    generation,
                    controller,
                    RunInfo {
                        kind: TaskKind::Tid,
                        start_point: config.start,
                        loop_mode: config.loop_mode,
                        started_at: wall_ms(),
                    },
                    || Ok(None),
                    move |gateway, context| {
                        if cancel {
                            gateway
                                .request("task.stop", json!({"runId":context.permit.run_id()}))
                                .unwrap();
                            context.check()
                        } else {
                            Err(WorkflowFailure::script("首轮前准备失败"))
                        }
                    },
                )
                .unwrap();
            let deadline = Instant::now() + STOP_TIMEOUT;
            while core.automation_active() {
                assert!(Instant::now() < deadline, "首轮前未完成收尾");
                std::thread::yield_now();
            }
            let live: Vec<_> = rx.try_iter().map(|e| e.event).collect();
            for events in [live, core.snapshot_bundle().events] {
                // SPEC-LOCK：重连仍须先知道是哪次准备，再收到唯一的第 0 轮报告，不能伪造第 1 轮。
                let transitions: Vec<_> = events
                    .iter()
                    .filter(|e| {
                        matches!(
                            e["type"].as_str(),
                            Some("run.preparing" | "run.started" | "round.started" | "run.stopped")
                        )
                    })
                    .collect();
                assert_eq!(transitions.len(), 2, "{transitions:?}");
                assert_eq!(transitions[0]["type"], "run.preparing");
                assert_eq!(transitions[0]["runId"], receipt["runId"]);
                assert_eq!(transitions[1]["type"], "run.stopped");
                let report = &transitions[1]["report"];
                assert_eq!(report["runId"], receipt["runId"]);
                assert_eq!(report["round"], 0);
                assert_eq!(
                    report["code"],
                    if cancel { "userStopped" } else { "scriptError" }
                );
            }
            assert!(!core.controller_port().output().input_locked());
            assert!(
                serial
                    .reports()
                    .iter()
                    .all(|r| *r == controller_port::SwitchReport::NEUTRAL)
            );
            core.shutdown_drain().unwrap();
        }
    }

    #[test]
    fn hunt_freeze_uses_six_current_slots_even_with_legacy_sync_paths() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        std::fs::write(scripts_dir.join("valid.txt"), "A 20").unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), &scripts_dir)).unwrap();
        let store = dir.path().join("automation");
        std::fs::create_dir_all(&store).unwrap();
        // SPEC-09: 历史路径可能仍存在、已删除或留空，六槽冻结与诊断不依赖它们。
        for legacy in [Some("deleted.txt"), Some("valid.txt"), None] {
            let raw = json!({"starterShinyThresholdSec":5.0, "starterDelaysBySpecies":{}, "transitionReserve":1, "scripts":{
                "seed":"valid.txt", "advance":"valid.txt", "shiny":"valid.txt",
                "transition":"valid.txt", "reverse":"valid.txt", "escape":"missing.txt",
                "sync_switch":legacy, "sync_shiny":legacy, "naming":"valid.txt"
            }});
            std::fs::write(store.join("hunt.json"), raw.to_string()).unwrap();
            let config = core.config.hunt().unwrap();
            assert_eq!(config.scripts["sync_switch"].as_deref(), legacy);
            assert_eq!(config.scripts["sync_shiny"].as_deref(), legacy);
            let (scripts, failures) = core.freeze_hunt_scripts(&config);
            assert_eq!(
                scripts.keys().map(String::as_str).collect::<Vec<_>>(),
                ["advance", "reverse", "seed", "shiny", "transition"]
            );
            assert_eq!(
                failures.keys().map(String::as_str).collect::<Vec<_>>(),
                ["escape"]
            );
        }
    }

    #[test]
    fn gateway_starter_fallback_tracks_normal_delay_without_persisting_estimate() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), &scripts_dir)).unwrap();
        let fixed = |base| {
            json!({
                "strategy": "fixed",
                "base": base,
                "nextEstimate": base,
                "window": 5
            })
        };
        let mut config = core.request("hunt.getConfig", json!({})).unwrap();
        config["delay"] = fixed(72);
        config["delaysBySpecies"] = json!({"387": fixed(72)});
        core.request(
            "hunt.saveConfig",
            json!({
                "config": config,
                "delayUpdates": [{"species": 387, "starter": false, "delay": fixed(72)}]
            }),
        )
        .unwrap();

        // 首次开启托管时没有专属策略，返回值不得把 72 固化到 starterDelaysBySpecies。
        config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(true);
        let starter = core
            .request("hunt.saveConfig", json!({"config": config}))
            .unwrap();
        assert!(starter["starterDelaysBySpecies"].get("387").is_none());

        // 切回普通模式显式保存 74，再次开启托管应动态回退到 74。
        config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(false);
        config["delay"] = fixed(74);
        config["delaysBySpecies"]["387"] = fixed(74);
        core.request(
            "hunt.saveConfig",
            json!({
                "config": config,
                "delayUpdates": [{"species": 387, "starter": false, "delay": fixed(74)}]
            }),
        )
        .unwrap();
        config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(true);
        let starter = core
            .request("hunt.saveConfig", json!({"config": config}))
            .unwrap();
        assert_eq!(starter["delay"]["base"], 74);
        assert!(starter["starterDelaysBySpecies"].get("387").is_none());

        let persisted: Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("automation/hunt.json")).unwrap(),
        )
        .unwrap();
        assert!(persisted["starterDelaysBySpecies"].get("387").is_none());
    }

    #[test]
    fn save_config_rejects_bad_delay_store_before_writing_hunt_file() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        std::fs::create_dir_all(scripts_dir.clone()).unwrap();
        let automation = dir.path().join("automation");
        std::fs::create_dir_all(&automation).unwrap();
        let original = json!({
            "target": {"species": 387, "groups": [{"shiny": "either"}]},
            "starterAuto": false,
            "shinyThresholdSec": 4.0,
            "starterShinyThresholdSec": 5.0,
            "starterDelaysBySpecies": {}
        });
        let hunt_path = automation.join("hunt.json");
        std::fs::write(&hunt_path, serde_json::to_vec(&original).unwrap()).unwrap();
        let before = std::fs::read(&hunt_path).unwrap();
        // SPEC-9C: 不支持的校准库版本应在配置提交前失败，不能先改判闪阈值。
        std::fs::write(
            automation.join("delay-samples-v1.json"),
            br#"{"version":2,"legacy_baselines":{},"modes":{}}"#,
        )
        .unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), &scripts_dir)).unwrap();
        // 已有文件时全量草稿须含契约必填字段（SPEC-32/9C），这里只让校准库版本成为唯一问题。
        let mut config = serde_json::to_value(HuntConfig::default()).unwrap();
        config["shinyThresholdSec"] = json!(7.5);
        let result = core.request("hunt.saveConfig", json!({ "config": config }));
        let error = result.unwrap_err();
        assert!(
            error.message.contains("Delay 校准库版本"),
            "{}",
            error.message
        );
        assert_eq!(std::fs::read(&hunt_path).unwrap(), before);
    }

    #[test]
    fn save_config_rejects_invalid_starter_delay_before_overwriting_valid_policy() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), &scripts_dir)).unwrap();
        let fixed = |base| {
            json!({
                "strategy": "fixed",
                "base": base,
                "nextEstimate": base,
                "window": 5
            })
        };
        let mut config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(true);
        config["starterDelaysBySpecies"] = json!({"387": fixed(77)});
        core.request("hunt.saveConfig", json!({"config": config}))
            .unwrap();
        let path = dir.path().join("automation/hunt.json");
        let before = std::fs::read(&path).unwrap();

        // SPEC-08 / SPEC-32：固定 78 超出 200 帧保护窗口，必须在写盘前拒绝。
        config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(true);
        let error = core
            .request(
                "hunt.saveConfig",
                json!({"config": config, "starterDelayUpdates": {"387": fixed(78)}}),
            )
            .unwrap_err();
        assert!(error.message.contains("200 帧窗口"), "{}", error.message);
        assert_eq!(std::fs::read(path).unwrap(), before);

        // 合法边界 0、1、66、77 仍可提交，普通模式的显式 100 不受影响。
        for value in [0, 1, 66, 77] {
            config = core.request("hunt.getConfig", json!({})).unwrap();
            config["starterAuto"] = json!(true);
            core.request(
                "hunt.saveConfig",
                json!({"config": config, "starterDelayUpdates": {"387": fixed(value)}}),
            )
            .unwrap();
        }
        config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(false);
        config["delay"] = fixed(100);
        config["delaysBySpecies"] = json!({"387": fixed(100)});
        core.request(
            "hunt.saveConfig",
            json!({"config": config, "delayUpdates": [{"species": 387, "starter": false, "delay": fixed(100)}]}),
        )
        .unwrap();
    }

    #[test]
    fn save_config_rejects_managed_species_without_registered_recipe() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), &scripts_dir)).unwrap();
        let mut config = core.request("hunt.getConfig", json!({})).unwrap();
        config["starterAuto"] = json!(true);
        config["target"]["species"] = json!(493);
        let error = core
            .request("hunt.saveConfig", json!({"config": config}))
            .unwrap_err();

        // SPEC-08 / SPEC-32：托管物种未注册时必须明确拒绝，不能降级写成自定义流程。
        assert!(
            error.message.contains("没有可用的托管配方"),
            "{}",
            error.message
        );
        let saved = core.request("hunt.getConfig", json!({})).unwrap();
        assert_eq!(saved["starterAuto"], json!(false));
    }

    #[test]
    fn history_preserves_round_outcome_independently_of_the_stop_code() {
        use bdsp_ledger::RoundFrozen;
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let events = core.subscribe_events();
        let frozen = RoundFrozen {
            delay: 0,
            delay_revision: None,
            strategy: bdsp_ledger::DelayStrategy::Fixed,
            species: 481,
            target: None,
            script_wait_frames: 0,
            shiny_threshold_sec: None,
        };
        // SPEC-11 / SPEC-LOOP: 轮次判定与整次运行的停机原因是独立字段，历史按原判定归档。
        for (run, outcome, expected) in [
            ("unchecked", RoundOutcome::Unknown, "unknown"),
            ("confirmed", RoundOutcome::NotShiny, "notShiny"),
        ] {
            let key = RoundKey::new(run, 1);
            core.ledger
                .start_round(key, TaskKind::Hunt, Phase::Capture, 1, frozen.clone())
                .unwrap();
            let report: StopReport = serde_json::from_value(json!({
                "runId":run,"round":1,"phase":"capture","code":"completed",
                "title":"完成","detail":"","evidence":[],"candidateIds":[],"suggestions":[]
            }))
            .unwrap();
            let terminal = core.ledger.finish_run(2, outcome, report).unwrap();
            core.on_event(WorkflowEvent::RoundUpdated {
                summary: terminal.summary,
            });
            core.on_event(WorkflowEvent::RunStopped {
                report: terminal.report,
            });
            let history = core
                .request("records.rounds", json!({"runId":run}))
                .unwrap();
            assert_eq!(history.as_array().unwrap().len(), 1);
            assert_eq!(history[0]["outcome"], expected);
            let updated = events
                .try_iter()
                .find(|e| e.event["type"] == "round.updated")
                .unwrap()
                .event;
            assert_eq!(updated["summary"]["outcome"], expected);
            let stopped = events
                .try_iter()
                .find(|e| e.event["type"] == "run.stopped")
                .unwrap()
                .event;
            assert_eq!(stopped["report"]["code"], "completed");
        }
    }

    #[test]
    fn search_snapshot_wire_and_records_snapshots_always_include_seed_object() {
        use bdsp_automation::ports::SearchSnapshotWire;
        use bdsp_ledger::{CandidateColumns, CandidateTable, RoundFrozen};

        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let events = core.subscribe_events();
        let frozen = RoundFrozen {
            delay: 50,
            delay_revision: None,
            strategy: bdsp_ledger::DelayStrategy::Fixed,
            species: 481,
            target: None,
            script_wait_frames: 0,
            shiny_threshold_sec: None,
        };
        // 属性：无论快照类型与 seed0/seed1 是否缺省，运行中与停机后下发及查询的搜索快照都包含 seed 对象与 searchId，
        // 避免前端轮次记录读取 snapshot.seed.seed0 时触发未捕获异常导致黑屏。
        let kinds = [
            SearchSnapshotKind::Initial,
            SearchSnapshotKind::Refilter,
            SearchSnapshotKind::Reseed,
            SearchSnapshotKind::Legacy,
        ];
        let seed_cases = [
            (Some("0123456789abcdef"), Some("fedcba9876543210")),
            (Some("00000000000000aa"), None),
            (None, Some("00000000000000bb")),
            (None, None),
        ];
        for (idx, (kind, (seed0, seed1))) in kinds
            .into_iter()
            .flat_map(|k| seed_cases.into_iter().map(move |s| (k, s)))
            .enumerate()
        {
            let run_id = format!("snap-{idx}");
            let key = RoundKey::new(&run_id, 1);
            core.ledger
                .start_round(
                    key.clone(),
                    TaskKind::Hunt,
                    Phase::Search,
                    100 + idx as u64,
                    frozen.clone(),
                )
                .unwrap();
            let snapshot_id = format!("{run_id}:1:s1");
            core.ledger
                .set_candidates(
                    &key,
                    Some(snapshot_id.clone()),
                    Arc::new(CandidateTable::new(CandidateColumns::default()).unwrap()),
                )
                .unwrap();
            core.on_event(WorkflowEvent::SearchSnapshotPublished {
                snapshot: SearchSnapshotWire {
                    run_id: run_id.clone(),
                    round: 1,
                    snapshot_id: snapshot_id.clone(),
                    seed_epoch: 1,
                    kind,
                    reason: None,
                    parent_snapshot_id: None,
                    seed0: seed0.map(str::to_owned),
                    seed1: seed1.map(str::to_owned),
                    created_at: 200 + idx as u64,
                    status: "locked".into(),
                    raw_count: 1,
                    reachable_count: 1,
                    locked_row_id: None,
                    locked_adv: None,
                },
            });
            let expected_s0 = seed0.map(|s| s.to_ascii_uppercase());
            let expected_s1 = seed1.map(|s| s.to_ascii_uppercase());
            let check = |snap: &Value| {
                assert!(snap["seed"].is_object(), "snapshot 缺少 seed 对象: {snap}");
                assert_eq!(snap["seed"]["seed0"].as_str(), expected_s0.as_deref());
                assert_eq!(snap["seed"]["seed1"].as_str(), expected_s1.as_deref());
                assert_eq!(snap["searchId"].as_str(), Some(snapshot_id.as_str()));
            };
            let emitted = events
                .try_iter()
                .find(|e| {
                    e.event["type"] == "search.snapshot"
                        && e.event["snapshot"]["snapshotId"] == snapshot_id
                })
                .expect("应发出 search.snapshot 事件")
                .event;
            check(&emitted["snapshot"]);

            // 运行中查询 records.snapshots
            let during = core
                .request("records.snapshots", json!({"runId": run_id, "round": 1}))
                .unwrap();
            let during_arr = during.as_array().unwrap();
            assert_eq!(during_arr.len(), 1);
            check(&during_arr[0]);

            // 停机后再次查询 records.snapshots
            let report: StopReport = serde_json::from_value(json!({
                "runId": run_id, "round": 1, "phase": "search", "code": "user",
                "title": "已停止", "detail": "", "evidence": [], "candidateIds": [], "suggestions": []
            }))
            .unwrap();
            let _ = core
                .ledger
                .finish_run(300 + idx as u64, RoundOutcome::UserStopped, report)
                .unwrap();
            let after = core
                .request("records.snapshots", json!({"runId": run_id, "round": 1}))
                .unwrap();
            let after_arr = after.as_array().unwrap();
            assert_eq!(after_arr.len(), 1);
            check(&after_arr[0]);
        }
    }

    #[test]
    fn preflight_and_start_report_only_referenced_corrupt_labels() {
        let dir = tempfile::tempdir().unwrap();
        let builtin = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), builtin)).unwrap();
        let repo = core.script_repository();
        let labels = dir.path().join("script-overrides/ImgLabel");
        std::fs::create_dir_all(&labels).unwrap();
        std::fs::write(labels.join("broken_label.IL"), "{").unwrap();
        let reason = repo.read_label("broken_label").unwrap_err().to_string();
        let payload = |naming| json!({"config":{"targets":[123456],"scripts":{"naming":naming}}});
        let check_naming = |naming| {
            let check = core.request("tid.preflight", payload(naming)).unwrap();
            check["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "tidNaming")
                .unwrap()
                .clone()
        };
        assert_eq!(check_naming("取名.txt")["status"], "ok");
        let lib = dir.path().join("script-overrides/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("vision.ecs"), "PRINT @broken_label").unwrap();
        for text in ["PRINT @broken_label", "IMPORT 'vision.ecs'"] {
            core.request("scripts.save", json!({"path":"bad.txt","text":text}))
                .unwrap();
            let check = check_naming("bad.txt");
            assert_eq!(check["status"], "missing");
            let start = core.request("tid.start", payload("bad.txt")).unwrap_err();
            let editor = core
                .request("scripts.run", json!({"path":"bad.txt","text":text}))
                .unwrap_err();
            for message in [
                check["detail"].as_str().unwrap(),
                start.message.as_str(),
                editor.message.as_str(),
            ] {
                assert!(message.contains("broken_label"), "{message}");
                assert!(message.contains(&reason), "{message}");
            }
        }
        // 同一坏标签不妨碍手动纯按键脚本通过编译并进入设备检查。
        let pure = core
            .request("scripts.run", json!({"path":"plain.txt","text":"A 20"}))
            .unwrap_err();
        assert!(pure.message.contains("请先连接伊机控"), "{pure}");
    }

    #[test]
    fn bundled_starter_scripts_compile() {
        for (slot, compiled) in managed_scripts(ManagedRecipe::from_species(387).unwrap()) {
            assert!(
                compiled.is_ok(),
                "御三家 {slot} 脚本编译失败：{:?}",
                compiled.err()
            );
        }
    }

    #[test]
    fn readiness_replays_correlations_and_tid_slot_fix() {
        let config = TidConfig::default();
        let request = Correlation {
            request_id: Some("tab-1".into()),
            config_revision: Some(7),
            device_generation: Some(GenerationWire {
                video: 2,
                controller: 6,
            }),
        };
        let devices = PreflightDevices {
            generation: DeviceGeneration {
                video: 3,
                controller: 6,
            },
            video_size: Some((1920, 1080)),
            controller_ready: true,
            ocr_ready: false,
        };
        let result = preflight::tid_preflight(&TidPreflight {
            request: &request.request(devices.generation),
            devices,
            config: &config,
            template: None,
            scripts: &FrozenScripts::new(),
        });
        let failures = BTreeMap::from([("naming".into(), "脚本第一行无效".into())]);
        let wire = preflight_wire(&result, None, Some(&config), None, &failures);
        assert_eq!(wire["requestId"], "tab-1");
        assert_eq!(wire["configRevision"], 7);
        assert_eq!(
            wire["deviceGeneration"],
            json!({"video": 2, "controller": 6})
        );
        let items = wire["items"].as_array().unwrap();
        let item = |id| items.iter().find(|row| row["id"] == id);
        assert_eq!(item("video").unwrap()["status"], "missing");
        let naming = item("tidNaming").unwrap();
        assert_eq!(naming["group"], "script");
        assert_eq!(
            naming["fix"],
            json!({"kind": "pickScript", "slot": "tidNaming"})
        );
        assert_eq!(naming["detail"], "脚本第一行无效");
        assert!(item("displayTid").is_none());
    }

    #[test]
    fn automated_capture_timeout_covers_40_and_64_blink_replays() {
        assert_eq!(automated_capture_timeout_ms(SeedKind::Normal), 600_000);
        assert_eq!(automated_capture_timeout_ms(SeedKind::Transition), 600_000);
        assert_eq!(automated_capture_timeout_ms(SeedKind::Starter), 600_000);
        assert_eq!(automated_capture_timeout_ms(SeedKind::Tid), 1_200_000);
    }

    #[test]
    fn stale_task_stop_preserves_the_next_run_until_its_own_stop() {
        use std::sync::mpsc;

        use bdsp_ledger::{DelayStrategy, Progress, RoundFrozen};

        // SPEC-LOCK/LOOP：两次任务共用网关和控制器。让工作线程停在进度发布后，
        // 确保旧任务的停止请求恰好落在新任务持有许可且账本有活跃轮的窗口。
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let serial = controller_port::MockEasyConTransport::new();
        core.controller_port()
            .connect_with("COM17", Box::new(serial))
            .unwrap();
        let run = |previous: Option<&str>| {
            let generation = core.automation_devices().generation;
            let controller = core
                .reserve_automation_controller(generation.controller)
                .unwrap();
            let permit = arbiter::ReadinessChecker::default()
                .check_and_prepare(&(), &core.arbiter, StopPlan::default())
                .admission
                .unwrap();
            let cancel = permit.cancel_token();
            let config = TidConfig::default();
            let info = RunInfo {
                kind: TaskKind::Tid,
                start_point: config.start,
                loop_mode: config.loop_mode,
                started_at: wall_ms(),
            };
            let (ready, published) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            let receipt = core
                .launch_automation(
                    permit,
                    generation,
                    controller,
                    info,
                    || Ok(None),
                    move |_, context| {
                        context.start_run(info)?;
                        let key = RoundKey::new(context.permit.run_id(), 1);
                        let frozen = RoundFrozen {
                            delay: i64::from(config.delay),
                            delay_revision: None,
                            strategy: DelayStrategy::Fixed,
                            species: 0,
                            target: None,
                            script_wait_frames: 0,
                            shiny_threshold_sec: None,
                        };
                        context.start_round(&key, info.kind, Phase::WaitTrigger, frozen)?;
                        let progress = Progress {
                            key,
                            at: wall_ms(),
                            current_adv: 17,
                            base_adv: 0,
                            target_adv: 100,
                            trigger_adv: 80,
                            eta_ms: 1000.0,
                            target_eta_ms: None,
                            adv_per_sec: None,
                        };
                        context.ledger.set_progress(progress.clone())?;
                        context.sink.on_event(WorkflowEvent::ProgressUpdated {
                            progress: progress.clone(),
                        });
                        ready.send(progress).unwrap();
                        wait.recv().unwrap();
                        context.check()
                    },
                )
                .unwrap();
            let progress = published.recv_timeout(STOP_TIMEOUT).unwrap();
            assert_eq!(receipt["runId"], progress.key.run_id);
            let terminal = core.ledger.subscribe_terminal();
            let events = core.subscribe_events();
            if let Some(old) = previous {
                assert_ne!(old, progress.key.run_id);
                let before = core.snapshot_bundle().watermarks.run;
                core.request("task.stop", json!({"runId":old})).unwrap();
                assert!(!cancel.is_cancelled());
                let ledger = core.ledger.snapshot();
                let active = ledger.active().unwrap();
                assert_eq!(active.summary.key, progress.key);
                assert_eq!(active.progress.as_ref(), Some(&progress));
                assert_eq!(terminal.try_iter().count(), 0);
                assert!(
                    !events
                        .try_iter()
                        .any(|e| e.slice == Some(crate::GatewaySlice::Run))
                );
                let after = core.snapshot_bundle();
                assert_eq!(after.watermarks.run, before);
                let wire = json!({"type":"progress","progress":progress_wire(&progress)});
                assert!(after.events.contains(&wire));
            }
            core.request("task.stop", receipt).unwrap();
            assert!(cancel.is_cancelled());
            resume.send(()).unwrap();
            let report = terminal.recv_timeout(STOP_TIMEOUT).unwrap().report;
            assert_eq!(report.key, progress.key);
            assert_eq!(report.code, StopCode::UserStopped);
            let deadline = Instant::now() + STOP_TIMEOUT;
            while core.automation_active() {
                assert!(Instant::now() < deadline, "停止后未交还运行许可");
                std::thread::yield_now();
            }
            let stops: Vec<_> = events
                .try_iter()
                .map(|e| e.event)
                .filter(|e| e["type"] == "run.stopping")
                .collect();
            assert_eq!(
                stops,
                [json!({"type":"run.stopping","runId":progress.key.run_id,"by":"user"})]
            );
            progress.key.run_id
        };
        let first = run(None);
        run(Some(&first));
        core.shutdown_drain().unwrap();
    }
}
