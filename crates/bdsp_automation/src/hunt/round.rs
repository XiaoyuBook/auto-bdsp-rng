use super::{
    HuntGuard, HuntRecipe, HuntRound, HuntRunFrozen, HuntRunner, Position, RoundConfigProvider,
    RoundFlow, Selection, Terminal,
    capture::CorrectionKind,
    frozen::validate_round,
    timing::{AdvancePlan, AdvanceRecovery, advance_plan},
};
use crate::{
    loop_policy::allows_next,
    ports::{AutomationContext, RunInfo, SearchSnapshotKind, WorkflowEvent, WorkflowFailure},
    preflight::needs_transition_advance,
    scripts::FrozenScript,
};
use bdsp_actions::vision_ops::ocr::OcrError;
use bdsp_config_store::configs::StartPoint;
use bdsp_ledger::{
    Phase, RoundKey, RoundObservation, RoundOutcome, StopCode, StopReport, SyncSource, TimelineKind,
};
use bdsp_rng::{SeedPair64, blink::AdvanceMode};
use std::sync::Arc;

const MAX_CAPTURE_FAILURES: u32 = 5;
const MAX_SAME_SEED_EMPTY: u32 = 3;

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
            let frozen = match latest {
                Ok(frozen) => frozen,
                Err(error) => {
                    // SPEC-05/09: 本轮最新参数校验失败时，必须保留原始错误，不能用首轮冻结参数预热覆盖它。
                    let frozen = prepared.first_round.clone();
                    ctx.start_round(&key, kind, phase, frozen)?;
                    let terminal = Terminal::failure(error);
                    return ctx.finish_run(
                        &key,
                        terminal.outcome,
                        terminal.report(key.clone(), phase),
                    );
                }
            };
            previous_target = frozen.target.clone();
            ctx.start_round(&key, kind, phase, frozen.clone())?;
            if let Err(error) = self.warm_up_det_rec(ctx, &frozen) {
                let error = match ctx.check() {
                    Err(error) => error,
                    Ok(()) => error,
                };
                // SPEC-06/LOCK: 预热取消或设备故障沿用运行门禁语义，只有 OCR 自身失败才是脚本错误。
                let terminal = Terminal::failure(error);
                return ctx.finish_run(&key, terminal.outcome, terminal.report(key.clone(), phase));
            }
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
            let result = execution.play(start, &mut guard);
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

    pub(super) fn warm_up_det_rec(
        &self,
        ctx: &AutomationContext<'_>,
        frozen: &bdsp_ledger::RoundFrozen,
    ) -> Result<(), WorkflowFailure> {
        if frozen.shiny_threshold_sec.unwrap_or(0.0) <= 0.0 {
            return Ok(());
        }
        ctx.check()?;
        let Some(engine) = ctx.ocr else {
            // 准入阶段已拦截生产缺少 OCR 的配置。离线运行器没有引擎时保留原有
            // 轮次失败边界，真正进入判闪时仍由 with_judgment 报告缺失。
            return Ok(());
        };
        // SPEC-26：每轮首个控制器输入前幂等预热 DetRec。取消、代数和硬故障由同一门禁复查。
        let cancelled = || ctx.check().is_err();
        match engine.warm_up_det_rec(&cancelled) {
            Ok(()) => {}
            Err(OcrError::Cancelled) => {
                return Err(WorkflowFailure::new(
                    StopCode::UserStopped,
                    "OCR DetRec 预热已取消",
                ));
            }
            Err(error) => {
                return Err(WorkflowFailure::script(format!(
                    "OCR DetRec 预热失败：{error}"
                )));
            }
        }
        ctx.check()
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

fn missed(message: &str) -> RoundFlow {
    RoundFlow::Next(Terminal::new(
        StopCode::MissedTrigger,
        RoundOutcome::Missed,
        "未能执行目标",
        message,
    ))
}

impl HuntGuard {
    pub(super) fn captured(&mut self) {
        self.consecutive_capture_failures = 0;
    }
    pub(super) fn capture_failed(&mut self) -> bool {
        self.consecutive_capture_failures += 1;
        self.consecutive_capture_failures >= MAX_CAPTURE_FAILURES
    }
    pub(super) fn searched(&mut self, seed: SeedPair64, empty: bool) -> bool {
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

impl Terminal {
    pub(super) fn new(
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
    pub(super) fn report(self, key: RoundKey, phase: Phase) -> StopReport {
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

    pub(super) fn hunt(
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
            if matches!(run.recipe, HuntRecipe::Custom) {
                // SPEC-07/11：无论撞闪成功或错过，判定返回后都清空当前目标，避免旧快照带入校正阶段。
                self.ctx.sink.on_event(WorkflowEvent::ProgressCleared {
                    run_id: self.key.run_id.clone(),
                });
            }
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

    fn mark_missed(&self, selection: &Selection) -> Result<(), WorkflowFailure> {
        self.warning(format!(
            "已错过 {} 帧撞闪目标，继续搜索同 Seed",
            selection.candidate.adv
        ))
    }

    pub(super) fn phase(&mut self, phase: Phase, label: &str) -> Result<(), WorkflowFailure> {
        self.phase = phase;
        self.ctx.phase(self.key, phase, label)
    }

    pub(super) fn script(
        &mut self,
        slot: &str,
        phase: Phase,
        label: &str,
    ) -> Result<(), WorkflowFailure> {
        self.phase(phase, label)?;
        self.get_script(slot)?.run(self.ctx, None)
    }

    pub(super) fn get_script(&self, slot: &str) -> Result<&FrozenScript, WorkflowFailure> {
        self.runner
            .frozen
            .prepared
            .scripts
            .get(slot)
            .ok_or_else(|| WorkflowFailure::script(format!("未配置 {slot} 脚本")))
    }

    pub(super) fn warning(&self, text: String) -> Result<(), WorkflowFailure> {
        self.ctx.sink.on_log(
            self.phase,
            "hunt",
            Some(self.key),
            crate::ports::AutomationLogLevel::Warn,
            text.clone(),
        );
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

    pub(super) fn preserve(&self, report: &mut Terminal) -> Result<(), WorkflowFailure> {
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
