use super::*;

#[test]
fn spec11_silent_monitor_wakes_on_child_stop_and_script_deadline() {
    use crate::{hunt::judgment::start_first_timeout, ports::CaptureClock};
    use bdsp_actions::{
        timing::{ActionClock, ActionContext, ActionError, FrameCursor},
        video_hub::FrameWake,
    };
    use std::time::Duration;

    struct Observer<'a> {
        clock: CaptureClock<'a>,
        waiting: mpsc::Sender<()>,
        deadline: &'a AtomicU64,
    }
    impl ActionClock for Observer<'_> {
        fn now_ms(&self) -> u64 {
            // 首段期限一旦写入，让观察线程在该边界复查，期间没有任何新帧。
            match self.deadline.load(Ordering::Acquire) {
                u64::MAX => 0,
                end => end,
            }
        }
        fn sleep(&self, _: Duration) {
            panic!("真实等待应同时订阅帧版本和判闪子令牌");
        }
        fn try_wait_frame(&self, wake: &FrameWake, version: u64, budget: Duration) -> bool {
            assert_eq!(budget, Duration::from_millis(10));
            self.waiting.send(()).unwrap();
            // 放大底层超时，缺失主动通知时必然触发测试失败，避免依赖机器调度精度。
            self.clock
                .try_wait_frame(wake, version, Duration::from_secs(15))
        }
    }

    for stop in [true, false] {
        let h = Harness::new();
        let frames: Arc<dyn FrameHub> = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
        let mut ctx = h.context(&|_, _| unreachable!());
        ctx.frame_hub = &frames;
        ctx.sleeper = None;
        let token = h.permit.cancel_token().child_token();
        let deadline = AtomicU64::new(u64::MAX);
        let (waiting, ready) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let clock = Observer {
            clock: CaptureClock {
                clock: ctx.clock.as_ref(),
                token: &token,
            },
            waiting,
            deadline: &deadline,
        };
        let limit = Duration::from_secs(3);
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut cursor = FrameCursor::new(frames.as_ref(), 1);
                let cancelled = || token.is_cancelled();
                let result =
                    cursor.next_with_deadline(ActionContext::new(&clock, &cancelled), 0, || {
                        deadline.load(Ordering::Acquire)
                    });
                done.send(result.unwrap_err()).unwrap();
            });
            ready.recv_timeout(limit).unwrap();
            if stop {
                token.cancel();
                assert_eq!(
                    finished.recv_timeout(limit).unwrap(),
                    ActionError::Cancelled
                );
                assert!(!h.permit.cancel_token().is_cancelled());
            } else {
                start_first_timeout(&ctx, &deadline);
                assert_eq!(finished.recv_timeout(limit).unwrap(), ActionError::TimedOut);
                assert_eq!(deadline.load(Ordering::Acquire), h.now.now_ms() + 30_000);
            }
        });
    }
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
        fn on_log(
            &self,
            _: Phase,
            _: &'static str,
            _: Option<&RoundKey>,
            _: crate::ports::AutomationLogLevel,
            _: String,
        ) {
        }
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
            // K9：阶段内去重按裁剪像素判断。模拟文字随时钟变化时同步改变一字节输入，
            // 保留首段和第二段的原始时序断言。
            Arc::make_mut(&mut frame.bytes)[0] = if ms >= second {
                2
            } else if ms >= first {
                1
            } else {
                0
            };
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
            FrozenScript::compile(&ScriptBundle::standalone("hit.txt", "A 32000\nB 1")).unwrap(),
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
fn golden_reverse_guard_records_delay_and_retains_frame_without_input() {
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../../test_corpus/scenarios/tid_and_hunt_golden.json"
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
        let expected =
            serde_json::from_value::<Vec<Vec<u32>>>(case["output"]["writtenDelayRounds"].clone())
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
    let engine: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(|_, _| Ok((String::new(), 0.99))));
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
