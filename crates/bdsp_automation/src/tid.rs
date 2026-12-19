//! 自动 TID 的测种、目标搜索与取名调度。

use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use bdsp_actions::{
    blink::{
        BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate, MunchlaxSeedCapture, capture_seed_munchlax_64,
    },
    timing::ActionError,
};
use bdsp_config_store::configs::{LoopMode, StartPoint, TidConfig};
use bdsp_ledger::{
    DelayStrategy, EvidenceItem, EvidenceTone, Phase, Progress, RoundFrozen, RoundKey,
    RoundObservation, RoundOutcome, StopCode, StopReport, TaskKind, TidColumns, TidOutcome, TidRow,
    TidTable, TimelineKind, TimelineValue,
};
use bdsp_rng::{
    blink::AdvAnchor,
    generator::{ScanRange, generate_numeric_ids},
    munchlax::MunchlaxAdvanceCounter,
    prng::SeedPair64,
};
use ecs_runtime::AdapterError;

use crate::{
    loop_policy::allows_next,
    ports::{
        AutomationContext, AutomationLogLevel, BlinkOverlayGuard, CaptureWireMode,
        NamingResultWire, NamingStatus, RunInfo, WorkflowEvent, WorkflowFailure,
    },
    scripts::FrozenScript,
};

const SEARCH_CHUNK: u64 = 8192;
const FULL_TABLE_ROW_LIMIT: u64 = 2_000_000;
const WAIT_POLL_MS: u64 = 750;
const DISPLAY_TID_COUNT: usize = 1_000_000;

/// 在 Preparing 阶段一次冻结的 TID 配置和资源。整次运行及后续轮次共享该快照。
#[derive(Clone)]
pub struct TidRunFrozen {
    config: TidConfig,
    template: EyeTemplate,
    capture: BlinkCaptureConfig,
    seed: Option<FrozenScript>,
    naming: FrozenScript,
    target_pool: Vec<bool>,
}

// SPEC-22: 启动预检和运行器共用允许的搜索长度（RNG 帧）。
pub(crate) const TID_SEARCH_LIMIT: u32 = 1_000_000_000;

impl TidRunFrozen {
    /// 接管已构建的眼睛模板、捕获参数及已编译脚本。捕获强制使用自动入口。
    /// `range` 和 `delay` 的单位为 RNG 帧，捕获超时为毫秒。
    /// 脚本起步必须有测种脚本；直接捕获缺少测种脚本时只执行首轮。
    /// 缺资源或参数越界返回 `ScriptError`，且无设备读写。
    pub fn new(
        config: TidConfig,
        template: EyeTemplate,
        mut capture: BlinkCaptureConfig,
        seed: Option<FrozenScript>,
        naming: FrozenScript,
    ) -> Result<Self, WorkflowFailure> {
        // SPEC-22: 搜索范围采用配置层的一十亿帧上界，与六位 Display TID 空间无关。
        if config.start == StartPoint::Correction
            || config.range > TID_SEARCH_LIMIT
            || config.delay > 1_000_000_000
            || matches!(config.loop_mode, LoopMode::Count { count } if !(1..=9_999).contains(&count))
            || config.targets.is_empty()
            || config.targets.len() > DISPLAY_TID_COUNT
            || config
                .targets
                .iter()
                .any(|&target| target as usize >= DISPLAY_TID_COUNT)
            || !(-1.0..=1.0).contains(&capture.threshold)
            || capture.timeout_ms == 0
        {
            return Err(WorkflowFailure::script("TID 启动参数无效"));
        }
        if config.start == StartPoint::Script && seed.is_none() {
            return Err(WorkflowFailure::script("缺少 TID 重开脚本"));
        }
        let mut target_pool = vec![false; DISPLAY_TID_COUNT];
        for &target in &config.targets {
            target_pool[target as usize] = true;
        }
        capture.entry = BlinkEntryMode::automated(config.wake_before_capture);
        Ok(Self {
            config,
            template,
            capture,
            seed,
            naming,
            target_pool,
        })
    }

    /// 读取启动时冻结的 TID 配置。
    pub fn config(&self) -> &TidConfig {
        &self.config
    }
}

/// 执行自动 TID。设备、时钟及账本由调用方通过上下文提供。
#[derive(Clone, Copy, Debug, Default)]
pub struct TidRunner;

impl TidRunner {
    /// 同步运行已准入的 TID 工作流，供拥有 `RunPermit` 的后台线程调用。
    /// 已进入轮次的业务失败写入停机报告，阶段或账本提交失败通过 `Err` 返回。
    pub fn run(
        &self,
        ctx: &AutomationContext<'_>,
        frozen: &TidRunFrozen,
    ) -> Result<Arc<StopReport>, WorkflowFailure> {
        // SPEC-LOCK：独立调用者仍由运行器排空失败的槽位。
        let result = self.run_admitted(ctx, frozen);
        if let Err(error) = &result {
            ctx.abort_run(error.code);
        }
        result
    }

    /// SPEC-06/LOCK：按已准入的上下文和冻结配置执行。宿主收到 `Err` 后须按是否已建轮
    /// 调用 [`AutomationContext::abort_with_report`] 或 [`AutomationContext::finish_run`]，
    /// 由同一次停机提供归中回执和保护警告。
    pub fn run_admitted(
        &self,
        ctx: &AutomationContext<'_>,
        frozen: &TidRunFrozen,
    ) -> Result<Arc<StopReport>, WorkflowFailure> {
        ctx.start_run(RunInfo {
            kind: TaskKind::Tid,
            start_point: frozen.config.start,
            loop_mode: frozen.config.loop_mode,
            started_at: (ctx.wall_now_ms)(),
        })?;
        let mut round = 1;
        loop {
            let key = RoundKey::new(ctx.permit.run_id(), round);
            let use_seed_script = round > 1 || frozen.config.start == StartPoint::Script;
            let initial_phase = if use_seed_script {
                Phase::SeedScript
            } else {
                Phase::Capture
            };
            ctx.start_round(
                &key,
                TaskKind::Tid,
                initial_phase,
                RoundFrozen {
                    delay: i64::from(frozen.config.delay),
                    delay_revision: None,
                    strategy: DelayStrategy::Fixed,
                    species: 0,
                    target: None,
                    script_wait_frames: 0,
                    shiny_threshold_sec: None,
                },
            )?;
            let result =
                run_round(ctx, &key, frozen, use_seed_script).unwrap_or_else(RoundEnd::failure);
            // SPEC-13 / SPEC-LOOP: 可恢复的测种失败只在允许重跑测种脚本时计入新一轮。
            if result.can_continue
                && frozen.seed.is_some()
                && allows_next(frozen.config.loop_mode, round)
                && round < u32::MAX
            {
                if let Err(error) = ctx.check() {
                    return finish(ctx, &key, RoundEnd::failure(error));
                }
                ctx.finish_round(&key, result.round_outcome)?;
                round += 1;
            } else {
                return finish(ctx, &key, result);
            }
        }
    }
}

fn run_round(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    frozen: &TidRunFrozen,
    use_seed_script: bool,
) -> Result<RoundEnd, WorkflowFailure> {
    ctx.check()?;
    // SPEC-01: 仅在测种脚本前恢复缩放；首轮直接捕获要保留玩家框选的画面。
    if use_seed_script {
        ctx.phase(key, Phase::SeedScript, "运行 TID 测种脚本")?;
        ctx.recover_zoom()?;
        let script = frozen
            .seed
            .as_ref()
            .ok_or_else(|| WorkflowFailure::script("缺少 TID 重开脚本"))?;
        script.run(ctx, None)?;
    }
    let captured = capture(ctx, key, frozen)?;
    let SeedPair64(first, second) = captured.anchor.state.into();
    ctx.ledger.observe(
        key,
        RoundObservation {
            seed: Some([first, second]),
            ..RoundObservation::default()
        },
    )?;
    ctx.round_updated(key);
    note(
        ctx,
        key,
        TimelineKind::Result,
        format!("TID/SID 测种成功，起点 Adv {}。", captured.anchor.advances),
        BTreeMap::new(),
    )?;

    ctx.phase(key, Phase::Search, "搜索目标 Display TID")?;
    let searched = search_rows(ctx, frozen, &captured)?;
    let total = searched.table.len();
    ctx.ledger.set_tid_rows(key, searched.table)?;
    if (total as u64) < u64::from(frozen.config.range) + 1 {
        note(
            ctx,
            key,
            TimelineKind::Info,
            format!(
                "搜索范围 Adv 0–{}；行表仅预览首块与锁定目标。",
                frozen.config.range
            ),
            BTreeMap::new(),
        )?;
    }
    ctx.sink.on_event(WorkflowEvent::TidRowsPublished {
        key: key.clone(),
        total,
        matches: searched.matches,
    });
    let Some(target) = searched.target else {
        let end = RoundEnd::new(
            StopCode::NoCandidate,
            RoundOutcome::NoCandidate,
            TidOutcome::NoCandidate,
            "未找到可达的 Display TID",
            format!(
                "Adv 0–{} 内没有满足触发 Delay 的目标。",
                frozen.config.range
            ),
            true,
        );
        note(
            ctx,
            key,
            TimelineKind::Result,
            end.detail.clone(),
            BTreeMap::new(),
        )?;
        return Ok(end);
    };
    ctx.ledger.observe(
        key,
        RoundObservation {
            locked_adv: Some(target.adv),
            ..RoundObservation::default()
        },
    )?;
    ctx.round_updated(key);
    let mut counter = captured.counter;
    let naming = wait_and_name(
        ctx,
        key,
        &frozen.naming,
        &target,
        captured.anchor,
        &mut counter,
    );
    ctx.sink.on_event(WorkflowEvent::ProgressCleared {
        run_id: key.run_id.clone(),
    });
    match naming {
        Ok(sample) => complete_naming(ctx, key, target, sample),
        Err(error) => {
            let sample = TimingSample::at(ctx, captured.anchor, &counter);
            if error.code == StopCode::MissedTrigger {
                emit_naming(ctx, key, &target, sample, NamingStatus::SkippedLate);
                let data = [
                    (
                        "实际 Adv".to_owned(),
                        TimelineValue::Number(sample.actual_adv as f64),
                    ),
                    (
                        "最近调度滞后 (ms)".to_owned(),
                        TimelineValue::Number(counter.last_tick_lag() * 1000.0),
                    ),
                    (
                        "最大调度滞后 (ms)".to_owned(),
                        TimelineValue::Number(counter.max_tick_lag() * 1000.0),
                    ),
                ]
                .into();
                note(ctx, key, TimelineKind::Warn, error.message.clone(), data)?;
                let mut end = RoundEnd::failure(error);
                end.evidence = target.evidence();
                end.evidence
                    .push(evidence("实际 Adv", sample.actual_adv.to_string()));
                Ok(end)
            } else {
                if error.code == StopCode::ScriptError {
                    emit_naming(ctx, key, &target, sample, NamingStatus::Failed);
                }
                Err(error)
            }
        }
    }
}

fn capture(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    frozen: &TidRunFrozen,
) -> Result<MunchlaxSeedCapture, WorkflowFailure> {
    ctx.phase(key, Phase::Capture, "TID/SID 测种")?;
    let warn_keepalive = |text: String| {
        ctx.sink.on_log(
            Phase::Capture,
            "tid",
            Some(key),
            AutomationLogLevel::Warn,
            text.clone(),
        );
        let _ = note(ctx, key, TimelineKind::Warn, text, BTreeMap::new());
    };
    // SPEC-13: 单轮只执行一次 64 眨采集并求解，旧 captureRetries 不参与轮次策略。
    // SPEC-18：占锁或接管归中失败时尚未开始测种，没有眨次可报。保留原停机原因并单独告警。
    let lease = ctx.lease_with_warning(|error| {
        warn_keepalive(format!("眨眼保活租约失败：{error}"));
    })?;
    let action = BlinkCapture {
        ctx: ctx.action_context(),
        hub: ctx.frame_hub.as_ref(),
        video_generation: ctx.expected_video_gen,
        template: &frozen.template,
        config: frozen.capture,
        keepalive: Some(&lease),
    };
    let progress = |done| {
        ctx.sink.on_event(WorkflowEvent::CaptureProgress {
            key: key.clone(),
            done,
            total: 64,
            mode: CaptureWireMode::Tid,
        })
    };
    progress(0);
    let _overlay = BlinkOverlayGuard::new(ctx.sink, ctx.expected_video_gen);
    let result = capture_seed_munchlax_64(&action, |event| match event {
        BlinkEvent::Diagnostics {
            skipped_frames,
            ring_overflows,
        } => ctx.sink.on_log(
            Phase::Capture,
            "tid",
            Some(key),
            AutomationLogLevel::Debug,
            format!("眨眼采集跳帧 {skipped_frames}，环溢出 {ring_overflows}"),
        ),
        BlinkEvent::Progress(value) => progress(value.done as u32),
        BlinkEvent::Sample(sample) => {
            ctx.sink
                .on_blink_sample(ctx.expected_video_gen, Some(sample));
        }
        BlinkEvent::KeepAliveFailed { blink, error } => {
            // SPEC-18: 先保留失败眨次和串口原因，再由设备检查决定继续采集或停机。
            if blink == 0 {
                warn_keepalive(format!("采集前唤醒画面失败：{error}"));
            } else {
                warn_keepalive(format!("第 {blink} 眨保活失败：{error}"));
            }
        }
    });
    drop(_overlay);
    // 保活完成后手柄已归中，静默交接。保活中断时由租约收尾确保归中。
    let released = lease.release_neutral();
    ctx.check()?;
    match result {
        Ok(captured) => {
            released?;
            // SPEC-15: 取名成功与否不影响已解出的 Seed，直接同步给工具页。
            ctx.sink
                .on_seed_captured(SeedPair64::from(captured.anchor.state), TaskKind::Tid);
            Ok(captured)
        }
        Err(BlinkActionError::Action(ActionError::Controller(error))) => Err(error.into()),
        Err(BlinkActionError::Action(error @ (ActionError::Cancelled | ActionError::Video(_)))) => {
            Err(error.into())
        }
        Err(error) => {
            released?;
            let detail = format!("TID/SID 测种失败：{error}");
            note(
                ctx,
                key,
                TimelineKind::Warn,
                detail.clone(),
                BTreeMap::new(),
            )?;
            Err(WorkflowFailure::new(StopCode::CaptureExhausted, detail))
        }
    }
}

#[derive(Clone, Copy)]
struct Target {
    display: u32,
    adv: u64,
    trigger: u64,
    trigger_at_sec: f64,
}

impl Target {
    fn evidence(self) -> Vec<EvidenceItem> {
        vec![
            evidence("目标 Display TID", format!("{:06}", self.display)),
            evidence("目标 Adv", self.adv.to_string()),
            evidence("触发 Adv", self.trigger.to_string()),
        ]
    }
}

struct SearchResult {
    table: Arc<TidTable>,
    matches: Vec<u64>,
    target: Option<Target>,
}

fn search_rows(
    ctx: &AutomationContext<'_>,
    frozen: &TidRunFrozen,
    captured: &MunchlaxSeedCapture,
) -> Result<SearchResult, WorkflowFailure> {
    let anchor = captured.anchor;
    let mut schedule = captured.counter;
    let mut columns = TidColumns::default();
    let mut matches = Vec::new();
    let mut target = None;
    let base_wall = (ctx.wall_now_ms)().saturating_sub(
        ((ctx.now_sec() - anchor.measured_at_sec) * 1000.0)
            .max(0.0)
            .round() as u64,
    );
    let end = u64::from(frozen.config.range);
    let delay = u64::from(frozen.config.delay);
    // SPEC-14: 第 64 眨是 Adv=0。按原锚逐拍估算时刻，搜索或求解结束时不重置时钟。
    // SPEC-22: 按 Adv 升序分块搜索并检查取消。超大范围只物化首块和锁定目标，防止行表耗尽内存。
    let full_table = end - anchor.advances < FULL_TABLE_ROW_LIMIT;
    for from in (anchor.advances..=end).step_by(SEARCH_CHUNK as usize) {
        ctx.check()?;
        let count = (end - from + 1).min(SEARCH_CHUNK);
        // SPEC-14/22：逐帧排程和目标池只读数值，按原块边界检查设备并保留完整预览。
        let rows = generate_numeric_ids(
            anchor.state.into(),
            ScanRange {
                initial_adv: from - anchor.advances,
                extra_adv: count - 1,
                offset: 0,
            },
            None,
        )
        .map_err(|err| WorkflowFailure::script(format!("TID 行表生成失败：{err:?}")))?;
        for row in rows {
            let adv = row.advances + anchor.advances;
            let arrive_at = schedule.last_tick_at().unwrap_or(anchor.measured_at_sec);
            let elapsed_ms = ((arrive_at - anchor.measured_at_sec) * 1000.0).round() as i64;
            let matches_pool = frozen.target_pool[row.display_tid as usize];
            if matches_pool
                && target.is_none()
                // SPEC-22: 先剔除扣减 Delay 后早于锚点的目标，再锁定 Adv 最早的目标。
                && let Some(trigger) = adv
                    .checked_sub(delay)
                    .filter(|&trigger| trigger >= anchor.advances)
            {
                // 只在锁定首个候选时计算一次精准触发时间，毫秒显示值不参与门禁。
                let trigger_at_sec = if trigger == adv {
                    arrive_at
                } else {
                    trigger_time(ctx, captured.counter, anchor, trigger)?
                };
                target = Some(Target {
                    display: row.display_tid,
                    adv,
                    trigger,
                    trigger_at_sec,
                });
            }
            if full_table || from == anchor.advances || target.is_some_and(|hit| hit.adv == adv) {
                if matches_pool {
                    matches.try_reserve(1).map_err(WorkflowFailure::script)?;
                    matches.push(adv);
                }
                columns.push(TidRow {
                    adv,
                    tid: row.tid,
                    sid: row.sid,
                    tsv: row.tsv,
                    display: row.display_tid,
                    elapsed_ms: Some(elapsed_ms),
                    arrival_at: Some(base_wall.saturating_add(elapsed_ms as u64)),
                });
            }
            if adv < end {
                let next_tick = schedule.next_tick_at();
                advance(&mut schedule, next_tick)?;
            }
        }
        // SPEC-14/22：稀疏表仅发布首块和最早可达行。填完首块后，更晚的行不会改变
        // 这两项结果，继续扫描可能错过第 64 眨后的触发窗口。全表或尚未命中仍扫至上限。
        if !full_table && target.is_some() {
            break;
        }
    }
    ctx.check()?;
    Ok(SearchResult {
        table: Arc::new(TidTable::new(columns).map_err(WorkflowFailure::script)?),
        matches,
        target,
    })
}

fn trigger_time(
    ctx: &AutomationContext<'_>,
    mut counter: MunchlaxAdvanceCounter,
    anchor: AdvAnchor,
    trigger: u64,
) -> Result<f64, WorkflowFailure> {
    if trigger == anchor.advances {
        return Ok(anchor.measured_at_sec);
    }
    // SPEC-06/14：底层单次 ETA 限制 100,000 帧，远目标分段估算时也要响应取消与设备断开。
    while trigger - counter.current_advances() > 100_000 {
        ctx.check()?;
        let at = counter
            .estimate_target_at(counter.current_advances() + 100_000)
            .ok_or_else(|| WorkflowFailure::script("无法估算小卡比兽触发时刻"))?;
        advance(&mut counter, at)?;
    }
    counter
        .estimate_target_at(trigger)
        .ok_or_else(|| WorkflowFailure::script("无法估算小卡比兽触发时刻"))
}

fn advance(counter: &mut MunchlaxAdvanceCounter, now: f64) -> Result<(), WorkflowFailure> {
    counter
        .advance_to(now)
        .map(|_| ())
        .ok_or_else(|| WorkflowFailure::script("小卡比兽推进时钟无效"))
}

#[derive(Clone, Copy)]
struct TimingSample {
    actual_adv: u64,
    waited_ms: f64,
}

impl TimingSample {
    fn at(
        ctx: &AutomationContext<'_>,
        anchor: AdvAnchor,
        counter: &MunchlaxAdvanceCounter,
    ) -> Self {
        Self {
            actual_adv: counter.current_advances(),
            waited_ms: ((ctx.now_sec() - anchor.measured_at_sec) * 1000.0).max(0.0),
        }
    }
}

fn wait_and_name(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    naming: &FrozenScript,
    target: &Target,
    anchor: AdvAnchor,
    counter: &mut MunchlaxAdvanceCounter,
) -> Result<TimingSample, WorkflowFailure> {
    ctx.phase(key, Phase::WaitTrigger, "等待取名帧")?;
    loop {
        let now = ctx.now_sec();
        let current_adv = check_trigger(ctx, counter, target.trigger)?;
        let eta_ms = (target.trigger_at_sec - now) * 1000.0;
        let progress = Progress {
            key: key.clone(),
            at: (ctx.wall_now_ms)(),
            current_adv,
            base_adv: anchor.advances,
            target_adv: target.adv,
            trigger_adv: target.trigger as i64,
            eta_ms: eta_ms.max(0.0),
            target_eta_ms: None,
            adv_per_sec: None,
        };
        ctx.ledger.set_progress(progress.clone())?;
        ctx.sink
            .on_event(WorkflowEvent::ProgressUpdated { progress });
        if current_adv == target.trigger {
            break;
        }
        ctx.wait_ms((eta_ms.ceil() as u64).clamp(1, WAIT_POLL_MS))?;
    }
    ctx.phase(key, Phase::Naming, "执行取名脚本")?;
    let counter = RefCell::new(counter);
    let mut first = None;
    naming.run_with_checks(
        ctx,
        Some(&mut || {
            // SPEC-14: 解释器准备完成后、申请租约前，以第 64 眨为锚复核同一单调时钟。
            check_trigger(ctx, &mut counter.borrow_mut(), target.trigger)?;
            Ok(())
        }),
        Some(&mut |_| {
            // SPEC-14: 租约交接及首键准备也可能跨 Adv。复核迟到时静默释放归中租约，零按键。
            let now = ctx.now_sec();
            let actual_adv = check_trigger_at(ctx, &mut counter.borrow_mut(), target.trigger, now)
                .map_err(|error| AdapterError {
                    code: if error.code == StopCode::MissedTrigger {
                        "MISSED_TRIGGER"
                    } else {
                        "TID_GATE"
                    }
                    .to_owned(),
                    message: error.message,
                })?;
            first = Some(TimingSample {
                actual_adv,
                waited_ms: ((now - anchor.measured_at_sec) * 1000.0).max(0.0),
            });
            Ok(())
        }),
    )?;
    ctx.check()?;
    first.ok_or_else(|| WorkflowFailure::script("取名脚本未执行任何手柄输入"))
}

fn check_trigger(
    ctx: &AutomationContext<'_>,
    counter: &mut MunchlaxAdvanceCounter,
    trigger: u64,
) -> Result<u64, WorkflowFailure> {
    check_trigger_at(ctx, counter, trigger, ctx.now_sec())
}

fn check_trigger_at(
    ctx: &AutomationContext<'_>,
    counter: &mut MunchlaxAdvanceCounter,
    trigger: u64,
    now: f64,
) -> Result<u64, WorkflowFailure> {
    ctx.check()?;
    advance(counter, now)?;
    let actual = counter.current_advances();
    if actual > trigger {
        return Err(WorkflowFailure::new(
            StopCode::MissedTrigger,
            format!("已超过取名触发帧 {trigger}，实际 Adv {actual}。"),
        ));
    }
    Ok(actual)
}

fn complete_naming(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    target: Target,
    sample: TimingSample,
) -> Result<RoundEnd, WorkflowFailure> {
    // SPEC-24: 取名完成即停在游戏现场，零屏幕校验读帧，交由玩家核对训练家卡片。
    emit_naming(ctx, key, &target, sample, NamingStatus::Done);
    let mut end = RoundEnd::new(
        StopCode::Completed,
        RoundOutcome::Named,
        TidOutcome::Named,
        "取名脚本已执行完毕",
        "请在游戏中核对训练家卡片上的 Display TID。".to_owned(),
        false,
    );
    end.evidence = target.evidence();
    note(
        ctx,
        key,
        TimelineKind::Result,
        end.title.to_owned(),
        BTreeMap::new(),
    )?;
    Ok(end)
}

fn emit_naming(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    target: &Target,
    sample: TimingSample,
    status: NamingStatus,
) {
    ctx.sink.on_event(WorkflowEvent::NamingFinished {
        result: NamingResultWire {
            run_id: key.run_id.clone(),
            round: key.round,
            status,
            target_tid: target.display,
            target_adv: target.adv,
            trigger_adv: target.trigger as i64,
            actual_adv: sample.actual_adv,
            waited_ms: sample.waited_ms,
        },
    });
}

fn note(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    kind: TimelineKind,
    text: String,
    data: BTreeMap<String, TimelineValue>,
) -> Result<(), WorkflowFailure> {
    let id = ctx
        .ledger
        .append_timeline(key, (ctx.wall_now_ms)(), kind, text, data)?;
    if let Some(round) = ctx.ledger.snapshot().active()
        && let Some(item) = round.timeline().find(|item| item.id == id)
    {
        ctx.sink.on_event(WorkflowEvent::TimelineAppended {
            item: item.as_ref().clone(),
        });
    }
    Ok(())
}

fn evidence(label: &str, value: String) -> EvidenceItem {
    EvidenceItem {
        label: label.to_owned(),
        value,
        compare: None,
        tone: Some(EvidenceTone::Neutral),
    }
}

struct RoundEnd {
    code: StopCode,
    round_outcome: RoundOutcome,
    outcome: TidOutcome,
    title: &'static str,
    detail: String,
    can_continue: bool,
    evidence: Vec<EvidenceItem>,
}

impl RoundEnd {
    fn new(
        code: StopCode,
        round_outcome: RoundOutcome,
        outcome: TidOutcome,
        title: &'static str,
        detail: String,
        can_continue: bool,
    ) -> Self {
        Self {
            code,
            round_outcome,
            outcome,
            title,
            detail,
            can_continue,
            evidence: Vec::new(),
        }
    }

    fn failure(error: WorkflowFailure) -> Self {
        let (round, outcome, title, can_continue) = match error.code {
            StopCode::User | StopCode::UserStopped => (
                RoundOutcome::UserStopped,
                TidOutcome::UserStopped,
                "自动 TID 已停止",
                false,
            ),
            StopCode::DeviceLost => (
                RoundOutcome::DeviceLost,
                TidOutcome::DeviceLost,
                "设备连接已中断",
                false,
            ),
            // SPEC-13: 捕获超时或求解失败可交给外层判断是否按轮次重开。
            StopCode::CaptureExhausted => (
                RoundOutcome::CaptureExhausted,
                TidOutcome::CaptureExhausted,
                "TID/SID 测种失败",
                true,
            ),
            StopCode::MissedTrigger => (
                RoundOutcome::MissedTrigger,
                TidOutcome::MissedTrigger,
                "已错过取名触发帧",
                true,
            ),
            _ => (
                RoundOutcome::ScriptError,
                TidOutcome::ScriptError,
                "自动 TID 执行失败",
                false,
            ),
        };
        Self::new(
            error.code,
            round,
            outcome,
            title,
            error.message,
            can_continue,
        )
    }
}

fn finish(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    end: RoundEnd,
) -> Result<Arc<StopReport>, WorkflowFailure> {
    let snapshot = ctx.ledger.snapshot();
    let row = snapshot.active();
    let report = StopReport {
        key: key.clone(),
        phase: row.map_or(Phase::Idle, |row| row.phase),
        code: end.code,
        title: end.title.to_owned(),
        detail: end.detail,
        evidence: end.evidence,
        candidate_ids: Vec::new(),
        suggestions: Vec::new(),
        outcome: Some(end.outcome),
        inputs_stopped: None,
        controller_neutral: None,
        candidate_refs: Vec::new(),
        frame_preserved: row.and_then(|row| row.frame.as_ref()).map(|_| true),
        frame_path: None,
    };
    ctx.finish_run(key, end.round_outcome, report)
}
