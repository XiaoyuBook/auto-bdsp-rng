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
mod tests {
    use super::*;
    use arbiter::{AutomationRunSlot, Clock, ReadinessChecker, StopPlan, VirtualClock};
    use bdsp_actions::{
        controller_port::{ControllerPort, MockEasyConTransport},
        video_hub::{
            CaptureSource, FrameHub, LatestFrameHub,
            synthetic::{Fault, SyntheticSource},
        },
        vision_ops::pixel::{GrayImage, Rect},
    };
    use bdsp_config_store::configs::HuntTarget as StoreTarget;
    use bdsp_ledger::{HuntTarget, RunLedger};
    use ecs_runtime::ScriptBundle;
    use serde_json::Value;
    use std::num::NonZeroUsize;

    #[test]
    fn one_frozen_advance_script_gets_current_frames_and_selects_the_recovery_route() {
        use AdvanceRecovery::{Recapture, Relocate};
        use bdsp_actions::controller_port::SwitchButton;
        let harness = Harness::new();
        let sleeper = |duration, _: &arbiter::CancelToken| {
            harness.now.advance_by(duration);
        };
        let ctx = harness.context(&sleeper);
        let frozen = FrozenScript::compile(&ScriptBundle::standalone("advance.ecs", "_目标帧数 = 1000\nIF _目标帧数 == 3000\n A DOWN\n A UP\nELIF _目标帧数 == 900000\n B DOWN\n B UP\nELIF _目标帧数 == 900001\n X DOWN\n X UP\nELIF _目标帧数 == 1000\n Y DOWN\n Y UP\nENDIF")).unwrap();
        let limit = HuntCorrection::default().max_adv;
        assert_eq!(limit, 900_000);
        for (frames, threshold, next, button) in [
            (3000, limit, Relocate { hint: 3000 }, SwitchButton::A),
            (900_000, limit, Relocate { hint: 900_000 }, SwitchButton::B),
            (900_001, limit, Recapture, SwitchButton::X),
            (3000, 2999, Recapture, SwitchButton::A),
        ] {
            let before = harness.transport.reports().len();
            assert_eq!(
                advance_and_plan(&frozen, &ctx, 0, frames, threshold, false, false).unwrap(),
                next
            );
            assert_eq!(
                harness.transport.reports()[before..]
                    .iter()
                    .filter(|r| !r.buttons.is_empty())
                    .map(|r| r.buttons.as_slice())
                    .collect::<Vec<_>>(),
                [&[button][..]]
            );
        }
        let before = harness.transport.reports().len();
        frozen.run(&ctx, None).unwrap();
        assert!(
            harness.transport.reports()[before..]
                .iter()
                .any(|r| r.buttons == [SwitchButton::Y])
        );
    }

    #[derive(Default)]
    struct Provider {
        samples: Mutex<Vec<Vec<u32>>>,
        reads: Mutex<u32>,
    }

    impl RoundConfigProvider for Provider {
        fn latest_round_params(
            &self,
            species: u16,
            _: bool,
        ) -> Result<RoundFrozen, WorkflowFailure> {
            assert_eq!(species, 493);
            let mut reads = self.reads.lock().unwrap();
            *reads += 1;
            Ok(frozen_round(1452 + i64::from(*reads)))
        }
        fn record_delay_sample(
            &self,
            species: u16,
            starter: bool,
            candidates: Vec<u32>,
        ) -> Result<(u32, u64), WorkflowFailure> {
            assert_eq!(species, 493);
            assert!(!starter);
            let estimate = candidates[0];
            let mut samples = self.samples.lock().unwrap();
            samples.push(candidates);
            Ok((estimate, samples.len() as u64))
        }
    }

    #[derive(Default)]
    struct Sink(Mutex<Vec<WorkflowEvent>>);

    impl crate::ports::AutomationSink for Sink {
        fn on_event(&self, event: WorkflowEvent) {
            self.0.lock().unwrap().push(event);
        }
        fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, _: String) {}
    }

    fn frozen_round(delay: i64) -> RoundFrozen {
        RoundFrozen {
            delay,
            delay_revision: None,
            strategy: DelayStrategy::Last,
            species: 493,
            target: Some(HuntTarget {
                species: 493,
                groups: vec![TargetFilter::default()],
            }),
            script_wait_frames: 0,
            shiny_threshold_sec: Some(0.0),
        }
    }

    fn fixture_run(
        video_generation: u64,
        controller_generation: u64,
        loop_mode: LoopMode,
    ) -> HuntRunFrozen {
        let config = HuntConfig {
            target: StoreTarget {
                species: 493,
                ..StoreTarget::default()
            },
            loop_mode,
            ..HuntConfig::default()
        };
        let script =
            |slot, body| FrozenScript::compile(&ScriptBundle::standalone(slot, body)).unwrap();
        HuntRunFrozen::new(
            &config,
            HuntPreparation {
                scripts: [
                    ("seed".into(), script("seed.ecs", "WAIT 1")),
                    ("shiny".into(), script("shiny.ecs", "_闪帧 = 10\nA 50")),
                ]
                .into(),
                seed: HuntSeedTemplate {
                    template: EyeTemplate::new(GrayImage::new(2, 2, vec![0, 0, 255, 255]).unwrap())
                        .unwrap(),
                    capture: BlinkCaptureConfig {
                        region: Rect::full(2, 2),
                        threshold: 0.9,
                        entry: BlinkEntryMode::ManualOrConfigTest,
                        timeout_ms: 20,
                    },
                    npc: 0,
                    one_pk_npc: false,
                    timeline: TimelineConfig::default(),
                },
                transition: None,
                profile: TrainerProfile::default(),
                first_round: frozen_round(1452),
                existing_seed: None,
                video_generation,
                controller_generation,
                ocr_regions: HuntOcrRegions::default(),
            },
        )
        .unwrap()
    }

    struct Harness {
        slot: AutomationRunSlot,
        permit: arbiter::RunPermit,
        clock: Arc<dyn Clock>,
        hub: Arc<dyn FrameHub>,
        controller: ControllerPort,
        transport: MockEasyConTransport,
        ledger: RunLedger,
        sink: Sink,
        now: Arc<VirtualClock>,
    }

    impl Harness {
        fn new() -> Self {
            let slot = AutomationRunSlot::default();
            let permit = ReadinessChecker::<()>::default()
                .check_and_prepare(&(), &slot, StopPlan::default())
                .admission
                .unwrap();
            let now = Arc::new(VirtualClock::default());
            let clock: Arc<dyn Clock> = now.clone();
            let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let mut source =
                SyntheticSource::color_bars("hunt-test", hub.generation(), 64, 32, 60, Fault::None)
                    .unwrap();
            hub.publish(source.next_frame(100).unwrap()).unwrap();
            let controller = ControllerPort::new();
            let transport = MockEasyConTransport::new();
            controller
                .connect_with("COM23", Box::new(transport.clone()))
                .unwrap();
            Self {
                slot,
                permit,
                clock,
                hub,
                controller,
                transport,
                ledger: RunLedger::new(),
                sink: Sink::default(),
                now,
            }
        }
        /// 最近一次阶段事件。
        fn last_phase(&self) -> Option<Phase> {
            self.sink
                .0
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find_map(|event| match event {
                    WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                    _ => None,
                })
        }

        /// SPEC-11 测试时钟：真实时钟下，判闪线程的轮询与撞闪脚本并行，不会让时间多走。
        /// 共享虚拟时钟若被两个线程各自累加，推进量取决于调度，运行线程可能在首键复核时
        /// 被判越过触发帧。运行线程仍在执行脚本时，判闪线程的等待只让出 CPU，由运行线程推进；
        /// 运行线程进入“读取撞闪结果”后在等判闪线程结束，才由判闪线程推进。
        /// 返回 `true` 时调用方的 sleeper 应直接返回，不推进时钟、不发布画面。
        fn judge_waits_for_runner(&self) -> bool {
            if thread::current().name() != Some("定点判闪") || self.last_phase() == Some(Phase::Ocr)
            {
                return false;
            }
            thread::sleep(std::time::Duration::from_micros(50));
            true
        }

        /// 可重放的调度扰动（真实时间）：运行线程在撞闪阶段每次复核设备时随机停顿 0～1 毫秒，
        /// 模拟 CPU 繁忙时被抢占。`generation` 原样返回，作 `video_generation` 使用。
        fn runner_jitter(&self, seed: u64, generation: u64) -> impl Fn() -> u64 + Send + Sync + '_ {
            let state = Mutex::new(seed.max(1));
            move || {
                if thread::current().name() != Some("定点判闪")
                    && self.last_phase() == Some(Phase::Shiny)
                {
                    let mut x = state.lock().unwrap();
                    *x ^= *x << 13;
                    *x ^= *x >> 7;
                    *x ^= *x << 17;
                    let micros = [0, 20, 200, 1_000][(*x % 4) as usize];
                    drop(x);
                    thread::sleep(std::time::Duration::from_micros(micros));
                }
                generation
            }
        }

        fn context<'a>(
            &'a self,
            sleeper: &'a crate::ports::AutomationSleeper<'a>,
        ) -> AutomationContext<'a> {
            static WALL: fn() -> u64 = || 1_700_000_000_000;
            static VIDEO: fn() -> u64 = || 0;
            // LatestFrameHub 从第一代起步。读取同步槽时沿用同一常量。
            static VIDEO_ONE: fn() -> u64 = || 1;
            let video = self.hub.latest(1).map_or(0, |frame| frame.video_generation);
            AutomationContext {
                permit: &self.permit,
                slot: &self.slot,
                clock: &self.clock,
                wall_now_ms: &WALL,
                frame_hub: &self.hub,
                video_generation: if video == 0 { &VIDEO } else { &VIDEO_ONE },
                expected_video_gen: video,
                controller: &self.controller,
                expected_controller_gen: self.controller.output().connection_generation,
                ocr: None,
                ledger: &self.ledger,
                sink: &self.sink,
                sleeper: Some(sleeper),
            }
        }
    }

    #[test]
    fn spec01_preserves_capture_and_correction_views_until_a_seed_script() {
        use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
        use std::sync::atomic::{AtomicUsize, Ordering};
        for start in [
            StartPoint::Capture,
            StartPoint::Correction,
            StartPoint::Script,
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let touches = Arc::new(AtomicUsize::new(0));
            let tally = touches.clone();
            let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, _| {
                tally.fetch_add(1, Ordering::Relaxed);
                Ok((String::new(), 0.99))
            }));
            let mut ctx = h.context(&sleep);
            ctx.ocr = Some(&ocr);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.start = start;
            run.prepared.existing_seed = Some((SeedPair64(1, 2), 0));
            let report = HuntRunner::new(run, &Provider::default())
                .run(&ctx)
                .unwrap();
            assert_eq!(report.key.round, 1);
            assert_eq!(
                touches.load(Ordering::Relaxed) > 0,
                start == StartPoint::Script
            );
        }
    }

    #[test]
    fn spec02_and_05_split_at_reserve_and_keep_advancing_until_wait() {
        use AdvancePlan::*;
        for reserve in [0, 1, 500, 100_000] {
            for remaining in [0, u64::from(reserve), u64::from(reserve) + 1, 150_000] {
                let actual = advance_plan(remaining, reserve, 300, false, false, true, 90_000);
                let expected = if reserve == 0 {
                    if remaining <= 300 {
                        Wait
                    } else {
                        Advance(remaining)
                    }
                } else if remaining <= u64::from(reserve) {
                    Transition
                } else {
                    Advance(remaining - u64::from(reserve))
                };
                assert_eq!(actual, expected);
            }
        }
        for (residual, expected) in [
            (650, Advance(650)),
            (510, Advance(510)),
            (301, Advance(301)),
            (300, Wait),
            (1001, Restart),
        ] {
            assert_eq!(
                advance_plan(residual, 400, 300, false, true, true, 1000),
                expected
            );
        }
        // SPEC-04: 逃跑完成复位后重新走预留，允许同一 Seed 再次过场。
        assert_eq!(
            advance_plan(300, 400, 300, false, false, true, 1000),
            Transition
        );
    }

    #[test]
    fn spec05_post_transition_switch_never_recaptures_with_the_original_template() {
        // SPEC-03/05/09：等得起但必须换队首时仍要过帧，已出洞就不能超过重测阈值再拿起点模板测种。
        for remaining in [299, 300, 301, 499, 500, 501] {
            for switch in [false, true] {
                let expected = if !switch && remaining <= 500 {
                    AdvancePlan::Wait
                } else if remaining <= 300 {
                    AdvancePlan::Advance(remaining)
                } else {
                    AdvancePlan::Restart
                };
                assert_eq!(
                    advance_plan(remaining, 800, 500, switch, true, true, 300),
                    expected
                );
            }
        }
    }

    #[test]
    fn spec03_transition_uses_full_first_search_then_the_template_mode() {
        let mut template = fixture_run(1, 1, LoopMode::Once).prepared.seed;
        template.timeline = TimelineConfig {
            pokemon_npc: 1,
            white_delay_sec: 2.0,
            advance_delay: 7,
            ..TimelineConfig::default()
        };
        for noisy in [false, true] {
            template.one_pk_npc = noisy;
            for limit in [500_000, 1_000_001] {
                let first = CorrectionKind::FirstTransition.settings(&template, 412_345, limit);
                // SPEC-03: 首校的全量窗口不会改变保存配置决定的采样数和时钟。
                let (mode, clock) = if noisy {
                    (
                        ReidentifyMode::OnePokemonNpc,
                        AdvanceMode::TimelineWithDelay(template.timeline),
                    )
                } else {
                    (
                        ReidentifyMode::Regular { npc: template.npc },
                        AdvanceMode::Tracking { npc: template.npc },
                    )
                };
                assert_eq!(first, (mode, None, 1_000_000, clock));
                let later = CorrectionKind::AfterTransition.settings(&template, 412_345, limit);
                assert_eq!(later.1, Some(412_345));
                if noisy {
                    assert_eq!(later.0, ReidentifyMode::OnePokemonNpc);
                    assert_eq!(later.2, limit.max(1_000_000));
                    assert_eq!(later.3, first.3);
                } else {
                    assert_eq!(later.0, ReidentifyMode::Regular { npc: template.npc });
                    assert_eq!(later.2, limit);
                    assert_eq!(later.3, AdvanceMode::Tracking { npc: template.npc });
                }
            }
        }
    }

    #[test]
    fn spec05_expressions_block_automatic_advance_but_keep_ordinary_rhs_effects() {
        // SPEC-05/09：自动过帧在首键前拦截调用及可变下标。普通参数覆盖仍先执行初值，
        // 函数内 B 持续 1 ms，随后才按覆盖的时长发送 A。
        for (initial, calls_function) in [
            (
                "FUNC 初始帧: INT\nB 1\nRETURN 10\nENDFUNC\n_目标帧数 = 初始帧()",
                true,
            ),
            ("_目标帧数 = [5][$精灵切换开关]", false),
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let text = format!("$精灵切换开关 = 0\n{initial}\nA _目标帧数");
            let bundle = ScriptBundle::standalone("副本.ecs", &text);
            let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
            for switch in [false, true] {
                let issue = script.missing_advance_input(false, switch).unwrap();
                assert!(issue.contains("_目标帧数") && issue.contains("固定十进制整数"));
            }
            assert!(h.transport.reports().is_empty());
            for frames in [17, 37] {
                let fence = h.transport.reports().len();
                let start = h.now.now_ms();
                script
                    .run_with_parameters(
                        &ctx,
                        [("_目标帧数".into(), ecs_runtime::ScriptValue::Int(frames))],
                    )
                    .unwrap();
                let presses: Vec<_> = h.transport.reports()[fence..]
                    .iter()
                    .flat_map(|report| report.buttons.iter().copied())
                    .collect();
                if calls_function {
                    assert_eq!(presses, [SwitchButton::B, SwitchButton::A], "{initial}");
                } else {
                    assert_eq!(presses, [SwitchButton::A], "{initial}");
                }
                assert_eq!(
                    h.now.now_ms() - start,
                    frames as u64 + u64::from(calls_function)
                );
            }
        }
    }

    #[test]
    fn spec05_loop_declaration_drives_one_real_advance_press() {
        // SPEC-05：把唯一数字声明前移，保留循环与按键的相对位置。注入后只能按一次 A 37 ms。
        for text in [
            "FOR 2\n_目标帧数=10\nA _目标帧数\nBREAK\nNEXT",
            "WHILE 1\n_目标帧数=10\nBREAK\nEND\nA _目标帧数",
            "FOR $i=1 TO 2\nIF $i==2\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT",
            // SPEC-05：另一轮只写统计变量，不能消耗执行副本中的唯一推进量声明。
            "FOR $i=1 TO 2\nIF $i==2\n_目标帧数=10\nA _目标帧数\nELSE\n$计数=0\nENDIF\nNEXT",
            "$x=0\n$y=1\nFOR 2\n$x=$y\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
            "$x=0\nFOR $i=1 TO 2\nIF $i==1\nCONTINUE\nENDIF\n$x=1\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
            "$x=0\nFOR $i=1 TO 2\nIF $i==2\nBREAK\nENDIF\n$x=1\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let compile = |source: &str| {
                let bundle = ScriptBundle::standalone("循环.ecs", source);
                FrozenScript::compile_for_slot(&bundle, "advance").unwrap()
            };
            let original = compile(text);
            let issue = original.missing_advance_input(false, false).unwrap();
            assert!(issue.contains("主流程最外层"));
            assert!(h.transport.reports().is_empty());
            let body = text.replace("_目标帧数=10\n", "");
            let script = compile(&format!("_目标帧数=10\n{body}"));
            assert_eq!(script.missing_advance_input(false, false), None, "{text}");
            let start = h.now.now_ms();
            script.run_hunt_advance(&ctx, 37, false, false).unwrap();
            let reports = h.transport.reports();
            let keys: Vec<_> = reports
                .iter()
                .flat_map(|r| r.buttons.iter().copied())
                .collect();
            assert_eq!(keys, [SwitchButton::A], "{text}");
            assert_eq!(h.now.now_ms() - start, 37, "{text}");
            assert_eq!(
                reports.last(),
                Some(&bdsp_actions::controller_port::SwitchReport::NEUTRAL)
            );
        }
    }

    #[test]
    fn spec05_advance_clears_legacy_underground_variable_for_each_post_transition_segment() {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let script = FrozenScript::compile(&ScriptBundle::standalone("advance.ecs",
            "$地下过帧 = 1\n_目标帧数 = 0\nIF $地下过帧 == 0 AND _目标帧数 > 0\n A 1\nELSE\n B 1\nENDIF")).unwrap();
        for (frames, after, button) in [
            (10, false, SwitchButton::B),
            (7, true, SwitchButton::A),
            (3, true, SwitchButton::A),
            (10, false, SwitchButton::B),
        ] {
            let fence = h.transport.reports().len();
            assert_eq!(
                advance_and_plan(&script, &ctx, 0, frames, 100, after, false).unwrap(),
                AdvanceRecovery::Relocate { hint: frames }
            );
            assert!(
                h.transport.reports()[fence..]
                    .iter()
                    .any(|report| report.buttons == [button])
            );
        }
    }

    #[test]
    fn spec09_condition_error_cannot_commit_the_lead() {
        // SPEC-05/09：两处开关都是固定整数。条件除零只能产生接管归中，不能按 A 或翻转队首。
        let text = "_目标帧数=10\n$精灵切换开关=0\nIF 1/0\n    $精灵切换开关=0\nENDIF\nA _目标帧数";
        for active in [false, true] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let bundle = ScriptBundle::standalone("过帧.ecs", text);
            let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
            run.prepared.scripts.insert("advance".into(), script);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = active;
            let error = round.advance(0, 37, 100, false, true).unwrap_err();
            assert_eq!(round.sync_active, active);
            assert_eq!(error.code, StopCode::ScriptError);
            assert!(
                error.message.contains("过帧.ecs:3:") && error.message.contains("除数不能为 0"),
                "{error:?} {:?}",
                h.transport.reports()
            );
            assert_eq!(
                h.transport.reports(),
                [bdsp_actions::controller_port::SwitchReport::NEUTRAL]
            );
        }
    }

    #[test]
    fn spec05_and_09_every_entry_switch_write_matches_the_actual_lead() {
        // SPEC-05/09：执行前覆盖入口全文。局部开关可在分支、函数内重新赋值，
        // 不能只翻转运行器里的队首，实际按键却仍走洞内或不换队首的分支。
        for setup in [
            "$精灵切换开关 = 0\n$地下过帧 = 1",
            "IF _目标帧数 > 0\n$精灵切换开关 = 0\n$地下过帧 = -1\nENDIF",
            "IF 0\nB 1\nELSE\n$精灵切换开关 = 0 # 再赋值\n$地下过帧 = 1\nENDIF",
            "FOR 2\n$精灵切换开关 = 0\n$地下过帧 = 1\nNEXT",
            "FUNC 补帧\n$精灵切换开关 = 0\n$地下过帧 = 1\nENDFUNC\nCALL 补帧",
            // SPEC-05/09：显式正号是 Rust 已接受的十进制写法，函数和循环不能绕过开关覆盖。
            "$精灵切换开关 = +0\n$地下过帧 = +1",
            "FOR 2\n$精灵切换开关 = +00\n$地下过帧 = +01\nNEXT",
            "FUNC 补帧\n$精灵切换开关 = + 0\n$地下过帧 = + 1\nENDFUNC\nCALL 补帧",
            "FUNC 补帧\n    $精灵切换开关=+ 0\n    $地下过帧=+ 001\nENDFUNC\nCALL 补帧",
            "FUNC 补帧\n$精灵切换开关=- 1\n$地下过帧=- 001\nENDFUNC\nCALL 补帧",
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let text = format!(
                "_目标帧数=100\n$精灵切换开关=0\n$地下过帧=1\n{setup}\nIF $精灵切换开关 == 1\nA 1\nELSE\nB 1\nENDIF\nIF $地下过帧 == 0\nX 1\nELSE\nY 1\nENDIF"
            );
            let script = FrozenScript::compile_for_slot(
                &ScriptBundle::standalone("切换.ecs", &text),
                "advance",
            )
            .unwrap();
            assert_eq!(script.missing_advance_input(true, true), None);
            run.prepared.scripts.insert("advance".into(), script);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let mut lead = round.sync_active;
            for (passed, switch) in [(true, true), (false, false), (true, false), (false, true)] {
                let fence = h.transport.reports().len();
                round.advance(0, 17, 100, passed, switch).unwrap();
                lead ^= switch;
                let presses: Vec<_> = h.transport.reports()[fence..]
                    .iter()
                    .flat_map(|report| report.buttons.iter().copied())
                    .collect();
                assert_eq!(
                    presses,
                    [
                        if switch {
                            SwitchButton::A
                        } else {
                            SwitchButton::B
                        },
                        if passed {
                            SwitchButton::X
                        } else {
                            SwitchButton::Y
                        }
                    ],
                    "{setup}, 过场={passed} 切换={switch}"
                );
                assert_eq!(round.sync_active, lead);
            }
        }
    }

    #[test]
    fn spec05_underground_local_in_an_entry_function_only_affects_that_run() {
        // SPEC-05：函数的局部初值在主调用帧中不存在。任务交接后不能沿用上次的过场覆盖。
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let script = FrozenScript::compile(&ScriptBundle::standalone("补帧.ecs",
            "FUNC 补帧\n$地下过帧 = 1\nIF $地下过帧 == 0\nA 1\nELSE\nB 1\nENDIF\nENDFUNC\n_目标帧数 = 1\nCALL 补帧")).unwrap();
        for passed in [false, true, true, false] {
            let fence = h.transport.reports().len();
            script.run_hunt_advance(&ctx, 17, passed, false).unwrap();
            let presses: Vec<_> = h.transport.reports()[fence..]
                .iter()
                .flat_map(|report| report.buttons.iter().copied())
                .collect();
            assert_eq!(
                presses,
                [if passed {
                    SwitchButton::A
                } else {
                    SwitchButton::B
                }]
            );
        }
    }

    #[test]
    fn spec09_switch_expressions_block_only_the_enabled_override() {
        // SPEC-05/09：仅改数字前缀会使后续计算覆盖开关。启用时须检查入口内的每一处写回。
        for name in ["$精灵切换开关", "$地下过帧"] {
            for write in [
                "=0+2",
                "=+0+2",
                "=-1+5",
                "+=1",
                "=+0x1",
                "=$局部",
                "=2147483648",
            ] {
                let text = format!(
                    "_目标帧数=10\n$精灵切换开关=0\n$地下过帧=1\n$局部=1\nFUNC 补帧\n{name}{write}\nENDFUNC"
                );
                let bundle = ScriptBundle::standalone("过帧.ecs", &text);
                let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
                for passed in [false, true] {
                    for switch in [false, true] {
                        let issue = script.missing_advance_input(passed, switch);
                        let enabled = if name == "$地下过帧" {
                            passed
                        } else {
                            switch
                        };
                        if enabled {
                            assert!(
                                issue.unwrap().contains(&format!("过帧.ecs:6: {name}")),
                                "{text}"
                            );
                        } else {
                            assert_eq!(issue, None, "{text}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn spec09_numeric_switches_preserve_imports_and_following_expressions() {
        // SPEC-05/09/30：未启用的开关照常执行计算式。导入库同名单 $ 和字符串内容独立于入口。
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let text = "IMPORT '库.ecs'\n_目标帧数 = 1\n$精灵切换开关 = 0\n$地下过帧 = 1\n\
            $注释 = '$精灵切换开关 = 0'\n$精灵切换开关 = 0 + 2\n$地下过帧 = -1 + 5\n$地下过帧 += 1\n\
            IF $精灵切换开关 == 3 AND $地下过帧 == 6 AND $注释 == '$精灵切换开关 = 0'\nA 1\nENDIF\nCALL 库内\n\
            $精灵切换开关 = +0 + 2\n$地下过帧 = +1 + 5\n\
            IF $精灵切换开关 == 3 AND $地下过帧 == 5\nX 1\nENDIF\n\
            $地下过帧 = +0x1\nIF $地下过帧 == 1\nY 1\nENDIF";
        let library = "FUNC 库内\n$精灵切换开关 = 0\n$地下过帧 = 1\nIF $精灵切换开关 == 0 AND $地下过帧 == 1\nB 1\nENDIF\nENDFUNC";
        let mut bundle = ScriptBundle::standalone("入口.ecs", text);
        bundle.libraries.push((
            "lib/库.ecs".into(),
            ScriptBundle::standalone("库.ecs", library).main,
        ));
        let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
        let switch = script.missing_advance_input(false, true).unwrap();
        let underground = script.missing_advance_input(true, false).unwrap();
        assert!(switch.contains("$精灵切换开关"));
        assert!(underground.contains("$地下过帧"));
        assert_eq!(script.missing_advance_input(false, false), None);
        script.run_hunt_advance(&ctx, 17, false, false).unwrap();
        let presses: Vec<_> = h
            .transport
            .reports()
            .iter()
            .flat_map(|report| report.buttons.iter().copied())
            .collect();
        assert_eq!(presses, [SwitchButton::B, SwitchButton::Y]);
        assert_eq!(bundle.main.text(), text);
        assert_eq!(bundle.libraries[0].1.text(), library);

        let direct = "IMPORT '库.ecs'\n_目标帧数=10\n$精灵切换开关=0\n$地下过帧=1\n\
            $注释='$精灵切换开关 = 0'\n$精灵切换开关=+ 0\n$地下过帧=- 1\n\
            IF $精灵切换开关 == 1 AND $地下过帧 == 0 AND $注释 == '$精灵切换开关 = 0'\nA _目标帧数\nENDIF\nCALL 库内";
        bundle.main = ScriptBundle::standalone("入口.ecs", direct).main;
        let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
        assert_eq!(script.missing_advance_input(true, true), None);
        for (frames, inject) in [(17, false), (17, true), (37, true), (37, false)] {
            let fence = h.transport.reports().len();
            let start = h.now.now_ms();
            script
                .run_hunt_advance(&ctx, frames, inject, inject)
                .unwrap();
            let presses: Vec<_> = h.transport.reports()[fence..]
                .iter()
                .flat_map(|r| &r.buttons)
                .copied()
                .collect();
            if inject {
                assert_eq!(presses, [SwitchButton::A, SwitchButton::B]);
                assert_eq!(h.now.now_ms() - start, frames as u64 + 1);
            } else {
                assert_eq!(presses, [SwitchButton::B]);
                assert_eq!(h.now.now_ms() - start, 1);
            }
            assert_eq!(bundle.main.text(), direct);
            assert_eq!(bundle.libraries[0].1.text(), library);
        }
    }

    #[test]
    fn spec09_switch_commits_only_on_success_and_does_not_leak() {
        for (initial, passed, failure) in [false, true].into_iter().flat_map(|initial| {
            [
                (initial, initial, None),
                (initial, !initial, Some(StopCode::ScriptError)),
                (initial, !initial, Some(StopCode::UserStopped)),
                (initial, initial, Some(StopCode::DeviceLost)),
            ]
        }) {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
                if failure == Some(StopCode::UserStopped) {
                    h.slot.request_stop(&h.permit, std::time::Instant::now());
                } else if failure == Some(StopCode::DeviceLost) {
                    h.controller.disconnect();
                }
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let script = if failure == Some(StopCode::ScriptError) {
                "A -1"
            } else {
                "A 1"
            };
            let body = format!(
                "_目标帧数 = 0\n$精灵切换开关 = 0\n$地下过帧 = 1\nIF $精灵切换开关 == 1 AND _目标帧数 == 17 AND $地下过帧 == {}\n{script}\nELSE\nB 1\nENDIF",
                i32::from(!passed)
            );
            let bundle = ScriptBundle::standalone("切换.ecs", &body);
            let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
            run.prepared.scripts.insert("advance".into(), script);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = initial;
            let result = round.advance(0, 17, 100, passed, true);
            if let Some(code) = failure {
                assert_eq!(result.unwrap_err().code, code);
                assert_eq!(round.sync_active, initial);
            } else {
                assert_eq!(result.unwrap(), AdvanceRecovery::Relocate { hint: 17 });
                assert_ne!(round.sync_active, initial);
            }
            // SPEC-09: 即使前次中途失败，新执行实例仍读取冻结的开关默认值。
            let fresh = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                fresh.now.advance_by(duration);
            };
            advance_and_plan(
                round.get_script("advance").unwrap(),
                &fresh.context(&sleep),
                0,
                17,
                100,
                passed,
                false,
            )
            .unwrap();
            assert!(
                fresh
                    .transport
                    .reports()
                    .iter()
                    .any(|report| report.buttons == [SwitchButton::B])
            );
        }
    }

    #[test]
    fn bundled_advance_uses_the_requested_frame_count() {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let script = FrozenScript::compile(&ScriptBundle::standalone(
            "bdsp过帧.txt",
            include_str!("../../../script/bdsp过帧.txt"),
        ))
        .unwrap();
        for (frames, expected_page_turns) in [(300, 0), (480, 1), (660, 2)] {
            let fence = h.transport.reports().len();
            script.run_hunt_advance(&ctx, frames, true, false).unwrap();
            // 随包脚本扣除 300 帧预留，每再多 180 帧翻页一次；地面收尾另有一次向右。
            let hats = h.transport.reports()[fence..]
                .iter()
                .filter(|report| {
                    matches!(
                        report.hat,
                        bdsp_actions::controller_port::HatDir::Right
                            | bdsp_actions::controller_port::HatDir::Left
                    )
                })
                .count();
            assert_eq!(hats, expected_page_turns + 1, "{frames}");
        }
    }

    #[test]
    fn spec31_flash_boundaries_and_all_entry_writes() {
        // SPEC-31：缺省和显式零在余量为零时有不同结论。正值只在 6..F 内缩短一帧。
        for declared in [
            None,
            Some(0_u64),
            Some(1),
            Some(5),
            Some(6),
            Some(7),
            Some(60),
            Some(1_000_000),
        ] {
            let frames = declared.unwrap_or_default();
            for remaining in [0, 1, 5, 6, frames.saturating_sub(1), frames, frames + 1] {
                let expected = if declared.is_none() || frames > 0 && remaining > frames {
                    FinalTiming::Wait
                } else if remaining == 0 || remaining < frames && remaining < 6 {
                    FinalTiming::Missed
                } else if remaining < frames {
                    FinalTiming::Adjust((remaining - 1) as i32)
                } else {
                    FinalTiming::Calibrate
                };
                assert_eq!(
                    final_timing(remaining, declared),
                    expected,
                    "{declared:?} {remaining}"
                );
            }
        }

        // SPEC-31/30：入口函数各自的等待都要缩短，库内普通表达式及下次执行使用各自原值。
        let text = "IMPORT '库.ecs'\nFUNC 第一段\n_闪帧=+ 060\nA _闪帧\nENDFUNC\n\
            FUNC 第二段\nIF 1\n_闪帧=7\nB _闪帧\nENDIF\nENDFUNC\nCALL 第一段\nCALL 第二段\nCALL 库内";
        let library = "FUNC 库内\n_闪帧=2+1\nX _闪帧\nENDFUNC";
        let mut bundle = ScriptBundle::standalone("撞闪.ecs", text);
        bundle.libraries.push((
            "lib/库.ecs".into(),
            ScriptBundle::standalone("库.ecs", library).main,
        ));
        let frozen = FrozenScript::compile_for_slot(&bundle, "shiny").unwrap();
        assert_eq!(frozen.declared_flash_frames, Some(60));
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        for (adjust, elapsed) in [(None, 70), (Some(8), 19), (Some(5), 13), (None, 70)] {
            let start = h.now.now_ms();
            let fence = h.transport.reports().len();
            let stop_hit = ctx.permit.cancel_token();
            frozen
                .run_hunt_hit(&ctx, None, None, None, (None, adjust), &stop_hit)
                .unwrap();
            assert_eq!(h.now.now_ms() - start, elapsed);
            let presses: Vec<_> = h.transport.reports()[fence..]
                .iter()
                .flat_map(|r| &r.buttons)
                .copied()
                .collect();
            assert_eq!(presses, [SwitchButton::A, SwitchButton::B, SwitchButton::X]);
            assert_eq!(bundle.main.text(), text);
            assert_eq!(bundle.libraries[0].1.text(), library);
        }
    }

    #[test]
    fn spec31_original_final_adjust_and_fixed_wait_boundaries() {
        // SPEC-07/31：只剩 2、3 帧仍可正常等待，6 帧下限仅用于缩短已声明的正闪帧。
        for (remaining, declared, expected) in [
            (0, None, FinalTiming::Wait),
            (2, None, FinalTiming::Wait),
            (3, None, FinalTiming::Wait),
            (9, None, FinalTiming::Wait),
            (0, Some(0), FinalTiming::Missed),
            (9, Some(0), FinalTiming::Calibrate),
            (0, Some(60), FinalTiming::Missed),
            (2, Some(60), FinalTiming::Missed),
            (3, Some(60), FinalTiming::Missed),
            (5, Some(60), FinalTiming::Missed),
            (6, Some(60), FinalTiming::Adjust(5)),
            (9, Some(60), FinalTiming::Adjust(8)),
            (59, Some(60), FinalTiming::Adjust(58)),
            (60, Some(60), FinalTiming::Calibrate),
            (61, Some(60), FinalTiming::Wait),
        ] {
            assert_eq!(final_timing(remaining, declared), expected);
        }
        // SPEC-31: 真实达克莱伊脚本的首个 HOME 在脚本自己的等待之后。
        let text = include_str!("../../../script/达克莱伊.txt");
        let script =
            FrozenScript::compile(&ScriptBundle::standalone("达克莱伊.txt", text)).unwrap();
        let absent =
            FrozenScript::compile(&ScriptBundle::standalone("普通.txt", "HOME 1")).unwrap();
        for (remaining, defined, expected_ms) in [
            (5, true, None),
            (6, true, Some(5000)),
            (9, true, Some(8000)),
            (60, true, Some(60_000)),
            (61, true, Some(61 * 1018 + 60_000)),
            (9, false, Some(9 * 1018)),
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let script = if defined {
                script.clone()
            } else {
                absent.clone()
            };
            let fixed = script.script_wait_frames;
            run.prepared.scripts.insert("shiny".into(), script);
            run.prepared.first_round.delay = 30;
            run.prepared.first_round.script_wait_frames = fixed;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let seed = SeedPair64(1, 2);
            let mut position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let mut candidate = test_candidate(&round, seed);
            candidate.adv = fixed + 30 + remaining;
            let selection = Selection {
                trigger: trigger_for(candidate.adv, round.frozen).unwrap(),
                candidate,
            };
            let first_home = Arc::new(AtomicU64::new(u64::MAX));
            let first = first_home.clone();
            let clock = h.now.clone();
            h.transport.observe_reports(move |report| {
                if report.buttons == [SwitchButton::Home] {
                    let _ = first.compare_exchange(
                        u64::MAX,
                        clock.now_ms(),
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
            });
            assert_eq!(
                round
                    .hit(
                        &mut position,
                        &selection,
                        &mut || {},
                        &ctx.permit.cancel_token()
                    )
                    .unwrap(),
                expected_ms.is_some()
            );
            assert_eq!(
                first_home.load(Ordering::Relaxed),
                expected_ms.unwrap_or(u64::MAX),
                "{remaining}"
            );
            assert_eq!(
                position.anchor.advances,
                u64::from(defined && (6..60).contains(&remaining))
            );
            assert_eq!(round.get_script("shiny").unwrap().script_wait_frames, fixed);
        }
        assert!(text.starts_with("_闪帧 = 60"));
    }

    #[test]
    fn spec31_prepare_keeps_the_original_event_phase_and_one_compensation() {
        use std::time::Duration;

        // SPEC-07：在确定缩短量与解释器启动之间跨越一次真实推进，必须保留原锚点供顺延。
        struct Prepare<'a>(&'a VirtualClock, u64);
        impl crate::ports::AutomationSink for Prepare<'_> {
            fn on_event(&self, event: WorkflowEvent) {
                if matches!(
                    event,
                    WorkflowEvent::PhaseChanged {
                        phase: Phase::Shiny,
                        ..
                    }
                ) {
                    self.0.advance_by(Duration::from_millis(self.1));
                }
            }
            fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, _: String) {}
        }

        // SPEC-03：每拍主角和 3 个固定 NPC，第三拍越过第 11 事件，早于任意宝可梦的首次眨眼。
        for pokemon_npc in 0..=2 {
            for (first, second) in [(0, 0), (5, 0), (0, 3), (5, 3)] {
                for (elapsed, prep, real, landed) in [
                    (750, 0, first, true),
                    (1016, 1, first, false),
                    (3050, 1, first + 8, false),
                    (3051, 0, first + 12 + second, true),
                ] {
                    let h = Harness::new();
                    let sleep = |d, _: &arbiter::CancelToken| {
                        h.now.advance_by(d);
                    };
                    let sink = Prepare(&h.now, prep);
                    let mut ctx = h.context(&sleep);
                    ctx.sink = &sink;
                    let mut run = fixture_run(
                        ctx.expected_video_gen,
                        ctx.expected_controller_gen,
                        LoopMode::Once,
                    );
                    run.prepared.scripts.insert(
                        "shiny".into(),
                        FrozenScript::compile(&ScriptBundle::standalone(
                            "缩短.txt",
                            "_闪帧 = 60\nWAIT _闪帧\nHOME 1",
                        ))
                        .unwrap(),
                    );
                    let provider = Provider::default();
                    let runner = HuntRunner::new(run, &provider);
                    let key = RoundKey::new(ctx.permit.run_id(), 1);
                    let mut round = start_search(&runner, &ctx, &key);
                    let seed = SeedPair64(1, 2);
                    let anchor = AdvAnchor {
                        advances: 0,
                        state: seed.into(),
                        measured_at_sec: 0.0,
                        mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                            npc: 3,
                            pokemon_npc,
                            advance_delay: first,
                            advance_delay_2: second,
                            white_delay_sec: 0.0,
                        }),
                    };
                    let mut position = Position { seed, anchor };
                    let selection = Selection {
                        trigger: 30,
                        candidate: test_candidate(&round, seed),
                    };
                    h.now.advance_by(Duration::from_millis(elapsed));
                    let at = Arc::new(AtomicU64::new(u64::MAX));
                    let (clock, home) = (h.now.clone(), at.clone());
                    h.transport.observe_reports(move |report| {
                        if report.buttons == [SwitchButton::Home] {
                            home.store(clock.now_ms(), Ordering::Relaxed);
                        }
                    });
                    assert_eq!(
                        round
                            .hit(
                                &mut position,
                                &selection,
                                &mut || {},
                                &ctx.permit.cancel_token()
                            )
                            .unwrap(),
                        landed,
                        "{pokemon_npc} 只，补偿 {first}/{second}，{elapsed} + {prep} ms"
                    );
                    if landed {
                        assert_eq!(at.load(Ordering::Relaxed), elapsed + 30 - real - 1);
                        assert_eq!(position.anchor.advances, real + 1);
                    } else {
                        assert_eq!(at.load(Ordering::Relaxed), u64::MAX);
                        assert_eq!(position.anchor, anchor);
                    }
                }
            }
        }
    }

    fn test_candidate(round: &HuntRound<'_, '_, '_>, seed: SeedPair64) -> Candidate {
        let row = generate_static(
            &round.request(
                seed,
                ScanRange {
                    initial_adv: 0,
                    extra_adv: 0,
                    offset: 0,
                },
                Lead::None,
            ),
            &[],
            None,
        )
        .unwrap()
        .remove(0);
        candidate_row(
            &row,
            1,
            "测试",
            Lead::None,
            CandidateSource::Normal,
            Some(true),
            true,
        )
    }

    #[test]
    fn spec09_teleport_expression_runs_only_as_an_ordinary_parameter() {
        // SPEC-09：游走同步启用时函数型初值无法注入。关闭同步时仍先按 B，接着按函数结果等待。
        let text = "FUNC 槽位: INT\nB 1\nRETURN 2\nENDFUNC\n_瞬移精灵槽位=槽位()\nA _瞬移精灵槽位";
        let bundle = ScriptBundle::standalone("撞闪.ecs", text);
        let script = FrozenScript::compile_for_slot(&bundle, "shiny").unwrap();
        let issue = script.teleport_issue().unwrap();
        assert!(issue.contains("撞闪.ecs:5: _瞬移精灵槽位"));
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let stop_hit = ctx.permit.cancel_token();
        script
            .run_hunt_hit(&ctx, None, None, None, (None, None), &stop_hit)
            .unwrap();
        let presses: Vec<_> = h
            .transport
            .reports()
            .into_iter()
            .flat_map(|r| r.buttons)
            .collect();
        assert_eq!(presses, [SwitchButton::B, SwitchButton::A]);
        assert_eq!(h.now.now_ms(), 3);
    }

    #[test]
    fn spec09_only_sync_roamers_override_teleport_slot_for_each_lead() {
        for species in [481, 488, 483] {
            for (enabled, active) in [(true, true), (true, false), (false, false)] {
                let h = Harness::new();
                let sleep = |duration, _: &arbiter::CancelToken| {
                    h.now.advance_by(duration);
                };
                let ctx = h.context(&sleep);
                let mut run = fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Once,
                );
                run.encounter = *encounter(species, run.prepared.profile.version).unwrap();
                run.prepared.first_round.species = species;
                run.prepared.first_round.delay = 0;
                run.prepared.first_round.script_wait_frames = 0;
                run.sync_lead = enabled.then_some(Lead::Synchronize(3));
                let text = "_瞬移精灵槽位 = 3\nIF _瞬移精灵槽位 == 1\nA 1\nELSE\nIF _瞬移精灵槽位 == 2\nB 1\nELSE\nX 1\nENDIF\nENDIF";
                run.prepared.scripts.insert(
                    "shiny".into(),
                    FrozenScript::compile(&ScriptBundle::standalone("共用撞闪.txt", text)).unwrap(),
                );
                let provider = Provider::default();
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new(ctx.permit.run_id(), 1);
                let mut round = start_search(&runner, &ctx, &key);
                round.sync_active = active;
                let seed = SeedPair64(1, 2);
                let mut position = Position {
                    seed,
                    anchor: AdvAnchor {
                        state: seed.into(),
                        advances: 0,
                        measured_at_sec: 0.0,
                        mode: AdvanceMode::Tracking { npc: 0 },
                    },
                };
                let selection = Selection {
                    candidate: test_candidate(&round, seed),
                    trigger: 0,
                };
                assert!(
                    round
                        .hit(
                            &mut position,
                            &selection,
                            &mut || {},
                            &ctx.permit.cancel_token()
                        )
                        .unwrap()
                );
                let expected = match (uses_teleport_slot(u32::from(species)) && enabled, active) {
                    (true, true) => SwitchButton::A,
                    (true, false) => SwitchButton::B,
                    _ => SwitchButton::X,
                };
                let presses = h
                    .transport
                    .reports()
                    .into_iter()
                    .filter(|report| !report.buttons.is_empty())
                    .collect::<Vec<_>>();
                assert_eq!(presses.len(), 1);
                assert_eq!(presses[0].buttons, [expected]);
            }
        }
    }

    fn start_search<'a, 'run, 'ctx>(
        runner: &'a HuntRunner<'run>,
        ctx: &'a AutomationContext<'ctx>,
        key: &'a RoundKey,
    ) -> HuntRound<'a, 'run, 'ctx> {
        let frozen = &runner.frozen.prepared.first_round;
        ctx.start_run(RunInfo {
            kind: TaskKind::Hunt,
            start_point: StartPoint::Capture,
            loop_mode: LoopMode::Once,
            started_at: 0,
        })
        .unwrap();
        ctx.start_round(key, TaskKind::Hunt, Phase::Search, frozen.clone())
            .unwrap();
        HuntRound {
            runner,
            ctx,
            key,
            frozen,
            phase: Phase::Search,
            search_count: 0,
            snapshot_id: None,
            parent_snapshot_id: None,
            sync_active: false,
            locked_target: None,
        }
    }

    #[test]
    fn spec18_only_failed_controller_takeover_warns_about_the_blink_lease() {
        // SPEC-18/LOCK：占锁失败要保留底层原因。归中成功时玩家取消不能在时间线误报为手柄故障。
        for cancel in [false, true] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let provider = Provider::default();
            let run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let round = start_search(&runner, &ctx, &key);
            let _held = if cancel {
                let token = h.permit.cancel_token();
                h.transport.observe_reports(move |_| {
                    token.cancel();
                });
                None
            } else {
                Some(h.controller.acquire().unwrap())
            };
            let error = round.blink_lease().err().expect("接管应失败");
            assert_eq!(
                error.code,
                if cancel {
                    StopCode::UserStopped
                } else {
                    StopCode::ScriptError
                }
            );
            let events = h.sink.0.lock().unwrap();
            let warnings = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::TimelineAppended { item } if item.kind == TimelineKind::Warn => {
                        Some(&item.text)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(warnings.len(), usize::from(!cancel), "{warnings:?}");
            if !cancel {
                assert!(warnings[0].contains("CONTROLLER_BUSY"));
            }
            assert!(h.transport.reports().iter().all(|r| r.buttons.is_empty()));
        }
    }

    #[test]
    fn spec07_missed_first_input_advances_within_the_same_window() {
        assert_same_window_after_missed_trigger(2, &[5], &[4, 9], 1);
    }

    #[test]
    fn spec07_trigger_boundaries_and_repeated_misses_use_one_batch() {
        // SPEC-07 / SPEC-17: 等于触发帧可以发键；越过一帧后顺延，直到整批耗尽。
        let candidates = [0, 1, 4, 9];
        for current in 0..=10 {
            let expected = candidates.partition_point(|&adv| adv < current);
            let remaining = &candidates[expected..];
            for misses in 0..=remaining.len() {
                let waits: Vec<_> = remaining[..misses].iter().map(|adv| adv + 1).collect();
                let locked = &remaining[..remaining.len().min(misses + 1)];
                assert_same_window_after_missed_trigger(
                    current,
                    &waits,
                    locked,
                    usize::from(misses < remaining.len()),
                );
            }
        }
    }

    fn assert_same_window_after_missed_trigger(
        initial: u64,
        waits: &[u64],
        expected_locked: &[u64],
        expected_presses: usize,
    ) {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let mut ctx = h.context(&sleep);
        let expected = ctx.expected_video_gen;
        let generation = || {
            let events = h.sink.0.lock().unwrap();
            let phase = events.iter().rev().find_map(|event| match event {
                WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                _ => None,
            });
            // SPEC-07: 开窗后再走表，每次进入等待可注入一次实机时钟前移。
            let now = h.now.now_ms();
            if phase == Some(Phase::Search) && now < initial * 1_018 {
                assert!(h.now.advance_to(initial * 1_018));
            } else if phase == Some(Phase::WaitTrigger) {
                let attempt = events
                    .iter()
                    .filter(|event| {
                        matches!(
                            event,
                            WorkflowEvent::PhaseChanged {
                                phase: Phase::WaitTrigger,
                                ..
                            }
                        )
                    })
                    .count();
                if let Some(at) = waits
                    .get(attempt - 1)
                    .map(|adv| adv * 1_018)
                    .filter(|&at| at > now)
                {
                    assert!(h.now.advance_to(at));
                }
            }
            expected
        };
        ctx.video_generation = &generation;
        let seed = SeedPair64(1, 2);
        let mut run = fixture_run(expected, ctx.expected_controller_gen, LoopMode::Once);
        run.config.range = 9;
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        run.prepared.scripts.insert(
            "shiny".into(),
            FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "A 50")).unwrap(),
        );
        let provider = Provider::default();
        let rows = generate_static(
            &StaticRequest {
                seed,
                range: ScanRange {
                    initial_adv: 0,
                    extra_adv: 9,
                    offset: 0,
                },
                encounter: run.encounter,
                profile: run.prepared.profile,
                lead: Lead::None,
            },
            &[],
            None,
        )
        .unwrap();
        run.prepared.first_round.target.as_mut().unwrap().groups = [0, 1, 4, 9]
            .map(|adv| {
                let ivs = rows[adv].ivs;
                TargetFilter {
                    iv_min: Some(ivs),
                    iv_max: Some(ivs),
                    ..TargetFilter::default()
                }
            })
            .into();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        round
            .hunt(
                Position {
                    seed,
                    anchor: AdvAnchor {
                        state: seed.into(),
                        advances: 0,
                        measured_at_sec: 0.0,
                        mode: AdvanceMode::Tracking { npc: 0 },
                    },
                },
                &mut HuntGuard::default(),
            )
            .unwrap();
        let events = h.sink.0.lock().unwrap();
        let locked: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                WorkflowEvent::TargetLocked { candidate, .. } => Some(candidate.adv),
                _ => None,
            })
            .collect();
        let scans = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    WorkflowEvent::PhaseChanged {
                        phase: Phase::Search,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(locked, expected_locked, "initial={initial} waits={waits:?}");
        assert_eq!(scans, 1);
        let snapshots: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                _ => None,
            })
            .collect();
        assert!(
            snapshots
                .iter()
                .all(|row| row.raw_count == 4 && row.snapshot_id == snapshots[0].snapshot_id)
        );
        assert_eq!(
            h.transport
                .reports()
                .iter()
                .filter(|r| r.buttons == [SwitchButton::A])
                .count(),
            expected_presses
        );
    }

    #[test]
    fn spec21_correction_entry_keeps_the_seed_bounds_when_candidates_are_past() {
        // SPEC-21: 从已有 Seed 校正时，刚超过上限便无目标；原始表仍包含两端。
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.start = StartPoint::Correction;
        run.config.range = 2;
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 3,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let (selection, reachable) = round
            .search(&position, None, SearchSnapshotKind::Initial)
            .unwrap();
        assert_eq!((selection.map(|s| s.candidate.adv), reachable), (None, 0));
        let snapshot = h.ledger.snapshot();
        let table = snapshot.round(&key).unwrap().candidates.as_ref().unwrap();
        assert_eq!(table.table().len(), 3);
        assert_eq!(table.table().row(0).unwrap().adv, 0);
        assert_eq!(table.table().row(2).unwrap().adv, 2);
    }

    #[test]
    fn spec21_reaches_unfiltered_candidates_at_the_end_of_a_large_window() {
        // SPEC-21 / SPEC-17: 留存表满时，末尾可达行仍须锁定，且计入真实可达数。
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 200_002;
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let batch = round.prepare_search(&position, None).unwrap();
        let (selection, view) = round
            .lock_search(&position, &batch, None, SearchSnapshotKind::Initial, None)
            .unwrap();
        let reachable = view.reachable_count;
        assert_eq!(reachable, 200_003);
        assert_eq!(selection.unwrap().candidate.adv, 0);
        assert_eq!(batch.last_adv, Some(200_002));
        assert_eq!(batch.display.len(), MAX_CANDIDATES);
        assert!(batch.display.iter().all(|row| row.1 < 200_002));
        // SPEC-19 / SPEC-21: 原表尾行仍可决定逃跑；校正后可为它替换展示行。
        let corrected = Position {
            anchor: AdvAnchor {
                advances: 200_002,
                ..position.anchor
            },
            ..position
        };
        let (selection, view) = round
            .lock_search(
                &corrected,
                &batch,
                Some(200_001),
                SearchSnapshotKind::Refilter,
                None,
            )
            .unwrap();
        let reachable = view.reachable_count;
        let (adv, trigger) = selection
            .map(|selection| (selection.candidate.adv, selection.trigger))
            .unwrap();
        assert_eq!(
            (adv, trigger, reachable, batch.last_adv),
            (200_002, 200_002, 1, Some(adv))
        );
    }

    #[test]
    fn spec21_and_17_count_the_inclusive_large_window_before_applying_the_table_limit() {
        let mut guard = HuntGuard::default();
        let seed = SeedPair64(1, 2);
        // SPEC-17: 三轮窗口末尾有可达均不熔断，后续连续三轮确认无可达才熔断。
        for (index, (range, after)) in [
            (200_000, None),
            (200_001, None),
            (200_002, Some(200_001)),
            (199_999, None),
            (200_000, Some(200_000)),
            (200_002, Some(200_002)),
        ]
        .into_iter()
        .enumerate()
        {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = range;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = 200_000;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let first = after.map_or(200_000, |adv| 200_000.max(adv + 1));
            let (selection, reachable) = round
                .search(&position, after, SearchSnapshotKind::Initial)
                .unwrap();
            assert_eq!(reachable, (first..=u64::from(range)).count());
            assert_eq!(guard.searched(seed, reachable == 0), index == 5);
            let ledger = h.ledger.snapshot();
            let table = ledger.round(&key).unwrap().candidates.as_ref().unwrap();
            assert_eq!(
                table.table().len(),
                (range as usize + 1).min(MAX_CANDIDATES)
            );
            let events = h.sink.0.lock().unwrap();
            let snapshot = events
                .iter()
                .find_map(|event| match event {
                    WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                    _ => None,
                })
                .unwrap();
            assert_eq!(snapshot.raw_count, range as usize + 1);
            assert_eq!(snapshot.reachable_count, reachable);
            assert_eq!(
                snapshot.status,
                if reachable == 0 { "empty" } else { "locked" }
            );
            assert_eq!(snapshot.locked_adv, (reachable > 0).then_some(first));
            assert_eq!(
                snapshot.locked_row_id.as_deref(),
                selection
                    .as_ref()
                    .and_then(|s| s.candidate.row_id.as_deref()),
            );
            if let Some(id) = snapshot.locked_row_id.as_deref() {
                let offset = table.find_row(Some(&snapshot.snapshot_id), id).unwrap();
                let row = table.table().row(offset).unwrap();
                assert_eq!(row.adv, first);
                assert_eq!(row.tags.as_deref(), Some(&[CandidateTag::Locked][..]));
                assert_eq!(
                    table
                        .table()
                        .rows()
                        .filter(|row| row.reachable == Some(true))
                        .count(),
                    reachable
                );
            }
        }
    }

    #[test]
    fn spec07_and_17_search_results_follow_the_clock_at_the_end_of_the_window() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let mut guard = HuntGuard::default();
        let seed = SeedPair64(1, 2);
        // SPEC-07 / SPEC-21: 走表可跨过旧锁定或展示上限，闭区间原始数量不变。
        for (index, (range, elapsed, preferred, wait)) in [
            (6, 0, None, 0),
            (6, 2, None, 1),
            (6, 2, Some(3), 0),
            (6, 3, Some(3), 0),
            (6, 4, Some(3), 0),
            (225_000, 200_000, Some(3), 0),
            (6, 7, None, 0),
            (6, 6, None, 1),
            (225_000, 225_001, None, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let h = Harness::new();
            let armed = AtomicBool::new(false);
            let checks = AtomicUsize::new(0);
            let mut ctx = h.context(&|_, _| {});
            let generation = ctx.expected_video_gen;
            let last_chunk = range as usize / SEARCH_CHUNK_FRAMES as usize;
            let advance_in_search = || {
                if armed.load(Ordering::Relaxed)
                    && checks.fetch_add(1, Ordering::Relaxed) == last_chunk
                {
                    assert!(h.now.advance_to(elapsed * 1_018));
                }
                generation
            };
            ctx.video_generation = &advance_in_search;
            let mut run = fixture_run(generation, ctx.expected_controller_gen, LoopMode::Once);
            run.config.range = range;
            run.config.escape_continue = true;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = wait;
            run.prepared
                .scripts
                .insert("escape".into(), run.prepared.scripts["shiny"].clone());
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.locked_target = preferred.map(|adv| (adv, SyncSource::NoSync));
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            armed.store(true, Ordering::Relaxed);
            let (selection, reachable) = round
                .search(&position, None, SearchSnapshotKind::Initial)
                .unwrap();
            let first_live = elapsed + wait;
            let end = u64::from(range);
            let expected = (first_live..=end).count();
            let locked = (expected != 0).then(|| {
                preferred
                    .filter(|adv| (first_live..=end).contains(adv))
                    .unwrap_or(first_live)
            });
            assert_eq!(
                reachable, expected,
                "range={range} elapsed={elapsed} preferred={preferred:?} wait={wait}"
            );
            assert_eq!(
                selection.as_ref().map(|s| (s.candidate.adv, s.trigger)),
                locked.map(|adv| (adv, adv - wait))
            );
            // SPEC-17: 仅最后三轮同 Seed 的最终可达数为零，第三轮才熔断。
            assert_eq!(guard.searched(seed, reachable == 0), index == 8);
            let ledger = h.ledger.snapshot();
            let table = ledger
                .round(&key)
                .unwrap()
                .candidates
                .as_ref()
                .unwrap()
                .table();
            assert_eq!(table.len(), (range as usize + 1).min(MAX_CANDIDATES));
            let mut displayed_reachable = 0;
            let mut displayed_locked = None;
            for row in table.rows() {
                assert_eq!(row.reachable, Some(row.adv >= first_live));
                displayed_reachable += usize::from(row.reachable == Some(true));
                if row.tags.as_deref() == Some(&[CandidateTag::Locked][..]) {
                    assert!(displayed_locked.replace(row.adv).is_none());
                }
            }
            assert_eq!(displayed_reachable, expected.min(MAX_CANDIDATES));
            assert_eq!(displayed_locked, locked);
            let events = h.sink.0.lock().unwrap();
            let snapshot = events
                .iter()
                .find_map(|event| match event {
                    WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                    _ => None,
                })
                .unwrap();
            assert_eq!(snapshot.raw_count, range as usize + 1);
            assert_eq!(snapshot.reachable_count, expected);
            assert_eq!(snapshot.locked_adv, locked);
            assert_eq!(snapshot.locked_row_id.is_some(), locked.is_some());
            assert_eq!(
                snapshot.status,
                if locked.is_some() { "locked" } else { "empty" }
            );
        }
    }

    #[test]
    fn spec09_and_21_deduplicate_both_sources_and_keep_a_late_preferred_target() {
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 100_500;
        // SPEC-09: 游走的 PID 由 EC 决定，固定 Seed 会在跨块搜索中遇到重复候选。
        run.encounter = *encounter(488, run.prepared.profile.version).unwrap();
        run.sync_lead = Some(Lead::Synchronize(5));
        // SPEC-09：本例要求两表都可执行，须为原本的远端优先锁定提供真正的换队首能力。
        run.prepared.scripts.insert(
            "advance".into(),
            FrozenScript::compile(&ScriptBundle::standalone(
                "换队首.txt",
                "_目标帧数 = 0\n$精灵切换开关 = 0\nWAIT 1",
            ))
            .unwrap(),
        );
        run.config.escape_continue = true;
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        let script = FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "A 50")).unwrap();
        // SPEC-09: 用两组真正收窄身高的条件互补覆盖全值域，确保启用双表搜索且不漏行。
        let target = run.prepared.first_round.target.as_mut().unwrap();
        let mut high = target.groups[0].clone();
        target.groups[0].height = Some([0, 254]);
        high.height = Some([255, 255]);
        target.groups.push(high);
        run.prepared.scripts.insert("escape".into(), script);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        round.sync_active = true;
        let seed = SeedPair64(4, 68);
        let start = 37;
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: start,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let range = ScanRange {
            initial_adv: start,
            extra_adv: u64::from(runner.frozen.config.range) - start,
            offset: 0,
        };
        let rows = generate_static(&round.request(seed, range, Lead::None), &[], None).unwrap();
        let mut seen = HashSet::new();
        let unique = rows
            .iter()
            .filter(|row| seen.insert((row.pid, row.ec)))
            .collect::<Vec<_>>();
        assert!(unique.len() < rows.len());
        assert!(unique.len() * 2 > MAX_CANDIDATES + 2);
        let preferred = unique[unique.len() - 2].advances;
        round.locked_target = Some((preferred, SyncSource::NoSync));
        let (selection, reachable) = round
            .search(&position, None, SearchSnapshotKind::Initial)
            .unwrap();
        let selection = selection.unwrap();
        assert_eq!(reachable, unique.len() * 2);
        assert_eq!(selection.candidate.adv, preferred);
        assert_eq!(selection.candidate.sync_source, Some(SyncSource::NoSync));
        assert_eq!(
            rows.last().unwrap().advances,
            u64::from(runner.frozen.config.range)
        );
        let ledger = h.ledger.snapshot();
        let table = ledger.round(&key).unwrap().candidates.as_ref().unwrap();
        assert_eq!(table.table().len(), MAX_CANDIDATES);
        for (offset, source) in [SyncSource::Sync, SyncSource::NoSync]
            .into_iter()
            .enumerate()
        {
            let row = table.table().row(offset).unwrap();
            assert_eq!((row.adv, row.sync_source), (start, Some(source)));
        }
        assert_eq!(
            table.table().row(MAX_CANDIDATES - 1).unwrap().adv,
            preferred
        );
        assert!(table.find_id(&selection.candidate.id).is_some());
    }

    #[test]
    fn spec21_checks_cancellation_between_large_search_chunks() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        for cancel_at in [1, 3] {
            let h = Harness::new();
            let armed = AtomicBool::new(false);
            let checks = AtomicUsize::new(0);
            let mut ctx = h.context(&|_, _| {});
            let expected = ctx.expected_video_gen;
            // SPEC-21: 在指定块的代数门禁取消，下一块必须停止，且不发布半份快照。
            let generation = || {
                if armed.load(Ordering::Relaxed)
                    && checks.fetch_add(1, Ordering::Relaxed) + 1 == cancel_at
                {
                    h.permit.cancel_token().cancel();
                }
                expected
            };
            ctx.video_generation = &generation;
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = 1_000_000;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            armed.store(true, Ordering::Relaxed);
            let seed = SeedPair64(1, 2);
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            assert!(matches!(
                round.search(&position, None, SearchSnapshotKind::Initial),
                Err(error) if error.code == StopCode::UserStopped
            ));
            assert_eq!(checks.load(Ordering::Relaxed), cancel_at);
            assert!(
                h.ledger
                    .snapshot()
                    .round(&key)
                    .unwrap()
                    .candidates
                    .is_none()
            );
        }
    }

    #[test]
    fn spec09_only_body_filters_search_the_other_lead() {
        for (active, height, weight) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, false, true),
            (true, true, true),
        ] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = 24;
            run.sync_lead = Some(Lead::Synchronize(5));
            let group = &mut run.prepared.first_round.target.as_mut().unwrap().groups[0];
            group.height = height.then_some([0, 254]);
            group.weight = weight.then_some([0, 254]);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = active;
            let seed = SeedPair64(1, 2);
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let batch = round.prepare_search(&position, None).unwrap();
            let first = if active {
                Lead::Synchronize(5)
            } else {
                Lead::None
            };
            let second = if active {
                Lead::None
            } else {
                Lead::Synchronize(5)
            };
            let actual = batch
                .leads
                .iter()
                .map(|(lead, _)| *lead)
                .collect::<Vec<_>>();
            let expected = if height || weight {
                vec![first, second]
            } else {
                vec![first]
            };
            assert_eq!(actual, expected, "{active}/{height}/{weight}");
        }
    }

    #[test]
    fn spec09_prepare_search_searches_other_lead_iff_size_range_is_narrowed() {
        // SPEC-09: 全范围 [0, 255] 不属于体型筛选，不得触发另一队首的额外搜索。
        const SEED: u64 = 0x5EED_0909_0000_0002;
        fn next_u64(state: &mut u64) -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        }
        fn gen_range(state: &mut u64) -> Option<[u8; 2]> {
            match next_u64(state) % 6 {
                0 => None,
                1 => Some([0, 255]),
                2 => Some([0, 254]),
                3 => Some([1, 255]),
                4 => {
                    let v = (next_u64(state) % 256) as u8;
                    Some([v, v])
                }
                _ => {
                    let a = (next_u64(state) % 256) as u8;
                    let b = (next_u64(state) % 256) as u8;
                    Some([a.min(b), a.max(b)])
                }
            }
        }
        let mut state = SEED;
        let narrows = |range: Option<[u8; 2]>| range.is_some_and(|[lo, hi]| lo > 0 || hi < u8::MAX);

        // SPEC-09：每个筛选组包含可选的身高、体重闭区间。
        type SizePair = (Option<[u8; 2]>, Option<[u8; 2]>);
        let mut cases: Vec<Vec<SizePair>> = vec![
            vec![(Some([0, 255]), None)],
            vec![(None, Some([0, 255]))],
            vec![(Some([0, 255]), Some([0, 255]))],
            vec![(Some([0, 255]), None), (None, Some([0, 255]))],
            vec![(Some([0, 254]), None)],
            vec![(Some([1, 255]), None)],
            vec![(None, Some([0, 254]))],
            vec![(None, Some([1, 255]))],
            vec![(Some([0, 0]), None)],
            vec![(None, Some([255, 255]))],
            vec![(Some([0, 255]), None), (Some([128, 128]), None)],
        ];
        for _ in 0..48 {
            let len = 1 + (next_u64(&mut state) % 4) as usize;
            cases.push(
                (0..len)
                    .map(|_| (gen_range(&mut state), gen_range(&mut state)))
                    .collect(),
            );
        }

        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };

        for (case_idx, groups) in cases.iter().enumerate() {
            let has_narrow_body = groups.iter().any(|&(h, w)| narrows(h) || narrows(w));
            for active in [false, true] {
                let h = Harness::new();
                let ctx = h.context(&|_, _| {});
                let mut run = fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Once,
                );
                run.config.range = 24;
                run.sync_lead = Some(Lead::Synchronize(5));
                let base_group =
                    run.prepared.first_round.target.as_ref().unwrap().groups[0].clone();
                run.prepared.first_round.target.as_mut().unwrap().groups = groups
                    .iter()
                    .map(|&(height, weight)| {
                        let mut g = base_group.clone();
                        g.height = height;
                        g.weight = weight;
                        g
                    })
                    .collect();
                let provider = Provider::default();
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new(ctx.permit.run_id(), 1);
                let mut round = start_search(&runner, &ctx, &key);
                round.sync_active = active;
                let batch = round.prepare_search(&position, None).unwrap();
                let first = if active {
                    Lead::Synchronize(5)
                } else {
                    Lead::None
                };
                let second = if active {
                    Lead::None
                } else {
                    Lead::Synchronize(5)
                };
                let actual = batch
                    .leads
                    .iter()
                    .map(|(lead, _)| *lead)
                    .collect::<Vec<_>>();
                let expected = if has_narrow_body {
                    vec![first, second]
                } else {
                    vec![first]
                };
                assert_eq!(
                    actual, expected,
                    "seed={SEED:#x} case={case_idx} active={active} groups={groups:?}"
                );
            }
        }
    }

    #[test]
    fn spec09_same_batch_prefers_the_active_lead_at_equal_adv() {
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 2;
        run.sync_lead = Some(Lead::Synchronize(0));
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        // SPEC-09: 用互补收窄身高启用双表搜索，保证第 0 帧双表均命中。
        let target = run.prepared.first_round.target.as_mut().unwrap();
        let mut high = target.groups[0].clone();
        target.groups[0].height = Some([0, 254]);
        high.height = Some([255, 255]);
        target.groups.push(high);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let batch = round.prepare_search(&position, None).unwrap();
        // SPEC-09: 同批可经历队首切换，等帧同样可达时优先使用实际在前的队首。
        for source in [SyncSource::NoSync, SyncSource::Sync, SyncSource::NoSync] {
            round.sync_active = source == SyncSource::Sync;
            round.locked_target = None;
            let (selection, _) = round
                .lock_search(&position, &batch, None, SearchSnapshotKind::Refilter, None)
                .unwrap();
            let candidate = selection.unwrap().candidate;
            assert_eq!((candidate.adv, candidate.sync_source), (0, Some(source)));
            let ledger = h.ledger.snapshot();
            let table = ledger.round(&key).unwrap().candidates.as_ref().unwrap();
            let index = table
                .find_row(
                    candidate.snapshot_id.as_deref(),
                    candidate.row_id.as_deref().unwrap(),
                )
                .unwrap();
            assert_eq!(table.find_id(&candidate.id), Some(index));
            assert_eq!(table.table().row(index), Some(candidate));
        }
    }

    #[test]
    fn spec09_and_21_publish_both_tables_from_seed_zero_with_distinct_rows_and_slots() {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 300;
        run.sync_lead = Some(Lead::Synchronize(5));
        run.prepared.first_round.delay = 0;
        let target = run.prepared.first_round.target.as_mut().unwrap();
        target.groups[0].natures = vec![NATURES[0].into()];
        let mut high = target.groups[0].clone();
        target.groups[0].height = Some([0, 254]);
        high.height = Some([255, 255]);
        target.groups.push(high);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 10_000,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        round
            .search(&position, None, SearchSnapshotKind::Initial)
            .unwrap();
        let snapshot = h.ledger.snapshot();
        let table = snapshot
            .round(&key)
            .unwrap()
            .candidates
            .as_ref()
            .unwrap()
            .table();
        let mut modes = HashSet::new();
        let mut ids = HashSet::new();
        for row in table.rows() {
            assert!(row.adv <= 300);
            assert!(ids.insert(row.id));
            let sync = row.sync_source == Some(SyncSource::Sync);
            assert_eq!(row.nature.as_ref(), NATURES[if sync { 5 } else { 0 }]);
            modes.insert(sync);
        }
        assert_eq!(modes, HashSet::from([false, true]));
        let (selection, reachable) = round
            .search(&position, Some(300), SearchSnapshotKind::Refilter)
            .unwrap();
        assert!(selection.is_none() && reachable == 0);
        assert!(h.sink.0.lock().unwrap().iter().any(|event| matches!(event, WorkflowEvent::SearchSnapshotPublished { snapshot } if snapshot.raw_count > 0 && snapshot.reachable_count == 0)));
    }

    // SPEC-07：临界锁帧统一从无偏移、全命中、固定窗口起步。特殊时钟和脚本在各例中设置。
    fn dense_run(ctx: &AutomationContext<'_>, range: u32) -> HuntRunFrozen {
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = range;
        run.config.max_wait = range;
        run.prepared.first_round.delay = 0;
        run.prepared.first_round.script_wait_frames = 0;
        run
    }

    fn search_origin(seed: SeedPair64, npc: u8) -> Position {
        Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.,
                mode: AdvanceMode::Tracking { npc },
            },
        }
    }

    #[test]
    fn spec07_expired_other_lead_does_not_request_an_advance_script() {
        use std::sync::atomic::AtomicUsize;
        // SPEC-07/09/17：仅另一表 0 可达，发布时已到 1 就不能再提示补脚本。等号仍应提示。
        for (at, blocked) in [(1017, true), (1018, false)] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = dense_run(&ctx, 0);
            run.config.max_wait = 10;
            run.sync_lead = Some(Lead::Synchronize(5));
            run.prepared.first_round.target.as_mut().unwrap().groups = [[0, 254], [255, 255]]
                .map(|height| TargetFilter {
                    height: Some(height),
                    natures: vec![NATURES[1].into()],
                    ..Default::default()
                })
                .into();
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let p = search_origin(seed, 0);
            let mut round = start_search(&runner, &ctx, &key);
            let batch = round.prepare_search(&p, None).unwrap();
            assert_eq!(batch.keys.len(), 1);
            assert_eq!(batch.keys[0].1, Lead::Synchronize(5));
            let checks = AtomicUsize::new(0);
            let tick = || {
                if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                    assert!(h.now.advance_to(at));
                }
                ctx.expected_video_gen
            };
            let mut injected = h.context(&|_, _| {});
            injected.video_generation = &tick;
            round.ctx = &injected;
            let (selected, view) = round
                .lock_search(&p, &batch, None, SearchSnapshotKind::Initial, None)
                .unwrap();
            let n = view.reachable_count;
            let hint = view.blocked_count > 0;
            assert!(selected.is_none());
            assert_eq!(n, 0);
            assert_eq!(hint, blocked, "{at}");
        }
    }

    #[test]
    fn spec06_refilter_checks_devices_and_cancel_inside_the_expiring_prefix() {
        use std::sync::atomic::AtomicUsize;
        // SPEC-06/07/21：恢复同批筛选时若长时间挂起，清除过期前缀途中仍须响应取消和视频换代。
        for cancel in [true, false] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let run = dense_run(&ctx, 4 * SEARCH_CHUNK_FRAMES as u32);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let p = search_origin(seed, 0);
            let mut round = start_search(&runner, &ctx, &key);
            let batch = round.prepare_search(&p, None).unwrap();
            let mut view = round.search_result(&p, &batch, None, 0., false).unwrap();
            let checks = AtomicUsize::new(0);
            let fault = || {
                if checks.fetch_add(1, Ordering::Relaxed) == 1 {
                    if cancel {
                        h.permit.cancel_token().cancel();
                    } else {
                        return ctx.expected_video_gen + 1;
                    }
                }
                ctx.expected_video_gen
            };
            let mut injected = h.context(&|_, _| {});
            injected.video_generation = &fault;
            round.ctx = &injected;
            let at = 3 * SEARCH_CHUNK_FRAMES;
            let err = round
                .advance_search_clock(&p, &batch, None, &mut view, at as f64 * 1.018, at)
                .unwrap_err();
            assert_eq!(
                err.code,
                if cancel {
                    StopCode::UserStopped
                } else {
                    StopCode::DeviceLost
                }
            );
            assert!(view.reachable_count > (SEARCH_CHUNK_FRAMES + 1) as usize);
            assert!(h.transport.reports().iter().all(|r| r.buttons.is_empty()));
        }
    }

    #[test]
    fn spec07_publishing_the_same_overflow_lock_does_not_rebuild_it_each_tick() {
        use std::sync::atomic::AtomicUsize;
        // SPEC-07/21：校正后旧锁在展示外。补行和发布交替跨拍，原锁仍可达就复用同一静态行。
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let run = dense_run(&ctx, 216_383);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let seed = SeedPair64(1, 2);
        let mut p = search_origin(seed, 0);
        let mut round = start_search(&runner, &ctx, &key);
        let batch = round.prepare_search(&p, None).unwrap();
        assert_eq!(batch.display.last().unwrap().1, 199_999);
        round.locked_target = Some((200_000, SyncSource::NoSync));
        p.anchor.advances = 199_998;
        let checks = AtomicUsize::new(0);
        let tick = || {
            // 扣除入口和首块门禁，从补行开始每两次门禁推进一拍，第三拍后停钟取证。
            if matches!(checks.fetch_add(1, Ordering::Relaxed), 2 | 4 | 6) {
                h.now.advance_by(std::time::Duration::from_millis(1018));
            }
            ctx.expected_video_gen
        };
        let mut injected = h.context(&|_, _| {});
        injected.video_generation = &tick;
        round.ctx = &injected;
        let (selected, view) = round
            .lock_search(
                &p,
                &batch,
                Some(199_999),
                SearchSnapshotKind::Refilter,
                None,
            )
            .unwrap();
        let candidate = selected.unwrap().candidate;
        assert_eq!(candidate.adv, 200_000);
        assert_eq!(view.reachable_count, 16_384);
        assert!(
            h.ledger
                .snapshot()
                .round(&key)
                .unwrap()
                .candidates
                .as_ref()
                .unwrap()
                .find_id(&candidate.id)
                .is_some()
        );
    }

    #[test]
    fn spec07_rechecks_live_rows_and_recovers_preferred_before_publishing() {
        use std::sync::atomic::AtomicUsize;
        // SPEC-03/07/09/21：发布时原首行 2 仍准点，第 5 帧刚进入等待窗口才确定跳过。
        // 游走 488 的第 5、6 帧同 PID/EC，旧锁 6 这时重获资格，普通表只需更新行状态。
        for (roamer, linear, prior, expected, live) in [
            (true, false, Some(6), 6, vec![2, 4, 6]),
            (false, false, None, 2, vec![2, 4, 6]),
            (false, true, Some(5), 5, vec![1, 2, 3, 4, 5, 6]),
        ] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = dense_run(&ctx, 6);
            run.config.max_wait = 3;
            if roamer {
                run.encounter = *encounter(488, run.prepared.profile.version).unwrap();
                run.sync_lead = Some(Lead::Synchronize(5));
            }
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(0xddd9995501002004, 0x0100200411022044);
            let p = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.,
                    mode: if linear {
                        AdvanceMode::Tracking { npc: 0 }
                    } else {
                        AdvanceMode::Timeline {
                            npc: 1,
                            pokemon_npc: 0,
                        }
                    },
                },
            };
            let mut round = start_search(&runner, &ctx, &key);
            round.locked_target = prior.map(|adv| (adv, SyncSource::NoSync));
            let after = (!linear).then_some(0);
            let batch = round.prepare_search(&p, after).unwrap();
            if roamer {
                assert_eq!(batch.keys[5].3, 0x80002060);
                assert_eq!(
                    (batch.keys[5].2, batch.keys[5].3),
                    (batch.keys[6].2, batch.keys[6].3)
                );
            }
            let checks = AtomicUsize::new(0);
            let tick = || {
                if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                    assert!(h.now.advance_to(if linear { 1018 } else { 1017 }));
                }
                ctx.expected_video_gen
            };
            let mut injected = h.context(&|_, _| {});
            injected.video_generation = &tick;
            round.ctx = &injected;
            let (selected, view) = round
                .lock_search(&p, &batch, after, SearchSnapshotKind::Refilter, None)
                .unwrap();
            let count = view.reachable_count;
            assert_eq!(selected.unwrap().candidate.adv, expected);
            assert_eq!(count, live.len());
            let ledger = h.ledger.snapshot();
            let table = ledger
                .round(&key)
                .unwrap()
                .candidates
                .as_ref()
                .unwrap()
                .table();
            assert_eq!(
                table
                    .rows()
                    .filter(|r| r.reachable == Some(true))
                    .map(|r| r.adv)
                    .collect::<Vec<_>>(),
                live
            );
        }
    }

    #[test]
    fn spec07_missed_flash_keeps_the_live_filter_until_the_actual_press() {
        use std::sync::atomic::AtomicUsize;
        // SPEC-07/17/31：每次全量筛选都推进一拍。显式零和正闪帧均须逐条报告错过，
        // 同一锚点的顺延不能为每条重筛，否则每次锁定时都恰好剩零帧，永远无法发键。
        for flash in [10, 0] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = dense_run(&ctx, 8 * SEARCH_CHUNK_FRAMES as u32 - 1);
            run.sync_lead = Some(Lead::Synchronize(5));
            run.prepared.first_round.script_wait_frames = flash;
            run.prepared.scripts.insert(
                "shiny".into(),
                FrozenScript::compile(&ScriptBundle::standalone(
                    "撞闪.ecs",
                    format!("_闪帧 = {flash}\nWAIT _闪帧\nA 37"),
                ))
                .unwrap(),
            );
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let p = search_origin(seed, 0);
            let mut round = start_search(&runner, &ctx, &key);
            let mut guard = HuntGuard {
                batch: Some(round.prepare_search(&p, None).unwrap()),
                ..Default::default()
            };
            let checks = AtomicUsize::new(0);
            let last = AtomicUsize::new(0);
            let tick = || {
                let events = h.sink.0.lock().unwrap();
                let locks = events
                    .iter()
                    .filter(|e| matches!(e, WorkflowEvent::TargetLocked { .. }))
                    .count();
                if last.swap(locks, Ordering::Relaxed) != locks {
                    checks.store(0, Ordering::Relaxed);
                }
                // 限定注入四次，让错误实现也能返回。只给整表扫描计时，不给实际脚本额外加钟。
                if locks < 4
                    && !events.iter().any(|e| {
                        matches!(
                            e,
                            WorkflowEvent::PhaseChanged {
                                phase: Phase::Shiny,
                                ..
                            }
                        )
                    })
                    && checks.fetch_add(1, Ordering::Relaxed) == 7
                {
                    h.now.advance_by(std::time::Duration::from_millis(1018));
                }
                ctx.expected_video_gen
            };
            let mut injected = h.context(&sleep);
            injected.video_generation = &tick;
            round.ctx = &injected;
            let at = Arc::new(AtomicU64::new(u64::MAX));
            let (pressed, clock) = (at.clone(), h.now.clone());
            h.transport.observe_reports(move |r| {
                if r.buttons == [SwitchButton::A] {
                    pressed.store(clock.now_ms(), Ordering::Relaxed);
                }
            });
            round.hunt(p, &mut guard).unwrap();
            let events = h.sink.0.lock().unwrap();
            let locks = events
                .iter()
                .filter_map(|e| match e {
                    WorkflowEvent::TargetLocked { candidate, .. } => Some(candidate.adv),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let expected = if flash == 0 {
                vec![1, 2]
            } else {
                (11..=17).collect()
            };
            assert_eq!(locks, expected);
            assert_eq!(
                h.transport
                    .reports()
                    .iter()
                    .filter(|r| r.buttons == [SwitchButton::A])
                    .count(),
                1
            );
            assert_eq!(
                at.load(Ordering::Relaxed),
                if flash == 0 { 1018 } else { 1023 }
            );
            assert_eq!(guard.same_seed_empty_streak, None);
            assert_eq!(
                h.ledger
                    .snapshot()
                    .round(&key)
                    .unwrap()
                    .summary
                    .warnings
                    .len(),
                locks.len() - 1
            );
        }
    }

    #[test]
    fn spec07_clock_updates_preserve_duplicate_successors_counts_and_tail_order() {
        // SPEC-03/07/09/17/21：同批键独立枚举。多帧和第 12 帧故意使用同一 PID/EC，
        // 另外让第 12 帧开始的行走溢出块。按最新测量逐行判定，不借用增量筛选或生产去重。
        let seed = SeedPair64(4, 68);
        for (switch, tail) in [(false, false), (true, false), (false, true), (true, true)] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = dense_run(&ctx, 42);
            run.config.max_wait = 7;
            run.prepared.first_round.delay = 1;
            run.prepared.first_round.script_wait_frames = 2;
            run.sync_lead = Some(Lead::Synchronize(5));
            let groups = &mut run.prepared.first_round.target.as_mut().unwrap().groups;
            groups[0].height = Some([0, 254]);
            let mut high = groups[0].clone();
            high.height = Some([255, 255]);
            groups.push(high);
            if switch {
                run.prepared.scripts.insert(
                    "advance".into(),
                    FrozenScript::compile(&ScriptBundle::standalone(
                        "换队首.txt",
                        "_目标帧数=1\n$精灵切换开关=0\nWAIT 1",
                    ))
                    .unwrap(),
                );
            }
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let mut p = search_origin(seed, 0);
            let mut batch = round.prepare_search(&p, None).unwrap();
            assert_eq!(batch.keys.len(), 86);
            for i in 0..2 {
                for adv in [3, 4, 6, 9, 11] {
                    let (_, _, pid, ec) = batch.keys[24 + i];
                    batch.keys[2 * adv + i].2 = pid;
                    batch.keys[2 * adv + i].3 = ec;
                }
            }
            let raw = batch.keys.clone();
            if tail {
                batch.keys.truncate(24);
                batch.tail.push(SearchBlock {
                    base: 24,
                    start: 12,
                    count: raw.len() - 24,
                    residues: Default::default(),
                });
            }
            for mode in [
                AdvanceMode::Tracking { npc: 0 },
                AdvanceMode::Player { npc: 1 },
                AdvanceMode::Tracking { npc: 2 },
                AdvanceMode::Timeline {
                    npc: 2,
                    pokemon_npc: 1,
                },
                AdvanceMode::TimelineWithDelay(TimelineConfig {
                    npc: 1,
                    pokemon_npc: 2,
                    white_delay_sec: 0.375,
                    advance_delay: 2,
                    advance_delay_2: 3,
                }),
            ] {
                p.anchor.mode = mode;
                for active in [true, false] {
                    round.sync_active = active;
                    for prior in [
                        None,
                        Some((12, SyncSource::NoSync)),
                        Some((12, SyncSource::Sync)),
                        Some((27, SyncSource::NoSync)),
                    ] {
                        round.locked_target = prior;
                        // SPEC-07/31：另走一轮递增的错过下界，验证整帧移除和双表去重的交接。
                        for (mut after, missed) in [(None, false), (Some(7), false), (None, true)] {
                            let mut current =
                                round.search_result(&p, &batch, after, 0., false).unwrap();
                            for (i, at) in [
                                0.375, 1.017999, 1.018, 2.036, 3.5, 5.2, 10.2, 11.5, 14., 24., 45.,
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                if missed {
                                    after = Some([3, 4, 7, 8, 9, 11, 12, 16, 22, 26, 42][i]);
                                    current.preferred = None;
                                }
                                let prior = if missed { None } else { prior };
                                let now = project_adv(&p.anchor, at).unwrap();
                                round
                                    .advance_search_clock(&p, &batch, after, &mut current, at, now)
                                    .unwrap();
                                let mut seen = HashSet::new();
                                let mut expected = Vec::new();
                                let mut blocked = 0;
                                let mut flags = vec![false; raw.len()];
                                for (i, &(adv, lead, pid, ec)) in raw.iter().enumerate() {
                                    let adv = u64::from(adv);
                                    if adv < now + 3 || after.is_some_and(|a| adv <= a) {
                                        continue;
                                    }
                                    let due = adv - 3;
                                    let exact = match mode {
                                        AdvanceMode::Tracking { npc }
                                        | AdvanceMode::Player { npc } => {
                                            (due - now).is_multiple_of(1 + u64::from(npc))
                                        }
                                        _ => {
                                            due == now
                                                || due > now + 7
                                                || project_adv(
                                                    &p.anchor,
                                                    time_to_adv_sec(&p.anchor, due).unwrap(),
                                                ) == Some(due)
                                        }
                                    };
                                    if !exact {
                                        continue;
                                    }
                                    let synced = lead != Lead::None;
                                    if synced != active && !switch {
                                        blocked += 1;
                                        continue;
                                    }
                                    if !seen.insert((synced, pid, ec)) {
                                        continue;
                                    }
                                    flags[i] = true;
                                    let source = if synced {
                                        SyncSource::Sync
                                    } else {
                                        SyncSource::NoSync
                                    };
                                    expected.push((
                                        (prior != Some((adv, source)), adv, synced != active),
                                        (i, adv, lead, Some(due)),
                                    ));
                                }
                                let selected =
                                    expected.iter().min_by_key(|pair| pair.0).map(|pair| pair.1);
                                assert_eq!(
                                    (
                                        current.raw_count,
                                        current.reachable_count,
                                        current.blocked_count,
                                        current.locked()
                                    ),
                                    (86, expected.len(), blocked, selected),
                                    "{mode:?} t={at} switch={switch} active={active} after={after:?} prior={prior:?} tail={tail}"
                                );
                                assert_eq!(current.reachable, flags);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn spec07_managed_clock_expires_on_the_preparation_microsecond() {
        // SPEC-08：即使线性 Adv 未变，19.190 秒准备余量的等号也须移到下一目标。
        let h = Harness::new();
        let ctx = h.context(&|_, _| {});
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 249;
        run.recipe = HuntRecipe::Managed(ManagedRecipe::from_species(390).unwrap());
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let seed = SeedPair64(1, 2);
        let mut round = start_search(&runner, &ctx, &key);
        let p = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 1,
                measured_at_sec: 0.,
                mode: AdvanceMode::Tracking { npc: 1 },
            },
        };
        let batch = round.prepare_search(&p, None).unwrap();
        let mut scan = round
            .search_result(&p, &batch, None, 1.169999, false)
            .unwrap();
        for (at, adv, count) in [
            (1.169999, 243, 4),
            (1.17, 245, 3),
            (1.170001, 245, 3),
            (3.206, 249, 1),
            (4.224, 0, 0),
        ] {
            round
                .advance_search_clock(
                    &p,
                    &batch,
                    None,
                    &mut scan,
                    at,
                    project_adv(&p.anchor, at).unwrap(),
                )
                .unwrap();
            assert_eq!(scan.locked().map(|r| r.1), (count > 0).then_some(adv));
            assert_eq!(scan.reachable_count, count);
            assert_eq!(scan.reachable.iter().filter(|&&b| b).count(), count);
        }
    }

    #[test]
    fn spec07_slow_filter_locks_on_the_next_tick_without_another_full_sweep() {
        use std::sync::atomic::AtomicUsize;

        // SPEC-07/09/21：让逐块检查累计一次完整筛选的耗时。旧实现每筛完一遍便过期一拍，
        // 最后只能靠测试时钟停住才锁定。用 8 块等量键覆盖当前表、双表、普通 NPC 与时钟边界。
        for (mode, both, npc) in [
            ("noSync", false, 0),
            ("noSync", true, 0),
            ("sync", true, 0),
            ("off", false, 1),
        ] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let count = 8 * SEARCH_CHUNK_FRAMES / (1 + u64::from(both));
            let mut run = dense_run(&ctx, count as u32 - 1);
            run.config.sync_mode = mode.into();
            run.prepared.seed.npc = npc;
            if mode != "off" {
                run.sync_lead = Some(Lead::Synchronize(5));
            }
            if both {
                let groups = &mut run.prepared.first_round.target.as_mut().unwrap().groups;
                groups[0].height = Some([0, 254]);
                let mut high = groups[0].clone();
                high.height = Some([255, 255]);
                groups.push(high);
            }
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = mode == "sync";
            let mut p = search_origin(seed, npc);
            let batch = round.prepare_search(&p, None).unwrap();
            let mut failures = Vec::new();
            for duration in [1_017_999_u64, 1_018_000, 1_018_001] {
                round.locked_target = None;
                let base = h.now.now_us();
                p.anchor.measured_at_sec = base as f64 / 1e6;
                let calls = AtomicUsize::new(0);
                let check = || {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    // 每次全扫均会访问这八块。四拍后停钟，仅为让错误实现也能返回供断言取证。
                    if n.is_multiple_of(8) && n <= 32 {
                        assert!(h.now.advance_to_us(base + n as u64 / 8 * duration));
                    }
                    ctx.expected_video_gen
                };
                let mut injected = h.context(&|_, _| {});
                injected.video_generation = &check;
                let mut pass = HuntRound {
                    ctx: &injected,
                    snapshot_id: round.snapshot_id.clone(),
                    parent_snapshot_id: None,
                    ..round
                };
                let (hit, view) = pass
                    .lock_search(&p, &batch, None, SearchSnapshotKind::Initial, None)
                    .unwrap();
                let n = view.reachable_count;
                let hit = hit.unwrap();
                let stride = u64::from(npc) + 1;
                let advances = (h.now.now_us() - base) / 1_018_000 * stride;
                assert_eq!(hit.trigger, advances);
                assert_eq!(
                    hit.candidate.sync_source,
                    Some(if mode == "sync" {
                        SyncSource::Sync
                    } else {
                        SyncSource::NoSync
                    })
                );
                // 当前表全命中，另一表没有可用换队首脚本，不得计入可达数。
                assert_eq!(n as u64, (count - advances).div_ceil(stride));
                if advances > stride {
                    failures.push((duration, advances));
                }
            }
            assert!(failures.is_empty(), "{mode} both={both} {failures:?}");
        }
    }

    #[test]
    fn spec07_timeline_rechecks_the_first_row_after_building_the_display() {
        use std::sync::atomic::AtomicUsize;

        // SPEC-03/07：白屏后首补到 4，主角与一个 NPC 同拍到 6。展示完成恰在新拍时不能锁到 4 或 5。
        for (now, expected_adv) in [(1391, 4), (1392, 6)] {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = 100;
            run.config.max_wait = 100;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = 0;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                        npc: 1,
                        white_delay_sec: 0.375,
                        advance_delay: 4,
                        ..TimelineConfig::default()
                    }),
                },
            };
            let mut round = start_search(&runner, &ctx, &key);
            let batch = round.prepare_search(&position, Some(0)).unwrap();
            let checks = AtomicUsize::new(0);
            let mut injected = h.context(&|_, _| {});
            let generation = || {
                if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                    assert!(h.now.advance_to(now));
                }
                ctx.expected_video_gen
            };
            injected.video_generation = &generation;
            round.ctx = &injected;
            let (selected, _) = round
                .lock_search(
                    &position,
                    &batch,
                    Some(0),
                    SearchSnapshotKind::Initial,
                    None,
                )
                .unwrap();
            assert_eq!(h.now.now_ms(), now);
            assert_eq!(selected.unwrap().candidate.adv, expected_adv);
        }
    }

    #[test]
    fn spec06_sparse_timeline_checks_cancel_and_device_inside_one_candidate_gap() {
        use std::sync::atomic::AtomicUsize;

        // SPEC-06/21：候选键只有一个，不能等到整个空隙的事件都模拟完才检查取消或视频换代。
        for cancel in [true, false] {
            let h = Harness::new();
            let checks = AtomicUsize::new(0);
            let ctx = h.context(&|_, _| {});
            let expected = ctx.expected_video_gen;
            let generation = || {
                if checks.fetch_add(1, Ordering::Relaxed) == 1 {
                    if cancel {
                        h.permit.cancel_token().cancel();
                    } else {
                        return expected + 1;
                    }
                }
                expected
            };
            let mut run = fixture_run(expected, ctx.expected_controller_gen, LoopMode::Once);
            run.config.range = 0;
            run.config.max_wait = 100_000;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = 0;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let seed = SeedPair64(1, 2);
            let position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Timeline {
                        npc: 0,
                        pokemon_npc: 1,
                    },
                },
            };
            let mut round = start_search(&runner, &ctx, &key);
            let mut batch = round.prepare_search(&position, None).unwrap();
            batch.keys[0].0 = 90_000;
            let mut injected = h.context(&|_, _| {});
            injected.video_generation = &generation;
            round.ctx = &injected;
            let failure = round
                .search_result(&position, &batch, None, 0.0, false)
                .err()
                .expect("一次远距模拟也要检查停机");
            assert_eq!(
                failure.code,
                if cancel {
                    StopCode::UserStopped
                } else {
                    StopCode::DeviceLost
                }
            );
            assert!(h.transport.reports().iter().all(|r| r.buttons.is_empty()));
        }
    }

    #[test]
    fn spec03_dense_timeline_preserves_every_reachable_row_and_the_earliest_lock() {
        use std::time::Instant;

        // SPEC-03：独立逐事件模拟归档 runner.py 的小根堆。固定 NPC 分别排队，
        // 第 11 个事件前补偿。不能用生产的正推、反解或 RNG 产生期望。
        fn reference(mut state: [u32; 4], cfg: TimelineConfig, count: usize) -> Vec<bool> {
            let mut next = || {
                let t = state[0] ^ (state[0] << 11);
                let w = state[3];
                state.rotate_left(1);
                state[3] = (w ^ (w >> 19)) ^ (t ^ (t >> 8));
                state[3]
            };
            let interval = |word: u32| {
                let f = f64::from(word & 0x7fffff) / 8388607.0;
                3.0 * f + 12.0 * (1.0 - f)
            };
            let mut live = vec![false; count];
            let mut adv = cfg.advance_delay as usize;
            live[adv] = true;
            for _ in 0..=adv {
                next();
            }
            let mut events = vec![(cfg.white_delay_sec + 1.017, false); usize::from(cfg.npc) + 1];
            for _ in 0..cfg.pokemon_npc {
                events.push((cfg.white_delay_sec + interval(next()) + 0.285, true));
            }
            let mut n = 0;
            while adv < count - 1 {
                // 相同时间、相同类型按入队顺序。整拍处理完才可以锁定这一帧。
                let index = events
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.partial_cmp(b.1).unwrap())
                    .unwrap()
                    .0;
                let (at, wild) = events.remove(index);
                n += 1;
                if n == 11 {
                    for _ in 0..cfg.advance_delay_2 {
                        next();
                        adv += 1;
                    }
                }
                let word = next();
                adv += 1;
                events.push((
                    if wild {
                        at + interval(word) + 0.285
                    } else {
                        at + 1.017
                    },
                    wild,
                ));
                if adv < count && events.iter().all(|(due, _)| *due > at + 1e-9) {
                    live[adv] = true;
                }
            }
            live
        }

        // SPEC-07/21：Release 用实际建表、列物化与再锁定计时；普通回归保留相同三组时钟的短窗口。
        let sizes: &[usize] = if cfg!(debug_assertions) {
            &[256]
        } else {
            &[4096, 8192, 16384]
        };
        for (npc, pokemon_npc) in [(0, 0), (1, 1), (2, 2)] {
            for &count in sizes {
                let h = Harness::new();
                let ctx = h.context(&|_, _| {});
                let mut run = fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Once,
                );
                run.config.range = count as u32 - 1;
                run.config.max_wait = count as u32;
                run.prepared.first_round.delay = 0;
                run.prepared.first_round.script_wait_frames = 0;
                let provider = Provider::default();
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new(ctx.permit.run_id(), 1);
                let mut round = start_search(&runner, &ctx, &key);
                let seed = SeedPair64(0x123456789abcdef0, 0x1111111122222223);
                let config = TimelineConfig {
                    npc,
                    pokemon_npc,
                    white_delay_sec: 0.375,
                    advance_delay: 4,
                    advance_delay_2: 9,
                };
                let position = Position {
                    seed,
                    anchor: AdvAnchor {
                        state: seed.into(),
                        advances: 0,
                        measured_at_sec: 0.0,
                        mode: AdvanceMode::TimelineWithDelay(config),
                    },
                };
                let live = reference(position.anchor.state.0, config, count);
                let start = Instant::now();
                let batch = round.prepare_search(&position, Some(0)).unwrap();
                let built = start.elapsed();
                let (locked, view) = round
                    .lock_search(
                        &position,
                        &batch,
                        Some(0),
                        SearchSnapshotKind::Initial,
                        None,
                    )
                    .unwrap();
                let reachable = view.reachable_count;
                let total = start.elapsed();
                eprintln!(
                    "timeline fixed={npc} wild={pokemon_npc} count={count} build_us={} total_us={} reachable={reachable}",
                    built.as_micros(),
                    total.as_micros()
                );
                assert_eq!(locked.unwrap().candidate.adv, 4);
                assert_eq!(batch.display.len(), count);
                assert_eq!(reachable, live.iter().filter(|&&v| v).count());
                for (i, &(index, adv, _, due)) in batch.display.iter().enumerate() {
                    assert_eq!(
                        (index, adv, due),
                        (i, i as u64, live[i].then_some(i as u64))
                    );
                }
            }
        }
    }

    #[test]
    fn spec03_and_07_timeline_hit_waits_for_the_actual_event_and_skips_overdue_targets() {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.prepared.scripts.insert(
            "shiny".into(),
            FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "A 1")).unwrap(),
        );
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let mut position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                    pokemon_npc: 1,
                    white_delay_sec: 3.0,
                    ..TimelineConfig::default()
                }),
            },
        };
        let mut next = 1;
        let mut selected = 0;
        for n in 1..=10 {
            let at = time_to_adv_sec(&position.anchor, n).unwrap();
            if project_adv(&position.anchor, at) == Some(n) && at > 0.010 {
                selected = n;
                next = (n + 1..=30)
                    .find(|&adv| {
                        project_adv(
                            &position.anchor,
                            time_to_adv_sec(&position.anchor, adv).unwrap(),
                        ) == Some(adv)
                    })
                    .unwrap();
                break;
            }
        }
        assert!(selected > 0);
        let candidate = {
            let row = generate_static(
                &round.request(
                    seed,
                    ScanRange {
                        initial_adv: 0,
                        extra_adv: 0,
                        offset: 0,
                    },
                    Lead::None,
                ),
                &[],
                None,
            )
            .unwrap()
            .remove(0);
            candidate_row(
                &row,
                1,
                "测试",
                Lead::None,
                CandidateSource::Normal,
                Some(true),
                true,
            )
        };
        let mut stale = Selection {
            candidate: candidate.clone(),
            trigger: 0,
        };
        stale.candidate.adv = 0;
        let late_at = time_to_adv_sec(&position.anchor, selected).unwrap();
        h.now
            .advance_by(std::time::Duration::from_secs_f64(late_at + 0.001));
        let fence = h.transport.reports().len();
        assert!(
            !round
                .hit(
                    &mut position,
                    &stale,
                    &mut || {},
                    &ctx.permit.cancel_token()
                )
                .unwrap()
        );
        assert_eq!(h.transport.reports().len(), fence);
        let due = time_to_adv_sec(&position.anchor, next).unwrap();
        let mut later = Selection {
            candidate,
            trigger: next,
        };
        later.candidate.adv = next;
        assert!(
            round
                .hit(
                    &mut position,
                    &later,
                    &mut || {},
                    &ctx.permit.cancel_token()
                )
                .unwrap()
        );
        assert!((ctx.now_sec() - due).abs() <= 0.004);
        assert!(
            h.transport.reports()[fence..]
                .iter()
                .any(|report| report.buttons == [SwitchButton::A])
        );
    }

    #[test]
    fn spec11_observer_reads_during_the_hit_and_is_reaped_on_error() {
        use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
        use std::time::Duration;
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let (observed, ready) = mpsc::channel();
        let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, _| {
            let _ = observed.send(());
            Ok(("出现了！".into(), 0.99))
        }));
        let mut ctx = h.context(&sleep);
        ctx.ocr = Some(&engine);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.prepared.first_round.shiny_threshold_sec = Some(1.0);
        run.prepared.ocr_regions.dialog = Some(RectPx {
            x: 0,
            y: 0,
            w: 32,
            h: 16,
        });
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let error = round
            .with_judgment(|_, start, _| {
                assert!(ready.try_recv().is_err());
                start();
                ready
                    .recv_timeout(Duration::from_secs(3))
                    .expect("脚本返回前已开始识别");
                Err(WorkflowFailure::script("注入脚本失败"))
            })
            .unwrap_err();
        assert_eq!(error.message, "注入脚本失败");
        assert_eq!(DIALOG_TIMEOUT_MS, 30_000);
    }

    #[test]
    fn spec11_ordinary_hit_uses_two_timeout_origins() {
        use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
        use std::time::Duration;

        // SPEC-11: 虚拟钟由观察线程推进；到脚本结束时刻，等主线程进入 OCR 阶段再继续。
        struct FinishSignal(mpsc::Sender<()>);
        impl crate::ports::AutomationSink for FinishSignal {
            fn on_event(&self, event: WorkflowEvent) {
                if matches!(
                    event,
                    WorkflowEvent::PhaseChanged {
                        phase: Phase::Ocr,
                        ..
                    }
                ) {
                    self.0.send(()).unwrap();
                }
            }
            fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, _: String) {}
        }

        // SPEC-11：画面在期限内到达但推理耗时跨界，不能据此判未闪并离开现场。
        for (first, second, first_cost, second_cost, measured, stopped_at) in [
            (35_000, 39_000, 0, 0, Some(4.0), 39_000),
            (u64::MAX, u64::MAX, 0, 0, None, 50_000),
            (15_000, 44_000, 0, 0, Some(29.0), 44_000),
            (15_000, 46_000, 0, 0, None, 45_000),
            (15_000, 44_990, 0, 9, Some(29.99), 44_999),
            (15_000, 44_990, 0, 10, None, 45_000),
            (15_000, 44_990, 0, 20, None, 45_010),
            (15_000, 45_010, 20, 0, Some(30.01), 45_010),
            (49_990, 50_009, 9, 0, Some(0.019), 50_009),
            (49_990, 50_010, 10, 0, None, 50_000),
            (49_990, 50_020, 20, 0, None, 50_010),
            (50_000, 50_010, 0, 0, None, 50_000),
        ] {
            let h = Harness::new();
            let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let frames: Arc<dyn FrameHub> = hub.clone();
            let template = h.hub.latest(1).unwrap();
            let publish = |ms| {
                let mut frame = (*template).clone();
                frame.captured_at_ms = ms;
                frame.frame_seq = ms + 1;
                frame.frame_id = frame.frame_seq;
                hub.publish(Arc::new(frame)).unwrap();
            };
            publish(0);
            let (end, on_end) = mpsc::channel();
            let (joined_phase, on_ocr_phase) = mpsc::channel();
            let sink = FinishSignal(joined_phase);
            let on_ocr_phase = Mutex::new(on_ocr_phase);
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
                let now = h.now.now_ms();
                if now == 20_000 {
                    end.send(()).unwrap();
                    on_ocr_phase
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                }
                publish(now);
            };
            let clock = h.now.clone();
            let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, _| {
                let now = clock.now_ms();
                let text = if now >= second {
                    clock.advance_by(Duration::from_millis(second_cost));
                    "去吧"
                } else if now >= first {
                    if now == first {
                        clock.advance_by(Duration::from_millis(first_cost));
                    }
                    "出现了！"
                } else {
                    ""
                };
                Ok((text.into(), 0.99))
            }));
            let mut ctx = h.context(&sleep);
            ctx.sink = &sink;
            ctx.frame_hub = &frames;
            ctx.ocr = Some(&engine);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.prepared.first_round.shiny_threshold_sec = Some(1.0);
            run.prepared.ocr_regions.dialog = Some(RectPx {
                x: 0,
                y: 0,
                w: 32,
                h: 16,
            });
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let (_, observed) = round
                .with_judgment(|_, start, _| {
                    assert_eq!(h.now.now_ms(), 0);
                    start();
                    on_end.recv_timeout(Duration::from_secs(3)).unwrap();
                    assert_eq!(h.now.now_ms(), 20_000);
                    Ok(true)
                })
                .unwrap();
            assert_eq!(
                observed.unwrap().ok(),
                measured,
                "首段 {first} ms，第二段 {second} ms"
            );
            assert_eq!(h.now.now_ms(), stopped_at);
        }
    }

    #[test]
    fn spec11_only_a_shiny_result_permits_the_rest_of_the_hit_script() {
        use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine, OcrError};
        use std::{cell::Cell, time::Duration};

        // SPEC-11/12：先等真实 A 按下，再让判闪线程跑完。线程退出时释放唯一发送端，
        // 因此不靠调度延时猜测第二次写入是否晚于判闪结论。
        thread_local! {
            static OBSERVER: Cell<Option<mpsc::Sender<()>>> = const { Cell::new(None) };
        }
        for (result, threshold, keep_tail) in [
            ("去吧", 1.1, false),
            ("", 1.1, false),
            ("故障", 1.1, false),
            ("去吧", 1.0, true),
        ] {
            let h = Harness::new();
            let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let frames: Arc<dyn FrameHub> = hub.clone();
            let template = h.hub.latest(1).unwrap();
            let publish = |ms| {
                let mut frame = (*template).clone();
                frame.captured_at_ms = ms;
                frame.frame_seq = ms + 1;
                frame.frame_id = frame.frame_seq;
                hub.publish(Arc::new(frame)).unwrap();
            };
            publish(0);
            let (pressed, started) = mpsc::channel();
            h.transport.observe_reports(move |report| {
                if report.buttons == [SwitchButton::A] {
                    pressed.send(()).unwrap();
                }
            });
            let started = Mutex::new(started);
            let (alive, exited) = mpsc::channel();
            let alive = Mutex::new(Some(alive));
            let exited = Mutex::new(Some(exited));
            let sleep = |duration, _: &arbiter::CancelToken| {
                if thread::current().name() == Some("定点判闪") {
                    h.now.advance_by(duration);
                    if h.now.now_ms() == 1_000 {
                        publish(1_000);
                    }
                } else {
                    if let Some(exit) = exited.lock().unwrap().take() {
                        assert_eq!(
                            exit.recv_timeout(Duration::from_secs(3)),
                            Err(mpsc::RecvTimeoutError::Disconnected)
                        );
                    }
                    h.now.advance_by(duration);
                }
            };
            let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, _| {
                if let Some(alive) = alive.lock().unwrap().take() {
                    OBSERVER.set(Some(alive));
                    started
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                    return Ok(("出现了！".into(), 0.99));
                }
                if result == "故障" {
                    return Err(OcrError::WorkerStopped);
                }
                Ok((result.into(), 0.99))
            }));
            let mut ctx = h.context(&sleep);
            ctx.frame_hub = &frames;
            ctx.ocr = Some(&engine);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.prepared.first_round.shiny_threshold_sec = Some(threshold);
            run.prepared.ocr_regions.dialog = Some(RectPx {
                x: 0,
                y: 0,
                w: 32,
                h: 16,
            });
            run.prepared.scripts.insert(
                "shiny".into(),
                FrozenScript::compile(&ScriptBundle::standalone("hit.txt", "A 32000\nB 1"))
                    .unwrap(),
            );
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let seed = SeedPair64(1, 2);
            let mut position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let selection = Selection {
                candidate: test_candidate(&round, seed),
                trigger: 0,
            };
            let (landed, observed) = round
                .with_judgment(|this, start, stop| this.hit(&mut position, &selection, start, stop))
                .unwrap();
            assert!(landed);
            assert_eq!(observed.unwrap().ok(), (result == "去吧").then_some(1.0));
            let reports = h.transport.reports();
            let buttons: Vec<_> = reports
                .iter()
                .flat_map(|report| report.buttons.iter().copied())
                .collect();
            assert_eq!(
                buttons,
                if keep_tail {
                    vec![SwitchButton::A, SwitchButton::B]
                } else {
                    vec![SwitchButton::A]
                },
                "{result}, {threshold}"
            );
            assert_eq!(
                reports.last().unwrap(),
                &bdsp_actions::controller_port::SwitchReport::NEUTRAL
            );
            assert_eq!(h.now.now_ms() >= 32_000, keep_tail);
            assert!(!h.controller.output().lease_active);
            ctx.check().unwrap();
        }
    }

    #[test]
    fn spec27_reverse_rechecks_all_three_crops_when_valid_digits_match_nothing() {
        use bdsp_actions::{
            ocr_panels::NotesRegions,
            vision_ops::ocr::{MockOcrEngine, OcrEngine},
        };
        let h = Harness::new();
        let video = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
        let mut source = SyntheticSource::color_bars(
            "reverse-replay",
            video.generation(),
            64,
            40,
            60,
            Fault::None,
        )
        .unwrap();
        let image = source.next_frame(100).unwrap();
        let frames: Arc<dyn FrameHub> = video.clone();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
            let mut frame = (*image).clone();
            frame.captured_at_ms = h.now.now_ms();
            frame.frame_seq = frame.captured_at_ms;
            frame.frame_id = frame.frame_seq;
            video.publish(Arc::new(frame)).unwrap();
        };
        let crop_widths = Arc::new(Mutex::new(Vec::new()));
        let observed = crop_widths.clone();
        let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |image, _| {
            let text = if image.width() == 64 {
                "训练家笔记"
            } else {
                observed.lock().unwrap().push(image.width());
                "999"
            };
            Ok((text.into(), 0.99))
        }));
        let mut ctx = h.context(&sleep);
        ctx.frame_hub = &frames;
        ctx.ocr = Some(&engine);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.config.range = 2000;
        run.prepared.scripts.insert(
            "reverse".into(),
            FrozenScript::compile(&ScriptBundle::standalone("反查.ecs", "WAIT 1")).unwrap(),
        );
        run.prepared.ocr_regions.summary = Some(SummaryRegions {
            notes: NotesRegions::default(),
            stats: [RectPx {
                x: 20,
                y: 20,
                w: 20,
                h: 10,
            }; 6],
            ability: None,
            gender: None,
            shiny_mark: None,
        });
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let (selection, _) = round
            .search(&position, None, SearchSnapshotKind::Initial)
            .unwrap();
        let fence = h.transport.reports().len();
        assert!(
            round
                .reverse(&position, &selection.unwrap())
                .unwrap()
                .0
                .is_none()
        );
        let mut widths = crop_widths.lock().unwrap().clone();
        widths.dedup();
        assert_eq!(widths.len(), 3);
        assert!(widths.windows(2).all(|pair| pair[0] < pair[1]));
        let reports = h.transport.reports();
        assert_eq!(
            reports[fence..]
                .iter()
                .filter(|report| report.hat == bdsp_actions::controller_port::HatDir::Right)
                .count(),
            1
        );
        assert!(provider.samples.lock().unwrap().is_empty());
        assert_eq!(
            h.ledger
                .snapshot()
                .round(&key)
                .unwrap()
                .reverse
                .as_ref()
                .unwrap()
                .match_kind,
            ReverseMatchKind::None
        );
    }

    #[test]
    fn spec12_and_20_preserve_unknown_and_hold_capture_only_for_enabled_shiny() {
        for (species, enabled, measurement, threshold) in [
            (387, false, Some(2.0), 1.0),
            (390, true, Some(2.0), 1.0),
            (393, true, None, 1.0),
            (493, true, None, 1.0),
            (493, true, Some(2.0), 1.0),
            (493, true, Some(5.0), 5.0),
            (387, true, Some(4.71), 4.71),
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.auto_record_on_shiny = enabled;
            run.prepared.first_round.species = species;
            run.prepared.first_round.shiny_threshold_sec = Some(threshold);
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let row = generate_static(
                &round.request(
                    SeedPair64(1, 2),
                    ScanRange {
                        initial_adv: 0,
                        extra_adv: 0,
                        offset: 0,
                    },
                    Lead::None,
                ),
                &[],
                None,
            )
            .unwrap()
            .remove(0);
            let selection = Selection {
                candidate: candidate_row(
                    &row,
                    1,
                    "测试",
                    Lead::None,
                    CandidateSource::Normal,
                    Some(true),
                    true,
                ),
                trigger: 0,
            };
            let fence = h.transport.reports().len();
            // SPEC-12：关闭判闪不会产生测量，低于阈值可继续，达到阈值保留现场。
            assert!(round.judge_shiny(&selection, None).unwrap().is_none());
            if threshold == 5.0 {
                assert!(
                    round
                        .judge_shiny(&selection, Some(Ok(4.71)))
                        .unwrap()
                        .is_none()
                );
            }
            let report = round
                .judge_shiny(
                    &selection,
                    Some(measurement.ok_or_else(|| WorkflowFailure::script("对话等待超时"))),
                )
                .unwrap()
                .unwrap();
            let should_record = enabled && measurement.is_some();
            assert_eq!(
                report.outcome,
                if measurement.is_some() {
                    RoundOutcome::Shiny
                } else {
                    RoundOutcome::Unknown
                }
            );
            assert_eq!(h.now.now_ms(), if should_record { 5000 } else { 0 });
            let reports = h.transport.reports();
            assert_eq!(
                reports[fence..]
                    .iter()
                    .filter(|report| report.buttons == [SwitchButton::Capture])
                    .count(),
                usize::from(should_record)
            );
            assert!(
                reports
                    .last()
                    .is_none_or(|report| report.buttons.is_empty())
            );
            assert_eq!(
                Judgment::for_species(species).keywords(DialogStage::First),
                if species == 493 {
                    &["出现了！"][..]
                } else {
                    &["去吧", "上吧"][..]
                }
            );
        }
    }

    #[test]
    fn next_round_cannot_disable_judgment_required_at_launch() {
        // SPEC-12/19：另一窗口在首轮保存 0，托管和逃跑续搜均不得带着关闭的判闪进入下一轮。
        for species in [387, 390, 393] {
            let recipe = HuntRecipe::Managed(ManagedRecipe::from_species(species).unwrap());
            let mut round = frozen_round(66);
            round.species = species as u16;
            round.target.as_mut().unwrap().species = round.species;
            for seconds in [Some(5.0), Some(0.0), None, Some(0.001)] {
                round.shiny_threshold_sec = seconds;
                assert_eq!(
                    validate_round(&round, round.species, recipe, false).is_ok(),
                    seconds.is_some_and(|s| s > 0.0)
                );
            }
        }
    }

    #[test]
    fn escape_stops_before_restarting_with_zero_threshold() {
        // 首轮的有效阈值已冻结，第二轮 Provider 返回 0。只有普通无逃跑模式可以继续。
        for escape in [true, false] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let provider = Provider::default();
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Infinite,
            );
            run.config.escape_continue = escape;
            run.prepared.first_round.shiny_threshold_sec = Some(5.0);
            let report = HuntRunner::new(run, &provider).run(&ctx).unwrap();
            assert_eq!(
                (report.code, report.key.round),
                if escape {
                    (StopCode::ScriptError, 2)
                } else {
                    (StopCode::CaptureExhausted, 5)
                }
            );
        }
    }

    #[test]
    fn spec02_next_delay_is_checked_before_restarting_with_an_empty_slot() {
        // SPEC-02/05：首轮 1474−1454−10 = 10 恰在预留内，下轮 Delay 降到 1453，需补过 1 帧。
        for reserve in [10, 11] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Count { count: 2 },
            );
            run.config.start = StartPoint::Capture;
            run.config.range = 1474;
            run.config.max_wait = 1474;
            run.config.transition_reserve = reserve;
            run.prepared.transition = Some(run.prepared.seed.clone());
            run.prepared.first_round.delay = 1454;
            for (slot, key) in [("seed", "ZL 1"), ("transition", "B 1")] {
                run.prepared.scripts.insert(
                    slot.into(),
                    FrozenScript::compile(&ScriptBundle::standalone(slot, key)).unwrap(),
                );
            }
            let result = HuntRunner::new(run, &Provider::default())
                .run(&ctx)
                .unwrap();
            assert_eq!(result.key.round, 2);
            assert_eq!(result.code == StopCode::ScriptError, reserve == 10);
            assert_eq!(
                h.transport
                    .reports()
                    .iter()
                    .any(|r| r.buttons == [SwitchButton::Zl]),
                reserve == 11
            );
        }
    }

    #[test]
    fn five_failed_captures_stop_and_each_round_freezes_parameters() {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let provider = Provider::default();
        let run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Infinite,
        );
        let report = HuntRunner::new(run, &provider).run(&ctx).unwrap();
        assert_eq!(
            (report.code, report.key.round),
            (StopCode::CaptureExhausted, 5)
        );
        assert_eq!(*provider.reads.lock().unwrap(), 4);
        let delays = h
            .sink
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                WorkflowEvent::RoundStarted { summary } => {
                    Some((summary.frozen.delay, summary.frozen.script_wait_frames))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            delays,
            (1452..1457).map(|delay| (delay, 10)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn starter_delay_uses_saved_species_policy_or_desktop_default() {
        let mut config = HuntConfig::default();
        assert_eq!(delay_policy(&config, 387, true).base, 66);
        config.delays_by_species.insert(
            387,
            HuntDelay {
                base: 40,
                ..HuntDelay::default()
            },
        );
        assert_eq!(delay_policy(&config, 387, true).base, 40);
        config.starter_delays_by_species.insert(
            387,
            HuntDelay {
                base: 70,
                ..HuntDelay::default()
            },
        );
        assert_eq!(delay_policy(&config, 387, true).base, 70);
        assert_eq!(delay_policy(&config, 387, false).base, 40);
    }

    #[test]
    fn capture_success_clears_failure_streak_and_empty_seed_guard_is_consecutive() {
        let mut guard = HuntGuard::default();
        for _ in 0..4 {
            assert!(!guard.capture_failed());
        }
        guard.captured();
        for _ in 0..4 {
            assert!(!guard.capture_failed());
        }
        assert!(guard.capture_failed());
        let repeated = SeedPair64(1, 2);
        assert!(!guard.searched(repeated, true));
        assert!(!guard.searched(repeated, true));
        assert!(!guard.searched(SeedPair64(2, 1), true));
        assert!(!guard.searched(repeated, true));
        assert!(!guard.searched(repeated, false));
        assert!(!guard.searched(repeated, true));
        assert!(!guard.searched(repeated, true));
        assert!(guard.searched(repeated, true));
    }

    // 相邻两块 2×2 眼睛区域可分别模拟正常与过场模板。
    fn eye_frame(video: &LatestFrameHub, seq: u64, at: u64, left: [u8; 4], right: [u8; 4]) {
        use bdsp_actions::video_hub::{PixelFormat, PlaneLayout, RawFrame};
        video
            .publish(Arc::new(RawFrame {
                source_id: "定点眨眼回放".into(),
                frame_id: seq,
                frame_seq: seq,
                video_generation: video.generation(),
                captured_at_ms: at,
                width: 4,
                height: 2,
                pixel_format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 4,
                }],
                bytes: [
                    left[0], left[1], right[0], right[1], left[2], left[3], right[2], right[3],
                ]
                .into(),
            }))
            .unwrap();
    }

    const OPEN_EYE: [u8; 4] = [0, 0, 255, 255];
    const CLOSED_EYE: [u8; 4] = [0, 127, 127, 255];
    const DOUBLE_EYE: [u8; 4] = [0, 128, 128, 255];
    const REPLAY_SEED: SeedPair64 = SeedPair64(0xDE15C3C06E3C491D, 0x5679AE7823512BA9);

    // 按虚拟时钟回放原始眨眼样本。每次进入采集阶段从头播同一颗 Seed。
    fn with_eye_replay<T>(
        h: &Harness,
        replay_capture: impl Fn(u32) -> bool + Sync,
        exercise: impl FnOnce(&AutomationContext<'_>) -> T,
    ) -> T {
        let corpus: Value =
            serde_json::from_str(include_str!("../../test_corpus/rng/blink_40_seed.json")).unwrap();
        let samples = corpus["frameScores"].as_array().unwrap();
        let video = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
        let frames: Arc<dyn FrameHub> = video.clone();
        let playback = Mutex::new((0, 0, 0, 0));
        let sleep = |duration, _: &arbiter::CancelToken| {
            let mut playback = playback.lock().unwrap();
            let (round, start, next, seq) = &mut *playback;
            let events = h.sink.0.lock().unwrap();
            let capture = events.iter().rev().find_map(|event| match event {
                WorkflowEvent::PhaseChanged { key, phase, .. } => Some((key.round, *phase)),
                _ => None,
            });
            drop(events);
            if let Some((this_round, Phase::Capture)) = capture.filter(|(r, _)| replay_capture(*r))
            {
                if *round != this_round {
                    (*round, *start, *next) = (this_round, h.now.now_ms(), 0);
                }
                h.now.advance_by(duration);
                while let Some(sample) = samples.get(*next) {
                    let at = *start + (sample[0].as_f64().unwrap() * 1000.0).round() as u64;
                    if at > h.now.now_ms() {
                        break;
                    }
                    let pixels = if sample[1].as_f64().unwrap() >= 0.9 {
                        OPEN_EYE
                    } else if *next % 2 == 0 {
                        CLOSED_EYE
                    } else {
                        DOUBLE_EYE
                    };
                    *seq += 1;
                    eye_frame(&video, *seq, at, pixels, OPEN_EYE);
                    *next += 1;
                }
            } else {
                h.now.advance_by(duration);
            }
        };
        let mut ctx = h.context(&sleep);
        ctx.frame_hub = &frames;
        exercise(&ctx)
    }

    #[test]
    fn spec10_transition_failure_restarts_while_normal_failure_recaptures_in_place() {
        // SPEC-10: 模拟首轮测种成功、连续两次校正超时，比较同轮补救与下一轮脚本。
        for (transition, limit, seed_slot) in [
            (true, 2, true),
            (true, 1, true),
            (true, 2, false),
            (false, 2, true),
        ] {
            let h = Harness::new();
            with_eye_replay(
                &h,
                |round| round == 1,
                |ctx| {
                    let mut run = fixture_run(
                        ctx.expected_video_gen,
                        ctx.expected_controller_gen,
                        LoopMode::Count { count: limit },
                    );
                    run.config.start = StartPoint::Capture;
                    run.config.range = 32;
                    run.config.max_wait = 0;
                    run.config.correction.attempts = 2;
                    run.config.correction.reseed_attempts = 1;
                    run.config.correction.on_fail = "reseed".into();
                    run.prepared.first_round.delay = 8;
                    // 撞闪另有 10 帧脚本等待。只保留第 20 帧，让第 2 帧触发必须先过帧或过场。
                    let rows = generate_static(
                        &StaticRequest {
                            seed: REPLAY_SEED,
                            range: ScanRange {
                                initial_adv: 20,
                                extra_adv: 0,
                                offset: 0,
                            },
                            encounter: run.encounter,
                            profile: run.prepared.profile,
                            lead: Lead::None,
                        },
                        &[],
                        None,
                    )
                    .unwrap();
                    let target = &mut run.prepared.first_round.target.as_mut().unwrap().groups[0];
                    target.iv_min = Some(rows[0].ivs);
                    target.iv_max = target.iv_min;
                    run.prepared.seed.capture.timeout_ms = 290_000;
                    // SPEC-05/10：直接构造的普通副本也要能接收目标帧数。只有真正注入余量 2 才按 B，
                    // 保留与过场相同的实发动作，再比较后续两条校正失败路径。
                    let (slot, body) = if transition {
                        ("transition", "B 1")
                    } else {
                        ("advance", "_目标帧数=100\nIF _目标帧数==2\nB 1\nENDIF")
                    };
                    run.prepared.scripts.insert(
                        slot.into(),
                        FrozenScript::compile(&ScriptBundle::standalone("定位.ecs", body)).unwrap(),
                    );
                    if transition {
                        run.config.transition_reserve = 2;
                        let mut template = run.prepared.seed.clone();
                        template.capture.timeout_ms = 20;
                        run.prepared.transition = Some(template);
                    }
                    if seed_slot {
                        run.prepared.scripts.insert(
                            "seed".into(),
                            FrozenScript::compile(&ScriptBundle::standalone("重开.ecs", "ZL 1"))
                                .unwrap(),
                        );
                    } else {
                        run.prepared.scripts.remove("seed");
                    }
                    let report = HuntRunner::new(run, &Provider::default()).run(ctx).unwrap();
                    let events = h.sink.0.lock().unwrap();
                    let phases = events
                        .iter()
                        .filter_map(|event| match event {
                            WorkflowEvent::PhaseChanged { key, phase, .. } => {
                                Some((key.round, *phase))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert!(
                        phases.contains(&(1, Phase::Correction)),
                        "{phases:?} {report:?}"
                    );
                    let summary = h.ledger.snapshot();
                    let first = summary
                        .round(&RoundKey::new(ctx.permit.run_id(), 1))
                        .unwrap();
                    // 普通校正的第三条警告来自补救测种，过场应恰有两次超时。
                    assert_eq!(first.summary.warnings.len(), if transition { 2 } else { 3 });
                    assert_eq!(
                        h.transport
                            .reports()
                            .iter()
                            .filter(|r| r.buttons == [SwitchButton::B])
                            .count(),
                        1
                    );
                    assert_eq!(phases.contains(&(1, Phase::Reseed)), !transition);
                    let restarts = limit > 1 && seed_slot;
                    assert_eq!(report.key.round, if restarts { 2 } else { 1 });
                    assert_eq!(phases.contains(&(2, Phase::SeedScript)), restarts);
                    assert_eq!(
                        h.transport
                            .reports()
                            .iter()
                            .filter(|r| r.buttons == [SwitchButton::Zl])
                            .count(),
                        usize::from(restarts)
                    );
                },
            );
        }
    }

    #[test]
    fn spec07_run_locks_a_live_target_after_scanning_1_500_000_frames() {
        // SPEC-07 / SPEC-21: 从定点入口测种，窗口后半段模拟实机继续走表三帧。
        let h = Harness::new();
        with_eye_replay(
            &h,
            |_| true,
            |ctx| {
                let started_at = Mutex::new(None);
                let generation = || {
                    let events = h.sink.0.lock().unwrap();
                    let search = events.iter().rev().find_map(|event| match event {
                        WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                        _ => None,
                    }) == Some(Phase::Search);
                    drop(events);
                    if search {
                        let mut started_at = started_at.lock().unwrap();
                        let (at, checks) = started_at.get_or_insert((h.now.now_ms(), 0));
                        *checks += 1;
                        if *checks == 50 {
                            assert!(h.now.advance_to(*at + 3_054));
                        }
                    }
                    ctx.expected_video_gen
                };
                let wall_now_ms = || h.now.now_ms();
                let mut replay = h.context(ctx.sleeper.unwrap());
                replay.frame_hub = ctx.frame_hub;
                replay.video_generation = &generation;
                replay.wall_now_ms = &wall_now_ms;
                let mut run = fixture_run(
                    replay.expected_video_gen,
                    replay.expected_controller_gen,
                    LoopMode::Once,
                );
                run.config.start = StartPoint::Capture;
                run.config.range = 1_500_000;
                run.prepared.seed.capture.timeout_ms = 290_000;
                run.prepared.first_round.delay = 0;
                run.wait_frames = 0;
                run.prepared.scripts.insert(
                    "shiny".into(),
                    FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "A 100")).unwrap(),
                );
                HuntRunner::new(run, &Provider::default())
                    .run(&replay)
                    .unwrap();
                let events = h.sink.0.lock().unwrap();
                let snapshots = events
                    .iter()
                    .filter_map(|event| match event {
                        WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let first = snapshots[0];
                let elapsed = first.created_at - started_at.lock().unwrap().unwrap().0;
                let current = elapsed / 1_018;
                let presses = h
                    .transport
                    .reports()
                    .iter()
                    .filter(|r| r.buttons == [SwitchButton::A])
                    .count();
                assert_eq!((first.locked_adv, current), (Some(3), 3));
                assert_eq!(first.raw_count, 1_500_001);
                assert_eq!(first.reachable_count, 1_499_998);
                assert_eq!((snapshots.len(), presses), (1, 1));
            },
        );
    }

    #[test]
    fn spec17_three_same_seed_rounds_stop_when_filtered_rows_are_all_unreachable() {
        // SPEC-17: 即使候选在搜完时才全部错过，也须用最终可达数累计同 Seed 熔断。
        for (range, elapsed) in [(1, 0), (17, 0), (64, 0), (1_600, 1_601)] {
            let h = Harness::new();
            with_eye_replay(
                &h,
                |_| true,
                |ctx| {
                    let search_round = Mutex::new(0);
                    let generation = || {
                        let events = h.sink.0.lock().unwrap();
                        let active = events.iter().rev().find_map(|event| match event {
                            WorkflowEvent::PhaseChanged { key, phase, .. } => {
                                Some((key.round, *phase))
                            }
                            _ => None,
                        });
                        if let Some((round, Phase::Search)) = active {
                            let mut seen = search_round.lock().unwrap();
                            if *seen != round {
                                *seen = round;
                                assert!(h.now.advance_to(h.now.now_ms() + elapsed * 1_018));
                            }
                        }
                        ctx.expected_video_gen
                    };
                    let mut replay = h.context(ctx.sleeper.unwrap());
                    replay.frame_hub = ctx.frame_hub;
                    replay.video_generation = &generation;
                    let mut run = fixture_run(
                        replay.expected_video_gen,
                        replay.expected_controller_gen,
                        LoopMode::Count { count: 4 },
                    );
                    run.config.start = StartPoint::Capture;
                    run.config.range = range;
                    run.prepared.seed.capture.timeout_ms = 290_000;
                    let report = HuntRunner::new(run, &Provider::default())
                        .run(&replay)
                        .unwrap();
                    assert_eq!(
                        (report.code, report.key.round),
                        (StopCode::SameSeedNoCandidate, 3)
                    );
                    let events = h.sink.0.lock().unwrap();
                    let snapshots = events
                        .iter()
                        .filter_map(|event| match event {
                            WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(snapshots.len(), 3);
                    // SPEC-21: 同 Seed 重开只生成一次；每轮搜索视图有独立的快照与定位 ID。
                    assert_eq!(
                        events
                            .iter()
                            .filter(|e| matches!(e, WorkflowEvent::PhaseChanged {
                        phase: Phase::Search, label, ..
                    } if label == "搜索目标候选"))
                            .count(),
                        1
                    );
                    let ledger = h.ledger.snapshot();
                    for snapshot in &snapshots {
                        let key = RoundKey::new(ctx.permit.run_id(), snapshot.round);
                        let table = ledger.round(&key).unwrap().candidates.as_ref().unwrap();
                        let row = table.table().row(0).unwrap();
                        assert_eq!(row.id.as_ref(), format!("{}:0", snapshot.round));
                        assert_eq!(
                            row.snapshot_id.as_deref(),
                            Some(snapshot.snapshot_id.as_str())
                        );
                        assert_eq!(table.find_row(row.snapshot_id.as_deref(), &row.id), Some(0));
                        assert_eq!(table.find_id(&row.id), Some(0));
                    }
                    for (index, snapshot) in snapshots.iter().enumerate() {
                        assert_eq!(snapshot.round, index as u32 + 1);
                        assert!(snapshot.raw_count > 0);
                        assert_eq!(snapshot.reachable_count, 0);
                        assert_eq!(
                            (&snapshot.seed0, &snapshot.seed1),
                            (&snapshots[0].seed0, &snapshots[0].seed1)
                        );
                    }
                    assert_eq!(
                        events
                            .iter()
                            .filter(|e| matches!(
                                e,
                                WorkflowEvent::PhaseChanged {
                                    phase: Phase::SeedScript,
                                    ..
                                }
                            ))
                            .count(),
                        2
                    );
                },
            );
        }
    }

    #[test]
    fn spec04_escape_restores_tracking_and_normal_template_before_second_transition() {
        use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
        use bdsp_rng::Xorshift128;
        use std::sync::atomic::AtomicUsize;

        // SPEC-04: 过场和逃跑落点分别使用不同区域；逃跑后只给正常模板合法的 7 眨。
        // 属性：结果与线程调度无关。每组种子在撞闪阶段给运行线程注入不同的真实停顿。
        for (jitter_seed, normal_npc) in [1, 7, 20_261_215]
            .into_iter()
            .flat_map(|seed| [(seed, 1), (seed, 2)])
        {
            let observations = |first, npc, count| {
                let step = u64::from(npc) + 1;
                let mut rng = Xorshift128::new(REPLAY_SEED).advanced(first);
                let mut samples = vec![(0, OPEN_EYE)];
                for (tick, kind) in (0u64..)
                    .filter_map(|tick| {
                        let kind = rng.next_u32() & 15;
                        rng.advance(step - 1);
                        (kind <= 1).then_some((tick, kind))
                    })
                    .take(count)
                {
                    let at = 1_100 + tick * 1_017;
                    samples.push((at, CLOSED_EYE));
                    if kind == 1 {
                        samples.push((at + 380, DOUBLE_EYE));
                    }
                    samples.push((at + 750, OPEN_EYE));
                }
                samples
            };
            let batches = [
                observations(80, 0u8, 20),
                observations(1_500, normal_npc, 7),
            ];
            let h = Harness::new();
            let video = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let frames: Arc<dyn FrameHub> = video.clone();
            let playback = Mutex::new((0, 0, 0, 0));
            let sleep = |duration, _: &arbiter::CancelToken| {
                if h.judge_waits_for_runner() {
                    return;
                }
                let events = h.sink.0.lock().unwrap();
                let corrections = events
                    .iter()
                    .filter(|event| {
                        matches!(
                            event,
                            WorkflowEvent::PhaseChanged {
                                phase: Phase::Correction,
                                ..
                            }
                        )
                    })
                    .count();
                let phase = events.iter().rev().find_map(|event| match event {
                    WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                    _ => None,
                });
                let correction = phase == Some(Phase::Correction);
                drop(events);
                let mut playback = playback.lock().unwrap();
                let (stage, start, next, seq) = &mut *playback;
                if *stage != corrections {
                    (*stage, *start, *next) = (corrections, h.now.now_ms(), 0);
                }
                h.now.advance_by(duration);
                if correction
                    && let Some(samples) = corrections
                        .checked_sub(1)
                        .and_then(|index| batches.get(index))
                {
                    while let Some(&(offset, pixels)) = samples.get(*next) {
                        if *start + offset > h.now.now_ms() {
                            break;
                        }
                        let (left, right) = if corrections == 1 {
                            (OPEN_EYE, pixels)
                        } else {
                            (pixels, OPEN_EYE)
                        };
                        *seq += 1;
                        eye_frame(&video, *seq, *start + offset, left, right);
                        *next += 1;
                    }
                } else if phase == Some(Phase::Ocr) {
                    *seq += 1;
                    eye_frame(&video, *seq, h.now.now_ms(), OPEN_EYE, OPEN_EYE);
                }
            };
            // SPEC-19: 逃跑续搜必须在确认本场未闪后才执行，提供明确未闪对话供判闪线程读取。
            let dialogs = Arc::new(AtomicUsize::new(0));
            let ocr_calls = dialogs.clone();
            let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |_, _| {
                let text = if ocr_calls.fetch_add(1, Ordering::Relaxed).is_multiple_of(2) {
                    "出现了！"
                } else {
                    "去吧"
                };
                Ok((text.into(), 0.99))
            }));
            let jitter = h.runner_jitter(jitter_seed, (h.context(&sleep).video_generation)());
            let mut ctx = h.context(&sleep);
            ctx.video_generation = &jitter;
            ctx.frame_hub = &frames;
            ctx.ocr = Some(&engine);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = 3_000;
            run.config.transition_reserve = 8;
            run.config.max_wait = 8;
            run.config.escape_continue = true;
            run.config.correction.attempts = 1;
            run.prepared.first_round.delay = 0;
            // 本用例的撞闪脚本没有 `_闪帧`，同步清空启动时冻结的默认等待。
            run.prepared.first_round.script_wait_frames = 0;
            run.prepared.first_round.shiny_threshold_sec = Some(1.0);
            run.prepared.ocr_regions.dialog = Some(RectPx {
                x: 0,
                y: 0,
                w: 4,
                h: 2,
            });
            run.prepared.seed.npc = normal_npc;
            run.prepared.seed.capture.timeout_ms = 300_000;
            let mut transition = run.prepared.seed.clone();
            transition.npc = 0;
            transition.capture.region.x = 2;
            // SPEC-03 / SPEC-04: 显式勾选过场 20 眨，才能验证逃跑后恢复成起点的 7 眨和线性时钟。
            transition.one_pk_npc = true;
            transition.timeline = TimelineConfig {
                npc: 0,
                pokemon_npc: 0,
                ..TimelineConfig::default()
            };
            run.prepared.transition = Some(transition);
            for (slot, script) in [("shiny", "A 1"), ("transition", "B 1"), ("escape", "Y 1")] {
                run.prepared.scripts.insert(
                    slot.into(),
                    FrozenScript::compile(&ScriptBundle::standalone(slot, script)).unwrap(),
                );
            }
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let flow = round
                .hunt(
                    Position {
                        seed: REPLAY_SEED,
                        anchor: AdvAnchor {
                            state: REPLAY_SEED.into(),
                            advances: 0,
                            measured_at_sec: 0.0,
                            mode: AdvanceMode::Tracking { npc: normal_npc },
                        },
                    },
                    &mut HuntGuard::default(),
                )
                .unwrap();
            let events = h.sink.0.lock().unwrap();
            assert!(
                matches!(flow, RoundFlow::Next(result) if result.detail == "过场校正连续两次失败，结束本轮")
            );
            let resets = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::PhaseChanged { phase, .. }
                        if matches!(phase, Phase::Transition | Phase::Escape) =>
                    {
                        Some(*phase)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                resets,
                [Phase::Transition, Phase::Escape, Phase::Transition]
            );
            let completed = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::CaptureProgress { done, total, .. } if done == total => {
                        Some(*total)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(completed, [20, 7]);
            let searches = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::SearchSnapshotPublished { snapshot } => Some(snapshot),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(searches.len(), 3);
            assert!(searches.windows(2).all(|pair| {
                pair[0].snapshot_id == pair[1].snapshot_id && pair[0].raw_count == pair[1].raw_count
            }));
            assert_eq!(searches[0].raw_count, 3_001);
        }
    }

    #[test]
    fn spec19_and_21_replay_escape_then_relock_or_reverse_in_the_last_battle() {
        use bdsp_actions::{
            ocr_panels::NotesRegions,
            vision_ops::ocr::{MockOcrEngine, OcrEngine},
        };
        use bdsp_rng::Xorshift128;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let corrected = 110_000;
        let seed = (0..100)
            .map(|i| SeedPair64(REPLAY_SEED.0 + i, REPLAY_SEED.1))
            .find(|&seed| Xorshift128::new(seed).advanced(corrected).next_u32() & 15 <= 1)
            .expect("夹具的末眨必须恰好位于校正帧");
        let mut rng = Xorshift128::new(seed).advanced(corrected - 400);
        let blinks = (corrected - 400..=corrected)
            .filter_map(|adv| {
                let kind = rng.next_u32() & 15;
                (kind <= 1).then_some((adv, kind))
            })
            .collect::<Vec<_>>();
        let blinks = &blinks[blinks.len() - 7..];
        let mut samples = vec![(0, OPEN_EYE)];
        for &(adv, kind) in blinks {
            let at = 1_100 + (adv - blinks[0].0) * 1_017;
            samples.push((at, CLOSED_EYE));
            if kind == 1 {
                samples.push((at + 380, DOUBLE_EYE));
            }
            samples.push((at + 750, OPEN_EYE));
        }

        // SPEC-19 / SPEC-21: 固定范围、越过触发帧、恰好触发帧及旧战斗时钟均通过真实回放验证。
        // SPEC-11/19：29 秒已跨过相隔 20 帧的旧目标，仍在第二段期限内。
        // 原夹具的 30 秒正好触发超时，保留它单独检查现场保护与零逃跑输入。
        // 属性：结果与线程调度无关。每组种子在撞闪阶段给运行线程注入不同的真实停顿。
        for (jitter_seed, (limit, first, second, outside, inference_sec)) in [
            (1_000_000, 100_000, 900_000, Some(1_050_000), 0),
            (110_000, 109_979, 109_999, None, 0),
            (110_000, 109_979, 109_999, None, 29),
            (110_000, 109_980, 110_000, None, 29),
            (110_000, 109_979, 109_999, None, 30),
            (110_000, 109_980, 110_000, None, 30),
        ]
        .into_iter()
        .flat_map(|case| [1, 7, 20_261_215].map(|seed| (seed, case)))
        {
            let h = Harness::new();
            let video = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let frames: Arc<dyn FrameHub> = video.clone();
            let image = h.hub.latest(1).unwrap();
            let playback = Mutex::new((0, 0, None));
            let sleep = |duration, _: &arbiter::CancelToken| {
                if h.judge_waits_for_runner() {
                    return;
                }
                let mut playback = playback.lock().unwrap();
                let (seq, next_eye, correction_start) = &mut *playback;
                let events = h.sink.0.lock().unwrap();
                let phase = events.iter().rev().find_map(|event| match event {
                    WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                    _ => None,
                });
                let waiting = if phase == Some(Phase::WaitTrigger) {
                    events.iter().rev().find_map(|event| match event {
                        WorkflowEvent::ProgressUpdated { progress } => Some(progress.eta_ms),
                        _ => None,
                    })
                } else {
                    None
                };
                drop(events);
                if phase == Some(Phase::Correction) {
                    let start = *correction_start.get_or_insert_with(|| h.now.now_ms());
                    h.now.advance_by(duration);
                    while let Some(&(offset, pixels)) = samples.get(*next_eye) {
                        if start + offset > h.now.now_ms() {
                            break;
                        }
                        *seq += 1;
                        eye_frame(&video, *seq, start + offset, pixels, OPEN_EYE);
                        *next_eye += 1;
                    }
                } else {
                    h.now.advance_by(waiting.map_or(duration, |eta| {
                        Duration::from_millis(eta.ceil().max(1.0) as u64)
                    }));
                    *seq += 1;
                    let mut frame = (*image).clone();
                    frame.captured_at_ms = h.now.now_ms();
                    frame.frame_id = *seq;
                    frame.frame_seq = *seq;
                    video.publish(Arc::new(frame)).unwrap();
                }
            };
            let clock = h.now.clone();
            let dialog = Arc::new(AtomicUsize::new(0));
            let dialogs = dialog.clone();
            let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |image, _| {
                let text = match image.width() {
                    12 => match dialogs.fetch_add(1, Ordering::Relaxed) {
                        0 | 2 => "出现了！",
                        index => {
                            if index == 1 {
                                clock.advance_by(Duration::from_secs(inference_sec));
                            }
                            "去吧"
                        }
                    },
                    64 => "训练家笔记",
                    _ => "999",
                };
                Ok((text.into(), 0.99))
            }));
            let jitter = h.runner_jitter(jitter_seed, (h.context(&sleep).video_generation)());
            let mut ctx = h.context(&sleep);
            ctx.video_generation = &jitter;
            ctx.frame_hub = &frames;
            ctx.ocr = Some(&engine);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = limit;
            run.config.max_wait = 900_000;
            run.config.escape_continue = true;
            run.config.correction.attempts = 1;
            run.prepared.seed.capture.timeout_ms = 300_000;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = 0;
            run.prepared.first_round.shiny_threshold_sec = Some(1.0);
            run.prepared.ocr_regions.dialog = Some(RectPx {
                x: 0,
                y: 0,
                w: 12,
                h: 8,
            });
            run.prepared.ocr_regions.summary = Some(SummaryRegions {
                notes: NotesRegions::default(),
                stats: [RectPx {
                    x: 20,
                    y: 20,
                    w: 20,
                    h: 8,
                }; 6],
                ability: None,
                gender: None,
                shiny_mark: None,
            });
            for (slot, script) in [("shiny", "A 1"), ("escape", "B 1"), ("reverse", "X 1")] {
                run.prepared.scripts.insert(
                    slot.into(),
                    FrozenScript::compile(&ScriptBundle::standalone(slot, script)).unwrap(),
                );
            }
            let groups = [first, second]
                .into_iter()
                .chain(outside)
                .map(|adv| {
                    let row = generate_static(
                        &StaticRequest {
                            seed,
                            range: ScanRange {
                                initial_adv: adv,
                                extra_adv: 0,
                                offset: 0,
                            },
                            encounter: run.encounter,
                            profile: run.prepared.profile,
                            lead: Lead::None,
                        },
                        &[],
                        None,
                    )
                    .unwrap()
                    .remove(0);
                    TargetFilter {
                        iv_min: Some(row.ivs),
                        iv_max: Some(row.ivs),
                        natures: vec![NATURES[usize::from(row.nature)].into()],
                        characteristic_ids: vec![u16::from(row.characteristic)],
                        ability: Some(AbilityFilter::Index(row.ability)),
                        shiny: Some(match row.shiny {
                            1 => ShinyFilter::Star,
                            2 => ShinyFilter::Square,
                            _ => ShinyFilter::None,
                        }),
                        height: Some([row.height; 2]),
                        weight: Some([row.weight; 2]),
                        ..TargetFilter::default()
                    }
                })
                .collect();
            run.prepared.first_round.target.as_mut().unwrap().groups = groups;
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let mut guard = HuntGuard::default();
            let flow = round
                .hunt(
                    Position {
                        seed,
                        anchor: AdvAnchor {
                            state: Xorshift128::new(seed).advanced(first).state(),
                            advances: first,
                            measured_at_sec: 0.0,
                            mode: AdvanceMode::Tracking { npc: 0 },
                        },
                    },
                    &mut guard,
                )
                .unwrap();
            let batch = guard.batch.as_ref().unwrap();
            assert_eq!(
                batch
                    .keys
                    .iter()
                    .map(|key| u64::from(key.0))
                    .collect::<Vec<_>>(),
                [first, second]
            );
            let timeout = inference_sec == 30;
            assert!(
                match &flow {
                    RoundFlow::Stop(result) => timeout && result.outcome == RoundOutcome::Unknown,
                    RoundFlow::Next(result) => !timeout && result.outcome == RoundOutcome::NotShiny,
                },
                "limit={limit} first={first} second={second} inference={inference_sec}: {:?}",
                h.sink
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|e| match e {
                        WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            );
            let events = h.sink.0.lock().unwrap();
            let steps = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::PhaseChanged { phase, .. }
                        if matches!(
                            phase,
                            Phase::Search
                                | Phase::Shiny
                                | Phase::Ocr
                                | Phase::Escape
                                | Phase::Correction
                                | Phase::Reverse
                        ) =>
                    {
                        Some(*phase)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let mut expected = vec![Phase::Search, Phase::Shiny, Phase::Ocr];
            if !timeout {
                expected.extend([Phase::Escape, Phase::Correction]);
            }
            let second_hit = !timeout && second >= corrected;
            if second_hit {
                expected.extend([Phase::Shiny, Phase::Ocr, Phase::Reverse]);
                assert!(events.iter().any(|event| matches!(event,
                    WorkflowEvent::ProgressUpdated { progress } if progress.target_adv == second && progress.base_adv == corrected)));
            }
            assert_eq!(steps, expected);
            let fired = h
                .transport
                .reports()
                .into_iter()
                .filter_map(|r| match r.buttons.as_slice() {
                    [b @ (SwitchButton::A | SwitchButton::B | SwitchButton::X)] => Some(*b),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                fired,
                if timeout {
                    vec![SwitchButton::A]
                } else if second_hit {
                    vec![
                        SwitchButton::A,
                        SwitchButton::B,
                        SwitchButton::A,
                        SwitchButton::X,
                    ]
                } else {
                    vec![SwitchButton::A, SwitchButton::B]
                }
            );
            assert_eq!(
                dialog.load(Ordering::Relaxed),
                if second_hit { 4 } else { 2 }
            );
            assert_eq!(batch.last_adv, Some(second));
            println!(
                "上限 {limit}，首帧 {first}，校正 {corrected}，第二候选 {second}，推理 {inference_sec}s {steps:?} {fired:?}"
            );
        }
    }

    #[test]
    fn spec19_only_runs_reverse_ocr_when_escape_is_unavailable_and_slot_exists() {
        use bdsp_actions::{
            ocr_panels::NotesRegions,
            vision_ops::ocr::{MockOcrEngine, OcrEngine},
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        // SPEC-19: 原表有晚候选时先保留战斗现场供逃跑，旧时钟迟到也一样。
        for (enabled, escape_slot, later, reverse_slot, battle_late) in [
            (true, true, true, true, false),
            (true, true, true, true, true),
            (true, true, true, false, false),
            (true, true, false, true, false),
            (false, true, true, true, false),
            (true, false, true, true, false),
            (true, true, false, false, false),
        ] {
            let h = Harness::new();
            let video = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
            let frames: Arc<dyn FrameHub> = video.clone();
            let image = h.hub.latest(1).unwrap();
            let playback = Mutex::new(0);
            let sleep = |duration, _: &arbiter::CancelToken| {
                let mut seq = playback.lock().unwrap();
                h.now.advance_by(duration);
                *seq += 1;
                let mut frame = (*image).clone();
                frame.captured_at_ms = h.now.now_ms();
                frame.frame_id = *seq;
                frame.frame_seq = *seq;
                video.publish(Arc::new(frame)).unwrap();
            };
            let dialog = Arc::new(AtomicUsize::new(0));
            let reverse = Arc::new(AtomicUsize::new(0));
            let dialog_reads = dialog.clone();
            let reverse_reads = reverse.clone();
            let clock = h.now.clone();
            let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(move |image, _| {
                let text = match image.width() {
                    12 => {
                        if dialog_reads.fetch_add(1, Ordering::Relaxed) == 0 {
                            "出现了！"
                        } else {
                            if battle_late {
                                // OCR 返回前走过全部晚候选；两条对话的采集时间保持原间隔。
                                clock.advance_by(std::time::Duration::from_secs(6));
                            }
                            "去吧"
                        }
                    }
                    64 => {
                        reverse_reads.fetch_add(1, Ordering::Relaxed);
                        "训练家笔记"
                    }
                    _ => {
                        reverse_reads.fetch_add(1, Ordering::Relaxed);
                        "999"
                    }
                };
                Ok((text.into(), 0.99))
            }));
            let mut ctx = h.context(&sleep);
            ctx.frame_hub = &frames;
            ctx.ocr = Some(&engine);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.config.range = if later { 4 } else { 0 };
            run.config.escape_continue = enabled;
            run.config.correction.attempts = 1;
            run.config.correction.on_fail = "restart".into();
            run.prepared.first_round.delay = 0;
            // 本用例的撞闪脚本从触发帧直接执行，冻结的等待也必须为零。
            run.prepared.first_round.script_wait_frames = 0;
            run.prepared.first_round.shiny_threshold_sec = Some(1.0);
            run.prepared.ocr_regions.dialog = Some(RectPx {
                x: 0,
                y: 0,
                w: 12,
                h: 8,
            });
            run.prepared.ocr_regions.summary = Some(SummaryRegions {
                notes: NotesRegions::default(),
                stats: [RectPx {
                    x: 20,
                    y: 20,
                    w: 20,
                    h: 8,
                }; 6],
                ability: None,
                gender: None,
                shiny_mark: None,
            });
            for (slot, script) in [("shiny", "A 1"), ("escape", "B 1"), ("reverse", "X 1")] {
                if slot == "shiny"
                    || (slot == "escape" && escape_slot)
                    || (slot == "reverse" && reverse_slot)
                {
                    run.prepared.scripts.insert(
                        slot.into(),
                        FrozenScript::compile(&ScriptBundle::standalone(slot, script)).unwrap(),
                    );
                }
            }
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let seed = SeedPair64(1, 2);
            let flow = round
                .hunt(
                    Position {
                        seed,
                        anchor: AdvAnchor {
                            state: seed.into(),
                            advances: 0,
                            measured_at_sec: 0.0,
                            mode: AdvanceMode::Tracking { npc: 0 },
                        },
                    },
                    &mut HuntGuard::default(),
                )
                .unwrap();
            let should_escape = enabled && escape_slot && later;
            let should_reverse = !should_escape && reverse_slot;
            let result = match &flow {
                RoundFlow::Next(result) | RoundFlow::Stop(result) => result,
            };
            assert!(
                matches!(&flow, RoundFlow::Next(_))
                    && result.outcome
                        == if should_escape {
                            RoundOutcome::Missed
                        } else {
                            RoundOutcome::NotShiny
                        },
                "{enabled}/{escape_slot}/{later}/{reverse_slot}/{battle_late}：{:?} {}，判闪 OCR {} 次，反查 OCR {} 次",
                result.outcome,
                result.detail,
                dialog.load(Ordering::Relaxed),
                reverse.load(Ordering::Relaxed)
            );
            assert_eq!(dialog.load(Ordering::Relaxed), 2);
            assert_eq!(reverse.load(Ordering::Relaxed) > 0, should_reverse);
            let reports = h.transport.reports();
            assert_eq!(
                reports
                    .iter()
                    .filter(|r| r.buttons == [SwitchButton::B])
                    .count(),
                usize::from(should_escape)
            );
            assert_eq!(
                reports
                    .iter()
                    .filter(|r| r.buttons == [SwitchButton::X])
                    .count(),
                usize::from(should_reverse)
            );
        }
    }

    #[test]
    fn golden_reverse_guard_records_delay_and_retains_frame_without_input() {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../test_corpus/scenarios/tid_and_hunt_golden.json"
        ))
        .unwrap();
        for case in corpus["hunt"]["reverse"].as_array().unwrap() {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let provider = Provider::default();
            let runner = HuntRunner::new(
                fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Infinite,
                ),
                &provider,
            );
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let frozen = runner.frozen.prepared.first_round.clone();
            ctx.start_run(RunInfo {
                kind: TaskKind::Hunt,
                start_point: StartPoint::Capture,
                loop_mode: LoopMode::Infinite,
                started_at: 0,
            })
            .unwrap();
            ctx.start_round(&key, TaskKind::Hunt, Phase::Reverse, frozen.clone())
                .unwrap();
            let execution = HuntRound {
                runner: &runner,
                ctx: &ctx,
                key: &key,
                frozen: &frozen,
                phase: Phase::Reverse,
                search_count: 1,
                snapshot_id: Some("golden".into()),
                parent_snapshot_id: None,
                sync_active: false,
                locked_target: None,
            };
            let hit_adv = case["hitAdv"].as_u64().unwrap();
            let shiny = case["shiny"].as_u64().unwrap() as u8;
            let mut hit = generate_static(
                &execution.request(
                    SeedPair64(1, 2),
                    ScanRange {
                        initial_adv: hit_adv,
                        extra_adv: 0,
                        offset: 0,
                    },
                    Lead::None,
                ),
                &[],
                None,
            )
            .unwrap()
            .remove(0);
            hit.shiny = shiny;
            let trigger = trigger_for(hit_adv, &frozen).unwrap();
            let selection = Selection {
                candidate: candidate_row(
                    &hit,
                    1,
                    "golden",
                    Lead::None,
                    CandidateSource::Normal,
                    Some(true),
                    true,
                ),
                trigger,
            };
            let fence = h.transport.reports().len();
            let report = execution.apply_reverse(&selection, &[hit]).unwrap();
            let expected = serde_json::from_value::<Vec<Vec<u32>>>(
                case["output"]["writtenDelayRounds"].clone(),
            )
            .unwrap();
            assert_eq!(*provider.samples.lock().unwrap(), expected);
            assert_eq!(report.is_some(), shiny != 0);
            let view = h.ledger.snapshot();
            let round = view.round(&key).unwrap();
            assert_eq!(round.summary.actual_delay, Some(1452));
            assert_eq!(
                round.reverse.as_ref().unwrap().match_kind,
                ReverseMatchKind::Unique
            );
            if let Some(report) = report {
                let outcome = report.outcome;
                let terminal = ctx
                    .finish_run(&key, outcome, report.report(key.clone(), Phase::Reverse))
                    .unwrap();
                assert_eq!(terminal.code, StopCode::ReverseGuard);
                assert_eq!(terminal.frame_preserved, Some(true));
                assert!(
                    round
                        .frame
                        .as_ref()
                        .unwrap()
                        .png()
                        .starts_with(b"\x89PNG\r\n\x1a\n")
                );
            }
            assert_eq!(h.transport.reports().len(), fence);
        }
    }

    #[test]
    fn capture_and_correction_attempts_emit_zero_progress_before_first_blink() {
        // 属性：自动定点的每次测种、补救重测与校正尝试（含普通 7 眨、1 PK NPC 20 眨及多次重试）
        // 在首眨到达前都必须先发出 done=0 的进度事件，避免界面空白或重试沿用上一轮眨次。
        for (one_pk_npc, kind, attempts, expected_total) in [
            (false, CorrectionKind::Normal, 1, 7),
            (false, CorrectionKind::Normal, 2, 7),
            (true, CorrectionKind::Normal, 1, 20),
            (true, CorrectionKind::Normal, 3, 20),
            (false, CorrectionKind::FirstTransition, 2, 7),
            (true, CorrectionKind::FirstTransition, 2, 20),
            (false, CorrectionKind::AfterTransition, 2, 7),
            (true, CorrectionKind::AfterTransition, 2, 20),
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let provider = Provider::default();
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.prepared.seed.capture.timeout_ms = 20;
            run.prepared.seed.one_pk_npc = one_pk_npc;
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let frozen = runner.frozen.prepared.first_round.clone();
            ctx.start_run(RunInfo {
                kind: TaskKind::Hunt,
                start_point: StartPoint::Correction,
                loop_mode: LoopMode::Once,
                started_at: 0,
            })
            .unwrap();
            ctx.start_round(&key, TaskKind::Hunt, Phase::Correction, frozen.clone())
                .unwrap();
            let mut execution = HuntRound {
                runner: &runner,
                ctx: &ctx,
                key: &key,
                frozen: &frozen,
                phase: Phase::Correction,
                search_count: 0,
                snapshot_id: None,
                parent_snapshot_id: None,
                sync_active: false,
                locked_target: None,
            };
            let template = runner.frozen.prepared.seed.clone();
            let result = execution
                .relocate(REPLAY_SEED, 1_000, &template, kind, attempts)
                .unwrap();
            assert!(result.is_none());
            let emitted: Vec<_> = h
                .sink
                .0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::CaptureProgress {
                        done, total, mode, ..
                    } => Some((*done, *total, *mode)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                emitted,
                vec![(0, expected_total, CaptureWireMode::Correction); attempts as usize],
                "one_pk_npc={one_pk_npc} attempts={attempts}"
            );
        }

        // 测种（Capture）与补救重测（Reseed）同样应在首眨前发出 0/40。
        for reseed in [false, true] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let provider = Provider::default();
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.prepared.seed.capture.timeout_ms = 20;
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let frozen = runner.frozen.prepared.first_round.clone();
            ctx.start_run(RunInfo {
                kind: TaskKind::Hunt,
                start_point: StartPoint::Capture,
                loop_mode: LoopMode::Once,
                started_at: 0,
            })
            .unwrap();
            ctx.start_round(&key, TaskKind::Hunt, Phase::Capture, frozen.clone())
                .unwrap();
            let mut execution = HuntRound {
                runner: &runner,
                ctx: &ctx,
                key: &key,
                frozen: &frozen,
                phase: Phase::Capture,
                search_count: 0,
                snapshot_id: None,
                parent_snapshot_id: None,
                sync_active: false,
                locked_target: None,
            };
            let mut guard = HuntGuard::default();
            let result = execution.capture_with_guard(&mut guard, reseed).unwrap();
            assert!(result.is_none());
            let emitted: Vec<_> = h
                .sink
                .0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::CaptureProgress {
                        done, total, mode, ..
                    } => Some((*done, *total, *mode)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                emitted,
                vec![(0, 40, CaptureWireMode::Seed)],
                "reseed={reseed}"
            );
        }
    }

    #[test]
    fn spec09_called_guard_cannot_commit_a_skipped_lead_switch() {
        // SPEC-05/09：原反例注入 37 时只按 B，注入 100 时才按 A、B。预检时还不知道目标，
        // 必须阻止这种副本用于换队首。无论旧队首是哪一方，拒绝后保持原状且串口零输入。
        for active in [false, true] {
            for frames in [37, 100] {
                let h = Harness::new();
                let sleep = |duration, _: &arbiter::CancelToken| {
                    h.now.advance_by(duration);
                };
                let ctx = h.context(&sleep);
                let mut run = fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Once,
                );
                let body = "_目标帧数=100\n$$允许=1\nFUNC 准备\nIF _目标帧数 < 50\n$$允许=0\nENDIF\nENDFUNC\nCALL 准备\nIF $$允许\n$精灵切换开关=0\nENDIF\nIF $精灵切换开关\nA _目标帧数\nENDIF\nB 1";
                let script = FrozenScript::compile_for_slot(
                    &ScriptBundle::standalone("切换.ecs", body),
                    "advance",
                )
                .unwrap();
                assert_eq!(script.missing_advance_input(false, false), None);
                run.prepared
                    .scripts
                    .insert("advance".into(), script.clone());
                let provider = Provider::default();
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new(ctx.permit.run_id(), 1);
                let mut round = start_search(&runner, &ctx, &key);
                round.sync_active = active;
                let result = round.advance(0, frames, 100, false, true);
                assert_eq!(
                    round.sync_active,
                    active,
                    "{frames}: {result:?}, {:?}",
                    h.transport.reports()
                );
                assert!(result.unwrap_err().message.contains("$精灵切换开关"));
                assert!(h.transport.reports().is_empty());
                // SPEC-09：直接驱动实际副本，绕开预检模拟漏判。解释器正常结束时仍须核实切换声明。
                let result = script.run_hunt_advance(&ctx, frames as i32, false, true);
                let keys: Vec<_> = h
                    .transport
                    .reports()
                    .into_iter()
                    .flat_map(|r| r.buttons)
                    .collect();
                if frames == 37 {
                    assert!(result.unwrap_err().message.contains("$精灵切换开关"));
                    assert_eq!(keys, [SwitchButton::B]);
                } else {
                    result.unwrap();
                    assert_eq!(keys, [SwitchButton::A, SwitchButton::B]);
                }
            }
        }
    }

    #[test]
    fn spec05_and_09_skipped_task_inputs_cannot_finish_as_success() {
        // SPEC-05/09：直接用冻结副本检验运行时保护，避免预检本身把测试短路。
        // 未命中推进量、队首或游走槽位声明时，解释器正常退出也不能算自动任务成功。
        for (text, name) in [
            ("IF 0\n_目标帧数=1\nENDIF", "_目标帧数"),
            ("_目标帧数=1\nIF 0\n$精灵切换开关=0\nENDIF", "$精灵切换开关"),
            ("IF 0\n_瞬移精灵槽位=1\nENDIF", "_瞬移精灵槽位"),
        ] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let script =
                FrozenScript::compile(&ScriptBundle::standalone("遗漏.ecs", text)).unwrap();
            let result = if name == "_瞬移精灵槽位" {
                script.run_hunt_hit(
                    &ctx,
                    None,
                    None,
                    None,
                    (Some(2), None),
                    &ctx.permit.cancel_token(),
                )
            } else {
                script.run_hunt_advance(&ctx, 37, false, name == "$精灵切换开关")
            };
            let err = result.unwrap_err();
            assert_eq!(err.code, StopCode::ScriptError);
            assert!(err.message.contains(name), "{err:?}");
            // 直接调用已绕过启动预检，普通接管的唯一报文必须是归中，不能再发按键或二次归中。
            assert_eq!(
                h.transport.reports(),
                [bdsp_actions::controller_port::SwitchReport::NEUTRAL]
            );
        }
    }

    #[test]
    fn spec21_characteristic_ids_take_priority_over_legacy_labels() {
        // SPEC-21/32：编号为 PokeFinder 顺序，不能用页面表格的速度、特攻、特防顺序重排。
        for id in 0..30_u16 {
            for name in CHARACTERISTICS {
                let filter = TargetFilter {
                    characteristic_ids: vec![id],
                    characteristics: vec![name.into()],
                    ..Default::default()
                };
                assert_eq!(
                    rng_filter(&filter).unwrap().characteristics,
                    [id as u8],
                    "{name}"
                );
            }
        }
        for (label, id) in [
            ("喜欢跑步", 15),
            ("冒失", 17),
            ("有点轻浮", 18),
            ("非常讲究", 24),
            ("意志坚强", 25),
            ("讨厌输", 27),
            ("有一点点爱逞强", 28),
            ("很爱面子", 29),
        ] {
            let filter = TargetFilter {
                characteristics: vec![label.into()],
                ..Default::default()
            };
            assert_eq!(rng_filter(&filter).unwrap().characteristics, [id]);
        }
        for (ids, label) in [
            (vec![30], "喜欢跑步"),
            (vec![65535], "常常打瞌睡"),
            (vec![], "未知个性"),
        ] {
            let filter = TargetFilter {
                characteristic_ids: ids,
                characteristics: vec![label.into()],
                ..Default::default()
            };
            assert!(rng_filter(&filter).is_err());
        }
    }

    #[test]
    fn spec_lock_starter_observer_failure_returns_the_neutral_lease_before_stop() {
        use crate::starter::{FAIL_DIALOG_SPAWN, StarterRecipe, StarterSeed};
        use bdsp_actions::{
            controller_port::SwitchReport,
            vision_ops::ocr::{MockOcrEngine, OcrEngine},
        };

        // SPEC-06/LOCK：观察线程建不起来也要允许同一任务立即接管停机保护，不能多发异步归中或选球键。
        let mut h = Harness::new();
        h.controller = h
            .controller
            .reserve_for_automation(h.controller.output().connection_generation)
            .unwrap();
        let engine: Arc<dyn OcrEngine> =
            Arc::new(MockOcrEngine::new(|_, _| Ok((String::new(), 0.99))));
        let wait = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let mut ctx = h.context(&wait);
        ctx.ocr = Some(&engine);
        let seed = StarterSeed {
            seed: SeedPair64(1, 2),
            base_adv: 1,
            measured_at_sec: 0.0,
            menu_close: false,
        };
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let before = h.transport.reports().len();
        let writes = std::sync::atomic::AtomicUsize::new(0);
        h.transport.observe_reports(move |_| {
            if writes.fetch_add(1, Ordering::Relaxed) == 2 {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        });
        FAIL_DIALOG_SPAWN.set(true);
        let error = StarterRecipe::new(390, 40)
            .unwrap()
            .run(&ctx, &key, seed, 401)
            .unwrap_err();
        assert_eq!(error.code, StopCode::StarterUnknown);
        assert!(error.message.contains("模拟线程创建失败"));
        let status = h.controller.output();
        assert!(status.automation_reserved && !status.lease_active);
        h.controller
            .acquire_neutral()
            .unwrap()
            .release_neutral()
            .unwrap();
        // 只有退放大预检与托管接管各一次归中，没有析构补包。
        assert_eq!(
            &h.transport.reports()[before..],
            &[SwitchReport::NEUTRAL; 2]
        );
    }

    #[test]
    fn spec05_bundled_scripts_match_the_frozen_execution_baseline() {
        use bdsp_actions::{
            controller_port::SwitchReport,
            vision_ops::ocr::{MockOcrEngine, OcrEngine},
        };
        use std::{fs, path::Path};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
        let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::fixed("艾姆利多在水域", 1.0));
        // SPEC-05/09/31：按真实槽位冻结。每份脚本连续跑完各个副本，比较总毫秒数、报告数
        // 和按发送顺序拼接的「虚拟毫秒时刻 + EasyCon 八字节」FNV-1a 摘要，含接管和归中。
        for ((name, slot, flash), expected) in [
            (
                ("bdsp过帧.txt", "advance", None),
                (100500, 184, 0xf92e1abcbee8c702),
            ),
            (
                ("bdsp过帧(优化）.txt", "advance", None),
                (109100, 192, 0x25f4c27499fcad6c),
            ),
            (
                ("神奥图鉴过帧.txt", "advance", None),
                (141300, 200, 0xfa768728ec292cef),
            ),
            (
                ("阿尔宙斯.txt", "shiny", Some(1)),
                (84248, 357, 0x0bc85cc18234afa4),
            ),
            (
                ("冥王龙.txt", "shiny", Some(10)),
                (28150, 134, 0x6e80e1b02f84064c),
            ),
            (
                ("谢米.txt", "shiny", Some(5)),
                (23170, 419, 0xee21378f912eb232),
            ),
            (
                ("达克莱伊.txt", "shiny", Some(60)),
                (83508, 158, 0x67914a41b460e30c),
            ),
            (
                ("玫瑰公园.txt", "shiny", Some(60)),
                (109424, 302, 0x50db7d779b1a71db),
            ),
            (
                ("御三家撞帧.txt", "shiny", Some(5)),
                (34483, 37, 0xe521d2488691b5b8),
            ),
            (
                ("红圣菇.txt", "shiny", None),
                (303150, 1865, 0x50622799e87dbf68),
            ),
            (
                ("美梦神.txt", "shiny", None),
                (271800, 1001, 0x1d7e2535a7dc5591),
            ),
            (
                ("BDSP测种.txt", "seed", None),
                (36350, 329, 0xc2c2fd6cb9617118),
            ),
            (
                ("BDSP地下测种.txt", "seed", None),
                (50800, 429, 0x1de1d2854c93119d),
            ),
            (
                ("id测种.txt", "seed", None),
                (46499, 51, 0x94be5e2b8489ebbe),
            ),
            (
                ("御三家测种.txt", "seed", None),
                (61947, 59, 0xa9e71017bc1e7d0f),
            ),
            (("取名.txt", "naming", None), (9185, 43, 0x29c09df0a7d8cab9)),
            (
                ("达克莱伊过场.txt", "transition", None),
                (20623, 35, 0x441b19b67dd772ee),
            ),
            (
                ("捕捉反查脚本.txt", "reverse", None),
                (44600, 153, 0x3373ad6f7253523c),
            ),
            (
                ("捕捉反查脚本 游走.txt", "reverse", None),
                (44600, 153, 0xc61b1a400427d07c),
            ),
            (
                ("玫瑰公园捕捉反查脚本.txt", "reverse", None),
                (53350, 203, 0xca18b4be7a7fbd36),
            ),
            (
                ("达克莱伊捕捉反查.txt", "reverse", None),
                (63600, 261, 0x0dbc29632f8f44a8),
            ),
            (
                ("御三家反查.txt", "reverse", None),
                (98537, 67, 0xec491f4c1394ce68),
            ),
            (("录屏.txt", "capture", None), (5000, 3, 0x5e8ff7f8d4233832)),
            (("seed.ecs", "seed", None), (61947, 59, 0xa9e71017bc1e7d0f)),
            (
                ("reverse.ecs", "reverse", None),
                (98537, 67, 0xec491f4c1394ce68),
            ),
        ] {
            let text = if name.ends_with(".ecs") {
                let spec = ManagedRecipe::Starter { species: 387 }.spec();
                let (_, source) = spec.scripts.iter().find(|(key, _)| *key == slot).unwrap();
                source.to_string()
            } else {
                fs::read_to_string(root.join(name)).unwrap()
            };
            let mut bundle = ScriptBundle::standalone(name, &text);
            let roamer = matches!(name, "红圣菇.txt" | "美梦神.txt");
            if roamer {
                // SPEC-09：用随包标签名模拟右侧水域命中、宝可表消失，走完实际瞬移和遭遇动作。
                for key in ["艾姆利多在水域", "艾姆利多在202路", "喷雾消失了", "宝可表"]
                {
                    let mut label =
                        ecs_runtime::ImageLabel::read(root.join(format!("ImgLabel/{key}.IL")))
                            .unwrap();
                    label.search_method =
                        bdsp_actions::vision_ops::image_label::SearchMethod::TesserDetect as i32;
                    label.image_base64 = key.into();
                    label.target_x = 0;
                    label.target_y = 0;
                    label.target_width = 2;
                    label.target_height = 2;
                    label.range_x = 0;
                    label.range_y = 0;
                    label.range_width = 2;
                    label.range_height = 2;
                    bundle.labels.insert(key.into(), label);
                }
            }
            let frozen = FrozenScript::compile_for_slot(&bundle, slot).unwrap();
            assert_eq!(frozen.declared_flash_frames, flash, "{name}");
            assert_eq!(frozen.teleport_issue().is_none(), roamer, "{name}");
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let mut ctx = h.context(&sleep);
            ctx.ocr = Some(&ocr);
            let digest = Arc::new(Mutex::new(0xcbf29ce484222325_u64));
            let recorded = digest.clone();
            let clock = h.now.clone();
            h.transport.observe_reports(move |report| {
                let mut hash = recorded.lock().unwrap();
                let timestamp = clock.now_ms().to_le_bytes();
                for byte in timestamp.into_iter().chain(report.to_easycon_bytes()) {
                    *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            });
            match slot {
                "advance" => {
                    for passed in [false, true] {
                        for switch in [false, true] {
                            assert_eq!(
                                frozen.missing_advance_input(passed, switch),
                                None,
                                "{name}"
                            );
                            frozen
                                .run_hunt_advance(&ctx, 1_120, passed, switch)
                                .unwrap();
                            assert_eq!(h.transport.reports().last(), Some(&SwitchReport::NEUTRAL));
                        }
                    }
                }
                "shiny" => {
                    let inputs = if roamer {
                        &[(Some(1), None), (Some(2), None), (None, None)][..]
                    } else if flash.is_some_and(|frames| frames > 9) {
                        &[(None, Some(8)), (None, None)][..]
                    } else {
                        &[(None, None)][..]
                    };
                    let stop_hit = ctx.permit.cancel_token();
                    for &parameters in inputs {
                        frozen
                            .run_hunt_hit(&ctx, None, None, None, parameters, &stop_hit)
                            .unwrap();
                        assert_eq!(h.transport.reports().last(), Some(&SwitchReport::NEUTRAL));
                    }
                }
                _ => frozen.run(&ctx, None).unwrap(),
            }
            let reports = h.transport.reports();
            assert_eq!(reports.last(), Some(&SwitchReport::NEUTRAL), "{name}");
            assert_eq!(bundle.main.text(), text);
            let trace = (h.now.now_ms(), reports.len(), *digest.lock().unwrap());
            assert_eq!(trace, expected, "{name}");
        }
    }
}
