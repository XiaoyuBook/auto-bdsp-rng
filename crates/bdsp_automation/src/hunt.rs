//! 自动定点运行器。运行参数、视觉模板与脚本在准入时冻结，筛选和 Delay 在轮次边界冻结。

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

use bdsp_actions::{
    blink::{
        self, BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate,
    },
    controller_port::SwitchButton,
    ocr_panels::{PanelOcr, PanelOcrError, SummaryNavigationTiming, SummaryRegions},
    timing::{self, ActionContext, ActionError, DialogStage, FrameCursor},
    video_hub::RectPx,
};
#[cfg(test)]
use bdsp_config_store::configs::LoopMode;
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntCorrection, HuntDelay, StartPoint},
    delay_store::{DelayStore, DelayStrategy as StoreStrategy},
};
use bdsp_ledger::{
    AbilityFilter, Candidate, CandidateColumns, CandidateRef, CandidateSource, CandidateTable,
    CandidateTag, DelayStrategy, EvidenceCompare, EvidenceItem, EvidenceTone, Gender, GenderFilter,
    Phase, Progress, ReverseMatchKind, ReversePanel, RoundFrozen, RoundKey, RoundObservation,
    RoundOutcome, Shiny, ShinyFilter, StopCode, StopReport, Suggestion, SuggestionAction,
    SyncSource, TargetFilter, TaskKind, TimelineKind,
};
use bdsp_rng::{
    SeedPair64,
    blink::{
        AdvAnchor, AdvanceMode, ReidentifyMode, TRACKING_PERIOD_SEC, TimelineClock, TimelineConfig,
        project_adv, time_to_adv_sec,
    },
    filter::{ShinyFilter as RngShinyFilter, TargetFilter as RngFilter},
    generator::{
        Lead, ScanRange, StaticRequest, StaticRow, TrainerProfile, generate_static, reverse_lookup,
    },
    iv_calc::{ObservedPanel, StatObservation},
    prng::Xorshift128,
    species::{CHARACTERISTICS, NATURES, encounter},
};

use crate::{
    loop_policy::allows_next,
    ports::{
        AutomationContext, BlinkOverlayGuard, CaptureWireMode, RunInfo, SearchSnapshotKind,
        SearchSnapshotWire, WorkflowEvent, WorkflowFailure,
    },
    preflight::{decode_target, has_body_filters, needs_transition_advance, uses_teleport_slot},
    scripts::{FrozenScript, FrozenScripts},
    starter::{Judgment, ManagedRecipe},
};

#[derive(Debug, PartialEq, Eq)]
enum AdvanceRecovery {
    Relocate { hint: u64 },
    Recapture,
}

fn advance_and_plan(
    script: &FrozenScript,
    ctx: &AutomationContext<'_>,
    current: u64,
    frames: u64,
    threshold: u32,
    passed_transition: bool,
    switch_lead: bool,
) -> Result<AdvanceRecovery, WorkflowFailure> {
    let parameter = i32::try_from(frames).map_err(WorkflowFailure::script)?;
    // SPEC-05: 离开地下后仍需多段逼近，补跑必须关闭原脚本的地下过帧开关。
    script.run_hunt_advance(ctx, parameter, passed_transition, switch_lead)?;
    Ok(if frames > u64::from(threshold) {
        AdvanceRecovery::Recapture
    } else {
        AdvanceRecovery::Relocate {
            hint: current.saturating_add(frames),
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
enum AdvancePlan {
    Wait,
    Advance(u64),
    Transition,
    Restart,
}

fn advance_plan(
    remaining: u64,
    reserve: u32,
    max_wait: u32,
    switch_lead: bool,
    passed: bool,
    custom: bool,
    threshold: u32,
) -> AdvancePlan {
    if !custom {
        return AdvancePlan::Wait;
    }
    // SPEC-02: 地下高速过帧先逼近预留边界，进了边界才离开地下；预留零走普通路径。
    if !passed && reserve > 0 {
        return match remaining.checked_sub(u64::from(reserve)) {
            Some(frames) if frames > 0 => AdvancePlan::Advance(frames),
            _ => AdvancePlan::Transition,
        };
    }
    // SPEC-05/09：等待窗口内换队首也要运行过帧脚本。统一检查重测阈值，防止出洞后拿起点模板重测。
    if remaining <= u64::from(max_wait) && !switch_lead {
        AdvancePlan::Wait
    } else if passed && remaining > u64::from(threshold) {
        // SPEC-05: 过场后已离开起点；大幅过帧不能再用原地重测兜底。
        AdvancePlan::Restart
    } else {
        AdvancePlan::Advance(remaining)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FinalTiming {
    Wait,
    Calibrate,
    Adjust(i32),
    Missed,
}

fn final_timing(remaining: u64, declared_flash: Option<u64>) -> FinalTiming {
    // SPEC-31 / SPEC-07: 过帧和过场判断之后复刻原版末段。显式零在校准后直接运行。
    match declared_flash {
        None => FinalTiming::Wait,
        Some(_) if remaining == 0 => FinalTiming::Missed,
        Some(fixed) if fixed == 0 || remaining == fixed => FinalTiming::Calibrate,
        Some(fixed) if remaining > fixed => FinalTiming::Wait,
        Some(_) if remaining >= 6 => FinalTiming::Adjust((remaining - 1) as i32),
        Some(_) => FinalTiming::Missed,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CorrectionKind {
    Normal,
    FirstTransition,
    AfterTransition,
}

impl CorrectionKind {
    fn active(passed_transition: bool) -> Self {
        if passed_transition {
            Self::AfterTransition
        } else {
            Self::Normal
        }
    }

    fn settings(
        self,
        template: &HuntSeedTemplate,
        hint: u64,
        limit: u64,
    ) -> (ReidentifyMode, Option<u64>, u64, AdvanceMode) {
        let first = self == Self::FirstTransition;
        let hint = (!first).then_some(hint);
        // SPEC-03: 过场本身消耗的帧数难以估计，首校不使用提示窗口，固定全量搜索。
        let limit = if first { 1_000_000 } else { limit };
        // SPEC-03: 勾选项决定采样和校正后的时钟；配置的宝可梦数量独立用于时间线走表，0 也有效。
        if template.one_pk_npc {
            (
                ReidentifyMode::OnePokemonNpc,
                hint,
                limit.max(1_000_000),
                AdvanceMode::TimelineWithDelay(template.timeline),
            )
        } else {
            (
                ReidentifyMode::Regular { npc: template.npc },
                hint,
                limit,
                AdvanceMode::Tracking { npc: template.npc },
            )
        }
    }
}

const MAX_CAPTURE_FAILURES: u32 = 5;
const MAX_SAME_SEED_EMPTY: u32 = 3;
const MAX_CANDIDATES: usize = 200_000;
// SPEC-21: 轻量索引预算至少覆盖 150 万帧双表扫描，限制缓存而非搜索范围。
const MAX_SEARCH_MATCH_KEYS: usize = MAX_CANDIDATES * 16;
const SEARCH_CHUNK_FRAMES: u64 = 16_384;
const DIALOG_TIMEOUT_MS: u64 = 30_000;
const OCR_MIN_CONFIDENCE: f64 = 0.6;

/// 预检构建的眼睛模板和测种时序。区域为原图像素，采集预算为毫秒。
#[derive(Clone, Debug)]
pub struct HuntSeedTemplate {
    pub template: EyeTemplate,
    pub capture: BlinkCaptureConfig,
    pub npc: u8,
    pub one_pk_npc: bool,
    /// 过场校正后使用的冻结时间线，白屏延迟以秒计，推进补偿以帧计。
    pub timeline: TimelineConfig,
}

/// 冻结的判闪及反查区域。所有矩形均为原图像素。
#[derive(Clone, Copy, Debug, Default)]
pub struct HuntOcrRegions {
    /// 两段对话的共用 OCR 区域，缺省时使用检测到的白底框。
    pub dialog: Option<RectPx>,
    /// 御三家第二段战斗按钮框，缺省时使用动作侧的战斗框探针。
    pub starter_battle: Option<RectPx>,
    /// 反查双页所用区域，配置 `reverse` 脚本时需要提供。
    pub summary: Option<SummaryRegions>,
}

/// 本次运行所需的已加载输入。在启动准入期解析并编译，运行器不访问原始脚本和模板文件。
pub struct HuntPreparation {
    pub scripts: FrozenScripts,
    pub seed: HuntSeedTemplate,
    pub transition: Option<HuntSeedTemplate>,
    pub profile: TrainerProfile,
    pub first_round: RoundFrozen,
    /// 校正入口的原始 Seed 和绝对推进提示，单位为帧。
    pub existing_seed: Option<(SeedPair64, u64)>,
    pub video_generation: u64,
    pub controller_generation: u64,
    pub ocr_regions: HuntOcrRegions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HuntRecipe {
    Custom,
    Managed(ManagedRecipe),
}

impl HuntRecipe {
    /// SPEC-08：入口、预检和运行共用此解析。显式托管但未注册的物种必须拒绝。
    pub fn resolve(config: &HuntConfig) -> Result<Self, WorkflowFailure> {
        if !config.starter_auto {
            return Ok(Self::Custom);
        }
        ManagedRecipe::from_species(config.target.species)
            .map(Self::Managed)
            .ok_or_else(|| WorkflowFailure::script("当前物种没有可用的托管配方"))
    }

    /// 返回已绑定目标物种的动作实现，自定义脚本无需托管资源。
    pub fn managed(self) -> Option<ManagedRecipe> {
        match self {
            Self::Managed(recipe) => Some(recipe),
            Self::Custom => None,
        }
    }

    /// 仅对已解析的入口判断模式，不能用它把解析错误降级为自定义脚本。
    pub fn is_managed(self) -> bool {
        self.managed().is_some()
    }

    // SPEC-12/19：主动关闭判闪只适用于不续搜的普通定点。后续轮次也必须守住准入条件。
    pub(crate) fn valid_threshold(self, seconds: f64, escape: bool) -> bool {
        (0.0..=300.0).contains(&seconds)
            && (seconds > 0.0 || !(escape || self.managed().is_some_and(|r| r.spec().requires_ocr)))
    }

    /// 准入、账本、测种广播使用相同的任务类型。
    pub fn kind(self) -> TaskKind {
        self.managed()
            .map_or(TaskKind::Hunt, |recipe| recipe.spec().kind)
    }
}

/// 已冻结的运行配置。`new` 校验物种、起点、首轮 Delay 及配方必需的脚本。
pub struct HuntRunFrozen {
    config: HuntConfig,
    prepared: HuntPreparation,
    encounter: bdsp_rng::species::Encounter,
    recipe: HuntRecipe,
    sync_lead: Option<Lead>,
    wait_frames: u64,
}

impl HuntRunFrozen {
    /// 从已提交的启动配置与预检素材冻结。素材不全或参数非法时返回 `ScriptError`。
    pub fn new(
        config: &HuntConfig,
        mut prepared: HuntPreparation,
    ) -> Result<Self, WorkflowFailure> {
        let species = u16::try_from(config.target.species).map_err(WorkflowFailure::script)?;
        let encounter = *encounter(species, prepared.profile.version)
            .ok_or_else(|| WorkflowFailure::script("没有适用于当前版本的定点物种预设"))?;
        let recipe = HuntRecipe::resolve(config)?;
        if let Some(managed) = recipe.managed() {
            if !managed.allows_start(config.start) {
                return Err(WorkflowFailure::script("托管配方需要从新测种交接"));
            }
            // SPEC-08：内置资源必须真实冻结，不能由空槽或玩家选择的同名脚本替代。
            for &(slot, _) in managed.spec().scripts {
                if managed.spec().requires_slot(slot, config.start)
                    && !prepared.scripts.contains_key(slot)
                {
                    return Err(WorkflowFailure::script(format!("缺少内置 {slot} 脚本")));
                }
            }
        } else if !prepared.scripts.contains_key("shiny") {
            return Err(WorkflowFailure::script("没有配置撞闪脚本"));
        }
        if config.start == StartPoint::Script && !prepared.scripts.contains_key("seed") {
            return Err(WorkflowFailure::script("脚本起点需要测种脚本"));
        }
        if config.start == StartPoint::Correction && prepared.existing_seed.is_none() {
            return Err(WorkflowFailure::script("校正入口需要已有 Seed"));
        }
        if (prepared.scripts.contains_key("reverse")
            || recipe.managed().is_some_and(|r| r.spec().requires_summary))
            && prepared.ocr_regions.summary.is_none()
        {
            return Err(WorkflowFailure::script(
                "反查脚本需要训练家笔记和能力页 OCR 区域",
            ));
        }
        if config.transition_reserve > 0
            && !matches!(recipe, HuntRecipe::Managed(_))
            && prepared.scripts.contains_key("transition") != prepared.transition.is_some()
        {
            return Err(WorkflowFailure::script("过场脚本和过场模板需要配套设置"));
        }
        // SPEC-09: 两种初始队首共用原版撞闪和过帧脚本，历史同步槽不参与运行。
        let sync_lead = match config.sync_mode.as_str() {
            "sync" | "noSync" if !matches!(recipe, HuntRecipe::Managed(_)) => {
                if uses_teleport_slot(config.target.species)
                    && let Some(issue) = prepared.scripts["shiny"].teleport_issue()
                {
                    return Err(WorkflowFailure::script(issue));
                }
                Some(Lead::Synchronize(
                    lexicon_index(&NATURES, &config.sync_nature)
                        .ok_or_else(|| WorkflowFailure::script("请选择有效的同步性格"))?,
                ))
            }
            "off" | "noSync" | "sync" => None,
            _ => return Err(WorkflowFailure::script("同步模式无效")),
        };
        let wait_frames = if matches!(recipe, HuntRecipe::Managed(_)) {
            0
        } else {
            prepared.scripts["shiny"].script_wait_frames
        };
        prepared.first_round.script_wait_frames = wait_frames;
        validate_round(
            &prepared.first_round,
            species,
            recipe,
            config.escape_continue,
        )?;
        Ok(Self {
            config: config.clone(),
            prepared,
            encounter,
            recipe,
            sync_lead,
            wait_frames,
        })
    }

    /// 读取冻结的配方类型。
    pub fn recipe(&self) -> HuntRecipe {
        self.recipe
    }
}

/// 下一轮参数和 Delay 样本持久化端口。实现应在调用返回前完成写入，供下一轮估算读取。
pub trait RoundConfigProvider: Send + Sync {
    /// 读出指定运行物种与模式的筛选、判闪阈值及估算 Delay。
    /// `script_wait_frames` 由运行器覆盖为本次预编译脚本的声明值。
    fn latest_round_params(
        &self,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure>;

    /// SPEC-09：记录一轮非负的候选 Delay（帧），返回下一次估算（帧）及同一提交的会话修订号。
    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<(u32, u64), WorkflowFailure>;
}

/// 使用 ConfigStore 的已保存配置和同会话共享的 DelayStore 实现轮次参数端口。
pub struct StoreRoundConfigProvider<'a> {
    config: &'a ConfigStore,
    delay: &'a Mutex<DelayStore>,
}

impl<'a> StoreRoundConfigProvider<'a> {
    pub fn new(config: &'a ConfigStore, delay: &'a Mutex<DelayStore>) -> Self {
        Self { config, delay }
    }

    /// 以启动提交返回的配置计算首轮参数，避免启动后保存的配置越过首轮冻结边界。
    pub fn freeze_first_round(
        &self,
        committed: &HuntConfig,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        let species = u16::try_from(committed.target.species).map_err(WorkflowFailure::script)?;
        let store = self.delay.lock().map_err(WorkflowFailure::script)?;
        self.freeze(
            committed,
            &store,
            species,
            HuntRecipe::resolve(committed)?.is_managed(),
        )
    }

    fn freeze(
        &self,
        config: &HuntConfig,
        store: &DelayStore,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        let policy = delay_policy(config, u32::from(species), starter_auto);
        let delay = estimate_delay(store, &policy, u32::from(species), starter_auto)?;
        let target = decode_target(&config.target)?;
        Ok(RoundFrozen {
            delay: i64::from(delay),
            delay_revision: Some(store.revision()),
            strategy: ledger_strategy(policy.strategy),
            species,
            target: Some(target),
            script_wait_frames: 0,
            shiny_threshold_sec: Some(if starter_auto {
                config.starter_shiny_threshold_sec
            } else {
                config.shiny_threshold_sec
            }),
        })
    }
}

impl RoundConfigProvider for StoreRoundConfigProvider<'_> {
    fn latest_round_params(
        &self,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        // SPEC-09：读配置、估算和读取修订号放在同一仓库锁内，不能把先读的旧策略
        // 标为后提交的修订号。策略落盘及样本提交也使用这把锁。
        let store = self.delay.lock().map_err(WorkflowFailure::script)?;
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        // UI 可以切换至另一物种。只有同物种的筛选属于当前运行，Delay 仍单独按物种分桶。
        if config.target.species != u32::from(species) {
            let policy = delay_policy(&config, u32::from(species), starter_auto);
            return Ok(RoundFrozen {
                delay: i64::from(estimate_delay(
                    &store,
                    &policy,
                    u32::from(species),
                    starter_auto,
                )?),
                delay_revision: Some(store.revision()),
                strategy: ledger_strategy(policy.strategy),
                species,
                target: None,
                script_wait_frames: 0,
                shiny_threshold_sec: Some(if starter_auto {
                    config.starter_shiny_threshold_sec
                } else {
                    config.shiny_threshold_sec
                }),
            });
        }
        self.freeze(&config, &store, species, starter_auto)
    }

    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<(u32, u64), WorkflowFailure> {
        let mut store = self.delay.lock().map_err(WorkflowFailure::script)?;
        // SPEC-9C：反查完成时玩家可能已替换配置文件。先校验最新设置，再用未提交的样本估算。
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        let species = u32::from(species);
        let policy = delay_policy(&config, species, starter_auto);
        let estimate = store
            .append_checked(
                species,
                delay_bucket_for_species(species, starter_auto),
                candidates,
                None,
                false,
                |pending, _| {
                    estimate_delay(pending, &policy, species, starter_auto)
                        .map_err(|e| bdsp_config_store::StoreError::Invalid(e.message))
                },
            )
            .map_err(WorkflowFailure::script)?;
        Ok((estimate, store.revision()))
    }
}

/// 返回独立持久化桶，确保 normal/starter 的样本不会互相污染。
pub fn delay_bucket(starter_auto: bool) -> &'static str {
    if starter_auto { "starter" } else { "normal" }
}

/// 按已注册托管配方选择样本桶。未来配方可在注册表中提供不同桶名，公共运行器无需物种分支。
pub fn delay_bucket_for_species(species: u32, starter_auto: bool) -> &'static str {
    if starter_auto {
        ManagedRecipe::from_species(species)
            .map(|recipe| recipe.spec().delay_bucket)
            .unwrap_or_else(|| delay_bucket(true))
    } else {
        delay_bucket(false)
    }
}

/// 选择物种与运行模式对应的 Delay 配方。御三家托管模式缺省回退 66 帧。
pub fn delay_policy(config: &HuntConfig, species: u32, starter_auto: bool) -> HuntDelay {
    // 旧版首次启用托管配方时沿用同物种显式保存的普通设置；两种模式仍各自写样本。
    let ordinary = config.delays_by_species.get(&species).or_else(|| {
        (config.delay_species == Some(species)
            || (config.target.species == species
                && config.delay_species.is_none()
                && !config.delay.is_default()))
        .then_some(&config.delay)
    });
    if starter_auto && let Some(recipe) = ManagedRecipe::from_species(species) {
        return recipe.policy(config, ordinary);
    }
    ordinary.cloned().unwrap_or_default()
}

// SPEC-09：保留运行器的估算入口，样本状态与估算共用借用历史的适配层。
pub use crate::delay::estimate_delay;

fn ledger_strategy(strategy: StoreStrategy) -> DelayStrategy {
    match strategy {
        StoreStrategy::Fixed => DelayStrategy::Fixed,
        StoreStrategy::Last => DelayStrategy::Last,
        StoreStrategy::Mode => DelayStrategy::Mode,
        StoreStrategy::Median => DelayStrategy::Median,
        StoreStrategy::Mean => DelayStrategy::Rolling,
        StoreStrategy::Ema => DelayStrategy::Ema,
        StoreStrategy::TrimmedMean => DelayStrategy::Trimmed,
        StoreStrategy::DenseInterval => DelayStrategy::Dense,
    }
}

fn validate_round(
    round: &RoundFrozen,
    species: u16,
    recipe: HuntRecipe,
    escape: bool,
) -> Result<(), WorkflowFailure> {
    if round.species != species
        || !round
            .target
            .as_ref()
            .is_some_and(|target| target.species == species && !target.groups.is_empty())
    {
        return Err(WorkflowFailure::script("本轮缺少与运行物种一致的目标条件"));
    }
    if !recipe.valid_threshold(round.shiny_threshold_sec.unwrap_or(0.0), escape) || round.delay < 0
    {
        return Err(WorkflowFailure::script("Delay 或判闪阈值无效"));
    }
    if let Some(managed) = recipe.managed() {
        managed.validate_delay(round.delay)?;
    }
    if let Some(target) = &round.target {
        target
            .groups
            .iter()
            .map(rng_filter)
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
}

/// 同步驱动一次定点自动化。调用者为该运行提供独占准入令牌和设备代数。
pub struct HuntRunner<'a> {
    frozen: HuntRunFrozen,
    provider: &'a dyn RoundConfigProvider,
}

impl<'a> HuntRunner<'a> {
    pub fn new(frozen: HuntRunFrozen, provider: &'a dyn RoundConfigProvider) -> Self {
        Self { frozen, provider }
    }

    /// 从准备阶段进入运行，直到循环结束或生成停机报告。
    /// 准入、账本失败通过 `Err` 返回，运行阶段的失败记录为停机报告。
    pub fn run(&self, ctx: &AutomationContext<'_>) -> Result<Arc<StopReport>, WorkflowFailure> {
        let result = self.run_admitted(ctx);
        if let Err(error) = &result {
            ctx.abort_run(error.code);
        }
        result
    }

    /// SPEC-06/LOCK：由宿主统一处理尚未入账的失败，避免先排空而丢失保护回执。
    /// 使用已准入的定点或托管上下文。返回 `Err` 时宿主须按是否已建轮调用
    /// [`AutomationContext::abort_with_report`] 或 [`AutomationContext::finish_run`]。
    pub fn run_admitted(
        &self,
        ctx: &AutomationContext<'_>,
    ) -> Result<Arc<StopReport>, WorkflowFailure> {
        let config = &self.frozen.config;
        let prepared = &self.frozen.prepared;
        let kind = self.frozen.recipe.kind();
        if (prepared.video_generation, prepared.controller_generation)
            != (ctx.expected_video_gen, ctx.expected_controller_gen)
        {
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                "定点设备代数与准备阶段不一致",
            ));
        }
        ctx.start_run(RunInfo {
            kind,
            start_point: config.start,
            loop_mode: config.loop_mode,
            started_at: (ctx.wall_now_ms)(),
        })?;
        let mut guard = HuntGuard::default();
        let mut previous_target = prepared.first_round.target.clone();
        let mut round = 1;
        loop {
            let key = RoundKey::new(ctx.permit.run_id(), round);
            let first = round == 1;
            let start = if first {
                config.start
            } else {
                StartPoint::Script
            };
            let phase = match start {
                StartPoint::Script => Phase::SeedScript,
                StartPoint::Capture => Phase::Capture,
                StartPoint::Correction => Phase::Correction,
            };
            let species = self.frozen.encounter.species;
            let latest = if first {
                Ok(prepared.first_round.clone())
            } else {
                ctx.check().and_then(|()| {
                    self.provider
                        .latest_round_params(species, self.frozen.recipe.is_managed())
                })
            };
            let latest = latest.and_then(|mut frozen| {
                frozen.script_wait_frames = self.frozen.wait_frames;
                frozen.target = frozen.target.or_else(|| previous_target.clone());
                validate_round(&frozen, species, self.frozen.recipe, config.escape_continue)?;
                // SPEC-02/05：下轮生效的 Delay 可能变小，已冻结的空槽不能在重启游戏后才发现无法逼近预留。
                if !first
                    && prepared.transition.is_some()
                    && !prepared.scripts.contains_key("advance")
                    && needs_transition_advance(config, frozen.delay, frozen.script_wait_frames)
                {
                    return Err(WorkflowFailure::script(
                        "最晚触发帧超过过场预留，请选择过帧脚本",
                    ));
                }
                Ok(frozen)
            });
            let frozen = latest
                .as_ref()
                .cloned()
                .unwrap_or_else(|_| prepared.first_round.clone());
            previous_target = frozen.target.clone();
            ctx.start_round(&key, kind, phase, frozen.clone())?;
            let mut execution = HuntRound {
                runner: self,
                ctx,
                key: &key,
                frozen: &frozen,
                phase,
                search_count: 0,
                snapshot_id: None,
                parent_snapshot_id: None,
                // SPEC-09: 测种脚本重启游戏，队首回到存档中声明的初始状态。
                sync_active: self.frozen.sync_lead.is_some() && config.sync_mode == "sync",
                locked_target: None,
            };
            let result = latest.and_then(|_| execution.play(start, &mut guard));
            // SPEC-10: 首轮可以从玩家当前现场起步，重开游戏必须有测种脚本。
            let final_round =
                !allows_next(config.loop_mode, round) || !prepared.scripts.contains_key("seed");
            let terminal = match result {
                Ok(RoundFlow::Stop(terminal)) => terminal,
                Ok(RoundFlow::Next(next)) if !final_round => {
                    ctx.finish_round(&key, next.outcome)?;
                    round += 1;
                    continue;
                }
                Ok(RoundFlow::Next(next)) => next,
                Err(error) => Terminal::failure(error),
            };
            return ctx.finish_run(
                &key,
                terminal.outcome,
                terminal.report(key.clone(), execution.phase),
            );
        }
    }
}

fn completed_battle(confirmed_not_shiny: bool) -> RoundFlow {
    // SPEC-LOOP / SPEC-19: 任务完成只说明脚本跑完；对话或反查确认后才能记为未闪。
    let (outcome, detail) = if confirmed_not_shiny {
        (RoundOutcome::NotShiny, "本轮已判定为未闪。")
    } else {
        (
            RoundOutcome::Unknown,
            "本轮未取得自动判闪结果，请人工核对。",
        )
    };
    RoundFlow::Next(Terminal::new(
        StopCode::Completed,
        outcome,
        "定点轮次结束",
        detail,
    ))
}

#[derive(Default)]
struct HuntGuard {
    consecutive_capture_failures: u32,
    same_seed_empty_streak: Option<(SeedPair64, u32)>,
    rescued_this_round: bool,
    // SPEC-21: 重开若测回同一 Seed 和筛选，复用上一张原表数据，轮次状态独立。
    batch: Option<SearchBatch>,
}

impl HuntGuard {
    fn captured(&mut self) {
        self.consecutive_capture_failures = 0;
    }
    fn capture_failed(&mut self) -> bool {
        self.consecutive_capture_failures += 1;
        self.consecutive_capture_failures >= MAX_CAPTURE_FAILURES
    }
    fn searched(&mut self, seed: SeedPair64, empty: bool) -> bool {
        if !empty {
            self.same_seed_empty_streak = None;
            return false;
        }
        let count = self
            .same_seed_empty_streak
            .filter(|(last, _)| *last == seed)
            .map_or(1, |(_, count)| count + 1);
        self.same_seed_empty_streak = Some((seed, count));
        count >= MAX_SAME_SEED_EMPTY
    }
}

struct HuntRound<'a, 'run, 'ctx> {
    runner: &'a HuntRunner<'run>,
    ctx: &'a AutomationContext<'ctx>,
    key: &'a RoundKey,
    frozen: &'a RoundFrozen,
    phase: Phase,
    search_count: u32,
    snapshot_id: Option<String>,
    parent_snapshot_id: Option<String>,
    sync_active: bool,
    locked_target: Option<(u64, SyncSource)>,
}

#[derive(Clone, Copy)]
struct Position {
    seed: SeedPair64,
    anchor: AdvAnchor,
}

// SPEC-21: 键只保存 Seed 的绝对推进、来源和同步去重信息；完整行由展示列共享。
type SearchKey = (u32, Lead, u32, u32);
type SearchRow = (usize, u64, Lead, Option<u64>);

struct SearchBlock {
    // SPEC-21：原表中本块的首行号，复核跨入尾部时不能从第一块开始重新生成。
    base: usize,
    start: u64,
    count: usize,
    residues: [Vec<u16>; 2],
}

struct SearchBatch {
    seed: SeedPair64,
    target: bdsp_ledger::HuntTarget,
    origin_round: u32,
    last_adv: Option<u64>,
    end: u64,
    leads: Vec<(Lead, Vec<RngFilter>)>,
    keys: Vec<SearchKey>,
    tail: Vec<SearchBlock>,
    columns: CandidateColumns,
    display: Vec<SearchRow>,
}

impl SearchBatch {
    fn chunk_end(&self, from: u64) -> u64 {
        self.end.min(from.saturating_add(SEARCH_CHUNK_FRAMES - 1))
    }

    fn match_key(row: &StaticRow, lead: Lead) -> SearchKey {
        (row.advances as u32, lead, row.pid, row.ec)
    }
}

struct SearchResult {
    retained: Vec<SearchRow>,
    reachable: Vec<bool>,
    first: Option<SearchRow>,
    // 上次已纳入计算的最低候选 Adv（含）。顺延时只扣除新排除的区间。
    after: u64,
    raw_count: usize,
    reachable_count: usize,
    // SPEC-07/09：只保留本次时钟复核需要的状态。相同来源有冲突才保存重复行位置。
    at: f64,
    current: u64,
    timeline: Option<TimelineClock>,
    blocked_lead: Option<bool>,
    blocked_count: usize,
    duplicates: HashMap<SearchIdentity, BTreeSet<usize>>,
    preferred: Option<(SearchRow, SearchIdentity)>,
}

// SPEC-09：同来源、同 PID/EC 才互相遮挡。不同队首即使帧和精灵完全相同也分别参与选择。
type SearchIdentity = (bool, u32, u32);

impl SearchResult {
    // SPEC-09/21：原锁可能暂时被更早的同源行挡住。复核后先尝试恢复它，才取最早行。
    fn locked(&self) -> Option<SearchRow> {
        self.preferred
            .filter(|(row, id)| {
                self.duplicates
                    .get(id)
                    .is_none_or(|group| !group.contains(&row.0))
            })
            .map(|(row, _)| row)
            .or(self.first)
    }

    // SPEC-07/09/17：移除刚过期或进入等待窗口才确认会跳过的行。只有最后一个副本过期
    // 才减少可达总数。若被遮挡的下一行在展示内，还须同步点亮它，不能只改锁定帧。
    fn expire(&mut self, batch: &SearchBatch, index: usize, id: SearchIdentity) {
        if self.blocked_lead == Some(id.0) {
            self.blocked_count -= 1;
            return;
        }
        if self.first.is_some_and(|row| row.0 == index) {
            self.first = None;
        }
        if self.preferred.is_some_and(|(row, _)| row.0 == index) {
            self.preferred = None;
        }
        let mut mark = |i, live| {
            if let Ok(slot) = batch.display.binary_search_by_key(&i, |row| row.0) {
                self.reachable[slot] = live;
            }
        };
        mark(index, false);
        if let Some(group) = self.duplicates.get_mut(&id) {
            // SPEC-03/09：窗口末端跳帧可能先淘汰尚在遮挡中的行，此时首行仍在，计数不变。
            if group.remove(&index) {
                return;
            }
            if let Some(first) = group.pop_first() {
                mark(first, true);
                return;
            }
        }
        self.reachable_count -= 1;
    }
}

struct Selection {
    candidate: Candidate,
    trigger: u64,
}

#[allow(clippy::large_enum_variant)]
enum RoundFlow {
    Next(Terminal),
    Stop(Terminal),
}

struct Terminal {
    code: StopCode,
    outcome: RoundOutcome,
    title: &'static str,
    detail: String,
    evidence: Vec<EvidenceItem>,
    candidate_ids: Vec<String>,
    candidate_refs: Vec<CandidateRef>,
    suggestions: Vec<Suggestion>,
    frame_preserved: Option<bool>,
}

impl Terminal {
    fn new(
        code: StopCode,
        outcome: RoundOutcome,
        title: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            outcome,
            title,
            detail: detail.into(),
            evidence: Vec::new(),
            candidate_ids: Vec::new(),
            candidate_refs: Vec::new(),
            suggestions: Vec::new(),
            frame_preserved: None,
        }
    }
    fn failure(error: WorkflowFailure) -> Self {
        let (outcome, title) = match error.code {
            StopCode::User | StopCode::UserStopped => (RoundOutcome::UserStopped, "已停止自动定点"),
            StopCode::DeviceLost => (RoundOutcome::DeviceLost, "定点设备连接已变化"),
            StopCode::CaptureExhausted => (RoundOutcome::CaptureExhausted, "连续测种失败"),
            StopCode::MissedTrigger => (RoundOutcome::MissedTrigger, "已错过目标时机"),
            _ => (RoundOutcome::ScriptError, "自动定点执行失败"),
        };
        Self::new(error.code, outcome, title, error.message)
    }
    fn report(self, key: RoundKey, phase: Phase) -> StopReport {
        StopReport {
            key,
            phase,
            code: self.code,
            title: self.title.into(),
            detail: self.detail,
            evidence: self.evidence,
            candidate_ids: self.candidate_ids,
            suggestions: self.suggestions,
            outcome: None,
            inputs_stopped: None,
            controller_neutral: None,
            candidate_refs: self.candidate_refs,
            frame_preserved: self.frame_preserved,
            frame_path: None,
        }
    }
}

impl HuntRound<'_, '_, '_> {
    fn play(
        &mut self,
        start: StartPoint,
        guard: &mut HuntGuard,
    ) -> Result<RoundFlow, WorkflowFailure> {
        let run = &self.runner.frozen;
        guard.rescued_this_round = false;
        self.ctx.check()?;
        let initial = match start {
            StartPoint::Script => {
                // SPEC-01: 重启游戏前才自愈缩放，直接捕获或校正保留玩家框眼画面。
                self.ctx.recover_zoom()?;
                self.script("seed", Phase::SeedScript, "运行测种脚本")?;
                self.capture_with_guard(guard, false)?
            }
            StartPoint::Capture => self.capture_with_guard(guard, false)?,
            StartPoint::Correction => {
                let (seed, hint) = run.prepared.existing_seed.expect("校正入口已预检");
                self.relocate(
                    seed,
                    hint,
                    &run.prepared.seed,
                    CorrectionKind::Normal,
                    run.config.correction.attempts.max(1),
                )?
            }
        };
        let Some(position) = initial else {
            guard.same_seed_empty_streak = None;
            if start == StartPoint::Correction {
                return match self.reseed(guard)? {
                    Some(position) => self.hunt(position, guard),
                    None => Ok(missed("校正失败，未能重新定位 Seed")),
                };
            }
            return Ok(RoundFlow::Next(Terminal::new(
                StopCode::CaptureExhausted,
                RoundOutcome::Missed,
                "测种未成功",
                "本轮未恢复 Seed，请核对模板、捕获时机与眼睛区域。",
            )));
        };
        self.hunt(position, guard)
    }

    fn hunt(
        &mut self,
        mut position: Position,
        guard: &mut HuntGuard,
    ) -> Result<RoundFlow, WorkflowFailure> {
        let run = &self.runner.frozen;
        let mut after_adv = None;
        let mut escaped = false;
        let mut passed_transition = false;
        let mut had_reachable = false;
        let mut missed_before_hit = false;
        let mut search_kind = SearchSnapshotKind::Initial;
        // SPEC-07/21：只有首键前错过才交还筛选状态。校正、换队首、逃跑、重测及新轮均重算可达性。
        let mut resume = None;
        loop {
            // SPEC-21: 候选取决于 Seed 和筛选，校正、同 Seed 补测和同条件重开只更新筛选视图。
            if !guard.batch.as_ref().is_some_and(|batch| {
                batch.seed == position.seed && Some(&batch.target) == self.frozen.target.as_ref()
            }) {
                guard.batch = Some(self.prepare_search(&position, after_adv)?);
            } else if self.snapshot_id.is_none() {
                self.phase(Phase::Search, "复用 Seed 候选表")?;
                self.begin_search_snapshot();
            }
            let batch = guard.batch.as_ref().expect("已准备搜索批次");
            let last_adv = batch.last_adv;
            let (selection, view) =
                self.lock_search(&position, batch, after_adv, search_kind, resume.take())?;
            search_kind = SearchSnapshotKind::Refilter;
            let Some(selection) = selection else {
                // SPEC-17: 筛出来的候选可能全部已经错过，熔断看真正可达数，每轮至多累计一次。
                let blocked_switch = view.blocked_count > 0;
                if guard.searched(position.seed, !had_reachable && view.reachable_count == 0) {
                    return Ok(RoundFlow::Stop(Terminal::new(
                        StopCode::SameSeedNoCandidate,
                        RoundOutcome::NoCandidate,
                        "连续三轮同 Seed 无候选",
                        if blocked_switch {
                            "请确认测种脚本已重启游戏。当前可达目标均需换队首，请选择支持换队首的过帧脚本。"
                        } else {
                            "请确认测种脚本成功重启游戏，并核对搜索与筛选设置。"
                        },
                    )));
                }
                if escaped {
                    // SPEC-19: 逃跑已经结束上一场战斗，校正后无可达候选只按轮次收尾。
                    return Ok(completed_battle(true));
                }
                if missed_before_hit {
                    return Ok(missed("已错过锁定目标，当前 Seed 没有更晚的可达触发帧"));
                }
                return Ok(RoundFlow::Next(Terminal::new(
                    StopCode::NoCandidate,
                    RoundOutcome::NoCandidate,
                    "本轮没有可达目标",
                    // SPEC-09/17：仅当另一队首本可执行时提示补脚本。迟到、逃跑耗尽仍沿用各自的结论。
                    if blocked_switch {
                        "当前可达目标均需换队首，请选择支持换队首的过帧脚本。"
                    } else {
                        "当前 Seed 在搜索范围内没有可执行的目标。"
                    },
                )));
            };
            had_reachable = true;
            guard.searched(position.seed, false);
            let selected_sync = selection.candidate.sync_source == Some(SyncSource::Sync);
            let switch_lead = run.sync_lead.is_some() && selected_sync != self.sync_active;
            let current = self.current(&position)?;
            let Some(remaining) = selection.trigger.checked_sub(current) else {
                self.mark_missed(&selection)?;
                missed_before_hit = true;
                self.locked_target = None;
                resume = Some(view);
                continue;
            };
            let plan = advance_plan(
                remaining,
                if run.prepared.transition.is_some() {
                    run.config.transition_reserve
                } else {
                    0
                },
                run.config.max_wait,
                switch_lead,
                passed_transition,
                run.recipe == HuntRecipe::Custom,
                run.config.correction.max_adv,
            );
            let template = Self::active_template(&run.prepared, passed_transition);
            let relocation = match plan {
                AdvancePlan::Transition => {
                    self.script("transition", Phase::Transition, "运行过场脚本")?;
                    passed_transition = true;
                    let template = Self::active_template(&run.prepared, true);
                    Some(self.relocate(
                        position.seed,
                        0,
                        template,
                        CorrectionKind::FirstTransition,
                        2,
                    )?)
                }
                AdvancePlan::Advance(frames) => {
                    if !run.prepared.scripts.contains_key("advance") {
                        return Ok(missed("剩余推进超过等待或过场预留，请配置过帧脚本"));
                    }
                    self.phase(Phase::Advance, "运行过帧脚本")?;
                    // SPEC-05: 普通过帧仍可重测；预留前与过场后都保持原 Seed 校正。
                    let threshold = if !passed_transition
                        && run.config.transition_reserve > 0
                        && run.prepared.transition.is_some()
                    {
                        u32::MAX
                    } else {
                        run.config.correction.max_adv
                    };
                    match self.advance(
                        current,
                        frames,
                        threshold,
                        passed_transition,
                        switch_lead,
                    )? {
                        AdvanceRecovery::Recapture => {
                            if let Some(next) = self.recapture_seed(guard)? {
                                if position.seed != next.seed {
                                    after_adv = None;
                                    self.locked_target = None;
                                    search_kind = SearchSnapshotKind::Reseed;
                                }
                                position = next;
                                continue;
                            }
                            return Ok(missed("过帧后未能重新测种"));
                        }
                        AdvanceRecovery::Relocate { hint } => Some(self.relocate(
                            position.seed,
                            hint,
                            template,
                            CorrectionKind::active(passed_transition),
                            if passed_transition {
                                2
                            } else {
                                run.config.correction.attempts
                            },
                        )?),
                    }
                }
                AdvancePlan::Restart => {
                    return Ok(missed("过场后需补过帧量超过重测阈值，结束本轮"));
                }
                // SPEC-03/10：原地补救和逃跑后重测即使得到同一 Seed，40 眨也只会给出线性起点。
                // 以当前锚点为准，只有成功的噪声校正才能提供撞闪所需的 Timeline。
                AdvancePlan::Wait
                    if run.recipe == HuntRecipe::Custom
                        && template.one_pk_npc
                        && matches!(position.anchor.mode, AdvanceMode::Tracking { .. })
                        && run.config.correction.attempts > 0 =>
                {
                    Some(self.relocate(
                        position.seed,
                        current,
                        template,
                        CorrectionKind::Normal,
                        run.config.correction.attempts,
                    )?)
                }
                AdvancePlan::Wait => None,
            };
            if let Some(relocated) = relocation {
                if let Some(next) = relocated {
                    // SPEC-21: 校正只重置当前推进锚点，同一颗 Seed 继续使用原表。
                    position = next;
                } else if passed_transition {
                    // SPEC-10: 过场画面已换模板，连败两次直接重开，不能拿起点模板原地测种。
                    return Ok(missed("过场校正连续两次失败，结束本轮"));
                } else if let Some(next) = self.reseed(guard)? {
                    if position.seed != next.seed {
                        search_kind = SearchSnapshotKind::Reseed;
                        after_adv = None;
                        self.locked_target = None;
                    }
                    position = next;
                } else {
                    return Ok(missed("过帧后未能校正推进"));
                }
                // SPEC-05: 同一 Seed 反复校正，直到进入等待窗口或确定目标已经错过。
                continue;
            }
            let attempt = self.with_judgment(|this, start_observing, stop_hit| match run.recipe {
                HuntRecipe::Managed(recipe) => {
                    let (phase, title) = recipe.spec().action;
                    this.phase(phase, title)?;
                    recipe.run(
                        this.ctx,
                        this.key,
                        &position.anchor,
                        selection.candidate.adv,
                        this.frozen.delay,
                        start_observing,
                    )?;
                    Ok(true)
                }
                HuntRecipe::Custom => {
                    this.hit(&mut position, &selection, start_observing, stop_hit)
                }
            });
            let (landed, measurement) = match attempt {
                Err(error)
                    if let Some((outcome, title, restart)) =
                        run.recipe.managed().and_then(|r| r.recovery(error.code)) =>
                {
                    let report = Terminal::new(error.code, outcome, title, error.message);
                    return Ok(if restart {
                        RoundFlow::Next(report)
                    } else {
                        RoundFlow::Stop(report)
                    });
                }
                other => other?,
            };
            if !landed {
                // SPEC-07 / SPEC-31: 末段余量不足时当前帧还可能被旧候选视图选中，显式顺延。
                self.mark_missed(&selection)?;
                after_adv = Some(selection.candidate.adv);
                missed_before_hit = true;
                self.locked_target = None;
                resume = Some(view);
                continue;
            }
            let confirmed_by_dialog = measurement.as_ref().is_some_and(Result::is_ok);
            if let Some(report) = self.judge_shiny(&selection, measurement)? {
                return Ok(RoundFlow::Stop(report));
            }
            if confirmed_by_dialog
                && run.config.escape_continue
                && run.prepared.scripts.contains_key("escape")
                && last_adv.is_some_and(|adv| adv > selection.candidate.adv)
            {
                // SPEC-19: 原表还有晚候选便先逃跑；战斗时钟不能决定普通校正后的可达性。
                self.script("escape", Phase::Escape, "运行逃跑脚本，继续本轮搜索")?;
                escaped = true;
                missed_before_hit = false;
                after_adv = Some(selection.candidate.adv);
                self.locked_target = None;
                // SPEC-04: 回到测种现场后，立即丢弃过场状态和时钟，再用正常模板校正。
                passed_transition = false;
                position.anchor.mode = AdvanceMode::Tracking {
                    npc: run.prepared.seed.npc,
                };
                let hint = self.current(&position)?.max(selection.candidate.adv);
                if let Some(next) = self.relocate(
                    position.seed,
                    hint,
                    &run.prepared.seed,
                    CorrectionKind::Normal,
                    run.config.correction.attempts,
                )? {
                    position = next;
                } else if let Some(next) = self.reseed(guard)? {
                    if position.seed != next.seed {
                        search_kind = SearchSnapshotKind::Reseed;
                        after_adv = None;
                    }
                    position = next;
                } else {
                    return Ok(missed("逃跑后未能校正推进"));
                }
                continue;
            }
            let (protection, confirmed_by_reverse) = self.reverse(&position, &selection)?;
            if let Some(report) = protection {
                return Ok(RoundFlow::Stop(report));
            }
            return Ok(completed_battle(
                confirmed_by_dialog || confirmed_by_reverse,
            ));
        }
    }

    fn advance(
        &mut self,
        current: u64,
        frames: u64,
        threshold: u32,
        passed: bool,
        switch_lead: bool,
    ) -> Result<AdvanceRecovery, WorkflowFailure> {
        let script = self.get_script("advance")?;
        // SPEC-05/09：跨轮复用冻结脚本时按本段所需开关复核，缺声明须在控制器接管前拒绝。
        if let Some(issue) = script.missing_advance_input(passed, switch_lead) {
            return Err(WorkflowFailure::script(issue));
        }
        let recovery = advance_and_plan(
            script,
            self.ctx,
            current,
            frames,
            threshold,
            passed,
            switch_lead,
        )?;
        // SPEC-09: 脚本报错或取消不能当作交换成功；后续分段复用原始开关值。
        if switch_lead {
            self.sync_active = !self.sync_active;
        }
        Ok(recovery)
    }

    fn mark_missed(&self, selection: &Selection) -> Result<(), WorkflowFailure> {
        self.warning(format!(
            "已错过 {} 帧撞闪目标，继续搜索同 Seed",
            selection.candidate.adv
        ))
    }

    fn active_template(prepared: &HuntPreparation, passed_transition: bool) -> &HuntSeedTemplate {
        if passed_transition {
            prepared.transition.as_ref().unwrap_or(&prepared.seed)
        } else {
            &prepared.seed
        }
    }

    fn phase(&mut self, phase: Phase, label: &str) -> Result<(), WorkflowFailure> {
        self.phase = phase;
        self.ctx.phase(self.key, phase, label)
    }

    fn script(&mut self, slot: &str, phase: Phase, label: &str) -> Result<(), WorkflowFailure> {
        self.phase(phase, label)?;
        self.get_script(slot)?.run(self.ctx, None)
    }

    fn get_script(&self, slot: &str) -> Result<&FrozenScript, WorkflowFailure> {
        self.runner
            .frozen
            .prepared
            .scripts
            .get(slot)
            .ok_or_else(|| WorkflowFailure::script(format!("未配置 {slot} 脚本")))
    }

    fn capture_with_guard(
        &mut self,
        guard: &mut HuntGuard,
        reseed: bool,
    ) -> Result<Option<Position>, WorkflowFailure> {
        self.phase(
            if reseed {
                Phase::Reseed
            } else {
                Phase::Capture
            },
            if reseed {
                "补救重测 Seed"
            } else {
                "采集 40 次眨眼"
            },
        )?;
        let template = &self.runner.frozen.prepared.seed;
        let lease = self.blink_lease()?;
        let _overlay = BlinkOverlayGuard::new(self.ctx.sink, self.ctx.expected_video_gen);
        // 首眨到达前先发出 0/40，确保自动测种与补救重测进入阶段后立即显示进度。
        self.emit_capture_progress(0, 40, CaptureWireMode::Seed);
        let capture = self.capture_inputs(template, Some(&lease));
        let result = blink::capture_seed_40(&capture, template.npc, |event| {
            self.capture_progress(event, CaptureWireMode::Seed)
        });
        drop(_overlay);
        let release = lease.release_neutral();
        self.ctx.check()?;
        release?;
        match result {
            Ok(seed) => {
                guard.captured();
                let seed_pair = SeedPair64::from(seed.anchor.state);
                // SPEC-15: 普通测种、托管测种及补救重测共用同一个工具页回填槽。
                let recipe = self.runner.frozen.recipe;
                self.ctx.sink.on_seed_captured(seed_pair, recipe.kind());
                let anchor = match recipe {
                    HuntRecipe::Managed(managed) => managed.anchor(seed.anchor),
                    HuntRecipe::Custom => AdvAnchor {
                        mode: AdvanceMode::Tracking { npc: template.npc },
                        ..seed.anchor
                    },
                };
                Ok(Some(Position {
                    seed: seed_pair,
                    anchor,
                }))
            }
            Err(error) if recoverable_blink(&error) => {
                self.warning(error.to_string())?;
                if guard.capture_failed() {
                    return Err(WorkflowFailure::new(
                        StopCode::CaptureExhausted,
                        "连续 5 次测种失败，自动流程已停止。",
                    ));
                }
                Ok(None)
            }
            Err(error) => Err(self.blink_failure(error)),
        }
    }

    fn blink_lease(
        &self,
    ) -> Result<bdsp_actions::controller_port::ControllerLease, WorkflowFailure> {
        // SPEC-18: 占锁与实际保活写入失败都需留下告警供玩家排障。
        self.ctx.lease_with_warning(|err| {
            let _ = self.warning(format!("眨眼保活租约失败：{err}"));
        })
    }

    fn capture_inputs<'a>(
        &'a self,
        template: &'a HuntSeedTemplate,
        keepalive: Option<&'a bdsp_actions::controller_port::ControllerLease>,
    ) -> BlinkCapture<'a> {
        BlinkCapture {
            ctx: self.ctx.action_context(),
            hub: self.ctx.frame_hub.as_ref(),
            video_generation: self.ctx.expected_video_gen,
            template: &template.template,
            config: BlinkCaptureConfig {
                entry: BlinkEntryMode::Automated,
                ..template.capture
            },
            keepalive,
        }
    }

    fn emit_capture_progress(&self, done: u32, total: u32, mode: CaptureWireMode) {
        self.ctx.sink.on_event(WorkflowEvent::CaptureProgress {
            key: self.key.clone(),
            done,
            total,
            mode,
        });
    }

    fn capture_progress(&self, event: BlinkEvent, mode: CaptureWireMode) {
        match event {
            BlinkEvent::Progress(progress) => {
                self.emit_capture_progress(progress.done as u32, progress.total as u32, mode);
            }
            BlinkEvent::Sample(sample) => {
                self.ctx
                    .sink
                    .on_blink_sample(self.ctx.expected_video_gen, Some(sample));
            }
            // SPEC-18: 保活失败不会打断采集，但用户必须看到日志和账本告警。
            BlinkEvent::KeepAliveFailed { blink, error } => {
                let _ = self.warning(format!("第 {blink} 眨保活失败：{error}"));
            }
        }
    }

    fn blink_failure(&self, error: BlinkActionError) -> WorkflowFailure {
        match error {
            BlinkActionError::Action(action) => self
                .ctx
                .with_action::<()>(Err(action))
                .expect_err("已提供动作错误"),
            other => WorkflowFailure::script(other),
        }
    }

    fn relocate(
        &mut self,
        seed: SeedPair64,
        hint: u64,
        template: &HuntSeedTemplate,
        kind: CorrectionKind,
        attempts: u32,
    ) -> Result<Option<Position>, WorkflowFailure> {
        if attempts == 0 {
            return Ok(None);
        }
        self.phase(Phase::Correction, "重新定位 Seed 推进位置")?;
        let limit = u64::from(self.runner.frozen.config.correction.max_adv);
        let (mode, hint, limit, clock) = kind.settings(template, hint, limit);
        let total = match mode {
            ReidentifyMode::Regular { .. } => 7,
            ReidentifyMode::OnePokemonNpc => 20,
        };
        for _ in 0..attempts {
            self.ctx.check()?;
            // SPEC-18: 20 眨的第十眨按 L，复用当前自动流程的控制权，7 眨不发键。
            let lease = if mode == ReidentifyMode::OnePokemonNpc {
                Some(self.blink_lease()?)
            } else {
                None
            };
            let capture = self.capture_inputs(template, lease.as_ref());
            let _overlay = BlinkOverlayGuard::new(self.ctx.sink, self.ctx.expected_video_gen);
            // 每次校正尝试开始前先推 0/total，避免首眨前无进度显示及重试时沿用上次计数。
            self.emit_capture_progress(0, total, CaptureWireMode::Correction);
            // SPEC-03: 有提示的噪声校正窗口落空时由动作层复用采样回退全量；7 眨保留配置上限。
            let result = blink::reidentify_seed_with_limit(
                &capture,
                seed.into(),
                hint,
                mode,
                0,
                limit,
                |event| self.capture_progress(event, CaptureWireMode::Correction),
            );
            drop(_overlay);
            let released = lease.map(|lease| lease.release_neutral()).transpose();
            self.ctx.check()?;
            released?;
            match result {
                Ok(hit) => {
                    return Ok(Some(Position {
                        seed,
                        anchor: AdvAnchor {
                            state: hit.state,
                            advances: hit.advances,
                            measured_at_sec: hit.measured_at_sec,
                            mode: clock,
                        },
                    }));
                }
                Err(error) if recoverable_blink(&error) => self.warning(error.to_string())?,
                Err(error) => return Err(self.blink_failure(error)),
            }
        }
        Ok(None)
    }

    fn reseed(&mut self, guard: &mut HuntGuard) -> Result<Option<Position>, WorkflowFailure> {
        let correction: &HuntCorrection = &self.runner.frozen.config.correction;
        // SPEC-10: 普通校正可原地 40 眨补救；同轮最多一次，失败累计到全局熔断。
        if correction.on_fail != "reseed" || guard.rescued_this_round {
            return Ok(None);
        }
        guard.rescued_this_round = true;
        self.recapture_seed(guard)
    }

    fn recapture_seed(
        &mut self,
        guard: &mut HuntGuard,
    ) -> Result<Option<Position>, WorkflowFailure> {
        for _ in 0..self.runner.frozen.config.correction.reseed_attempts {
            if let Some(seed) = self.capture_with_guard(guard, true)? {
                return Ok(Some(seed));
            }
        }
        Ok(None)
    }

    fn request(&self, seed: SeedPair64, range: ScanRange, lead: Lead) -> StaticRequest {
        let run = &self.runner.frozen;
        StaticRequest {
            seed,
            range,
            encounter: run.encounter,
            // SPEC-32: 普通与同步搜索及反查都读取同一份启动时冻结的玩家档案。
            profile: run.prepared.profile,
            lead,
        }
    }

    fn current(&self, position: &Position) -> Result<u64, WorkflowFailure> {
        project_adv(&position.anchor, self.ctx.now_sec())
            .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))
    }

    #[cfg(test)]
    fn search(
        &mut self,
        position: &Position,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
    ) -> Result<(Option<Selection>, usize), WorkflowFailure> {
        let batch = self.prepare_search(position, after_adv)?;
        self.lock_search(position, &batch, after_adv, kind, None)
            .map(|(selection, view)| (selection, view.reachable_count))
    }

    fn scan_search_chunk(
        &self,
        position: &Position,
        batch: &SearchBatch,
        from: u64,
        through: u64,
    ) -> Result<Vec<(StaticRow, Lead)>, WorkflowFailure> {
        // SPEC-21: 初扫、补展示和超预算块回放都要及时响应设备异常及取消。
        self.ctx.check()?;
        let range = ScanRange {
            initial_adv: from,
            extra_adv: through - from,
            offset: 0,
        };
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let mut chunk = Vec::new();
        for (lead, filters) in &batch.leads {
            let rows =
                generate_static(&self.request(position.seed, range, *lead), filters, None)
                    .map_err(|error| WorkflowFailure::script(format!("定点搜索失败：{error:?}")))?;
            for mut row in rows {
                let mut groups = std::mem::take(&mut row.matched_groups);
                groups.retain(|&i| matches_extra(&target.groups[i], &row));
                row.matched_groups = groups;
                if !row.matched_groups.is_empty() {
                    chunk.push((row, *lead));
                }
            }
        }
        if batch.leads.len() > 1 {
            chunk.sort_by_key(|(row, _)| row.advances);
        }
        Ok(chunk)
    }

    fn begin_search_snapshot(&mut self) {
        // SPEC-21: 每轮发布自己的快照，底层行可与上一轮共享。
        self.search_count += 1;
        self.parent_snapshot_id = self.snapshot_id.replace(format!(
            "{}:{}:{}",
            self.key.run_id, self.key.round, self.search_count
        ));
    }

    fn prepare_search(
        &mut self,
        position: &Position,
        after_adv: Option<u64>,
    ) -> Result<SearchBatch, WorkflowFailure> {
        self.phase(Phase::Search, "搜索目标候选")?;
        self.begin_search_snapshot();
        let run = &self.runner.frozen;
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let filters = target
            .groups
            .iter()
            .map(rng_filter)
            .collect::<Result<Vec<_>, _>>()?;
        // SPEC-21: 配置为 Seed 的绝对上限，校正推进仅影响筛选视图。
        let end = u64::from(run.config.range);
        let leads = if let Some(Lead::Synchronize(nature)) = run.sync_lead {
            // SPEC-09: 单表只使用当前队首；体型筛选才查另一表，同步表覆盖性格筛选。
            let mut sync_filters = filters.clone();
            for filter in &mut sync_filters {
                filter.natures = vec![nature];
            }
            let normal = (Lead::None, filters);
            let sync = (Lead::Synchronize(nature), sync_filters);
            let (primary, secondary) = if self.sync_active {
                (sync, normal)
            } else {
                (normal, sync)
            };
            let mut leads = vec![primary];
            if has_body_filters(target) {
                leads.push(secondary);
            }
            leads
        } else {
            vec![(Lead::None, filters)]
        };
        let snapshot_id = self.snapshot_id.as_deref().expect("已准备搜索快照");
        let mut batch = SearchBatch {
            seed: position.seed,
            target: target.clone(),
            origin_round: self.key.round,
            last_adv: None,
            end,
            leads,
            keys: Vec::new(),
            tail: Vec::new(),
            columns: CandidateColumns::default(),
            display: Vec::new(),
        };
        // SPEC-21: 预记正常及过场线性步长，校正切时钟后仍可用原尾块摘要。
        let steps = if run.recipe.is_managed() || run.sync_lead.is_some() {
            [None, None]
        } else {
            [
                Some(usize::from(run.prepared.seed.npc) + 1),
                run.prepared
                    .transition
                    .as_ref()
                    .filter(|t| t.npc != run.prepared.seed.npc)
                    .map(|t| usize::from(t.npc) + 1),
            ]
        };
        let mut rows = Vec::new();
        let mut from = 0;
        loop {
            let chunk = self.scan_search_chunk(position, &batch, from, batch.chunk_end(from))?;
            // SPEC-19 / SPEC-21: 晚候选的存在与实时触发帧无关，统计包括溢出块与同步表。
            if let Some((row, _)) = chunk.last() {
                batch.last_adv = Some(row.advances);
            }
            // SPEC-21: 保留原轻量键预算；普通时钟的溢出块只需记录步长余数计数。
            if batch.tail.is_empty() && batch.keys.len() + chunk.len() <= MAX_SEARCH_MATCH_KEYS {
                let keys = chunk
                    .iter()
                    .map(|(row, lead)| SearchBatch::match_key(row, *lead))
                    .collect::<Vec<_>>();
                batch.keys.extend(keys);
                rows.extend(
                    chunk
                        .into_iter()
                        .take(MAX_CANDIDATES - rows.len())
                        .map(|(row, _)| row),
                );
            } else {
                let residues = steps.map(|step| {
                    let Some(step) = step else { return Vec::new() };
                    let mut residues = vec![0; step];
                    for (row, _) in &chunk {
                        residues[(row.advances % step as u64) as usize] += 1;
                    }
                    residues
                });
                batch.tail.push(SearchBlock {
                    base: batch
                        .tail
                        .last()
                        .map_or(batch.keys.len(), |block| block.base + block.count),
                    start: from,
                    count: chunk.len(),
                    residues,
                });
            }
            let to = batch.chunk_end(from);
            if to == end {
                break;
            }
            from = to + 1;
        }
        // SPEC-07: 先整理候选展示行；字符串分配等工作结束后才重新采样并发布锁定。
        let now_sec = self.ctx.now_sec();
        let result = self.search_result(position, &batch, after_adv, now_sec, true)?;
        let mut extra_rows = Vec::new().into_iter();
        let mut extra_end = None;
        for &(index, adv, lead, _) in &result.retained {
            let extra_row;
            let row = if let Some(row) = rows.get(index) {
                row
            } else {
                // SPEC-21: 展示优先保留可达行，只补生成含这些行的小块。
                if extra_end.is_none_or(|end| adv > end) {
                    extra_rows = self
                        .scan_search_chunk(position, &batch, adv, batch.chunk_end(adv))?
                        .into_iter();
                    extra_end = Some(batch.chunk_end(adv));
                }
                (extra_row, _) = extra_rows
                    .find(|(row, source)| row.advances == adv && *source == lead)
                    .ok_or_else(|| WorkflowFailure::script("定点搜索未能重建展示候选"))?;
                &extra_row
            };
            batch.columns.push(candidate_row(
                row,
                self.key.round,
                snapshot_id,
                lead,
                CandidateSource::Normal,
                None,
                false,
            ));
        }
        batch.display = result.retained;
        Ok(batch)
    }

    fn search_result(
        &self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        now_sec: f64,
        building_display: bool,
    ) -> Result<SearchResult, WorkflowFailure> {
        let run = &self.runner.frozen;
        let current = project_adv(&position.anchor, now_sec)
            .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
        let step = tracking_search_step(position, run);
        // SPEC-03/21：批内按 Adv 排序，两表共用固定偏移。逐候选沿同一事件序向前，不从末眨重算。
        let mut timeline = TimelineClock::new(&position.anchor);
        // SPEC-09：体型可能在下轮变更。只按实际冻结的过帧副本判断能否切换，不改原始双表与晚候选统计。
        let can_switch = run.prepared.scripts.get("advance").is_some_and(|script| {
            script
                .missing_advance_input(run.prepared.transition.is_some(), true)
                .is_none()
        });
        let mut result = SearchResult {
            retained: Vec::new(),
            reachable: vec![false; batch.display.len()],
            first: None,
            after: after_adv.map_or(0, |adv| adv.saturating_add(1)),
            raw_count: 0,
            reachable_count: 0,
            at: now_sec,
            current,
            timeline: None,
            blocked_lead: (run.sync_lead.is_some() && !can_switch).then_some(!self.sync_active),
            blocked_count: 0,
            duplicates: HashMap::new(),
            preferred: None,
        };
        let mut unreachable = Vec::new();
        let mut seen = HashSet::new();
        let mut display = batch.display.iter().enumerate().peekable();
        let offset = (self.frozen.delay as u64).checked_add(self.frozen.script_wait_frames);
        let lower = offset
            .and_then(|offset| current.checked_add(offset))
            .map(|adv| adv.max(result.after));
        for block in std::iter::once(None).chain(batch.tail.iter().map(Some)) {
            self.ctx.check()?;
            let replayed;
            let keys = if let Some(block) = block {
                let end = batch.chunk_end(block.start);
                let display_here = display
                    .peek()
                    .is_some_and(|(_, row)| row.0 < result.raw_count + block.count);
                let preferred_here = self
                    .locked_target
                    .is_some_and(|(adv, _)| (block.start..=end).contains(&adv));
                let needs_rows = building_display
                    && (result.retained.len() < MAX_CANDIDATES || !unreachable.is_empty());
                let summary = step.and_then(|step| match lower {
                    None => Some(0),
                    Some(lower) if lower > end => Some(0),
                    Some(lower) if lower <= block.start => {
                        let step = step as u64;
                        let residue = ((current % step + offset.unwrap() % step) % step) as usize;
                        block
                            .residues
                            .iter()
                            .find(|residues| residues.len() == step as usize)
                            .map(|residues| usize::from(residues[residue]))
                    }
                    _ => None,
                });
                // SPEC-17 / SPEC-21: 整块计数覆盖超预算尾部；只回放跨越门槛或确需候选键的块。
                if let Some(count) = summary.filter(|&count| {
                    !display_here
                        && (count == 0
                            || (!needs_rows && !preferred_here && result.first.is_some()))
                }) {
                    result.raw_count += block.count;
                    result.reachable_count += count;
                    continue;
                }
                replayed = self.scan_search_chunk(position, batch, block.start, end)?;
                replayed
                    .iter()
                    .map(|(row, lead)| SearchBatch::match_key(row, *lead))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let keys = if block.is_some() {
                keys.as_slice()
            } else {
                &batch.keys
            };
            if step == Some(1) && !building_display {
                // SPEC-07: 无 NPC 的单表触发帧单调，二分越过过期键，发键前不逐行遍历百万候选。
                let first = lower.map_or(keys.len(), |lower| {
                    keys.partition_point(|key| u64::from(key.0) < lower)
                });
                let base = result.raw_count;
                result.raw_count += keys.len();
                result.reachable_count += keys.len() - first;
                while let Some((slot, row)) = display.next_if(|(_, row)| row.0 < result.raw_count) {
                    result.reachable[slot] = row.0 >= base + first;
                }
                let preferred = self.locked_target.and_then(|(adv, _)| {
                    keys[first..]
                        .binary_search_by_key(&adv, |key| u64::from(key.0))
                        .ok()
                        .map(|index| first + index)
                });
                let row = |index: usize| {
                    let (key, lead, ..) = keys[index];
                    let adv = u64::from(key);
                    (base + index, adv, lead, adv.checked_sub(offset.unwrap()))
                };
                if result.first.is_none() && first < keys.len() {
                    result.first = Some(row(first));
                }
                if let Some(index) = preferred {
                    let (_, _, pid, ec) = keys[index];
                    result.preferred = Some((row(index), (false, pid, ec)));
                }
                continue;
            }
            for (chunk_index, keys) in keys.chunks(SEARCH_CHUNK_FRAMES as usize).enumerate() {
                if chunk_index > 0 {
                    self.ctx.check()?;
                }
                for &(offset, lead, pid, ec) in keys {
                    let adv = u64::from(offset);
                    let index = result.raw_count;
                    result.raw_count += 1;
                    let synced = matches!(lead, Lead::Synchronize(_));
                    let source = if synced {
                        SyncSource::Sync
                    } else {
                        SyncSource::NoSync
                    };
                    let due = self
                        .search_trigger(position, adv, current, now_sec, &mut timeline)?
                        .filter(|_| adv >= result.after)
                        // SPEC-09/17：另一张表中无法切换的候选不能抢锁或抬高可达数，当前队首仍可原地等待。
                        .filter(|_| {
                            let blocked = result.blocked_lead == Some(synced);
                            result.blocked_count += usize::from(blocked);
                            !blocked
                        })
                        // SPEC-09：先判可达再去重。记录同来源的后续行，复核时首行过期要让下一行接替。
                        .filter(|&due| {
                            let id = (synced, pid, ec);
                            let unique = run.sync_lead.is_none() || seen.insert(id);
                            if self.locked_target == Some((adv, source))
                                && (unique || !building_display)
                            {
                                result.preferred = Some(((index, adv, lead, Some(due)), id));
                            }
                            if !unique && !building_display {
                                result.duplicates.entry(id).or_default().insert(index);
                            }
                            unique
                        });
                    let row = (index, adv, lead, due);
                    if display.peek().is_some_and(|(_, row)| row.0 == index) {
                        let (slot, _) = display.next().unwrap();
                        result.reachable[slot] = due.is_some();
                    }
                    if due.is_some() {
                        result.reachable_count += 1;
                        // SPEC-09: 同批顺延时队首可能刚切换，同帧优先用实际队首，但保留仍可达的原锁定。
                        if result
                            .first
                            .is_none_or(|first| first.1 == adv && synced == self.sync_active)
                        {
                            result.first = Some(row);
                        }
                    }
                    if building_display {
                        if result.retained.len() < MAX_CANDIDATES {
                            if due.is_none() {
                                unreachable.push(result.retained.len());
                            }
                            result.retained.push(row);
                        } else if due.is_some()
                            // SPEC-21：只有可达行才能占用展示名额，保留原锁定行优先于最后一行。
                            && let Some(slot) = unreachable
                                .pop()
                                .or_else(|| (result.locked() == Some(row)).then_some(MAX_CANDIDATES - 1))
                        {
                            result.retained[slot] = row;
                        }
                    }
                }
            }
        }
        result.timeline = timeline;
        result.retained.sort_unstable_by_key(|row| row.0);
        Ok(result)
    }

    fn search_trigger(
        &self,
        position: &Position,
        adv: u64,
        current: u64,
        now_sec: f64,
        timeline: &mut Option<TimelineClock>,
    ) -> Result<Option<u64>, WorkflowFailure> {
        let run = &self.runner.frozen;
        if let Some(recipe) = run.recipe.managed() {
            return Ok(recipe.trigger(&position.anchor, adv, now_sec));
        }
        // SPEC-09: 两表共用撞闪脚本，因此相同的固定等待适用于所有来源。
        let Some(due) = adv
            .checked_sub(self.frozen.delay as u64)
            .and_then(|adv| adv.checked_sub(self.frozen.script_wait_frames))
        else {
            return Ok(None);
        };
        let Some(remaining) = due.checked_sub(current) else {
            return Ok(None);
        };
        let reachable = match position.anchor.mode {
            AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => {
                remaining.is_multiple_of(u64::from(npc) + 1)
            }
            // SPEC-03/17：仅等待窗口内用本次时钟判定跳帧。窗口外先过帧再校正，不能用当前时钟预判。
            AdvanceMode::Timeline { .. } | AdvanceMode::TimelineWithDelay(_)
                if remaining > 0 && remaining <= u64::from(run.config.max_wait) =>
            {
                let clock = timeline
                    .as_mut()
                    .ok_or_else(|| WorkflowFailure::script("无法建立校正时间线"))?;
                clock
                    .seek(due, || self.ctx.check())?
                    .is_some_and(|(_, exact)| exact)
            }
            _ => true,
        };
        Ok(reachable.then_some(due))
    }

    // SPEC-06/21：从绝对 Adv 二分定位，沿原表顺序访问闭区间。访客返回 false 即停止，
    // 过预算的候选只重建相交小块，行号始终为两表合并后的原始序号。
    fn visit_search_keys(
        &self,
        position: &Position,
        batch: &SearchBatch,
        from: u64,
        to: u64,
        mut visit: impl FnMut(usize, SearchKey) -> Result<bool, WorkflowFailure>,
    ) -> Result<(), WorkflowFailure> {
        if from > to || from > batch.end {
            return Ok(());
        }
        let first = batch.keys.partition_point(|k| u64::from(k.0) < from);
        for (i, &key) in batch.keys.iter().enumerate().skip(first) {
            if (i - first).is_multiple_of(SEARCH_CHUNK_FRAMES as usize) {
                self.ctx.check()?;
            }
            if u64::from(key.0) > to || !visit(i, key)? {
                return Ok(());
            }
        }
        let first = batch
            .tail
            .partition_point(|b| batch.chunk_end(b.start) < from);
        for block in &batch.tail[first..] {
            if block.start > to {
                break;
            }
            if block.count == 0 {
                self.ctx.check()?;
                continue;
            }
            for (i, (row, lead)) in self
                .scan_search_chunk(
                    position,
                    batch,
                    block.start,
                    to.min(batch.chunk_end(block.start)),
                )?
                .iter()
                .enumerate()
            {
                if row.advances > to {
                    return Ok(());
                }
                if row.advances >= from
                    && !visit(block.base + i, SearchBatch::match_key(row, *lead))?
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    // SPEC-03/07/09/21：一次锁定期间测量锚点、Delay、队首和筛选都不变。整表复筛若超过
    // 一拍，重做同样的工作会永远慢一拍。只有越过触发时刻的前缀和新进入 Timeline 等待
    // 窗口的区间会失效，其余行沿用这次筛选。校正、逃跑或换轮另起筛选，不能复用这里的状态。
    fn advance_search_clock(
        &self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        result: &mut SearchResult,
        now_sec: f64,
        current: u64,
    ) -> Result<(), WorkflowFailure> {
        let run = &self.runner.frozen;
        let managed = run.recipe.is_managed();
        let offset = if managed {
            0
        } else {
            (self.frozen.delay as u64).saturating_add(self.frozen.script_wait_frames)
        };
        let after = after_adv.map_or(0, |adv| adv.saturating_add(1));
        let lower = result.after.max(result.current.saturating_add(offset));
        let start = current.saturating_add(offset);
        let wait = u64::from(run.config.max_wait);
        if let Some(mut horizon) = result.timeline.take() {
            // SPEC-03：远端原本允许先过帧，只有进入窗口才查是否被跳过。沿上一轮检查的
            // 最后一拍向前走，新当前帧本身仍可触发。已经过期的行由下面的前缀统一扣除。
            let from = after.max(
                start
                    .max(result.current.saturating_add(offset).saturating_add(wait))
                    .saturating_add(1),
            );
            self.visit_search_keys(
                position,
                batch,
                from,
                start.saturating_add(wait),
                |index, (key, lead, pid, ec)| {
                    let due = u64::from(key) - offset;
                    if !horizon
                        .seek(due, || self.ctx.check())?
                        .is_some_and(|(_, exact)| exact)
                    {
                        result.expire(
                            batch,
                            index,
                            (matches!(lead, Lead::Synchronize(_)), pid, ec),
                        );
                    }
                    Ok(true)
                },
            )?;
            result.timeline = Some(horizon);
        }
        // SPEC-07/31：顺延须一次移除到错过帧为止的两表行，包括仍准点、但准备余量不足的行。
        let mut previous = TimelineClock::new(&position.anchor);
        let floor = start.max(after);
        if lower < floor {
            self.visit_search_keys(
                position,
                batch,
                lower,
                floor - 1,
                |index, (key, lead, pid, ec)| {
                    if self
                        .search_trigger(
                            position,
                            u64::from(key),
                            result.current,
                            result.at,
                            &mut previous,
                        )?
                        .is_some()
                    {
                        result.expire(
                            batch,
                            index,
                            (matches!(lead, Lead::Synchronize(_)), pid, ec),
                        );
                    }
                    Ok(result.reachable_count != 0 || result.blocked_count != 0)
                },
            )?;
        }
        // SPEC-08：严格准备截止点可在 Adv 不变时越过。其余模式首行仍在时无须重复扫描稀疏间隔。
        if (result.first.is_none() || managed) && result.reachable_count != 0 {
            let mut fresh = TimelineClock::new(&position.anchor);
            let from = result.first.take().map_or(floor, |row| row.1);
            self.visit_search_keys(
                position,
                batch,
                from,
                batch.end,
                |index, (key, lead, pid, ec)| {
                    let adv = u64::from(key);
                    if result.first.is_some_and(|row| row.1 != adv) {
                        return Ok(false);
                    }
                    let synced = matches!(lead, Lead::Synchronize(_));
                    if let Some(due) =
                        self.search_trigger(position, adv, current, now_sec, &mut fresh)?
                    {
                        // SPEC-09：最早剩余行未被任何更早的行遮挡，同 Adv 优先实际队首。
                        if result.blocked_lead != Some(synced) {
                            result.first = Some((index, adv, lead, Some(due)));
                            return Ok(run.sync_lead.is_some() && synced != self.sync_active);
                        }
                    } else if managed
                        && self
                            .search_trigger(
                                position,
                                adv,
                                result.current,
                                result.at,
                                &mut previous,
                            )?
                            .is_some()
                    {
                        result.expire(batch, index, (synced, pid, ec));
                    }
                    Ok(result.reachable_count != 0)
                },
            )?;
        }
        result.after = after;
        result.current = current;
        result.at = now_sec;
        Ok(())
    }

    fn lock_search(
        &mut self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
        resume: Option<SearchResult>,
    ) -> Result<(Option<Selection>, SearchResult), WorkflowFailure> {
        let snapshot_id = self.snapshot_id.as_ref().expect("已准备搜索快照");
        self.ctx.check()?;
        let mut result = if let Some(mut view) = resume {
            // SPEC-07/31：末段错过后不能再优先旧锁。保持逐条锁定、报错过和原有熔断口径。
            view.preferred = None;
            let now = self.ctx.now_sec();
            let current = project_adv(&position.anchor, now)
                .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
            self.advance_search_clock(position, batch, after_adv, &mut view, now, current)?;
            view
        } else {
            self.search_result(position, batch, after_adv, self.ctx.now_sec(), false)?
        };
        // SPEC-07/21：展示外只补锁定的那一帧。时钟变化但仍锁同一行时复用静态内容，
        // 每次按新的可达标记重新选择展示位置，不能为同一行反复生成一整块而错过首键。
        let mut restored: Option<(usize, StaticRow)> = None;
        let (locked, table) = loop {
            let mut replacement = None;
            let locked = result
                .locked()
                .map(|(index, adv, lead, _)| -> Result<_, WorkflowFailure> {
                    match batch.display.binary_search_by_key(&index, |row| row.0) {
                        Ok(slot) => Ok(slot),
                        Err(slot) => {
                            let row = match &restored {
                                Some((saved, row)) if *saved == index => row,
                                _ => {
                                    let (row, _) = self
                                        .scan_search_chunk(position, batch, adv, adv)?
                                        .into_iter()
                                        .find(|(row, source)| {
                                            row.advances == adv && *source == lead
                                        })
                                        .ok_or_else(|| {
                                            WorkflowFailure::script("定点搜索未能重建锁定候选")
                                        })?;
                                    &restored.insert((index, row)).1
                                }
                            };
                            let removed = result
                                .reachable
                                .iter()
                                .rposition(|live| !*live)
                                .unwrap_or(batch.display.len() - 1);
                            let inserted = slot - usize::from(removed < slot);
                            replacement = Some((
                                removed,
                                inserted,
                                candidate_row(
                                    row,
                                    batch.origin_round,
                                    snapshot_id,
                                    lead,
                                    CandidateSource::Normal,
                                    Some(true),
                                    true,
                                ),
                            ));
                            Ok(inserted)
                        }
                    }
                })
                .transpose()?;
            let table = CandidateTable::new(batch.columns.search_view(
                result.reachable.clone(),
                locked,
                replacement,
                (batch.origin_round, self.key.round, snapshot_id),
            ))
            .map_err(WorkflowFailure::script)?;
            // SPEC-07: 整理完成后按同一个最新时钟样本确认锁帧，迟到只重选同批键。
            self.ctx.check()?;
            let latest = self.ctx.now_sec();
            let current = project_adv(&position.anchor, latest)
                .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
            // SPEC-03/07/08：临时首行即使仍准点，也可能有其他行刚被跳过、旧锁恢复或换队首
            // 提示过期。托管还要独立核对 19.190 秒准备余量，不能只比较整帧。
            let expired = self.runner.frozen.recipe.managed().is_some_and(|recipe| {
                result.first.is_some_and(|(_, adv, _, due)| {
                    recipe.trigger(&position.anchor, adv, latest) != due
                })
            });
            if (current != result.current || expired)
                && (result.reachable_count != 0 || result.blocked_count != 0)
            {
                self.advance_search_clock(
                    position,
                    batch,
                    after_adv,
                    &mut result,
                    latest,
                    current,
                )?;
                continue;
            }
            break (locked, table);
        };
        let first = locked
            .and_then(|index| table.table().row(index))
            .zip(result.locked().and_then(|(_, _, _, due)| due));
        self.locked_target = first
            .as_ref()
            .and_then(|(candidate, _)| candidate.sync_source.map(|source| (candidate.adv, source)));
        self.ctx
            .ledger
            .set_candidates(self.key, Some(snapshot_id.clone()), Arc::new(table))?;
        let SeedPair64(seed0, seed1) = position.seed;
        self.ctx.ledger.observe(
            self.key,
            RoundObservation {
                seed: Some([seed0, seed1]),
                locked_adv: first.as_ref().map(|(row, _)| row.adv),
                research_count: Some(self.search_count - 1),
                ..RoundObservation::default()
            },
        )?;
        self.ctx
            .sink
            .on_event(WorkflowEvent::SearchSnapshotPublished {
                snapshot: SearchSnapshotWire {
                    run_id: self.key.run_id.clone(),
                    round: self.key.round,
                    snapshot_id: snapshot_id.clone(),
                    seed_epoch: u64::from(self.key.round),
                    kind,
                    reason: None,
                    parent_snapshot_id: self.parent_snapshot_id.clone(),
                    seed0: Some(format!("{seed0:016x}")),
                    seed1: Some(format!("{seed1:016x}")),
                    created_at: (self.ctx.wall_now_ms)(),
                    status: if first.is_some() { "locked" } else { "empty" }.into(),
                    raw_count: result.raw_count,
                    reachable_count: result.reachable_count,
                    locked_row_id: first
                        .as_ref()
                        .and_then(|(row, _)| row.row_id.as_deref().map(str::to_owned)),
                    locked_adv: first.as_ref().map(|(row, _)| row.adv),
                },
            });
        self.ctx.round_updated(self.key);
        if let Some((candidate, trigger)) = first {
            self.ctx.sink.on_event(WorkflowEvent::TargetLocked {
                key: self.key.clone(),
                candidate: candidate.clone(),
                researched: self.search_count > 1,
                snapshot_id: snapshot_id.clone(),
            });
            return Ok((Some(Selection { candidate, trigger }), result));
        }
        self.ctx.sink.on_event(WorkflowEvent::TargetCleared {
            key: self.key.clone(),
        });
        Ok((None, result))
    }

    fn hit(
        &mut self,
        position: &mut Position,
        selection: &Selection,
        start_observing: &mut dyn FnMut(),
        stop_hit: &arbiter::CancelToken,
    ) -> Result<bool, WorkflowFailure> {
        let script = self.get_script("shiny")?.clone();
        let now = self.ctx.now_sec();
        let current = project_adv(&position.anchor, now)
            .ok_or_else(|| WorkflowFailure::script("无法计算撞闪时机"))?;
        let Some(remaining) = selection.trigger.checked_sub(current) else {
            return Ok(false);
        };
        let timing = final_timing(remaining, script.declared_flash_frames);
        let mut flash_frames = None;
        let mut latest_start = selection.trigger;
        match timing {
            FinalTiming::Missed => return Ok(false),
            FinalTiming::Wait => {
                if !self.wait_hit_trigger(position, selection)? {
                    return Ok(false);
                }
            }
            FinalTiming::Calibrate => {}
            FinalTiming::Adjust(frames) => {
                // SPEC-03/31：缩短量已含虚拟一帧。复核真实时钟时两边都不计这帧，
                // 沿用测量锚点，避免重放白屏补偿或把下一次真实推进推迟一拍。
                latest_start = current;
                flash_frames = Some(frames);
            }
        }
        self.phase(Phase::Shiny, "运行撞闪脚本")?;
        // SPEC-07 / SPEC-11: 解释器准备后复核触发帧；敲首键前启动普通监看，游走等进战信号。
        let roamer = self.runner.frozen.encounter.roamer;
        let ctx = self.ctx;
        let anchor = position.anchor;
        let check = || {
            // SPEC-31: 正固定值等帧进入原版最终校准，重读时钟后仍需保留最小准备余量。
            if project_adv(&anchor, ctx.now_sec()).is_none_or(|adv| {
                adv > latest_start
                    || (timing == FinalTiming::Calibrate
                        && script.script_wait_frames > 0
                        && (1..5).contains(&(latest_start - adv)))
            }) {
                return Err(WorkflowFailure::new(
                    StopCode::MissedTrigger,
                    "撞闪脚本准备期间已越过触发帧",
                ));
            }
            Ok(())
        };
        let mut before_first_input = |_: &ecs_runtime::ScriptLocation| {
            check().map_err(|error| ecs_runtime::AdapterError {
                code: "MISSED_TRIGGER".into(),
                message: error.message,
            })
        };
        // SPEC-07: `_闪帧` 是脚本计划内的等待，不能在首键时按脚本启动帧判迟到。
        let first_input = (flash_frames.is_none() && script.script_wait_frames == 0)
            .then_some(&mut before_first_input as &mut crate::scripts::FirstInputCheck<'_>);
        let result = if roamer {
            let mut on_battle = |label: &str, score| {
                if label == "宝可表" && score < 95 {
                    start_observing();
                }
            };
            // 游走脚本的首键用于遇敌，首键后继续等待图像标签确认进战。
            // SPEC-09: 481/488 用实际队首选择瞬移手，其他物种和关闭同步时保留脚本原值。
            let teleport_slot = (self.runner.frozen.sync_lead.is_some()
                && uses_teleport_slot(u32::from(self.frozen.species)))
            .then_some(if self.sync_active { 1 } else { 2 });
            script.run_hunt_hit(
                ctx,
                Some(&mut || check()),
                first_input,
                Some(&mut on_battle),
                (teleport_slot, flash_frames),
                stop_hit,
            )
        } else {
            script.run_hunt_hit(
                ctx,
                Some(&mut || {
                    check()?;
                    start_observing();
                    Ok(())
                }),
                first_input,
                None,
                (None, flash_frames),
                stop_hit,
            )
        };
        match result {
            Err(error) if error.code == StopCode::MissedTrigger => Ok(false),
            result => {
                result?;
                if flash_frames.is_some() {
                    // SPEC-04/07/31：成功才交接内存 Adv + 1，供战后逃跑切回线性时钟估计校正位置。
                    // 准备迟到仍按原校正锚点顺延；能缩短意味着距触发帧至少 6 帧，加一安全。
                    position.anchor.state = Xorshift128::new(anchor.state)
                        .advanced(current + 1 - anchor.advances)
                        .state();
                    position.anchor.advances = current + 1;
                    position.anchor.measured_at_sec = now;
                }
                Ok(true)
            }
        }
    }
}

// SPEC-21: 单表线性走表的触发步长固定，溢出块可通过余数计数直接复核。
fn tracking_search_step(position: &Position, run: &HuntRunFrozen) -> Option<usize> {
    if run.recipe.is_managed() || run.sync_lead.is_some() {
        return None;
    }
    match position.anchor.mode {
        AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => Some(usize::from(npc) + 1),
        _ => None,
    }
}

fn recoverable_blink(error: &BlinkActionError) -> bool {
    matches!(
        error,
        BlinkActionError::Solver(_)
            | BlinkActionError::ReidentifyNotFound
            | BlinkActionError::Action(ActionError::TimedOut)
    )
}

fn missed(message: &str) -> RoundFlow {
    RoundFlow::Next(Terminal::new(
        StopCode::MissedTrigger,
        RoundOutcome::Missed,
        "未能执行目标",
        message,
    ))
}

#[cfg(test)]
fn trigger_for(adv: u64, frozen: &RoundFrozen) -> Option<u64> {
    adv.checked_sub(u64::try_from(frozen.delay).ok()?)?
        .checked_sub(frozen.script_wait_frames)
}

impl HuntRound<'_, '_, '_> {
    fn wait_hit_trigger(
        &mut self,
        position: &Position,
        selection: &Selection,
    ) -> Result<bool, WorkflowFailure> {
        self.phase(Phase::WaitTrigger, "等待撞闪触发帧")?;
        // SPEC-03: 时间线的推进包含野生宝可梦随机跳帧，必须共用时间线反解而非线性估计。
        let due_sec = match TimelineClock::new(&position.anchor) {
            Some(mut clock) if selection.trigger > position.anchor.advances => clock
                .seek(selection.trigger, || self.ctx.check())?
                .map(|(at, _)| at),
            _ => time_to_adv_sec(&position.anchor, selection.trigger),
        }
        .ok_or_else(|| WorkflowFailure::script("无法计算撞闪时刻"))?;
        // SPEC-03：进度采样按单调秒向前，不能每半秒重新排一次全部历史事件。
        let mut timeline = TimelineClock::new(&position.anchor);
        let adv_per_sec = match position.anchor.mode {
            AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => {
                Some((u64::from(npc) + 1) as f64 / TRACKING_PERIOD_SEC)
            }
            _ => None,
        };
        let mut sample_at_sec = f64::NEG_INFINITY;
        loop {
            self.ctx.check()?;
            let now = self.ctx.now_sec();
            let current = match &mut timeline {
                Some(clock) => clock
                    .project(now)
                    .ok_or_else(|| WorkflowFailure::script("无法计算撞闪时机"))?,
                None => self.current(position)?,
            };
            let eta_ms = (due_sec - now) * 1000.0;
            if now >= sample_at_sec || current >= selection.trigger {
                let progress = Progress {
                    key: self.key.clone(),
                    at: (self.ctx.wall_now_ms)(),
                    current_adv: current,
                    base_adv: position.anchor.advances,
                    target_adv: selection.candidate.adv,
                    trigger_adv: selection.trigger as i64,
                    eta_ms,
                    adv_per_sec,
                };
                self.ctx.ledger.set_progress(progress.clone())?;
                self.ctx
                    .sink
                    .on_event(WorkflowEvent::ProgressUpdated { progress });
                sample_at_sec = now + 0.5;
            }
            if current >= selection.trigger {
                self.ctx.sink.on_event(WorkflowEvent::ProgressCleared {
                    run_id: self.key.run_id.clone(),
                });
                if current > selection.trigger {
                    return Ok(false);
                }
                break;
            }
            // 500ms 只用于进度；最后一次 Sleep 对准单调时钟触发边界（扣除 1e-6 ms 避免 IEEE-754 尾数多进位 1 ms）。
            self.ctx
                .wait_ms((eta_ms - 1e-6).ceil().clamp(1.0, 500.0) as u64)?;
        }
        Ok(true)
    }

    fn with_judgment(
        &mut self,
        run: impl FnOnce(
            &mut Self,
            &mut dyn FnMut(),
            &arbiter::CancelToken,
        ) -> Result<bool, WorkflowFailure>,
    ) -> Result<(bool, Option<Result<f64, WorkflowFailure>>), WorkflowFailure> {
        let threshold = self.frozen.shiny_threshold_sec.unwrap_or(0.0);
        if threshold <= 0.0 {
            return run(self, &mut || {}, &self.ctx.permit.cancel_token())
                .map(|landed| (landed, None));
        }
        let ctx = self.ctx;
        let regions = self.runner.frozen.prepared.ocr_regions;
        // SPEC-12：对话和识别区域只跟随目标物种，与是否使用内置动作无关。
        let judgment = Judgment::for_species(self.frozen.species);
        let ordinary =
            self.runner.frozen.recipe == HuntRecipe::Custom && !self.runner.frozen.encounter.roamer;
        let first_deadline = AtomicU64::new(u64::MAX);
        let script_deadline = ordinary.then_some(&first_deadline);
        // SPEC-11: 监看与脚本并发；迟到、脚本失败、停机均取消并回收观察线程。
        let cancel = ctx.permit.cancel_token().child_token();
        let cancelled = || cancel.is_cancelled() || ctx.check().is_err();
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let observe = &cancelled;
            let stop_hit = &cancel;
            let monitor = thread::Builder::new()
                .name("定点判闪".into())
                .spawn_scoped(scope, move || {
                    rx.recv().ok().map(|start| {
                        let result = Self::measure_shiny(
                            ctx,
                            regions,
                            judgment,
                            start,
                            script_deadline,
                            observe,
                        );
                        // SPEC-11/12：明确未闪按原版结束撞闪副本；未知保护现场，不能等后续按键。
                        // 达到阈值时保留正常尾段及后续录像。局部停止不取消整轮或下一次撞闪。
                        if !matches!(result, Ok(interval) if interval >= threshold) {
                            stop_hit.cancel();
                        }
                        result
                    })
                })
                .map_err(WorkflowFailure::script)?;
            let mut signal = Some(tx);
            let landed = run(
                self,
                &mut || {
                    if let Some(tx) = signal.take() {
                        let _ = tx.send(ctx.action_context().now_ms());
                    }
                },
                stop_hit,
            )
            .and_then(|landed| {
                if landed {
                    // SPEC-11: 脚本尾段会等动画，普通首段在脚本运行时持续监看，结束后才启用 30 秒期限。
                    if let Some(deadline) = script_deadline {
                        deadline.store(
                            ctx.action_context()
                                .now_ms()
                                .saturating_add(DIALOG_TIMEOUT_MS),
                            Ordering::Relaxed,
                        );
                    }
                    self.phase(Phase::Ocr, "读取撞闪结果")?;
                }
                Ok(landed)
            });
            drop(signal);
            if !matches!(landed, Ok(true)) {
                cancel.cancel();
            }
            let measurement = monitor
                .join()
                .map_err(|_| WorkflowFailure::script("判闪观察线程异常结束"))?;
            let landed = landed?;
            Ok((
                landed,
                landed.then(|| {
                    measurement.unwrap_or_else(|| {
                        Err(WorkflowFailure::script("游走撞闪脚本结束前未确认进战"))
                    })
                }),
            ))
        })
    }

    fn judge_shiny(
        &mut self,
        selection: &Selection,
        measured: Option<Result<f64, WorkflowFailure>>,
    ) -> Result<Option<Terminal>, WorkflowFailure> {
        let Some(measured) = measured else {
            return Ok(None);
        };
        let threshold = self.frozen.shiny_threshold_sec.unwrap_or(0.0);
        // SPEC-12：自定义脚本也按目标物种识别战斗按钮和呈现专用停机码。
        let judgment = Judgment::for_species(self.frozen.species);
        self.ctx.check()?;
        let interval = match measured {
            Ok(value) => value,
            Err(error) => {
                self.warning(error.message)?;
                // SPEC-12: 未知时保留画面供人工核对，避免自动重开漏闪。
                let mut report = Terminal::new(
                    judgment.unknown,
                    RoundOutcome::Unknown,
                    "未能完成自动判闪",
                    "请人工核对当前游戏画面。",
                );
                self.preserve(&mut report)?;
                return Ok(Some(report));
            }
        };
        if interval < threshold {
            return Ok(None);
        }
        let mut report = Terminal::new(
            judgment.shiny,
            RoundOutcome::Shiny,
            "检测到疑似闪光",
            "对话间隔已达到阈值，请人工核对当前游戏画面。",
        );
        report
            .candidate_ids
            .push(selection.candidate.id.to_string());
        report.evidence.push(EvidenceItem {
            label: "对话间隔".into(),
            value: format!("{interval:.3} 秒"),
            tone: Some(EvidenceTone::Good),
            compare: Some(EvidenceCompare {
                measured: interval,
                threshold,
                unit: "秒".into(),
                // SPEC-12：等于阈值也停机，仍须由玩家核对。
                higher_means: "达到阈值提示疑似闪光".into(),
            }),
        });
        // SPEC-20: 定点和托管统一按住 Capture 5000 毫秒；失败仍停在闪光现场。
        if self.runner.frozen.config.auto_record_on_shiny
            && let Err(error) = self.record_shiny()
        {
            self.warning(format!("自动录像失败：{}", error.message))?;
        }
        self.preserve(&mut report)?;
        Ok(Some(report))
    }

    fn record_shiny(&self) -> Result<(), WorkflowFailure> {
        let lease = self.ctx.lease()?;
        let result = self
            .ctx
            .action_context()
            .tap_button(&lease, SwitchButton::Capture, 5000);
        // SPEC-06/20/LOCK：断流或取消也会松开截图键。先交还已归中的租约再上报错误，
        // 否则异步析构仍占用串口，紧接着的 HOME 保护会被自己的录像租约拦住。
        let released = lease.release_neutral();
        self.ctx.with_action(result)?;
        released?;
        Ok(())
    }

    fn measure_shiny(
        ctx: &AutomationContext<'_>,
        regions: HuntOcrRegions,
        judgment: Judgment,
        start: u64,
        script_deadline: Option<&AtomicU64>,
        cancelled: &(impl Fn() -> bool + Sync + Send),
    ) -> Result<f64, WorkflowFailure> {
        let engine = ctx
            .ocr
            .ok_or_else(|| WorkflowFailure::script("判闪需要 OCR 引擎"))?;
        let panel = PanelOcr::new(engine.as_ref(), OCR_MIN_CONFIDENCE, cancelled)
            .map_err(WorkflowFailure::script)?;
        let action = ActionContext::new(ctx, cancelled);
        let mut cursor = FrameCursor::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen);
        let mut window_start = start;
        let mut deadline = start.saturating_add(DIALOG_TIMEOUT_MS);
        let mut times = [0; 2];
        for (i, stage) in [DialogStage::First, DialogStage::Second]
            .into_iter()
            .enumerate()
        {
            loop {
                let cutoff = || {
                    if stage == DialogStage::First
                        && let Some(deadline) = script_deadline
                    {
                        deadline.load(Ordering::Relaxed)
                    } else {
                        deadline
                    }
                };
                // SPEC-11：共享帧游标允许截止毫秒，判闪要求在满 30 秒前完成识别。
                // 脚本可能在 OCR 中途结束，两处都要读取最新期限，不能只比较采集时间。
                let frame = cursor.next_with_deadline(action, window_start, cutoff)?;
                if action.now_ms() >= cutoff() {
                    return Err(ActionError::TimedOut.into());
                }
                let battle = judgment.battle && stage == DialogStage::Second;
                let region = if battle {
                    regions.starter_battle
                } else {
                    regions.dialog
                };
                let region = match region {
                    Some(region) => region,
                    None if battle => RectPx {
                        x: frame.width / 2,
                        y: frame.height / 2,
                        w: frame.width - frame.width / 2,
                        h: frame.height - frame.height / 2,
                    },
                    None => {
                        let Some(region) = timing::find_bdsp_dialog_box(&frame)? else {
                            continue;
                        };
                        RectPx {
                            x: region.x,
                            y: region.y,
                            w: region.width,
                            h: region.height,
                        }
                    }
                };
                let text = panel
                    .read_dialog_text(&frame, region)
                    .map_err(WorkflowFailure::script)?;
                action.check()?;
                let seen_at = action.now_ms();
                if seen_at >= cutoff() {
                    return Err(ActionError::TimedOut.into());
                }
                if text.as_deref().is_some_and(|text| {
                    let keywords = judgment.keywords(stage);
                    timing::contains_dialog_keyword(text, keywords)
                }) {
                    times[i] = frame.captured_at_ms;
                    window_start = frame.captured_at_ms;
                    // SPEC-11/26：等待从识别完成起算，间隔仍和手动校准一样按两帧采集时间量测。
                    deadline = seen_at.saturating_add(DIALOG_TIMEOUT_MS);
                    break;
                }
            }
        }
        Ok(times[1].saturating_sub(times[0]) as f64 / 1000.0)
    }

    fn reverse(
        &mut self,
        position: &Position,
        selection: &Selection,
    ) -> Result<(Option<Terminal>, bool), WorkflowFailure> {
        let prepared = &self.runner.frozen.prepared;
        if !prepared.scripts.contains_key("reverse") {
            return Ok((None, false));
        }
        self.script("reverse", Phase::Reverse, "运行反查脚本")?;
        let summary = prepared
            .ocr_regions
            .summary
            .as_ref()
            .expect("反查区域已预检");
        let engine = self
            .ctx
            .ocr
            .ok_or_else(|| WorkflowFailure::script("反查需要 OCR 引擎"))?;
        let cancelled = || self.ctx.check().is_err();
        let panel = PanelOcr::new(engine.as_ref(), OCR_MIN_CONFIDENCE, &cancelled)
            .map_err(WorkflowFailure::script)?;
        let mut cursor = FrameCursor::new(self.ctx.frame_hub.as_ref(), self.ctx.expected_video_gen);
        let lease = self.ctx.lease()?;
        let encounter = self.runner.frozen.encounter;
        let adv = selection.candidate.adv;
        let window = u64::from(self.runner.frozen.config.reverse_window);
        let start = adv.saturating_sub(window);
        let range = ScanRange {
            initial_adv: start,
            extra_adv: adv.saturating_add(window) - start,
            offset: 0,
        };
        let request = self.request(position.seed, range, self.selection_lead(selection));
        let mut lookup_error = None;
        // SPEC-27: 读齐能力但反查无匹配也重拍，0%/+12%/+24% 的扩框包住反查。
        let result = panel.read_pokemon_summary_checked_with_lease(
            summary,
            self.ctx.action_context(),
            &mut cursor,
            &lease,
            SummaryNavigationTiming::spec27(1250),
            |summary| {
                let observed = ObservedPanel {
                    observation: StatObservation {
                        level: encounter.level,
                        stats: summary.stats,
                        evs: [0; 6],
                    },
                    nature: summary.nature,
                    characteristic: summary.characteristic,
                    // OCR 判闪可能漏检，反查独立保护两种闪光。
                    shiny: None,
                };
                match reverse_lookup(&request, &observed, None) {
                    Ok(hits) => Ok((!hits.is_empty()).then_some(hits)),
                    Err(error) => {
                        lookup_error =
                            Some(WorkflowFailure::script(format!("定点反查失败：{error:?}")));
                        Err(PanelOcrError::StatsUnreadable)
                    }
                }
            },
        );
        let release = lease.release_neutral();
        self.ctx.check()?;
        release?;
        if let Some(error) = lookup_error {
            return Err(error);
        }
        match result {
            Ok(hits) => {
                let hits = hits.unwrap_or_default();
                // SPEC-19: 无匹配或候选混有闪光都不能作为明确未闪的反查证据。
                let confirmed = !hits.is_empty() && hits.iter().all(|hit| hit.shiny == 0);
                Ok((self.apply_reverse(selection, &hits)?, confirmed))
            }
            Err(error) => {
                self.warning(format!("未读到可反查的双页面板：{error}"))?;
                Ok((self.apply_reverse(selection, &[])?, false))
            }
        }
    }

    fn selection_lead(&self, selection: &Selection) -> Lead {
        if selection.candidate.sync_source == Some(SyncSource::Sync) {
            self.runner.frozen.sync_lead.unwrap_or(Lead::None)
        } else {
            Lead::None
        }
    }

    fn apply_reverse(
        &self,
        selection: &Selection,
        hits: &[StaticRow],
    ) -> Result<Option<Terminal>, WorkflowFailure> {
        let snapshot_id = self.snapshot_id.as_ref().expect("反查前已发布快照");
        let evidence_id = format!("{snapshot_id}:reverse");
        let mut columns = CandidateColumns::default();
        let snapshot = self.ctx.ledger.snapshot();
        if let Some(search) = snapshot
            .round(self.key)
            .and_then(|round| round.candidates.as_ref())
        {
            for row in search.table().rows() {
                columns.push(row);
            }
        }
        let match_kind = match hits {
            [] => ReverseMatchKind::None,
            [_] => ReverseMatchKind::Unique,
            _ => ReverseMatchKind::Multiple,
        };
        let mut refs = Vec::with_capacity(hits.len());
        let mut candidate_ids = Vec::with_capacity(hits.len());
        for (index, hit) in hits.iter().enumerate() {
            let mut row = candidate_row(
                hit,
                self.key.round,
                snapshot_id,
                self.selection_lead(selection),
                CandidateSource::Reverse,
                None,
                false,
            );
            let row_id = format!("reverse:{index}:{}", row.adv);
            // SPEC-19：实测可能恰好等于锁定帧。保留快照内的反查行号，运行内的候选 ID
            // 还要区分轮次和来源，避免停机报告按旧接口定位时选中普通候选。
            row.id = format!("{}:{row_id}", self.key.round).into();
            row.row_id = Some(row_id.clone().into());
            row.tags = Some(
                vec![if match_kind == ReverseMatchKind::Unique {
                    CandidateTag::Unique
                } else {
                    CandidateTag::Matched
                }]
                .into_boxed_slice(),
            );
            refs.push(CandidateRef {
                snapshot_id: snapshot_id.clone(),
                row_id,
                evidence_id: Some(evidence_id.clone()),
            });
            candidate_ids.push(row.id.to_string());
            columns.push(row);
        }
        if !hits.is_empty() {
            let table = CandidateTable::new(columns).map_err(WorkflowFailure::script)?;
            self.ctx
                .ledger
                .set_candidates(self.key, Some(snapshot_id.clone()), Arc::new(table))?;
        }
        self.ctx.ledger.set_reverse(
            self.key,
            Some(Arc::new(ReversePanel {
                snapshot_id: snapshot_id.clone(),
                evidence_id,
                match_kind,
                candidates: refs.clone(),
            })),
        )?;
        // Delay 仅统计脚本固有等待结束之后的偏移，故基点为 trigger + `_闪帧`。
        let expected_base = selection
            .candidate
            .adv
            .saturating_sub(self.frozen.delay as u64);
        let mut delays = hits
            .iter()
            .filter_map(|hit| measured_delay(hit.advances, expected_base))
            .collect::<Vec<_>>();
        delays.sort_unstable();
        delays.dedup();
        let delay_saved = if delays.is_empty() {
            Ok(())
        } else {
            self.runner
                .provider
                .record_delay_sample(
                    self.frozen.species,
                    self.runner.frozen.recipe.is_managed(),
                    delays.clone(),
                )
                .map(|(next_estimate, delay_revision)| {
                    self.ctx.sink.on_event(WorkflowEvent::DelayEstimateChanged {
                        species: self.frozen.species,
                        starter: self.runner.frozen.recipe.is_managed(),
                        next_estimate,
                        delay_revision,
                        reason: "reverse".into(),
                    });
                })
        };
        if let [delay] = delays.as_slice() {
            self.ctx.ledger.observe(
                self.key,
                RoundObservation {
                    actual_delay: Some(i64::from(*delay)),
                    ..RoundObservation::default()
                },
            )?;
        }
        self.ctx.round_updated(self.key);
        if !reverse_guard(hits) {
            delay_saved?;
            return Ok(None);
        }
        if let Err(error) = delay_saved {
            self.warning(format!("无法保存反查 Delay：{}", error.message))?;
        }
        let mut report = Terminal::new(
            StopCode::ReverseGuard,
            RoundOutcome::ReverseGuard,
            "反查唯一候选为闪光",
            "已停止自动流程。请人工确认，并检查 OCR 判闪阈值。",
        );
        report.candidate_ids = candidate_ids;
        report.candidate_refs = refs;
        report.suggestions = vec![
            Suggestion {
                label: "查看本轮记录".into(),
                action: SuggestionAction::OpenRecord,
            },
            Suggestion {
                label: "调整判闪阈值".into(),
                action: SuggestionAction::OpenThreshold,
            },
        ];
        self.preserve(&mut report)?;
        Ok(Some(report))
    }

    fn warning(&self, text: String) -> Result<(), WorkflowFailure> {
        self.ctx
            .sink
            .on_log(self.phase, "hunt", Some(self.key), text.clone());
        self.ctx.ledger.observe(
            self.key,
            RoundObservation {
                warnings: vec![text.clone()],
                ..RoundObservation::default()
            },
        )?;
        let id = self.ctx.ledger.append_timeline(
            self.key,
            (self.ctx.wall_now_ms)(),
            TimelineKind::Warn,
            text,
            Default::default(),
        )?;
        if let Some(item) = self
            .ctx
            .ledger
            .snapshot()
            .round(self.key)
            .and_then(|round| round.timeline().find(|item| item.id == id))
        {
            self.ctx.sink.on_event(WorkflowEvent::TimelineAppended {
                item: (**item).clone(),
            });
        }
        self.ctx.round_updated(self.key);
        Ok(())
    }

    fn preserve(&self, report: &mut Terminal) -> Result<(), WorkflowFailure> {
        report.frame_preserved = Some(match self.ctx.preserve_frame(self.key) {
            Ok(()) => true,
            Err(error) => {
                self.warning(format!("无法保存现场画面：{}", error.message))?;
                false
            }
        });
        Ok(())
    }
}

fn measured_delay(hit_adv: u64, expected_base: u64) -> Option<u32> {
    u32::try_from(hit_adv.checked_sub(expected_base)?).ok()
}

fn reverse_guard(hits: &[StaticRow]) -> bool {
    matches!(hits, [hit] if matches!(hit.shiny, 1 | 2))
}

fn lexicon_index<const N: usize>(words: &[&str; N], word: &str) -> Option<u8> {
    words
        .iter()
        .position(|known| *known == word.trim())
        .map(|index| index as u8)
}

fn rng_filter(filter: &TargetFilter) -> Result<RngFilter, WorkflowFailure> {
    let shiny = match filter.shiny.unwrap_or(ShinyFilter::Any) {
        ShinyFilter::Any => RngShinyFilter::Any,
        ShinyFilter::None => RngShinyFilter::None,
        ShinyFilter::Star => RngShinyFilter::Star,
        ShinyFilter::Square => RngShinyFilter::Square,
        ShinyFilter::Either => RngShinyFilter::Either,
    };
    let natures = filter
        .natures
        .iter()
        .map(|nature| {
            lexicon_index(&NATURES, nature)
                .ok_or_else(|| WorkflowFailure::script(format!("未知性格：{nature}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // SPEC-21：与预检和独立表共用编号优先规则，旧名称不能扩展已选集合。
    let characteristics = bdsp_rng::species::filter_characteristic_ids(
        &filter.characteristic_ids,
        &filter.characteristics,
    )
    .map_err(WorkflowFailure::script)?;
    Ok(RngFilter {
        shiny,
        natures,
        characteristics,
        iv_min: filter.iv_min,
        iv_max: filter.iv_max,
        stat_min: filter.stat_min.unwrap_or_default(),
        stat_max: filter.stat_max.unwrap_or_default(),
        height: filter.height,
        weight: filter.weight,
    })
}

fn matches_extra(filter: &TargetFilter, row: &StaticRow) -> bool {
    let ability_ok = match filter.ability {
        Some(AbilityFilter::Index(index)) => row.ability == index,
        _ => true,
    };
    ability_ok
        && match filter.gender.unwrap_or(GenderFilter::Any) {
            GenderFilter::Any => true,
            GenderFilter::Male => row.gender == 0,
            GenderFilter::Female => row.gender == 1,
            GenderFilter::Genderless => row.gender == 2,
        }
}

fn candidate_row(
    row: &StaticRow,
    round: u32,
    snapshot: &str,
    lead: Lead,
    source: CandidateSource,
    reachable: Option<bool>,
    locked: bool,
) -> Candidate {
    let synced = matches!(lead, Lead::Synchronize(_));
    let id = if synced {
        format!("{round}:{}:sync", row.advances)
    } else {
        format!("{round}:{}", row.advances)
    };
    Candidate {
        id: id.clone().into(),
        row_id: Some(id.into()),
        snapshot_id: Some(snapshot.into()),
        source: Some(if synced && source == CandidateSource::Normal {
            CandidateSource::Sync
        } else {
            source
        }),
        reachable,
        adv: row.advances,
        species: row.species,
        shiny: match row.shiny {
            1 => Shiny::Star,
            2 => Shiny::Square,
            _ => Shiny::None,
        },
        nature: NATURES[usize::from(row.nature)].into(),
        characteristic: Some(CHARACTERISTICS[usize::from(row.characteristic)].into()),
        characteristic_id: Some(u16::from(row.characteristic)),
        ivs: row.ivs,
        ability: row.ability,
        gender: match row.gender {
            0 => Gender::Male,
            1 => Gender::Female,
            _ => Gender::Genderless,
        },
        ec: format!("{:08X}", row.ec).into(),
        pid: format!("{:08X}", row.pid).into(),
        height: row.height,
        weight: row.weight,
        tags: locked.then(|| Box::from([CandidateTag::Locked]) as Box<[_]>),
        sync_source: Some(if synced {
            SyncSource::Sync
        } else {
            SyncSource::NoSync
        }),
        matched_groups: Some(
            row.matched_groups
                .iter()
                .map(|&group| group as u32)
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests;
