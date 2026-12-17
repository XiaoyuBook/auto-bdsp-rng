use super::*;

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
            let base_group = run.prepared.first_round.target.as_ref().unwrap().groups[0].clone();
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
fn spec07_and_21_chunked_parallel_columns_match_sequential_from_rows() {
    use super::super::candidate::candidate_row;
    use super::super::search::build_candidate_columns;
    use bdsp_ledger::{CandidateColumns, CandidateSource, CandidateTable};
    use bdsp_rng::generator::StaticRow;

    // 覆盖单行、块边界（8,191 / 8,192 / 8,193）与多块（40,000 行）及同步/非同步混合来源。
    for count in [1usize, 8_191, 8_192, 8_193, 40_000] {
        let mut state = (count as u32).wrapping_mul(1_664_525).wrapping_add(17);
        let mut next_u32 = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state
        };
        let mut rows = Vec::with_capacity(count);
        let mut display = Vec::with_capacity(count);
        for i in 0..count {
            let v = next_u32();
            let lead = if i % 3 == 0 {
                Lead::Synchronize((v % 25) as u8)
            } else {
                Lead::None
            };
            let adv = i as u64 * 2 + u64::from(v & 1);
            rows.push(StaticRow {
                advances: adv,
                species: 493,
                level: 70,
                ec: v,
                pid: v.rotate_left(7),
                sidtid: 0,
                shiny: (v % 3) as u8,
                nature: (v % 25) as u8,
                characteristic: (v % 30) as u8,
                ivs: [
                    (v & 31) as u8,
                    ((v >> 5) & 31) as u8,
                    ((v >> 10) & 31) as u8,
                    ((v >> 15) & 31) as u8,
                    ((v >> 20) & 31) as u8,
                    ((v >> 25) & 31) as u8,
                ],
                stats: [100; 6],
                ability: (v % 3) as u8,
                gender: (v % 3) as u8,
                height: (v & 255) as u8,
                weight: ((v >> 8) & 255) as u8,
                matched_groups: [(v % 4) as usize].into_iter().collect(),
            });
            display.push((i, adv, lead, None));
        }

        let snapshot_id = "run:7:1";
        let expected = CandidateTable::new(CandidateColumns::from_rows(
            rows.iter().zip(&display).map(|(row, &(_, _, lead, _))| {
                candidate_row(
                    row,
                    7,
                    snapshot_id,
                    lead,
                    CandidateSource::Normal,
                    None,
                    false,
                )
            }),
        ))
        .unwrap();
        let actual =
            CandidateTable::new(build_candidate_columns(&mut rows, &display, 7, snapshot_id))
                .unwrap();

        assert_eq!(actual.table().len(), expected.table().len());
        for i in 0..count {
            assert_eq!(
                actual.table().row(i),
                expected.table().row(i),
                "count={count} index={i}"
            );
        }
        assert!(rows.iter().all(|row| row.matched_groups.is_empty()));
    }
}

#[test]
fn prop_lazy_candidate_columns_match_legacy_serialization_and_lookup() {
    use bdsp_ledger::{CandidateColumns, CandidateTable, Gender, Shiny};
    use bdsp_rng::{
        generator::StaticRow,
        species::{CHARACTERISTICS, NATURES},
    };

    // 旧版 candidate_row 的逐字段 format! 参考实现，用于逐字节对照序列化与查询。
    fn legacy_candidate_row(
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
            matched_groups: Some(row.matched_groups.iter().map(|g| g as u32).collect()),
        }
    }

    let mut state = 0xC1_0001_5EED_u64;
    let mut next_u64 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        state
    };

    for (round, snapshot_id, count) in [
        (1u32, "run:1:1", 64usize),
        (42u32, "run:42:3", 128usize),
    ] {
        let mut legacy_rows = Vec::with_capacity(count);
        let mut lazy_columns = CandidateColumns::with_capacity(count);
        for i in 0..count {
            let v = next_u64();
            let adv = (i as u64) * 2 + (v & 1);
            let lead = if (v >> 3) & 1 == 0 {
                Lead::None
            } else {
                Lead::Synchronize((v % 25) as u8)
            };
            let locked = (v >> 7) & 7 == 0;
            let reachable = match (v >> 11) % 3 {
                0 => None,
                1 => Some(true),
                _ => Some(false),
            };
            let group_count = ((v >> 15) % 4) as usize;
            let matched_groups = (0..group_count)
                .map(|g| ((v >> (18 + g * 2)) % 6) as usize)
                .collect();
            let static_row = StaticRow {
                advances: adv,
                ec: v as u32,
                sidtid: 0,
                pid: (v >> 32) as u32,
                species: (387 + (v % 107)) as u16,
                level: 70,
                shiny: (v % 3) as u8,
                nature: (v % 25) as u8,
                characteristic: ((v >> 4) % 30) as u8,
                ivs: [
                    (v & 31) as u8,
                    ((v >> 5) & 31) as u8,
                    ((v >> 10) & 31) as u8,
                    ((v >> 15) & 31) as u8,
                    ((v >> 20) & 31) as u8,
                    ((v >> 25) & 31) as u8,
                ],
                stats: [100; 6],
                ability: (v % 3) as u8,
                gender: (v % 3) as u8,
                height: (v & 255) as u8,
                weight: ((v >> 8) & 255) as u8,
                matched_groups,
            };
            legacy_rows.push(legacy_candidate_row(
                &static_row,
                round,
                snapshot_id,
                lead,
                CandidateSource::Normal,
                reachable,
                locked,
            ));
            lazy_columns.push_search_row(
                super::super::candidate::search_candidate_row(
                    &static_row,
                    round,
                    snapshot_id,
                    lead,
                    CandidateSource::Normal,
                    reachable,
                    locked,
                ),
                Some(static_row.matched_groups.iter().map(|g| g as u32)),
            );
        }

        let legacy_table =
            CandidateTable::new(CandidateColumns::from_rows(legacy_rows.clone())).unwrap();
        let lazy_table = CandidateTable::new(lazy_columns).unwrap();

        for i in 0..count {
            let left = serde_json::to_string(&lazy_table.table().row(i).unwrap()).unwrap();
            let right = serde_json::to_string(&legacy_rows[i]).unwrap();
            assert_eq!(left, right, "round={round} index={i}");
        }

        for row in &legacy_rows {
            assert_eq!(
                lazy_table.find_id(&row.id),
                legacy_table.find_id(&row.id),
                "find_id({})",
                row.id
            );
            assert_eq!(
                lazy_table.find_row(Some(snapshot_id), &row.id),
                legacy_table.find_row(Some(snapshot_id), &row.id)
            );
            assert_eq!(
                lazy_table.find_row(None, &row.id),
                legacy_table.find_row(None, &row.id)
            );
        }
        for missing in [
            format!("{round}:99999999"),
            format!("{round}:99999999:sync"),
            format!("{}:0", round + 1),
            "not-an-id".into(),
            String::new(),
        ] {
            assert_eq!(lazy_table.find_id(&missing), None);
            assert_eq!(lazy_table.find_row(Some(snapshot_id), &missing), None);
        }
    }
}

#[test]
fn spec09_merge_sorted_by_adv_matches_stable_sort_with_ties() {
    use super::super::search::merge_sorted_by_adv;
    use bdsp_rng::Xorshift128;

    let mut rng = Xorshift128::new(SeedPair64(0x1357_2468_9ace_bdf0, 0x2468_1357_feca_db90));
    // 固定边界用例：空表、单元素、全同 Adv、交错同 Adv。
    let fixed: Vec<(Vec<(u64, u8, u32)>, Vec<(u64, u8, u32)>)> = vec![
        (vec![], vec![]),
        (vec![(0, 0, 1)], vec![]),
        (vec![], vec![(0, 1, 2)]),
        (
            vec![(5, 0, 1), (5, 0, 2), (10, 0, 3)],
            vec![(5, 1, 4), (5, 1, 5), (10, 1, 6)],
        ),
    ];
    let mut cases = fixed;
    for _ in 0..200 {
        let len_a = (rng.next_u32() % 64) as usize;
        let len_b = (rng.next_u32() % 64) as usize;
        let mut a = Vec::with_capacity(len_a);
        let mut b = Vec::with_capacity(len_b);
        let mut adv_a = 0u64;
        for i in 0..len_a {
            // 高概率产生相同 Adv，充分验证稳定次序。
            adv_a += u64::from(rng.next_u32() % 3);
            a.push((adv_a, 0u8, i as u32));
        }
        let mut adv_b = 0u64;
        for i in 0..len_b {
            adv_b += u64::from(rng.next_u32() % 3);
            b.push((adv_b, 1u8, i as u32));
        }
        cases.push((a, b));
    }

    for (primary, secondary) in cases {
        let mut expected = primary.clone();
        expected.extend(secondary.iter().copied());
        expected.sort_by_key(|&(adv, _, _)| adv);
        let actual = merge_sorted_by_adv(primary, secondary, |&(adv, _, _)| adv);
        assert_eq!(actual, expected);
    }
}

#[test]
fn spec21_lightweight_key_scan_matches_full_scan_and_residues() {
    use bdsp_ledger::{AbilityFilter, GenderFilter, ShinyFilter, TargetFilter};
    use bdsp_rng::Xorshift128;

    let mut rng = Xorshift128::new(SeedPair64(0xfeed_face_0123_4567, 0x89ab_cdef_7654_3210));
    for case in 0..12 {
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
        run.config.range = 511;
        run.prepared.first_round.delay = 0;
        let dual_sync = case % 2 == 1;
        run.sync_lead = dual_sync.then(|| Lead::Synchronize((rng.next_u32() % 25) as u8));

        let group_count = 1 + (rng.next_u32() % 4) as usize;
        let mut groups = Vec::with_capacity(group_count);
        for g in 0..group_count {
            let mut f = TargetFilter {
                shiny: Some(match rng.next_u32() % 4 {
                    0 => ShinyFilter::Any,
                    1 => ShinyFilter::None,
                    2 => ShinyFilter::Either,
                    _ => ShinyFilter::Any,
                }),
                ..TargetFilter::default()
            };
            if dual_sync && g == 0 {
                // 启用体型筛选以触发同步双表。
                f.height = Some([0, 200]);
            } else if rng.next_u32() % 2 == 0 {
                f.height = Some([10, 240]);
            }
            if rng.next_u32() % 3 == 0 {
                f.natures = vec![NATURES[(rng.next_u32() % 25) as usize].into()];
            }
            if rng.next_u32() % 3 == 0 {
                f.ability = Some(AbilityFilter::Index((rng.next_u32() % 2) as u8));
            }
            if rng.next_u32() % 3 == 0 {
                f.gender = Some(match rng.next_u32() % 3 {
                    0 => GenderFilter::Male,
                    1 => GenderFilter::Female,
                    _ => GenderFilter::Any,
                });
            }
            if rng.next_u32() % 3 == 0 {
                f.iv_min = Some([5, 0, 0, 0, 0, 0]);
            }
            groups.push(f);
        }
        run.prepared.first_round.target.as_mut().unwrap().groups = groups;

        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(
            u64::from(rng.next_u32()) << 32 | u64::from(rng.next_u32()),
            u64::from(rng.next_u32()) << 32 | u64::from(rng.next_u32()),
        );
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
        let full_chunk = round.scan_search_chunk(&position, &batch, 0, 511).unwrap();
        let full_keys: Vec<_> = full_chunk
            .iter()
            .map(|(row, lead)| (row.advances as u32, *lead, row.pid, row.ec))
            .collect();
        let light_keys = round
            .scan_search_keys_chunk(&position, &batch, 0, 511)
            .unwrap();
        assert_eq!(light_keys, full_keys, "case={case} dual_sync={dual_sync}");

        // 核对任意步长下的余数统计与完整扫描一致。
        for step in [1usize, 2, 3, 7] {
            let mut full_res = vec![0u16; step];
            for &(adv, _, _, _) in &full_keys {
                full_res[(u64::from(adv) % step as u64) as usize] += 1;
            }
            let mut light_res = vec![0u16; step];
            for &(adv, _, _, _) in &light_keys {
                light_res[(u64::from(adv) % step as u64) as usize] += 1;
            }
            assert_eq!(light_res, full_res, "case={case} step={step}");
        }
    }
}
