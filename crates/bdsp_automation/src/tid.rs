//! 自动 TID 的测种、取名调度与屏幕校验。

use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use bdsp_actions::{
    blink::{
        BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate, MunchlaxSeedCapture, capture_seed_munchlax_64,
    },
    ocr_panels::{PanelOcr, TidOcrStatus},
    timing::{ActionError, FrameCursor},
    video_hub::RectPx,
};
use bdsp_config_store::configs::{LoopMode, StartPoint, TidConfig};
use bdsp_ledger::{
    DelayStrategy, EvidenceItem, EvidenceTone, Phase, Progress, RoundFrozen, RoundKey,
    RoundObservation, RoundOutcome, StopCode, StopReport, TaskKind, TidColumns, TidOutcome, TidRow,
    TidTable, TimelineKind, TimelineValue,
};
use bdsp_rng::{
    blink::AdvAnchor,
    generator::{IdFilter, ScanRange, generate_ids},
    munchlax::MunchlaxAdvanceCounter,
    prng::SeedPair64,
};
use ecs_runtime::AdapterError;

use crate::{
    ports::{
        AutomationContext, CaptureWireMode, NamingResultWire, NamingStatus, RunInfo, WorkflowEvent,
        WorkflowFailure,
    },
    preflight::MAX_TID_RANGE,
    scripts::FrozenScript,
};

const SEARCH_CHUNK: u64 = 8192;
const WAIT_POLL_MS: u64 = 750;
const DISPLAY_TID_COUNT: usize = 1_000_000;

/// 可选屏幕校验的运行级参数，在 `TidRunFrozen::new` 中随脚本一同冻结。
#[derive(Clone, Copy, Debug)]
pub struct TidVerification {
    /// 游戏显示六位 TID 的原图像素框。
    pub region: RectPx,
    /// OCR 置信度下限，范围 `0..=1`。
    pub min_confidence: f64,
    /// 取名脚本结束后等待新帧的预算，单位毫秒。
    pub fresh_frame_timeout_ms: u64,
    /// 反查使用 `trigger_adv` 左右各多少帧，范围 `0..=10000`。
    pub reverse_window: u32,
}

impl TidVerification {
    /// 从已校验的像素区域构造屏幕校验。默认置信度 0.6、新帧等待 1500 毫秒、反查半径 500 帧。
    pub fn new(region: RectPx) -> Self {
        Self {
            region,
            min_confidence: 0.6,
            fresh_frame_timeout_ms: 1_500,
            reverse_window: 500,
        }
    }
}

/// 在 Preparing 阶段一次冻结的 TID 配置和资源。整次运行及后续轮次共享该快照。
#[derive(Clone)]
pub struct TidRunFrozen {
    config: TidConfig,
    template: EyeTemplate,
    capture: BlinkCaptureConfig,
    seed: Option<FrozenScript>,
    naming: FrozenScript,
    verification: Option<TidVerification>,
    target_pool: Vec<bool>,
}

impl TidRunFrozen {
    /// 接管已构建的眼睛模板、捕获参数及已编译脚本。捕获强制使用自动入口。
    /// 循环或脚本起步需要重开脚本。OCR 启用时必须给定验证参数。
    /// 缺资源或参数越界返回 `ScriptError`，且无设备读写。
    pub fn new(
        config: TidConfig,
        template: EyeTemplate,
        mut capture: BlinkCaptureConfig,
        seed: Option<FrozenScript>,
        naming: FrozenScript,
        ocr: Option<TidVerification>,
    ) -> Result<Self, WorkflowFailure> {
        if config.start == StartPoint::Correction
            || config.range > MAX_TID_RANGE
            || config.delay > 1_000_000_000
            || matches!(config.loop_mode, LoopMode::Count { count } if !(1..=9_999).contains(&count))
            || config.capture_retries > 99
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
        if (config.start == StartPoint::Script || allows_next(config.loop_mode, 1))
            && seed.is_none()
        {
            return Err(WorkflowFailure::script("缺少 TID 重开脚本"));
        }
        let verification = if config.ocr_enabled {
            Some(
                ocr.filter(|settings| {
                    settings.region.fits_in(u32::MAX, u32::MAX)
                        && (0.0..=1.0).contains(&settings.min_confidence)
                        && settings.fresh_frame_timeout_ms > 0
                        && settings.reverse_window <= 10_000
                })
                .ok_or_else(|| WorkflowFailure::script("TID 屏幕校验参数无效"))?,
            )
        } else {
            None
        };
        let mut target_pool = vec![false; DISPLAY_TID_COUNT];
        for &target in &config.targets {
            target_pool[target as usize] = true;
        }
        capture.entry = BlinkEntryMode::Automated;
        Ok(Self {
            config,
            template,
            capture,
            seed,
            naming,
            verification,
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
        if frozen.verification.is_some() && ctx.ocr.is_none() {
            ctx.abort_run(StopCode::ScriptError);
            return Err(WorkflowFailure::script("TID 屏幕校验需要可用的 OCR 引擎"));
        }
        if let Err(error) = ctx.start_run(RunInfo {
            kind: TaskKind::Tid,
            start_point: frozen.config.start,
            loop_mode: frozen.config.loop_mode,
            started_at: (ctx.wall_now_ms)(),
        }) {
            ctx.abort_run(error.code);
            return Err(error);
        }
        let mut round = 1;
        loop {
            let key = RoundKey::new(ctx.permit.run_id(), round);
            let use_seed_script = round > 1 || frozen.config.start == StartPoint::Script;
            let initial_phase = if use_seed_script {
                Phase::SeedScript
            } else {
                Phase::Capture
            };
            if let Err(error) = ctx.start_round(
                &key,
                TaskKind::Tid,
                initial_phase,
                RoundFrozen {
                    delay: i64::from(frozen.config.delay),
                    strategy: DelayStrategy::Fixed,
                    species: 0,
                    target: None,
                    script_wait_frames: 0,
                    shiny_threshold_sec: None,
                },
            ) {
                ctx.abort_run(error.code);
                return Err(error);
            }
            let result =
                run_round(ctx, &key, frozen, use_seed_script).unwrap_or_else(RoundEnd::failure);
            if result.can_continue
                && allows_next(frozen.config.loop_mode, round)
                && round < u32::MAX
            {
                if let Err(error) = ctx.check() {
                    return finish(ctx, &key, RoundEnd::failure(error));
                }
                if let Err(error) = ctx.finish_round(&key, result.round_outcome) {
                    ctx.abort_run(error.code);
                    return Err(error);
                }
                round += 1;
            } else {
                return finish(ctx, &key, result);
            }
        }
    }
}

fn allows_next(mode: LoopMode, round: u32) -> bool {
    match mode {
        LoopMode::Once => false,
        LoopMode::Count { count } => round < count,
        LoopMode::Infinite => true,
    }
}

fn run_round(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    frozen: &TidRunFrozen,
    use_seed_script: bool,
) -> Result<RoundEnd, WorkflowFailure> {
    ctx.check()?;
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
        Ok(sample) => verify(ctx, key, frozen, captured.anchor, target, sample),
        Err(error) => {
            let sample = TimingSample::at(ctx, captured.anchor, &counter);
            if error.code == StopCode::MissedTrigger {
                emit_naming(ctx, key, &target, sample, NamingStatus::SkippedLate, None);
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
                    emit_naming(ctx, key, &target, sample, NamingStatus::Failed, None);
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
    for attempt in 0..=frozen.config.capture_retries {
        let lease = ctx.lease()?;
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
        let result = capture_seed_munchlax_64(&action, |event| {
            if let BlinkEvent::Progress(value) = event {
                progress(value.done as u32);
            }
        });
        // 保活完成后手柄已归中，静默交接。若保活中断，租约的 Drop 仍会安全收尾。
        let released = lease.release_neutral();
        ctx.check()?;
        match result {
            Ok(captured) => {
                released?;
                return Ok(captured);
            }
            Err(BlinkActionError::Action(ActionError::Controller(error))) => {
                return Err(error.into());
            }
            Err(BlinkActionError::Action(
                error @ (ActionError::Cancelled | ActionError::Video(_)),
            )) => return Err(error.into()),
            Err(error) => {
                released?;
                let detail = format!("TID/SID 测种第 {} 次失败：{error}", attempt + 1);
                note(
                    ctx,
                    key,
                    TimelineKind::Warn,
                    detail.clone(),
                    BTreeMap::new(),
                )?;
                if attempt == frozen.config.capture_retries {
                    return Err(WorkflowFailure::new(StopCode::CaptureExhausted, detail));
                }
            }
        }
    }
    unreachable!("含首轮在内，至少采集一次")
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
    // 以测种锚点作为 RNG 起点。时刻按顺序累加，每行只计算一个新间隔。
    // 分块检查取消与设备代数，避免极长搜索阻塞停机。
    for from in (anchor.advances..=end).step_by(SEARCH_CHUNK as usize) {
        ctx.check()?;
        let count = (end - from + 1).min(SEARCH_CHUNK);
        let rows = generate_ids(
            anchor.state.into(),
            ScanRange {
                initial_adv: from - anchor.advances,
                extra_adv: count - 1,
                offset: 0,
            },
            IdFilter::default(),
            None,
        )
        .map_err(|err| WorkflowFailure::script(format!("TID 行表生成失败：{err:?}")))?;
        for row in rows {
            let adv = row.advances + anchor.advances;
            let arrive_at = schedule.last_tick_at().unwrap_or(anchor.measured_at_sec);
            let elapsed_ms = ((arrive_at - anchor.measured_at_sec) * 1000.0).round() as i64;
            if frozen.target_pool[row.display_tid as usize] {
                matches.try_reserve(1).map_err(WorkflowFailure::script)?;
                matches.push(adv);
                if target.is_none()
                    && let Some(trigger) = adv
                        .checked_sub(delay)
                        .filter(|&trigger| trigger >= anchor.advances)
                {
                    // 只在锁定首个候选时计算一次精准触发时间，毫秒显示值不参与门禁。
                    let trigger_at_sec = if trigger == adv {
                        arrive_at
                    } else {
                        trigger_time(captured.counter, anchor, trigger)?
                    };
                    target = Some(Target {
                        display: row.display_tid,
                        adv,
                        trigger,
                        trigger_at_sec,
                    });
                }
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
            if adv < end {
                let next_tick = schedule.next_tick_at();
                advance(&mut schedule, next_tick)?;
            }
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
    mut counter: MunchlaxAdvanceCounter,
    anchor: AdvAnchor,
    trigger: u64,
) -> Result<f64, WorkflowFailure> {
    if trigger == anchor.advances {
        return Ok(anchor.measured_at_sec);
    }
    // 底层单次 ETA 限制 100,000 帧，远目标分段估算，保留原运行计数器。
    while trigger - counter.current_advances() > 100_000 {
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
            // 解释器准备完成后、申请租约前重新读单调时钟。
            check_trigger(ctx, &mut counter.borrow_mut(), target.trigger)?;
            Ok(())
        }),
        Some(&mut |_| {
            // 租约交接及首个输入的运行时准备也可能耗时。拒绝时由 LeaseGamepadSink
            // 静默释放已归中的租约，不写首键，也不追加归中报文。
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

fn verify(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    frozen: &TidRunFrozen,
    anchor: AdvAnchor,
    target: Target,
    sample: TimingSample,
) -> Result<RoundEnd, WorkflowFailure> {
    let complete = |title, detail| {
        RoundEnd::new(
            StopCode::Completed,
            RoundOutcome::Named,
            TidOutcome::Named,
            title,
            detail,
            false,
        )
    };
    let Some(settings) = frozen.verification else {
        // 默认不等待、不读取帧，也不调用 OCR，留在游戏现场供人工核对。
        emit_naming(ctx, key, &target, sample, NamingStatus::Done, None);
        let mut end = complete(
            "取名脚本已执行完毕",
            "请在游戏中核对训练家卡片上的 Display TID。".to_owned(),
        );
        end.evidence = target.evidence();
        note(
            ctx,
            key,
            TimelineKind::Result,
            end.title.to_owned(),
            BTreeMap::new(),
        )?;
        return Ok(end);
    };

    let after_ms = ctx.clock.now_ms().saturating_add(1);
    ctx.phase(key, Phase::Ocr, "屏幕校验 Display TID")?;
    let mut cursor = FrameCursor::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen);
    let read = cursor.next(
        ctx.action_context(),
        after_ms,
        after_ms.saturating_add(settings.fresh_frame_timeout_ms),
    );
    ctx.check()?;
    let mut failure = None;
    let status = match read {
        Ok(frame) => {
            let cancelled = || ctx.check().is_err();
            let engine = ctx
                .ocr
                .ok_or_else(|| WorkflowFailure::script("OCR 引擎已不可用"))?;
            match PanelOcr::new(engine.as_ref(), settings.min_confidence, &cancelled)
                .and_then(|panel| panel.read_tid(&frame, settings.region, target.display))
            {
                Ok(status) => status,
                Err(error) => {
                    failure = Some(error.to_string());
                    TidOcrStatus::Unreadable
                }
            }
        }
        Err(error) => {
            failure = Some(error.to_string());
            TidOcrStatus::Unreadable
        }
    };
    ctx.check()?;
    let mut end = match status {
        TidOcrStatus::Verified { observed } => {
            emit_naming(
                ctx,
                key,
                &target,
                sample,
                NamingStatus::Verified,
                Some(observed.clone()),
            );
            let mut end = complete(
                "已验证目标 Display TID",
                format!("屏幕上的 Display TID 为 {observed}。"),
            );
            preserve(ctx, key, &mut end)?;
            end.evidence.push(evidence("屏幕 Display TID", observed));
            end
        }
        TidOcrStatus::Mismatch { observed }
            if observed
                .parse::<usize>()
                .ok()
                .is_some_and(|read| frozen.target_pool.get(read) == Some(&true)) =>
        {
            emit_naming(
                ctx,
                key,
                &target,
                sample,
                NamingStatus::Verified,
                Some(observed.clone()),
            );
            let mut end = complete(
                "已验证目标池命中",
                format!("屏幕上的 Display TID {observed} 在目标池内。"),
            );
            preserve(ctx, key, &mut end)?;
            end.evidence.push(evidence("屏幕 Display TID", observed));
            end
        }
        TidOcrStatus::Mismatch { observed } => mismatch(
            ctx,
            key,
            anchor,
            &target,
            sample,
            observed,
            settings.reverse_window,
        )?,
        TidOcrStatus::Unreadable => {
            emit_naming(ctx, key, &target, sample, NamingStatus::Unreadable, None);
            let mut end = complete(
                "无法确认屏幕 TID，已保留现场请人工核对",
                "请查看游戏中的训练家卡片。".to_owned(),
            );
            end.warning = true;
            if let Some(error) = failure {
                end.evidence.push(evidence("校验失败原因", error));
            }
            preserve(ctx, key, &mut end)?;
            end
        }
    };
    end.evidence.splice(..0, target.evidence());
    note(
        ctx,
        key,
        if end.warning {
            TimelineKind::Warn
        } else {
            TimelineKind::Result
        },
        end.detail.clone(),
        BTreeMap::new(),
    )?;
    Ok(end)
}

fn mismatch(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    anchor: AdvAnchor,
    target: &Target,
    sample: TimingSample,
    observed: String,
    window: u32,
) -> Result<RoundEnd, WorkflowFailure> {
    ctx.phase(key, Phase::Reverse, "反查屏幕 Display TID")?;
    let start = target
        .trigger
        .saturating_sub(u64::from(window))
        .max(anchor.advances);
    let last = target.trigger + u64::from(window);
    let hits = generate_ids(
        anchor.state.into(),
        ScanRange {
            initial_adv: start - anchor.advances,
            extra_adv: last - start,
            offset: 0,
        },
        IdFilter {
            display_tid: observed.parse::<u32>().ok(),
            ..IdFilter::default()
        },
        None,
    )
    .map_err(|error| WorkflowFailure::script(format!("TID 反查失败：{error:?}")))?;
    ctx.check()?;
    let advances = hits
        .iter()
        .map(|row| (row.advances + anchor.advances).to_string())
        .collect::<Vec<_>>();
    let hit_text = if advances.is_empty() {
        "窗口内没有匹配帧".to_owned()
    } else {
        advances.join("、")
    };
    note(
        ctx,
        key,
        TimelineKind::Result,
        format!("屏幕 TID {observed}，Adv {start}–{last} 反查：{hit_text}。"),
        [
            (
                "实测 Display TID".to_owned(),
                TimelineValue::Text(observed.clone()),
            ),
            ("匹配 Adv".to_owned(), TimelineValue::Text(hit_text.clone())),
        ]
        .into(),
    )?;
    if let [hit] = hits.as_slice() {
        ctx.ledger.observe(
            key,
            RoundObservation {
                actual_delay: Some((hit.advances + anchor.advances) as i64 - target.trigger as i64),
                ..RoundObservation::default()
            },
        )?;
        ctx.round_updated(key);
    }
    emit_naming(
        ctx,
        key,
        target,
        sample,
        NamingStatus::Mismatch,
        Some(observed.clone()),
    );
    let mut end = RoundEnd::new(
        StopCode::NoCandidate,
        RoundOutcome::Missed,
        TidOutcome::NoCandidate,
        "取名后的 Display TID 未命中",
        format!("期望 {:06}，实测 {observed}。", target.display),
        true,
    );
    end.warning = true;
    end.evidence.push(evidence("屏幕 Display TID", observed));
    end.evidence.push(evidence("反查 Adv", hit_text));
    Ok(end)
}

fn preserve(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    end: &mut RoundEnd,
) -> Result<(), WorkflowFailure> {
    match ctx.preserve_frame(key) {
        Ok(()) => {}
        Err(error) => {
            // 没有可保存的帧时仍停机。设备代数或取消变更优先由上下文判定。
            ctx.check()?;
            end.warning = true;
            end.evidence.push(evidence("现场截图", error.message));
            end.detail
                .push_str(" 未取得可保存的画面，游戏停在当前现场。");
        }
    }
    Ok(())
}

fn emit_naming(
    ctx: &AutomationContext<'_>,
    key: &RoundKey,
    target: &Target,
    sample: TimingSample,
    status: NamingStatus,
    verified_tid: Option<String>,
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
            verified_tid,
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
    warning: bool,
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
            warning: false,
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
            StopCode::CaptureExhausted => (
                RoundOutcome::CaptureExhausted,
                TidOutcome::CaptureExhausted,
                "TID/SID 测种次数已耗尽",
                false,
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
