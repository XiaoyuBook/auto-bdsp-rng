//! 自动定点运行器。运行参数、视觉模板与脚本在准入时冻结，筛选和 Delay 在轮次边界冻结。

use std::sync::{Arc, Mutex};

use bdsp_actions::{
    blink::{
        self, BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate,
    },
    ocr_panels::{PanelOcr, SummaryNavigationTiming, SummaryRegions},
    timing::{self, ActionError, DialogStage, FrameCursor},
    video_hub::RectPx,
};
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntCorrection, HuntDelay, LoopMode, StartPoint},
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
    blink::{AdvAnchor, AdvanceMode, ReidentifyMode, TRACKING_PERIOD_SEC, project_adv},
    filter::{ShinyFilter as RngShinyFilter, TargetFilter as RngFilter},
    generator::{
        Lead, ScanRange, StaticRequest, StaticRow, TrainerProfile, generate_static, reverse_lookup,
    },
    iv_calc::{ObservedPanel, StatObservation},
    species::{CHARACTERISTICS, NATURES, encounter},
};

use crate::{
    ports::{
        AutomationContext, CaptureWireMode, RunInfo, SearchSnapshotKind, SearchSnapshotWire,
        WorkflowEvent, WorkflowFailure,
    },
    preflight::decode_target,
    scripts::{FrozenScript, FrozenScripts},
    starter::{
        STARTER_PREPARATION_MS, StarterRecipe, StarterSeed, TIMELINE_BUFFER, validate_starter_delay,
    },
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
) -> Result<AdvanceRecovery, WorkflowFailure> {
    let parameter = i32::try_from(frames).map_err(WorkflowFailure::script)?;
    script.run_with_parameters(
        ctx,
        [("_目标帧数".into(), ecs_runtime::ScriptValue::Int(parameter))],
    )?;
    Ok(if frames > u64::from(threshold) {
        AdvanceRecovery::Recapture
    } else {
        AdvanceRecovery::Relocate {
            hint: current.saturating_add(frames),
        }
    })
}

const MAX_CAPTURE_FAILURES: u32 = 5;
const MAX_SAME_SEED_EMPTY: u32 = 3;
const MAX_CANDIDATES: usize = 200_000;
const SEARCH_CHUNK_FRAMES: u64 = 16_384;
const DIALOG_TIMEOUT_MS: u64 = 25_000;
const OCR_MIN_CONFIDENCE: f64 = 0.6;

/// 预检构建的眼睛模板和测种时序。区域为原图像素，采集预算为毫秒。
#[derive(Clone, Debug)]
pub struct HuntSeedTemplate {
    pub template: EyeTemplate,
    pub capture: BlinkCaptureConfig,
    pub npc: u8,
    pub one_pk_npc: bool,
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

/// 定点配方。托管模式只替代撞闪步骤，测种和可选的记录脚本仍随运行冻结。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HuntRecipe {
    Custom,
    ManagedStarter { species: u16 },
}

/// 已冻结的运行配置。`new` 校验物种、起点、首轮 Delay 及配方必需的脚本。
pub struct HuntRunFrozen {
    config: HuntConfig,
    prepared: HuntPreparation,
    encounter: bdsp_rng::species::Encounter,
    recipe: HuntRecipe,
    lead: Lead,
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
        let recipe = if config.starter_auto {
            StarterRecipe::new(species, prepared.first_round.delay)?;
            HuntRecipe::ManagedStarter { species }
        } else {
            if !prepared.scripts.contains_key("shiny") {
                return Err(WorkflowFailure::script("没有配置撞闪脚本"));
            }
            HuntRecipe::Custom
        };
        if (config.start == StartPoint::Script || config.loop_mode != LoopMode::Once)
            && !prepared.scripts.contains_key("seed")
        {
            return Err(WorkflowFailure::script("所选起点或循环方式需要测种脚本"));
        }
        if config.start == StartPoint::Correction && prepared.existing_seed.is_none() {
            return Err(WorkflowFailure::script("校正入口需要已有 Seed"));
        }
        if prepared.scripts.contains_key("reverse") && prepared.ocr_regions.summary.is_none() {
            return Err(WorkflowFailure::script(
                "反查脚本需要训练家笔记和能力页 OCR 区域",
            ));
        }
        if prepared.scripts.contains_key("transition") != prepared.transition.is_some() {
            return Err(WorkflowFailure::script("过场脚本和过场模板需要配套设置"));
        }
        let lead = match config.sync_mode.as_str() {
            "sync" => Lead::Synchronize(
                lexicon_index(&NATURES, &config.sync_nature)
                    .ok_or_else(|| WorkflowFailure::script("请选择有效的同步性格"))?,
            ),
            "off" | "noSync" => Lead::None,
            _ => return Err(WorkflowFailure::script("同步模式无效")),
        };
        let wait_frames = if config.starter_auto {
            0
        } else {
            prepared.scripts["shiny"].script_wait_frames
        };
        prepared.first_round.script_wait_frames = wait_frames;
        validate_round(&prepared.first_round, species, config.starter_auto)?;
        Ok(Self {
            config: config.clone(),
            prepared,
            encounter,
            recipe,
            lead,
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

    /// 记录一轮非负的候选 Delay，单位为帧。返回该物种和模式的下一次估算。
    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<u32, WorkflowFailure>;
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
        self.freeze(committed, species, committed.starter_auto)
    }

    fn freeze(
        &self,
        config: &HuntConfig,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        let policy = delay_policy(config, species, starter_auto);
        let delay = estimate_delay(
            &*self.delay.lock().map_err(WorkflowFailure::script)?,
            &policy,
            species,
            starter_auto,
        )?;
        let target = decode_target(&config.target)?;
        Ok(RoundFrozen {
            delay: i64::from(delay),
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
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        // UI 可以切换至另一物种。只有同物种的筛选属于当前运行，Delay 仍单独按物种分桶。
        if config.target.species != u32::from(species) {
            let policy = delay_policy(&config, species, starter_auto);
            let store = self.delay.lock().map_err(WorkflowFailure::script)?;
            return Ok(RoundFrozen {
                delay: i64::from(estimate_delay(&store, &policy, species, starter_auto)?),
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
        self.freeze(&config, species, starter_auto)
    }

    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<u32, WorkflowFailure> {
        let mut store = self.delay.lock().map_err(WorkflowFailure::script)?;
        store
            .append(
                u32::from(species),
                delay_bucket(starter_auto),
                candidates,
                None,
                false,
            )
            .map_err(WorkflowFailure::script)?;
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        estimate_delay(
            &store,
            &delay_policy(&config, species, starter_auto),
            species,
            starter_auto,
        )
    }
}

fn delay_bucket(starter_auto: bool) -> &'static str {
    if starter_auto { "starter" } else { "normal" }
}

fn delay_policy(config: &HuntConfig, species: u16, starter_auto: bool) -> HuntDelay {
    let species = u32::from(species);
    // 旧版首次启用托管配方时沿用同物种显式保存的普通设置；两种模式仍各自写样本。
    let ordinary = config.delays_by_species.get(&species).or_else(|| {
        (config.delay_species == Some(species)
            || (config.target.species == species
                && config.delay_species.is_none()
                && config.delay != HuntDelay::default()))
        .then_some(&config.delay)
    });
    if starter_auto {
        config
            .starter_delays_by_species
            .get(&species)
            .or(ordinary)
            .cloned()
            .unwrap_or_else(|| HuntDelay {
                base: 66,
                next_estimate: 66,
                ..HuntDelay::default()
            })
    } else {
        ordinary.cloned().unwrap_or_default()
    }
}

fn estimate_delay(
    store: &DelayStore,
    policy: &HuntDelay,
    species: u16,
    starter_auto: bool,
) -> Result<u32, WorkflowFailure> {
    let strategy = policy.strategy_config().map_err(WorkflowFailure::script)?;
    let species = u32::from(species);
    let baseline = store
        .legacy_baseline(species)
        .into_iter()
        .flat_map(|entry| &entry.samples);
    strategy
        .estimate(
            baseline.chain(store.mode_samples(species, delay_bucket(starter_auto))),
            policy.recommended_base,
        )
        .map_err(WorkflowFailure::script)
}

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
    starter_auto: bool,
) -> Result<(), WorkflowFailure> {
    if round.species != species
        || !round
            .target
            .as_ref()
            .is_some_and(|target| target.species == species && !target.groups.is_empty())
    {
        return Err(WorkflowFailure::script("本轮缺少与运行物种一致的目标条件"));
    }
    if round
        .shiny_threshold_sec
        .is_some_and(|seconds| !seconds.is_finite() || seconds < 0.0)
        || round.delay < 0
    {
        return Err(WorkflowFailure::script("Delay 或判闪阈值无效"));
    }
    if starter_auto {
        validate_starter_delay(round.delay)?;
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

    fn run_admitted(
        &self,
        ctx: &AutomationContext<'_>,
    ) -> Result<Arc<StopReport>, WorkflowFailure> {
        let config = &self.frozen.config;
        let prepared = &self.frozen.prepared;
        let kind = if config.starter_auto {
            TaskKind::Starter
        } else {
            TaskKind::Hunt
        };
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
                        .latest_round_params(species, config.starter_auto)
                })
            };
            let latest = latest.and_then(|mut frozen| {
                frozen.script_wait_frames = self.frozen.wait_frames;
                frozen.target = frozen.target.or_else(|| previous_target.clone());
                validate_round(&frozen, species, config.starter_auto)?;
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
            };
            let result = latest.and_then(|_| execution.play(start, &mut guard));
            let final_round = !allows_next(config.loop_mode, round);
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

fn allows_next(mode: LoopMode, round: u32) -> bool {
    match mode {
        LoopMode::Once => false,
        LoopMode::Count { count } => round < count,
        LoopMode::Infinite => round < u32::MAX,
    }
}

#[derive(Default)]
struct HuntGuard {
    consecutive_capture_failures: u32,
    same_seed_empty_streak: Option<(SeedPair64, u32)>,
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
}

#[derive(Clone, Copy)]
struct Position {
    seed: SeedPair64,
    anchor: AdvAnchor,
}

struct Selection {
    candidate: Candidate,
    trigger: u64,
    has_later: bool,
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
            StopCode::StarterUnknown => (RoundOutcome::Unknown, "御三家流程需要人工确认"),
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
        self.ctx.recover_zoom()?;
        self.ctx.check()?;
        let initial = match start {
            StartPoint::Script => {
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
                    run.config.correction.attempts.max(1),
                )?
            }
        };
        let Some(mut position) = initial else {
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
        // 保留同一 Seed 的绝对推进基准，校正只替换位置及时钟锚点。
        position.anchor.mode = AdvanceMode::Tracking {
            npc: run.prepared.seed.npc,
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
        let mut passed_transition = false;
        let mut attempted_transition = false;
        let mut advanced = false;
        let mut corrected_noisy = false;
        let mut effective_npc = run.prepared.seed.npc;
        let mut search_kind = SearchSnapshotKind::Initial;
        loop {
            let (selection, raw_count) = self.search(&position, after_adv, search_kind)?;
            search_kind = SearchSnapshotKind::Refilter;
            let Some(selection) = selection else {
                if guard.searched(position.seed, raw_count == 0) {
                    return Ok(RoundFlow::Stop(Terminal::new(
                        StopCode::SameSeedNoCandidate,
                        RoundOutcome::NoCandidate,
                        "连续三轮同 Seed 无候选",
                        "请确认测种脚本成功重启游戏，并核对搜索与筛选设置。",
                    )));
                }
                return Ok(RoundFlow::Next(Terminal::new(
                    StopCode::NoCandidate,
                    RoundOutcome::NoCandidate,
                    "本轮没有可达目标",
                    "当前 Seed 在搜索范围内没有可执行的目标。",
                )));
            };
            guard.searched(position.seed, false);
            let current = self.current(&position)?;
            let remaining = selection.trigger.saturating_sub(current);
            let mut relocation = None;
            if !attempted_transition
                && remaining > u64::from(run.config.transition_reserve)
                && let Some(template) = &run.prepared.transition
            {
                self.script("transition", Phase::Transition, "运行过场脚本")?;
                attempted_transition = true;
                passed_transition = true;
                effective_npc = template.npc;
                relocation =
                    Some(self.relocate(position.seed, self.current(&position)?, template, 2)?);
            } else if run.recipe == HuntRecipe::Custom && remaining > u64::from(run.config.max_wait)
            {
                if advanced || !run.prepared.scripts.contains_key("advance") {
                    return Ok(missed(
                        "剩余推进超过最大等待帧数，检查过帧脚本或增大等待范围",
                    ));
                }
                self.phase(Phase::Advance, "运行过帧脚本")?;
                let recovery = advance_and_plan(
                    self.get_script("advance")?,
                    self.ctx,
                    current,
                    remaining,
                    run.config.correction.max_adv,
                )?;
                advanced = true;
                if recovery == AdvanceRecovery::Recapture {
                    // 跨越重定位预算时直接重测，独立于常规校正失败策略。
                    if let Some(next) = self.recapture_seed(guard)? {
                        position = next;
                        search_kind = SearchSnapshotKind::Reseed;
                        after_adv = None;
                        passed_transition = false;
                        effective_npc = run.prepared.seed.npc;
                        continue;
                    }
                    return Ok(missed("过帧后未能重新测种"));
                }
                if let AdvanceRecovery::Relocate { hint } = recovery {
                    let template = Self::active_template(&run.prepared, passed_transition);
                    relocation = Some(self.relocate(
                        position.seed,
                        hint,
                        template,
                        run.config.correction.attempts,
                    )?);
                }
            }
            let template = Self::active_template(&run.prepared, passed_transition);
            if relocation.is_some() {
                corrected_noisy = true;
            } else if !corrected_noisy && template.one_pk_npc && run.config.correction.attempts > 0
            {
                // 有宝可梦 NPC 时，40 眨恢复的起点不能替代接近触发点的 20 眨重定位。
                corrected_noisy = true;
                relocation = Some(self.relocate(
                    position.seed,
                    self.current(&position)?,
                    template,
                    run.config.correction.attempts,
                )?);
            }
            if let Some(relocated) = relocation {
                if let Some(next) = relocated {
                    position = next;
                } else if let Some(next) = self.reseed(guard)? {
                    position = next;
                    search_kind = SearchSnapshotKind::Reseed;
                    after_adv = None;
                    passed_transition = false;
                    effective_npc = run.prepared.seed.npc;
                } else {
                    return Ok(missed("过场或过帧后未能校正推进"));
                }
                continue;
            }
            let landed = match run.recipe {
                HuntRecipe::ManagedStarter { species } => {
                    self.phase(Phase::StarterDialog, "御三家对话推进")?;
                    let recipe = StarterRecipe::new(species, self.frozen.delay)?;
                    let target =
                        u32::try_from(selection.candidate.adv).map_err(WorkflowFailure::script)?;
                    let seed = StarterSeed {
                        seed: SeedPair64::from(position.anchor.state),
                        base_adv: position.anchor.advances,
                        measured_at_sec: position.anchor.measured_at_sec,
                        menu_close: false,
                    };
                    match recipe.run(self.ctx, self.key, seed, target) {
                        Err(error) if error.code == StopCode::MissedTrigger => {
                            return Ok(RoundFlow::Next(Terminal::new(
                                StopCode::MissedTrigger,
                                RoundOutcome::StarterMissed,
                                "错过御三家选择时机",
                                error.message,
                            )));
                        }
                        other => other?,
                    }
                    true
                }
                HuntRecipe::Custom => self.hit(&position, &selection)?,
            };
            if !landed {
                return Ok(missed("时钟已越过脚本触发帧，本轮已放弃撞闪"));
            }
            if let Some(report) = self.judge_shiny(&selection)? {
                return Ok(RoundFlow::Stop(report));
            }
            // 原地停机判定在所有逃跑或下一轮的动作之前。反查阶段自行释放翻页租约。
            if let Some(report) = self.reverse(&position, &selection)? {
                return Ok(RoundFlow::Stop(report));
            }
            if run.config.escape_continue
                && selection.has_later
                && run.prepared.scripts.contains_key("escape")
            {
                self.script("escape", Phase::Escape, "运行逃跑脚本，继续本轮搜索")?;
                after_adv = Some(selection.candidate.adv);
                let template = Self::active_template(&run.prepared, passed_transition);
                let hint = self.current(&position)?.max(selection.candidate.adv);
                if let Some(next) = self.relocate(
                    position.seed,
                    hint,
                    template,
                    run.config.correction.attempts,
                )? {
                    position = next;
                } else if let Some(next) = self.reseed(guard)? {
                    position = next;
                    search_kind = SearchSnapshotKind::Reseed;
                    after_adv = None;
                    passed_transition = false;
                    effective_npc = run.prepared.seed.npc;
                } else {
                    return Ok(missed("逃跑后未能校正推进"));
                }
                position.anchor.mode = AdvanceMode::Tracking { npc: effective_npc };
                continue;
            }
            return Ok(RoundFlow::Next(Terminal::new(
                StopCode::Completed,
                RoundOutcome::NotShiny,
                "定点轮次结束",
                "本轮未判定为闪光。",
            )));
        }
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
        let lease = self.ctx.lease()?;
        let capture = self.capture_inputs(template, Some(&lease));
        let result = blink::capture_seed_40(&capture, template.npc, |event| {
            self.capture_progress(event, CaptureWireMode::Seed)
        });
        let release = lease.release_neutral();
        self.ctx.check()?;
        release?;
        match result {
            Ok(seed) => {
                guard.captured();
                Ok(Some(Position {
                    seed: SeedPair64::from(seed.anchor.state),
                    anchor: AdvAnchor {
                        mode: AdvanceMode::Tracking { npc: template.npc },
                        ..seed.anchor
                    },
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

    fn capture_progress(&self, event: BlinkEvent, mode: CaptureWireMode) {
        if let BlinkEvent::Progress(progress) = event {
            self.ctx.sink.on_event(WorkflowEvent::CaptureProgress {
                key: self.key.clone(),
                done: progress.done as u32,
                total: progress.total as u32,
                mode,
            });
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
        attempts: u32,
    ) -> Result<Option<Position>, WorkflowFailure> {
        if attempts == 0 {
            return Ok(None);
        }
        self.phase(Phase::Correction, "重新定位 Seed 推进位置")?;
        let mode = if template.one_pk_npc {
            ReidentifyMode::OnePokemonNpc
        } else {
            ReidentifyMode::Regular { npc: template.npc }
        };
        let limit = u64::from(self.runner.frozen.config.correction.max_adv);
        for _ in 0..attempts {
            self.ctx.check()?;
            let capture = self.capture_inputs(template, None);
            let result = blink::reidentify_seed(
                &capture,
                seed.into(),
                Some(hint.min(limit)),
                mode,
                |event| self.capture_progress(event, CaptureWireMode::Correction),
            );
            self.ctx.check()?;
            match result {
                Ok(hit) if hit.advances <= limit => {
                    return Ok(Some(Position {
                        seed,
                        anchor: AdvAnchor {
                            state: hit.state,
                            advances: hit.advances,
                            measured_at_sec: hit.measured_at_sec,
                            mode: AdvanceMode::Tracking { npc: template.npc },
                        },
                    }));
                }
                Ok(_) => self.warning(format!("校正命中已超过限制 {limit} 帧"))?,
                Err(error) if recoverable_blink(&error) => self.warning(error.to_string())?,
                Err(error) => return Err(self.blink_failure(error)),
            }
        }
        Ok(None)
    }

    fn reseed(&mut self, guard: &mut HuntGuard) -> Result<Option<Position>, WorkflowFailure> {
        let correction: &HuntCorrection = &self.runner.frozen.config.correction;
        if correction.on_fail != "reseed" {
            return Ok(None);
        }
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

    fn request(&self, seed: SeedPair64, range: ScanRange) -> StaticRequest {
        let run = &self.runner.frozen;
        StaticRequest {
            seed,
            range,
            encounter: run.encounter,
            profile: run.prepared.profile,
            lead: run.lead,
        }
    }

    fn current(&self, position: &Position) -> Result<u64, WorkflowFailure> {
        project_adv(&position.anchor, self.ctx.now_sec())
            .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))
    }

    fn search(
        &mut self,
        position: &Position,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
    ) -> Result<(Option<Selection>, usize), WorkflowFailure> {
        self.phase(Phase::Search, "搜索目标候选")?;
        let run = &self.runner.frozen;
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let filters = target
            .groups
            .iter()
            .map(rng_filter)
            .collect::<Result<Vec<_>, _>>()?;
        let start = self.current(position)?;
        let end = start.saturating_add(u64::from(run.config.range));
        let mut raw = Vec::new();
        let mut chunk_start = start;
        // 分块生成使停止和设备换代在大范围搜索中仍能及时生效。
        loop {
            self.ctx.check()?;
            let chunk_end = end.min(chunk_start.saturating_add(SEARCH_CHUNK_FRAMES - 1));
            let range = ScanRange {
                initial_adv: chunk_start,
                extra_adv: chunk_end - chunk_start,
                offset: 0,
            };
            let rows = generate_static(&self.request(position.seed, range), &filters, None)
                .map_err(|error| WorkflowFailure::script(format!("定点搜索失败：{error:?}")))?;
            for mut row in rows {
                let mut groups = std::mem::take(&mut row.matched_groups);
                groups.retain(|&i| matches_extra(&target.groups[i], &row));
                row.matched_groups = groups;
                if !row.matched_groups.is_empty() {
                    raw.push(row);
                }
                if raw.len() >= MAX_CANDIDATES {
                    break;
                }
            }
            if raw.len() >= MAX_CANDIDATES || chunk_end == end {
                break;
            }
            chunk_start = chunk_end + 1;
        }
        self.ctx.check()?;
        self.publish_search(position, raw, after_adv, kind)
    }

    fn publish_search(
        &mut self,
        position: &Position,
        raw: Vec<StaticRow>,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
    ) -> Result<(Option<Selection>, usize), WorkflowFailure> {
        let current = self.current(position)?;
        let managed = self.runner.frozen.config.starter_auto;
        let npc = match position.anchor.mode {
            AdvanceMode::Tracking { npc } => npc,
            _ => 0,
        };
        let stride = u64::from(npc) + 1;
        let minimum = if managed {
            let preparation =
                (STARTER_PREPARATION_MS as f64 / (TRACKING_PERIOD_SEC * 1000.0)).ceil() as u64;
            current.saturating_add(preparation * stride)
        } else {
            current
        };
        self.search_count += 1;
        let snapshot_id = format!(
            "{}:{}:{}",
            self.key.run_id, self.key.round, self.search_count
        );
        let mut columns = CandidateColumns::default();
        let mut first = None;
        let mut reachable_count = 0;
        let raw_count = raw.len();
        for row in &raw {
            let due = if managed {
                row.advances.checked_sub(TIMELINE_BUFFER as u64)
            } else {
                trigger_for(row.advances, self.frozen)
            };
            let due = due.filter(|due| {
                *due >= minimum
                    && after_adv.is_none_or(|adv| row.advances > adv)
                    && (*due - position.anchor.advances).is_multiple_of(if managed {
                        2
                    } else {
                        stride
                    })
            });
            reachable_count += usize::from(due.is_some());
            let locked = first.is_none() && due.is_some();
            let candidate = candidate_row(
                row,
                self.key.round,
                &snapshot_id,
                self.runner.frozen.lead,
                CandidateSource::Normal,
                Some(due.is_some()),
                locked,
            );
            if let Some(trigger) = due.filter(|_| locked) {
                first = Some((candidate.clone(), trigger));
            }
            columns.push(candidate);
        }
        let table = CandidateTable::new(columns).map_err(WorkflowFailure::script)?;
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
                    parent_snapshot_id: self.snapshot_id.replace(snapshot_id.clone()),
                    seed0: Some(format!("{seed0:016x}")),
                    seed1: Some(format!("{seed1:016x}")),
                    created_at: (self.ctx.wall_now_ms)(),
                    status: if first.is_some() { "locked" } else { "empty" }.into(),
                    raw_count,
                    reachable_count,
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
                snapshot_id,
            });
            return Ok((
                Some(Selection {
                    candidate,
                    trigger,
                    has_later: reachable_count > 1,
                }),
                raw_count,
            ));
        }
        self.ctx.sink.on_event(WorkflowEvent::TargetCleared {
            key: self.key.clone(),
        });
        Ok((None, raw_count))
    }

    fn hit(&mut self, position: &Position, selection: &Selection) -> Result<bool, WorkflowFailure> {
        self.phase(Phase::WaitTrigger, "等待撞闪触发帧")?;
        let npc = match position.anchor.mode {
            AdvanceMode::Tracking { npc } => npc,
            _ => 0,
        };
        let stride = u64::from(npc) + 1;
        let ticks = (selection.trigger - position.anchor.advances) / stride;
        let due_sec = position.anchor.measured_at_sec + ticks as f64 * TRACKING_PERIOD_SEC;
        let mut sample_at_sec = f64::NEG_INFINITY;
        loop {
            self.ctx.check()?;
            let now = self.ctx.now_sec();
            let current = self.current(position)?;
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
                    adv_per_sec: Some(stride as f64 / TRACKING_PERIOD_SEC),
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
            // 500ms 只用于进度；最后一次 Sleep 对准单调时钟触发边界。
            self.ctx.wait_ms(eta_ms.ceil().clamp(1.0, 500.0) as u64)?;
        }
        self.phase(Phase::Shiny, "运行撞闪脚本")?;
        // 事件回调和解释器准备均可能消耗时间，申请脚本租约前仍须复核触发帧。
        let mut check = || {
            if self.current(position)? > selection.trigger {
                return Err(WorkflowFailure::new(
                    StopCode::MissedTrigger,
                    "撞闪脚本准备期间已越过触发帧",
                ));
            }
            Ok(())
        };
        match self
            .get_script("shiny")?
            .run_with_checks(self.ctx, Some(&mut check), None)
        {
            Err(error) if error.code == StopCode::MissedTrigger => Ok(false),
            result => result.map(|()| true),
        }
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

fn trigger_for(adv: u64, frozen: &RoundFrozen) -> Option<u64> {
    adv.checked_sub(u64::try_from(frozen.delay).ok()?)?
        .checked_sub(frozen.script_wait_frames)
}

impl HuntRound<'_, '_, '_> {
    fn judge_shiny(&mut self, selection: &Selection) -> Result<Option<Terminal>, WorkflowFailure> {
        let threshold = self.frozen.shiny_threshold_sec.unwrap_or(0.0);
        if threshold <= 0.0 {
            return Ok(None);
        }
        self.phase(Phase::Ocr, "测量对话判闪间隔")?;
        let starter = self.runner.frozen.config.starter_auto;
        let measured = self.measure_shiny(starter);
        self.ctx.check()?;
        let interval = match measured {
            Ok(value) => value,
            Err(error) => {
                self.warning(error.message)?;
                if starter || self.runner.frozen.encounter.roamer {
                    let mut report = Terminal::new(
                        if starter {
                            StopCode::StarterUnknown
                        } else {
                            StopCode::Completed
                        },
                        RoundOutcome::Unknown,
                        "未能完成自动判闪",
                        "请人工核对当前游戏画面。",
                    );
                    self.preserve(&mut report)?;
                    return Ok(Some(report));
                }
                return Ok(None);
            }
        };
        if interval < threshold {
            return Ok(None);
        }
        let mut report = Terminal::new(
            if starter {
                StopCode::StarterShiny
            } else {
                StopCode::ShinyFound
            },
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
                higher_means: "超过阈值判为出闪".into(),
            }),
        });
        // 抓拍失败依然原地停机，防止之后的操作改变疑似闪光现场。
        if let Some(script) = self.runner.frozen.prepared.scripts.get("record")
            && let Err(error) = script.run(self.ctx, None)
        {
            self.warning(format!("抓拍脚本失败：{}", error.message))?;
        }
        self.preserve(&mut report)?;
        Ok(Some(report))
    }

    fn measure_shiny(&self, starter: bool) -> Result<f64, WorkflowFailure> {
        let engine = self
            .ctx
            .ocr
            .ok_or_else(|| WorkflowFailure::script("判闪需要 OCR 引擎"))?;
        let cancelled = || self.ctx.check().is_err();
        let panel = PanelOcr::new(engine.as_ref(), OCR_MIN_CONFIDENCE, &cancelled)
            .map_err(WorkflowFailure::script)?;
        let regions = self.runner.frozen.prepared.ocr_regions;
        let mut cursor = FrameCursor::new(self.ctx.frame_hub.as_ref(), self.ctx.expected_video_gen);
        timing::measure_dialog_interval::<WorkflowFailure>(
            self.ctx.action_context(),
            &mut cursor,
            DIALOG_TIMEOUT_MS,
            |stage, frame| {
                let battle = starter && stage == DialogStage::Second;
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
                        let Some(region) = timing::find_bdsp_dialog_box(frame)? else {
                            return Ok(false);
                        };
                        RectPx {
                            x: region.x,
                            y: region.y,
                            w: region.width,
                            h: region.height,
                        }
                    }
                };
                let keywords: &[&str] = match (starter, stage) {
                    (true, DialogStage::Second) => &["战斗", "戰鬥"],
                    (false, DialogStage::First) => &["出现了！"],
                    _ => &["去吧", "上吧"],
                };
                let text = panel
                    .read_dialog_text(frame, region)
                    .map_err(WorkflowFailure::script)?;
                Ok(text
                    .as_deref()
                    .is_some_and(|text| timing::contains_dialog_keyword(text, keywords)))
            },
        )
        .map(|interval| interval.interval_ms() as f64 / 1000.0)
    }

    fn reverse(
        &mut self,
        position: &Position,
        selection: &Selection,
    ) -> Result<Option<Terminal>, WorkflowFailure> {
        let prepared = &self.runner.frozen.prepared;
        if !prepared.scripts.contains_key("reverse") {
            return Ok(None);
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
        let result = panel.read_pokemon_summary_with_lease(
            summary,
            self.ctx.action_context(),
            &mut cursor,
            &lease,
            SummaryNavigationTiming {
                right_hold_ms: 100,
                settle_ms: 100,
                frame_timeout_ms: 1250,
            },
        );
        // 翻页已归中。静默释放后才读取反查结果，保护停机之后不会补发归中或输入。
        let release = lease.release_neutral();
        self.ctx.check()?;
        match result {
            Ok(summary) => {
                release?;
                let encounter = self.runner.frozen.encounter;
                let observed = ObservedPanel {
                    observation: StatObservation {
                        level: encounter.level,
                        stats: summary.stats,
                        evs: [0; 6],
                    },
                    nature: summary.nature,
                    characteristic: summary.characteristic,
                    // 判闪 OCR 可能漏检。反查独立校验，两种闪光都应进入保护停机。
                    shiny: None,
                };
                let adv = selection.candidate.adv;
                let window = u64::from(self.runner.frozen.config.reverse_window);
                let start = adv.saturating_sub(window);
                let range = ScanRange {
                    initial_adv: start,
                    extra_adv: adv.saturating_add(window) - start,
                    offset: 0,
                };
                let hits = reverse_lookup(&self.request(position.seed, range), &observed, None)
                    .map_err(|error| WorkflowFailure::script(format!("定点反查失败：{error:?}")))?;
                self.ctx.check()?;
                self.apply_reverse(selection, &hits)
            }
            Err(error) => {
                release?;
                self.warning(format!("未读到可反查的双页面板：{error}"))?;
                self.apply_reverse(selection, &[])
            }
        }
    }

    fn apply_reverse(
        &self,
        selection: &Selection,
        hits: &[StaticRow],
    ) -> Result<Option<Terminal>, WorkflowFailure> {
        let config = &self.runner.frozen.config;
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
                self.runner.frozen.lead,
                CandidateSource::Reverse,
                None,
                false,
            );
            let row_id = format!("reverse:{index}:{}", row.adv);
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
        let expected_base = if config.starter_auto {
            selection
                .candidate
                .adv
                .saturating_sub(self.frozen.delay as u64)
        } else {
            selection
                .trigger
                .saturating_add(self.frozen.script_wait_frames)
        };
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
                .record_delay_sample(self.frozen.species, config.starter_auto, delays.clone())
                .map(|next_estimate| {
                    self.ctx.sink.on_event(WorkflowEvent::DelayEstimateChanged {
                        species: self.frozen.species,
                        next_estimate,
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
    let mut characteristics = filter
        .characteristics
        .iter()
        .map(|value| {
            lexicon_index(&CHARACTERISTICS, value)
                .ok_or_else(|| WorkflowFailure::script(format!("未知个性：{value}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for &id in &filter.characteristic_ids {
        if usize::from(id) >= CHARACTERISTICS.len() {
            return Err(WorkflowFailure::script("个性索引超出范围"));
        }
        characteristics.push(id as u8);
    }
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
    let id = format!("{round}:{}", row.advances);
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
                advance_and_plan(&frozen, &ctx, 0, frames, threshold).unwrap(),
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
        ) -> Result<u32, WorkflowFailure> {
            assert_eq!(species, 493);
            assert!(!starter);
            let estimate = candidates[0];
            self.samples.lock().unwrap().push(candidates);
            Ok(estimate)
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
                has_later: true,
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
}
