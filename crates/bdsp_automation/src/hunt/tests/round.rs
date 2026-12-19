use super::*;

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
fn detrec_warmup_cancel_and_disconnect_keep_terminal_reason() {
    use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};

    for disconnect in [false, true] {
        let h = Harness::new();
        let (entered, ready) = mpsc::channel();
        let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::fixed("", 0.99).with_warmup(
            move |cancelled| {
                entered.send(()).unwrap();
                while !cancelled() {
                    thread::yield_now();
                }
                Err(bdsp_actions::vision_ops::ocr::OcrError::Cancelled)
            },
        ));
        let mut ctx = h.context(&|_, _| {});
        ctx.ocr = Some(&ocr);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        run.prepared.first_round.shiny_threshold_sec = Some(5.0);
        let token = h.permit.cancel_token();
        let controller = h.controller.clone();
        let signal = thread::spawn(move || {
            ready.recv().unwrap();
            if disconnect {
                controller.disconnect();
            } else {
                token.cancel();
            }
        });
        let report = HuntRunner::new(run, &Provider::default())
            .run(&ctx)
            .unwrap();
        signal.join().unwrap();
        assert_eq!(
            report.code,
            if disconnect {
                StopCode::DeviceLost
            } else {
                StopCode::UserStopped
            }
        );
        assert!(report.outcome.is_none());
    }
}

#[test]
fn detrec_cancelled_error_is_not_reported_as_script_error() {
    use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine, OcrError};

    let h = Harness::new();
    let ocr: Arc<dyn OcrEngine> =
        Arc::new(MockOcrEngine::fixed("", 0.99).with_warmup(|_| Err(OcrError::Cancelled)));
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let mut ctx = h.context(&sleep);
    ctx.ocr = Some(&ocr);
    let mut run = fixture_run(
        ctx.expected_video_gen,
        ctx.expected_controller_gen,
        LoopMode::Once,
    );
    run.prepared.first_round.shiny_threshold_sec = Some(5.0);
    let report = HuntRunner::new(run, &Provider::default())
        .run(&ctx)
        .unwrap();
    assert_eq!(report.code, StopCode::UserStopped);
    assert!(report.outcome.is_none());
}

#[test]
fn second_round_validation_error_skips_detrec_warmup() {
    struct ProviderWithError;
    impl RoundConfigProvider for ProviderWithError {
        fn latest_round_params(&self, _: u16, _: bool) -> Result<RoundFrozen, WorkflowFailure> {
            Err(WorkflowFailure::script("第二轮参数校验失败"))
        }
        fn record_delay_sample(
            &self,
            _: u16,
            _: bool,
            _: Vec<u32>,
        ) -> Result<(u32, u64), WorkflowFailure> {
            unreachable!()
        }
    }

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
    run.config.transition_reserve = 11;
    run.config.range = 1474;
    run.config.max_wait = 1474;
    run.prepared.transition = Some(run.prepared.seed.clone());
    run.prepared.first_round.delay = 1454;
    for (slot, key) in [("seed", "ZL 1"), ("transition", "B 1")] {
        run.prepared.scripts.insert(
            slot.into(),
            FrozenScript::compile(&ScriptBundle::standalone(slot, key)).unwrap(),
        );
    }
    let report = HuntRunner::new(run, &ProviderWithError).run(&ctx).unwrap();
    assert_eq!(report.code, StopCode::ScriptError);
    assert_eq!(report.key.round, 2);
    assert!(report.detail.contains("第二轮参数校验失败"));
}

#[test]
fn managed_frozen_threshold_warms_before_the_first_input() {
    use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let h = Harness::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::fixed("", 0.99).with_warmup(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }));
    let ctx = h.context(&|_, _| {});
    let run = fixture_run(
        ctx.expected_video_gen,
        ctx.expected_controller_gen,
        LoopMode::Once,
    );
    let provider = Provider::default();
    let runner = HuntRunner::new(run, &provider);
    let frozen = frozen_round(1452);
    runner.warm_up_det_rec(&ctx, &frozen).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let mut frozen = frozen;
    frozen.shiny_threshold_sec = Some(5.0);
    let mut ctx = ctx;
    ctx.ocr = Some(&ocr);
    runner.warm_up_det_rec(&ctx, &frozen).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn dynamic_second_round_threshold_warms_only_the_second_round() {
    use bdsp_actions::vision_ops::ocr::{MockOcrEngine, OcrEngine};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SecondRoundProvider {
        transport: MockEasyConTransport,
        reports_before_round: Arc<AtomicUsize>,
    }
    impl RoundConfigProvider for SecondRoundProvider {
        fn latest_round_params(&self, _: u16, _: bool) -> Result<RoundFrozen, WorkflowFailure> {
            self.reports_before_round
                .store(self.transport.reports().len(), Ordering::Relaxed);
            let mut frozen = frozen_round(1452);
            frozen.shiny_threshold_sec = Some(5.0);
            Ok(frozen)
        }

        fn record_delay_sample(
            &self,
            _: u16,
            _: bool,
            _: Vec<u32>,
        ) -> Result<(u32, u64), WorkflowFailure> {
            unreachable!()
        }
    }

    let h = Harness::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let transport = h.transport.clone();
    let reports_before_round = Arc::new(AtomicUsize::new(0));
    let baseline = reports_before_round.clone();
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::fixed("", 0.99).with_warmup(move |_| {
        assert_eq!(transport.reports().len(), baseline.load(Ordering::Relaxed));
        seen.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }));
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let mut ctx = h.context(&sleep);
    ctx.ocr = Some(&ocr);
    let mut run = fixture_run(
        ctx.expected_video_gen,
        ctx.expected_controller_gen,
        LoopMode::Count { count: 2 },
    );
    run.prepared.first_round.shiny_threshold_sec = Some(0.0);
    let provider = SecondRoundProvider {
        transport: h.transport.clone(),
        reports_before_round,
    };
    let report = HuntRunner::new(run, &provider).run(&ctx).unwrap();
    assert_eq!(report.key.round, 2);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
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
            bytes: vec![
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
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../../test_corpus/rng/blink_40_seed.json"
    ))
    .unwrap();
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
        if let Some((this_round, Phase::Capture)) = capture.filter(|(r, _)| replay_capture(*r)) {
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
                        WorkflowEvent::PhaseChanged { key, phase, .. } => Some((key.round, *phase)),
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
                        WorkflowEvent::PhaseChanged { key, phase, .. } => Some((key.round, *phase)),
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
                WorkflowEvent::CaptureProgress { done, total, .. } if done == total => Some(*total),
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
        if !timeout {
            let ocr = events
                .iter()
                .position(|event| {
                    matches!(
                        event,
                        WorkflowEvent::PhaseChanged {
                            phase: Phase::Ocr,
                            ..
                        }
                    )
                })
                .unwrap();
            let next_action = events
                .iter()
                .enumerate()
                .skip(ocr + 1)
                .find_map(|(index, event)| match event {
                    WorkflowEvent::PhaseChanged {
                        phase: Phase::Escape | Phase::Reverse,
                        ..
                    } => Some(index),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                events[ocr..next_action]
                    .iter()
                    .filter(|event| matches!(event, WorkflowEvent::ProgressCleared { .. }))
                    .count(),
                1
            );
        }
        for progress in events.iter().filter_map(|event| match event {
            WorkflowEvent::ProgressUpdated { progress } => Some(progress),
            _ => None,
        }) {
            assert!(
                progress
                    .target_eta_ms
                    .is_some_and(|target_eta| { target_eta + 1e-6 >= progress.eta_ms })
            );
        }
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
fn custom_missed_hit_clears_progress_before_research() {
    // SPEC-07/11：撞闪脚本在触发帧前已无法满足固定闪帧时，landed=false 也必须清空进度。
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
    run.config.range = 0;
    run.prepared.first_round.delay = 0;
    run.prepared.first_round.script_wait_frames = 0;
    run.prepared.scripts.insert(
        "shiny".into(),
        FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "_闪帧 = 60\nA 1")).unwrap(),
    );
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
    assert!(matches!(flow, RoundFlow::Next(_) | RoundFlow::Stop(_)));
    let events = h.sink.0.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, WorkflowEvent::ProgressCleared { .. }))
    );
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
