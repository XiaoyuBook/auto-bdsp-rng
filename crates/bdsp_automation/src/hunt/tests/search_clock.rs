use super::*;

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
            if armed.load(Ordering::Relaxed) && checks.fetch_add(1, Ordering::Relaxed) == last_chunk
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
                                    AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => {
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
#[ignore = "Release 自动定点初扫和锁帧基准"]
fn bench_hunt_search() {
    use std::time::{Duration, Instant};

    // SPEC-07/21：从零时刻搜索并锁帧，测量实际 16,384 帧分块及发布候选快照的总成本。
    let position = search_origin(SeedPair64(0x123456789abcdef0, 0x1111111122222222), 0);
    for frames in [100_000, 1_000_000, 10_000_000] {
        let sample = || {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let provider = Provider::default();
            let mut run = dense_run(&ctx, frames - 1);
            let target = run.prepared.first_round.target.as_mut().unwrap();
            target.groups[0].shiny = Some(ShinyFilter::Either);
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let start = Instant::now();
            let (selection, count) = round
                .search(&position, None, SearchSnapshotKind::Initial)
                .unwrap();
            let elapsed = start.elapsed();
            (elapsed, selection.unwrap().candidate.adv, count)
        };
        let (_, first, expected) = sample();
        let mut times = [Duration::ZERO; 9];
        for time in &mut times {
            let (elapsed, adv, count) = sample();
            assert_eq!((adv, count), (first, expected));
            *time = elapsed;
        }
        times.sort_unstable();
        println!(
            "hunt_search frames={frames} hits={expected} median={:?} max={:?} n={}",
            times[times.len() / 2],
            times.last().unwrap(),
            times.len()
        );
    }
}

#[test]
#[ignore = "Release 反查发布二十万行基准"]
fn bench_apply_reverse() {
    use std::time::{Duration, Instant};

    let h = Harness::new();
    let ctx = h.context(&|_, _| {});
    let provider = Provider::default();
    let mut run = dense_run(&ctx, MAX_CANDIDATES as u32 - 1);
    run.prepared.first_round.delay = 72;
    let runner = HuntRunner::new(run, &provider);
    let key = RoundKey::new(ctx.permit.run_id(), 1);
    let mut round = start_search(&runner, &ctx, &key);
    let position = search_origin(SeedPair64(1, 2), 0);
    let (selection, _) = round
        .search(&position, None, SearchSnapshotKind::Initial)
        .unwrap();
    let selection = selection.unwrap();
    let snapshot = h.ledger.snapshot();
    let original = snapshot.round(&key).unwrap().candidates.as_ref().unwrap();
    assert_eq!(original.table().len(), MAX_CANDIDATES);
    let range = ScanRange {
        initial_adv: selection.candidate.adv,
        ..Default::default()
    };
    let hit = generate_static(&round.request(position.seed, range, Lead::None), &[], None).unwrap();
    assert_eq!(hit[0].shiny, 0);

    // SPEC-19/21：每次从同一已锁定表开始，空反查和同帧唯一命中分开测。还原快照在计时外。
    for hits in [&hit[..0], &hit[..]] {
        let sample = |reference| {
            h.ledger
                .set_candidates(&key, round.snapshot_id.clone(), original.clone())
                .unwrap();
            h.ledger.set_reverse(&key, None).unwrap();
            let start = Instant::now();
            let terminal = if reference {
                round.apply_reverse_reference(&selection, hits)
            } else {
                round.apply_reverse(&selection, hits)
            }
            .unwrap();
            let elapsed = start.elapsed();
            assert!(terminal.is_none());
            let snapshot = h.ledger.snapshot();
            let view = snapshot.round(&key).unwrap();
            let table = view.candidates.as_ref().unwrap().table();
            assert_eq!(table.len(), MAX_CANDIDATES + hits.len());
            assert_eq!(view.reverse.as_ref().unwrap().candidates.len(), hits.len());
            assert_eq!(table.row(72).unwrap(), selection.candidate);
            elapsed
        };
        sample(true);
        sample(false);
        let mut old = [Duration::ZERO; 7];
        let mut times = [Duration::ZERO; 7];
        for i in 0..times.len() {
            if i % 2 == 0 {
                old[i] = sample(true);
                times[i] = sample(false);
            } else {
                times[i] = sample(false);
                old[i] = sample(true);
            }
        }
        old.sort_unstable();
        times.sort_unstable();
        println!(
            "apply_reverse rows={MAX_CANDIDATES} hits={} old median={:?} max={:?} new median={:?} max={:?} n={} speedup={:.2}x",
            hits.len(),
            old[old.len() / 2],
            old.last().unwrap(),
            times[times.len() / 2],
            times.last().unwrap(),
            times.len(),
            old[old.len() / 2].as_secs_f64() / times[times.len() / 2].as_secs_f64()
        );
    }
}

#[test]
fn spec19_reverse_matches_original_rows_evidence_delay_and_stop() {
    use serde_json::json;

    // 两套隔离账本使用同一个键，逐项比较候选、反查面板、回执事件顺序、停机报告与现场。
    for count in [0, 7, 64, 257] {
        for (hits, shiny) in [(0, 0), (1, 0), (1, 1), (1, 2), (2, 1), (4, 0)] {
            let run = |reference| {
                let h = Harness::new();
                let ctx = h.context(&|_, _| {});
                let provider = Provider::default();
                let mut run = dense_run(&ctx, count);
                run.prepared.first_round.delay = 4;
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new("reverse", 1);
                let mut round = start_search(&runner, &ctx, &key);
                let position = search_origin(SeedPair64(1 + u64::from(count), 2), 0);
                let selection = if count == 0 {
                    round.begin_search_snapshot();
                    Selection {
                        candidate: test_candidate(&round, position.seed),
                        trigger: 0,
                    }
                } else {
                    round
                        .search(&position, None, SearchSnapshotKind::Initial)
                        .unwrap()
                        .0
                        .unwrap()
                };
                let snapshot = h.ledger.snapshot();
                let original = snapshot.round(&key).unwrap();
                let range = ScanRange {
                    initial_adv: selection.candidate.adv,
                    extra_adv: 3,
                    offset: 0,
                };
                let mut rows =
                    generate_static(&round.request(position.seed, range, Lead::None), &[], None)
                        .unwrap();
                rows[0].shiny = shiny;
                h.sink.0.lock().unwrap().clear();
                let terminal = if reference {
                    round.apply_reverse_reference(&selection, &rows[..hits])
                } else {
                    round.apply_reverse(&selection, &rows[..hits])
                }
                .unwrap();
                let snapshot = h.ledger.snapshot();
                let view = snapshot.round(&key).unwrap();
                let candidates = view
                    .candidates
                    .as_ref()
                    .map(|search| search.table().rows().collect::<Vec<_>>());
                if let Some(search) = &original.candidates {
                    if hits == 0 {
                        assert!(Arc::ptr_eq(search, view.candidates.as_ref().unwrap()));
                    } else {
                        let added = &candidates.as_ref().unwrap()[search.table().len()];
                        assert_eq!(added.adv, selection.candidate.adv);
                        assert_ne!(added.id, selection.candidate.id);
                    }
                }
                let events = h
                    .sink
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|event| match event {
                        WorkflowEvent::DelayEstimateChanged {
                            species,
                            starter,
                            next_estimate,
                            delay_revision,
                            reason,
                        } => json!([species, starter, next_estimate, delay_revision, reason]),
                        WorkflowEvent::RoundUpdated { summary } => json!(summary.as_ref()),
                        _ => panic!("意外反查事件 {event:?}"),
                    })
                    .collect::<Vec<_>>();
                let delays = provider.samples.lock().unwrap().clone();
                (
                    candidates,
                    view.reverse.clone(),
                    view.summary.clone(),
                    events,
                    delays,
                    terminal.map(|t| t.report(key.clone(), Phase::Reverse)),
                    view.frame.as_ref().map(|frame| frame.png().to_vec()),
                    h.transport.reports(),
                )
            };
            assert_eq!(run(false), run(true), "{count} {hits} {shiny}");
        }
    }
}

#[test]
fn spec21_compacted_display_keeps_original_order_and_every_field() {
    // SPEC-07/09/21：稀疏表、单块末端、展示边界、同帧两来源、超展示的优先行与补生成。
    for (last, both, after, sparse) in [
        (0, false, None, false),
        (16_383, true, None, false),
        (16_384, false, Some(16_383), false),
        (200_003, false, Some(4096), true),
        (199_999, false, None, false),
        (216_384, false, Some(20_000), false),
        (100_031, true, Some(31), false),
    ] {
        let run = |reference| {
            let h = Harness::new();
            let ctx = h.context(&|_, _| {});
            let provider = Provider::default();
            let mut run = dense_run(&ctx, last);
            let groups = &mut run.prepared.first_round.target.as_mut().unwrap().groups;
            if both {
                run.sync_lead = Some(Lead::Synchronize(5));
                groups[0].height = Some([0, 254]);
                let mut high = groups[0].clone();
                high.height = Some([255, 255]);
                groups.push(high);
            }
            if sparse {
                groups[0].shiny = Some(ShinyFilter::Either);
            }
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new("display", 1);
            let mut round = start_search(&runner, &ctx, &key);
            let position = search_origin(SeedPair64(4, 68), 0);
            round.locked_target = Some((u64::from(last), SyncSource::NoSync));
            let batch = if reference {
                round.prepare_search_reference(&position, after)
            } else {
                round.prepare_search(&position, after)
            }
            .unwrap();
            let (selection, view) = round
                .lock_search(&position, &batch, after, SearchSnapshotKind::Initial, None)
                .unwrap();
            let snapshot = h.ledger.snapshot();
            let table = snapshot.round(&key).unwrap().candidates.clone().unwrap();
            let summary = (
                batch.last_adv,
                view.raw_count,
                view.reachable_count,
                view.blocked_count,
                selection.map(|s| (s.candidate, s.trigger)),
            );
            (batch.keys, batch.display, summary, table)
        };
        let old = run(true);
        let new = run(false);
        assert_eq!(old.0, new.0, "{last} {both} keys");
        assert_eq!(old.1, new.1, "{last} {both} display");
        assert_eq!(old.2, new.2, "{last} {both} selection");
        assert_eq!(old.3.table().len(), new.3.table().len());
        for (expected, row) in old.3.table().rows().zip(new.3.table().rows()) {
            assert_eq!(expected, row, "{last} {both} {after:?}");
        }
    }
}
