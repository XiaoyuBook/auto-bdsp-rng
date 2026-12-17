use super::{HuntOcrRegions, HuntRecipe, HuntRound, OCR_MIN_CONFIDENCE, Selection, Terminal};
use crate::{
    ports::{AutomationContext, CaptureClock, WorkflowFailure},
    starter::Judgment,
};
use bdsp_actions::{
    controller_port::SwitchButton,
    ocr_panels::{OcrMissCache, PanelOcr},
    timing::{self, ActionContext, ActionError, DialogStage, FrameCursor},
    video_hub::RectPx,
};
use bdsp_ledger::{EvidenceCompare, EvidenceItem, EvidenceTone, Phase, RoundOutcome};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

pub(super) const DIALOG_TIMEOUT_MS: u64 = 30_000;

impl HuntRound<'_, '_, '_> {
    pub(super) fn with_judgment(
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
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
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
                            stop_hit,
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
                        start_first_timeout(ctx, deadline);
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

    pub(super) fn judge_shiny(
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
        cancel: &arbiter::CancelToken,
    ) -> Result<f64, WorkflowFailure> {
        let engine = ctx
            .ocr
            .ok_or_else(|| WorkflowFailure::script("判闪需要 OCR 引擎"))?;
        let cancelled = || cancel.is_cancelled() || ctx.check().is_err();
        let panel = PanelOcr::new(engine.as_ref(), OCR_MIN_CONFIDENCE, &cancelled)
            .map_err(WorkflowFailure::script)?;
        // SPEC-11：脚本失败只取消本次观察。真实等待订阅子令牌，回放仍由注入的等待器推进。
        let clock = CaptureClock {
            clock: ctx.clock.as_ref(),
            token: cancel,
        };
        let action = if ctx.sleeper.is_some() {
            ActionContext::new(ctx, &cancelled)
        } else {
            ActionContext::new(&clock, &cancelled)
        };
        let mut cursor = FrameCursor::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen);
        let mut window_start = start;
        let mut deadline = start.saturating_add(DIALOG_TIMEOUT_MS);
        let mut times = [0; 2];
        for (i, stage) in [DialogStage::First, DialogStage::Second]
            .into_iter()
            .enumerate()
        {
            let mut miss_cache = OcrMissCache::default();
            loop {
                let cutoff = || {
                    if stage == DialogStage::First
                        && let Some(deadline) = script_deadline
                    {
                        deadline.load(Ordering::Acquire)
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
                    .read_dialog_text_cached(
                        &frame,
                        region,
                        if battle { "battle" } else { "dialog" },
                        &mut miss_cache,
                    )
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
}

// SPEC-11：普通撞闪脚本结束后，即便停帧也要唤醒首段观察者，使新期限立刻生效。
pub(super) fn start_first_timeout(ctx: &AutomationContext<'_>, deadline: &AtomicU64) {
    let now = ctx.action_context().now_ms();
    deadline.store(now.saturating_add(DIALOG_TIMEOUT_MS), Ordering::Release);
    if let Some(wake) = ctx.frame_hub.frame_wake() {
        wake.notify();
    }
}
