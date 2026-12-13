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
        HuntOcrRegions, HuntPreparation, HuntRunFrozen, HuntRunner, HuntSeedTemplate,
        StoreRoundConfigProvider, delay_bucket, delay_policy, estimate_delay,
    },
    ports::{
        AutomationContext, AutomationSink, CaptureWireMode, NamingStatus, RunInfo,
        SearchSnapshotKind, WorkflowEvent, WorkflowFailure,
    },
    preflight::{
        self, DeviceGeneration, HuntPreflight, PreflightDevices, PreflightRequest, PreflightResult,
        TemplateReadiness, TidPreflight,
    },
    scripts::{FrozenScript, FrozenScripts},
    starter::ManagedRecipe,
    starter::validate_starter_delay,
    tid::{TidRunFrozen, TidRunner},
};
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntDelay, HuntDelayUpdate, TidConfig},
    delay_store::{DelayStore, DelayStrategy, MultiCandidatePolicy},
    seed_config::{STARTER_ID, SeedKind},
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
    last_preparing: Mutex<Option<String>>,
    last_stopping: Mutex<Option<String>>,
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
    config: HuntConfig,
    #[serde(default)]
    starter_delay_updates: BTreeMap<u32, HuntDelay>,
    #[serde(default)]
    delay_updates: Vec<HuntDelayUpdate>,
    #[serde(flatten)]
    correlation: Correlation,
}

#[derive(Deserialize)]
struct TidRequest {
    config: TidConfig,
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
            // SPEC-9C: 配置文件拒绝时透出备份与重配提示，前端不得看到裸 Serde 错误。
            "hunt.getConfig" => {
                encode(self.hunt_config_wire(self.config.hunt().map_err(config_error)?)?)
            }
            "hunt.saveConfig" => {
                let _edit = self.automation.edit.lock().unwrap();
                // SPEC-9C: Delay 库版本、样本格式和估算输入必须在配置文件提交前完成读取校验。
                // 否则保存成功后响应构造才发现不支持版本，会留下本次请求的半提交配置。
                self.delay_store()?;
                let mut store = ConfigStore::new(&self.config_dir);
                let saved = if let Some(update) = payload.get("delayUpdate") {
                    let update: HuntDelayUpdate = decode(update.clone())?;
                    if update.starter {
                        validate_starter_policy(&update.delay)?;
                    }
                    let mut candidate = self.config.hunt().map_err(config_error)?;
                    let table = if update.starter {
                        &mut candidate.starter_delays_by_species
                    } else {
                        &mut candidate.delays_by_species
                    };
                    table.insert(update.species, update.delay.clone());
                    self.validate_hunt_estimates(&candidate)?;
                    store.update_hunt_delay(update).map_err(config_error)?
                } else {
                    let mut request: HuntRequest = decode(payload).map_err(config_payload_error)?;
                    let saved_config = self.config.hunt().map_err(config_error)?;
                    merge_delay_draft(&saved_config, &mut request);
                    let candidate = effective_hunt_config(request.config.clone());
                    self.validate_hunt_estimates(&candidate)?;
                    self.save_hunt_request(&mut store, request)?
                };
                let saved = self.hunt_config_wire(saved)?;
                self.emit_current_delay(saved.target.species, saved.starter_auto, "strategy")?;
                encode(saved)
            }
            "hunt.delaySamples" => self.delay_samples(decode(payload)?),
            "hunt.setDelaySampleExcluded" => self.set_delay_excluded(decode(payload)?),
            "hunt.clearDelaySamples" => self.clear_delay_samples(decode(payload)?),
            "hunt.preflight" => self.hunt_preflight_route(decode(payload)?, false),
            "hunt.start" => self.hunt_preflight_route(decode(payload)?, true),
            "tid.getConfig" => encode(self.config.tid().map_err(error)?),
            "tid.saveConfig" => {
                let _edit = self.automation.edit.lock().unwrap();
                let request: TidRequest = decode(payload)?;
                ConfigStore::new(&self.config_dir)
                    .save_tid(request.config)
                    .map_err(error)?;
                Ok(Value::Null)
            }
            "tid.preflight" => self.tid_preflight_route(decode(payload)?, false),
            "tid.start" => self.tid_preflight_route(decode(payload)?, true),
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
            return Ok(store);
        }
        let _init = self.automation.delay_init.lock().unwrap();
        if let Some(store) = self.automation.delay.get() {
            return Ok(store);
        }
        let store = DelayStore::open(&self.config_dir).map_err(error)?;
        Ok(self.automation.delay.get_or_init(|| Mutex::new(store)))
    }

    fn save_hunt_request(
        &self,
        store: &mut ConfigStore,
        request: HuntRequest,
    ) -> Result<HuntConfig, GatewayError> {
        let mut config = request.config;
        let mut starters = request.starter_delay_updates;
        if config.starter_auto && ManagedRecipe::from_config(&config).is_none() {
            return Err(GatewayError::new("当前物种没有可用的托管配方"));
        }
        // SPEC-08 / SPEC-32：托管 Delay 的 200 帧窗口在玩家主动提交时就校验，
        // 不能等到预检才拒绝，更不能先覆盖磁盘上的合法策略。
        for delay in config.starter_delays_by_species.values() {
            validate_starter_policy(delay)?;
        }
        for delay in starters.values() {
            validate_starter_policy(delay)?;
        }
        // 先校验全部策略，避免坏草稿导致此前的策略已写盘。
        for update in &request.delay_updates {
            if !(1..=493).contains(&update.species)
                || (update.starter && ![387, 390, 393].contains(&update.species))
            {
                return Err(GatewayError::new("Delay 配置的物种无效"));
            }
            update.delay.strategy_config().map_err(error)?;
            if update.starter {
                validate_starter_policy(&update.delay)?;
                starters.insert(update.species, update.delay.clone());
            } else {
                config
                    .delays_by_species
                    .insert(update.species, update.delay.clone());
            }
        }
        let ordinary = request
            .delay_updates
            .iter()
            .filter(|update| !update.starter)
            .map(|update| (update.species, update.delay.clone()))
            .collect::<BTreeMap<_, _>>();
        // SPEC-9C: 全量配置与普通/托管 Delay 更新一次性提交，避免前者已写盘后
        // 后者失败留下部分成功。方法内部在写盘前完成全部策略校验。
        store
            .save_hunt_with_delay_updates(config, &starters, &ordinary)
            .map_err(error)
    }

    fn hunt_config_wire(&self, mut config: HuntConfig) -> Result<HuntConfig, GatewayError> {
        let species = config.target.species;
        config.delay = self.estimate(species, false, pick_delay(&config, species, false))?;
        // SPEC-9C / SPEC-32: 计算出的托管回退策略只用于当前响应与预检，不能写入
        // starterDelaysBySpecies。该表只表示玩家明确保存的专属策略，否则普通策略
        // 后续变化将无法影响托管回退结果（72 → 阈值校准 → 74 反例）。
        if config.starter_auto {
            let _ = self.estimate(species, true, pick_delay(&config, species, true))?;
        }
        Ok(config)
    }

    fn estimate(
        &self,
        species: u32,
        starter: bool,
        mut delay: HuntDelay,
    ) -> Result<HuntDelay, GatewayError> {
        let store = self.delay_store()?.lock().unwrap();
        delay.next_estimate = estimate_delay(&store, &delay, species, starter)
            .map_err(|failure| GatewayError::new(failure.to_string()))?;
        Ok(delay)
    }

    /// 在配置事务提交前构造所有可能返回给前端的 Delay 估算，避免提交成功后才发现数学输入无效。
    /// SPEC-9C：保存失败时内存和磁盘都不得留下本次请求的部分修改。
    fn validate_hunt_estimates(&self, config: &HuntConfig) -> Result<(), GatewayError> {
        self.estimate(
            config.target.species,
            false,
            pick_delay(config, config.target.species, false),
        )?;
        if config.starter_auto {
            self.estimate(
                config.target.species,
                true,
                pick_delay(config, config.target.species, true),
            )?;
        }
        Ok(())
    }

    fn delay_samples(&self, request: DelayPageRequest) -> Result<Value, GatewayError> {
        let config = self.config.hunt().map_err(error)?;
        let delay = self.estimate(
            request.species,
            request.starter,
            request
                .delay
                .unwrap_or_else(|| pick_delay(&config, request.species, request.starter)),
        )?;
        let store = self.delay_store()?.lock().unwrap();
        let samples: Vec<_> = store
            .mode_samples(request.species, bucket(request.starter))
            .iter()
            .rev()
            .chain(
                store
                    .legacy_baseline(request.species)
                    .into_iter()
                    .flat_map(|baseline| baseline.samples.iter().rev()),
            )
            .collect();
        let mut effective = 0usize;
        let rows: Vec<_> = samples.iter().enumerate().take(request.offset.saturating_add(request.limit.unwrap_or(100).clamp(1, 500)))
            .filter_map(|(index, sample)| {
                let status = if sample.excluded { "excluded" }
                else if sample.candidates.is_empty() { "empty" }
                else if delay.strategy == DelayStrategy::Fixed { "fixed_strategy" }
                else if sample.candidates.len() > 1 && (delay.strategy == DelayStrategy::Last || delay.multi_candidate_policy.unwrap_or_default() == MultiCandidatePolicy::Ignore) { "ambiguous" }
                else {
                    effective += 1;
                    let window = if delay.strategy == DelayStrategy::Last { 1 } else { delay.window };
                    if effective > window { "outside_window" } else { "used" }
                };
                (index >= request.offset).then(|| json!({"round": sample.round_number, "observedAt": sample.observed_at.as_deref().unwrap_or_default(), "candidates": sample.candidates, "excluded": sample.excluded, "status": status}))
            }).collect();
        Ok(json!({"rows": rows, "total": samples.len(), "delay": delay}))
    }

    fn set_delay_excluded(&self, request: DelayExclusionRequest) -> Result<Value, GatewayError> {
        let config = self.config.hunt().map_err(error)?;
        let active_mode = config.target.species == request.species && config.starter_auto;
        {
            let mut store = self.delay_store()?.lock().unwrap();
            // 早期前端只有物种和轮号。两桶都有该轮时使用已保存的配方，
            // 若仅一桶存在该轮则使用该桶。新调用方可明确指定模式。
            let starter = request.starter.unwrap_or_else(|| {
                let contains = |starter| {
                    store
                        .mode_samples(request.species, bucket(starter))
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
                    bucket(starter),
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
        }
        self.emit_current_delay(request.species, active_mode, "excluded")?;
        Ok(json!({"ok": true}))
    }

    fn clear_delay_samples(&self, request: DelayClearRequest) -> Result<Value, GatewayError> {
        let config = self.config.hunt().map_err(error)?;
        self.delay_store()?
            .lock()
            .unwrap()
            .clear_species_samples(request.species)
            .map_err(error)?;
        let active_mode = config.target.species == request.species && config.starter_auto;
        self.emit_current_delay(request.species, active_mode, "cleared")?;
        Ok(json!({"ok": true}))
    }

    fn emit_current_delay(
        &self,
        species: u32,
        starter: bool,
        reason: &str,
    ) -> Result<(), GatewayError> {
        let config = self.config.hunt().map_err(error)?;
        let delay = self.estimate(species, starter, pick_delay(&config, species, starter))?;
        self.emit(json!({"type": "delay.estimate", "species": species, "nextEstimate": delay.next_estimate, "reason": reason}));
        Ok(())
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
        for (slot, path) in paths.iter().filter_map(|(slot, path)| {
            path.as_deref()
                .filter(|path| !path.is_empty())
                .map(|path| (slot, path))
        }) {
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
                .and_then(|bundle| FrozenScript::compile(&bundle).map_err(error))
            {
                Ok(script) => {
                    scripts.insert(slot.clone(), script);
                }
                Err(reason) => {
                    errors.insert(slot.clone(), reason.message);
                }
            }
        }
        (scripts, errors)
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
        mut payload: HuntRequest,
        start: bool,
    ) -> Result<Value, GatewayError> {
        let _edit = self.automation.edit.lock().unwrap();
        let saved = self.config.hunt().map_err(error)?;
        merge_delay_draft(&saved, &mut payload);
        let effective = effective_hunt_config(payload.config.clone());
        let config = &effective;
        let devices = self.automation_devices();
        let request = payload.correlation.request(devices.generation);
        // SPEC-08 / SPEC-32：托管开关和物种注册必须成对解析，未知物种直接拒绝，
        // 不能先按自定义流程准备素材后再由预检间接拦截。
        let managed_recipe = if config.starter_auto {
            Some(
                ManagedRecipe::from_config(config)
                    .ok_or_else(|| GatewayError::new("当前物种没有可用的托管配方"))?,
            )
        } else {
            None
        };
        let managed = managed_recipe.is_some();
        let seed_id = if managed {
            STARTER_ID
        } else {
            &config.seed_config_id
        };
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
        let uses_builtin_scripts =
            managed_recipe.is_some_and(|recipe| recipe.spec().uses_builtin_scripts());
        let (scripts, script_errors) = if uses_builtin_scripts {
            // SPEC-20: 托管和定点共用冻结配置内的录像开关，录像无需加载脚本。
            let mut scripts = FrozenScripts::new();
            let mut failures = BTreeMap::new();
            for (slot, script) in managed_starter_scripts() {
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
        let assets = HuntAssets {
            scripts,
            script_errors,
            seed: self.freeze_seed(seed_id).ok(),
            transition: transition_id.and_then(|id| self.freeze_seed(id).ok()),
            delay: self
                .estimate(
                    config.target.species,
                    managed,
                    pick_delay(config, config.target.species, config.starter_auto),
                )
                .ok(),
            regions: self.hunt_regions(devices.video_size)?,
            existing_seed: existing_seed(config),
        };
        // SPEC-32: 用同一份提交档案校验独占目标并冻结本次运行，后续保存设置不改本轮候选。
        let profile = TrainerProfile {
            version: match config.profile.version.as_str() {
                "BD" => GameVersion::Bd,
                "SP" => GameVersion::Sp,
                "BDSP" => GameVersion::Bdsp,
                _ => return Err(GatewayError::new("玩家档案版本须为 BD、SP 或 BDSP。")),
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
            existing_seed: assets.existing_seed,
        };
        let mut result = preflight::hunt_preflight(&context);
        if managed {
            let ready =
                assets.scripts.contains_key("seed") && assets.scripts.contains_key("reverse");
            result.items.push(ReadinessCheckItem {
                id: "starterScripts".into(),
                label: "御三家脚本".into(),
                required: true,
                status: if ready {
                    ReadinessCheckStatus::Ok
                } else {
                    ReadinessCheckStatus::Missing
                },
                why: if ready {
                    "已绑定内置测种和反查脚本"
                } else {
                    "内置测种或反查脚本编译失败"
                }
                .into(),
                fix: None,
            });
        }
        if assets.scripts.contains_key("reverse") && assets.regions.summary.is_none() {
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
        // SPEC-LOCK: 在准入前封住手动串口入口，配置冻结等准备步骤也属于控制器独占窗口。
        let controller = self
            .controller
            .reserve_for_automation(devices.generation.controller)
            .map_err(error)?;
        let permit = admission(preflight::prepare_hunt(
            &context,
            &self.arbiter,
            StopPlan::default(),
        ))?;
        let info = RunInfo {
            kind: if managed {
                TaskKind::Starter
            } else {
                TaskKind::Hunt
            },
            start_point: config.start,
            loop_mode: config.loop_mode,
            started_at: wall_ms(),
        };
        let prepared = (|| {
            let committed =
                self.save_hunt_request(&mut ConfigStore::new(&self.config_dir), payload)?;
            let rounds = StoreRoundConfigProvider::new(&self.config, self.delay_store()?);
            let first_round = rounds.freeze_first_round(&committed).map_err(error)?;
            let prepared = HuntPreparation {
                scripts: assets.scripts,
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
            HuntRunFrozen::new(&effective_hunt_config(committed), prepared).map_err(error)
        })();
        match prepared {
            Ok(frozen) => self.launch_automation(
                permit,
                devices.generation,
                controller,
                info,
                move |gateway, context| {
                    let store = gateway.delay_store().map_err(WorkflowFailure::script)?;
                    let provider = StoreRoundConfigProvider::new(&gateway.config, store);
                    HuntRunner::new(frozen, &provider).run(context).map(|_| ())
                },
            ),
            Err(err) => {
                self.drain_automation_permit(&permit);
                Err(err)
            }
        }
    }

    fn tid_preflight_route(&self, payload: TidRequest, start: bool) -> Result<Value, GatewayError> {
        let _edit = self.automation.edit.lock().unwrap();
        let config = payload.config;
        let devices = self.automation_devices();
        let request = payload.correlation.request(devices.generation);
        let seed = self.freeze_seed(&config.seed_config_id).ok();
        let (mut scripts, failures) = self.freeze_scripts(&config.scripts);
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
        let controller = self
            .controller
            .reserve_for_automation(devices.generation.controller)
            .map_err(error)?;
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
            let config = ConfigStore::new(&self.config_dir)
                .save_tid(config)
                .map_err(error)?;
            let (_, seed) = seed.ok_or_else(|| GatewayError::new("缺少 TID 测种模板"))?;
            let naming = scripts
                .remove("naming")
                .ok_or_else(|| GatewayError::new("缺少取名脚本"))?;
            TidRunFrozen::new(
                config,
                seed.template,
                seed.capture,
                scripts.remove("seed"),
                naming,
            )
            .map_err(error)
        })();
        match prepared {
            Ok(frozen) => self.launch_automation(
                permit,
                devices.generation,
                controller,
                info,
                move |_, context| TidRunner.run(context, &frozen).map(|_| ()),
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
        let worker_controller = controller.clone();
        let (begin, starting) = std::sync::mpsc::sync_channel(1);
        if let Err(err) = self.spawn("automation-run", move || {
            // 先让前端收到 Preparing，再开始运行，确保立即停止也能关联同一次任务。
            if starting.recv().is_err() {
                return;
            }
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
                sleeper: None,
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
            self.sync_activity();
            return Err(err);
        }
        {
            let mut active = self.automation.active.lock().unwrap();
            *active = Some((permit, info.kind));
            self.on_event(WorkflowEvent::RunPreparing {
                run_id: id.clone(),
                kind: info.kind,
                start_point: info.start_point,
                loop_mode: info.loop_mode,
                started_at: info.started_at,
                video_gen: generation.video,
                controller_gen: generation.controller,
            });
        }
        let _ = begin.send(());
        Ok(json!({"runId": id}))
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
        let report = StopReport {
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
        // SPEC-06: 准备阶段无账本终态供通知桥订阅，沿同一渠道传递精确的错误原因。
        context.abort_run(failure.code);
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
        let permit = self
            .automation
            .active
            .lock()
            .unwrap()
            .as_ref()
            .map(|(permit, _)| permit.clone());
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

fn validate_starter_policy(delay: &HuntDelay) -> Result<(), GatewayError> {
    validate_starter_delay(i64::from(delay.base))
        .map_err(|failure| GatewayError::new(failure.message.clone()))?;
    validate_starter_delay(i64::from(delay.next_estimate))
        .map_err(|failure| GatewayError::new(failure.message))
}

fn error(cause: impl std::fmt::Display) -> GatewayError {
    GatewayError::from_error(cause)
}

fn config_error(cause: impl std::fmt::Display) -> GatewayError {
    let message = cause.to_string();
    GatewayError {
        message: if message.contains("备份") && message.contains("重新配置") {
            message
        } else {
            format!("定点配置读取失败，请先备份原文件后重新配置：{message}")
        },
        code: Some("CONFIG_INVALID".into()),
        limit: None,
        view_total: None,
        guidance: Some("请备份原配置文件后重新配置，再重试。".into()),
    }
}

fn config_payload_error(cause: GatewayError) -> GatewayError {
    GatewayError {
        message: format!(
            "定点配置提交失败，请先备份原文件后重新配置：{}",
            cause.message
        ),
        code: Some("CONFIG_INVALID".into()),
        limit: cause.limit,
        view_total: cause.view_total,
        guidance: Some("请备份原配置文件后重新配置，再重试。".into()),
    }
}

fn effective_hunt_config(mut config: HuntConfig) -> HuntConfig {
    // 页面会保留普通定点的同步与逃跑设置，托管配方固定使用无同步且不执行逃跑脚本。
    if config.starter_auto {
        config.sync_mode = "off".into();
        config.escape_continue = false;
    }
    config
}

fn managed_starter_scripts() -> [(&'static str, Result<FrozenScript, WorkflowFailure>); 2] {
    // 与旧版使用同一份随包脚本，托管配方不从用户覆盖目录重新读取这两个槽位。
    [
        ("seed", include_str!("../../../data/bdsp-starter/seed.ecs")),
        (
            "reverse",
            include_str!("../../../data/bdsp-starter/reverse.ecs"),
        ),
    ]
    .map(|(slot, text)| {
        let bundle = ScriptBundle::standalone(format!("__builtin__/bdsp-starter/{slot}.ecs"), text);
        (slot, FrozenScript::compile(&bundle))
    })
}

fn bucket(starter: bool) -> &'static str {
    delay_bucket(starter)
}

fn pick_delay(config: &HuntConfig, species: u32, starter: bool) -> HuntDelay {
    delay_policy(config, species, starter)
}

fn merge_delay_draft(saved: &HuntConfig, request: &mut HuntRequest) {
    // 已保存的策略优先于页面里的旧副本，只有显式草稿更新可以覆盖。
    request
        .config
        .delays_by_species
        .extend(saved.delays_by_species.clone());
    request
        .config
        .starter_delays_by_species
        .extend(saved.starter_delays_by_species.clone());
    request
        .config
        .starter_delays_by_species
        .extend(request.starter_delay_updates.clone());
    for update in &request.delay_updates {
        let table = if update.starter {
            &mut request.config.starter_delays_by_species
        } else {
            &mut request.config.delays_by_species
        };
        table.insert(update.species, update.delay.clone());
    }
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
    let items: Vec<_> = result.items.iter().map(|item| {
        let id = item.id.as_str();
        let group = match id {
            "video" | "easycon" | "deviceGeneration" => "device",
            "seedConfig" | "transitionConfig" | "existingSeed" => "seed",
            "ocr" | "reverseOcr" => "ocr",
            "seed" | "tidSeed" | "tidNaming" | "advance" | "shiny" | "reverse" | "transition" | "escape" | "starterScripts" => "script",
            _ => "target",
        };
        let mut row = json!({"id": id, "group": group, "label": item.label, "required": item.required, "status": item.status, "why": item.why});
        if let Some(reason) = failures.get(script_asset_slot(id)) { row["detail"] = json!(reason); }
        if id == "delay" && let Some(delay) = delay { row["delay"] = json!(delay); }
        let fix = match id {
            "video" => Some(json!({"kind": "connectVideo"})),
            "easycon" => Some(json!({"kind": "connectEasyCon"})),
            "seedConfig" => hunt.map(|config| if config.starter_auto { STARTER_ID } else { config.seed_config_id.as_str() }).or_else(|| tid.map(|config| config.seed_config_id.as_str())).map(|id| json!({"kind":"editSeedConfig", "configId": id})),
            "transitionConfig" => hunt.and_then(|config| config.extra.get("transitionConfigId")).map(|id| json!({"kind":"editSeedConfig", "configId": id})),
            "existingSeed" => Some(json!({"kind":"enterSeed"})),
            "target" | "targets" => Some(json!({"kind":"addTarget"})),
            "ocr" | "reverseOcr" => Some(json!({"kind":"openOcr"})),
            "starterScripts" => None,
            "seed" | "reverse" if hunt.is_some_and(|config| config.starter_auto) => None,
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
                let mut last = self.automation.last_preparing.lock().unwrap();
                if last.as_deref() == Some(run_id.as_str()) {
                    return;
                }
                *last = Some(run_id.clone());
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
                next_estimate,
                reason,
            } => {
                json!({"type":"delay.estimate", "species":species, "nextEstimate":next_estimate, "reason":reason})
            }
            WorkflowEvent::RunStopping { run_id, by_user } => {
                let mut last = self.automation.last_stopping.lock().unwrap();
                if last.as_deref() == Some(&run_id) {
                    return;
                }
                *last = Some(run_id.clone());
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

    fn on_log(&self, _phase: Phase, source: &'static str, key: Option<&RoundKey>, text: String) {
        let mut message = LogMessage::new(wall_ms(), LogLevel::Info, source, text);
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
        let result = core.request(
            "hunt.saveConfig",
            json!({"config": {"target": {"species": 387, "groups": [{"shiny": "either"}]}, "starterAuto": false, "shinyThresholdSec": 7.5, "starterShinyThresholdSec": 5.0, "starterDelaysBySpecies": {}}}),
        );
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
        for (slot, compiled) in managed_starter_scripts() {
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
}
