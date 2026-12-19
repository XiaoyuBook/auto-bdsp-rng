use bdsp_ledger::*;
use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use table_and_logs::{DelimitedFormat, ExportJob, ExportStage};

fn frozen() -> RoundFrozen {
    RoundFrozen {
        delay: 128,
        delay_revision: None,
        strategy: DelayStrategy::Median,
        species: 393,
        target: Some(HuntTarget {
            species: 393,
            groups: vec![TargetFilter {
                shiny: Some(ShinyFilter::Either),
                ..TargetFilter::default()
            }],
        }),
        script_wait_frames: 52,
        shiny_threshold_sec: Some(5.0),
    }
}

fn tid_table(count: u16) -> Arc<TidTable> {
    Arc::new(
        TidTable::new(TidColumns::from_rows((0..count).map(|i| TidRow {
            adv: u64::from(i),
            tid: i,
            sid: 42,
            tsv: 17,
            display: u32::from(i),
            elapsed_ms: Some(i64::from(i) * 100),
            arrival_at: None,
        })))
        .unwrap(),
    )
}

fn candidate_table() -> Arc<CandidateTable> {
    let row = Candidate {
        id: "z".into(),
        row_id: Some("row-1".into()),
        snapshot_id: Some("results-1".into()),
        source: None,
        reachable: Some(true),
        adv: 208,
        species: 393,
        shiny: Shiny::Star,
        nature: "认真".into(),
        characteristic: None,
        characteristic_id: None,
        ivs: [31; 6],
        ability: 0,
        gender: Gender::Male,
        ec: "00000000".into(),
        pid: "00000001".into(),
        height: 10,
        weight: 20,
        tags: Some(vec![CandidateTag::Locked].into_boxed_slice()),
        sync_source: None,
        matched_groups: Some(vec![0].into_boxed_slice()),
    };
    Arc::new(
        CandidateTable::new(CandidateColumns::from_rows([
            row.clone(),
            Candidate {
                id: "a".into(),
                row_id: Some("row-2".into()),
                adv: 410,
                ..row
            },
        ]))
        .unwrap(),
    )
}

#[test]
fn exact_clear_removes_only_completed_round_and_keeps_saving_files() {
    let ledger = Arc::new(RunLedger::new());
    let completed = RoundKey::new("retry", 1);
    let active = RoundKey::new("retry", 2);
    let manual = TableSource::Manual(completed.run_id.clone());
    let old = TableSource::Round(completed.clone());
    let new = TableSource::Round(active.clone());
    let other_run = RoundKey::new("other", 1);
    ledger.register_manual_tid(completed.run_id.clone(), tid_table(7));
    ledger
        .start_round(other_run.clone(), TaskKind::Tid, Phase::Naming, 1, frozen())
        .unwrap();
    ledger.set_tid_rows(&other_run, tid_table(2)).unwrap();
    ledger
        .finish_round(&other_run, 2, RoundOutcome::Named)
        .unwrap();
    ledger
        .start_round(
            completed.clone(),
            TaskKind::Tid,
            Phase::WaitTrigger,
            5,
            frozen(),
        )
        .unwrap();
    ledger
        .set_candidates(&completed, Some("results-1".into()), candidate_table())
        .unwrap();
    ledger.set_tid_rows(&completed, tid_table(14)).unwrap();
    ledger
        .finish_round(&completed, 10, RoundOutcome::MissedTrigger)
        .unwrap();
    ledger
        .start_round(active.clone(), TaskKind::Tid, Phase::Capture, 11, frozen())
        .unwrap();
    ledger.set_tid_rows(&active, tid_table(9)).unwrap();

    let old_view = ledger.snapshot();
    assert_eq!(
        ledger.candidates(&completed, 1, 1, Some("a")).found_index,
        Some(1)
    );
    assert_eq!(
        ledger
            .copy_candidates(&completed, Some("a"), 8192)
            .unwrap()
            .unwrap()
            .rows,
        1
    );
    assert_eq!(
        ledger.copy_tid(&old, Some(4), 8192).unwrap().unwrap().rows,
        1
    );
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("旧 轮次.csv");
    let candidate_destination = directory.path().join("候选 快照.tsv");
    let (saving_tx, saving_rx) = mpsc::channel();
    let (commit_tx, commit_rx) = mpsc::channel();
    let job = ExportJob::default();
    let control = job.control();
    let export = thread::spawn({
        let ledger = ledger.clone();
        let destination = destination.clone();
        let old = old.clone();
        let completed = completed.clone();
        let candidate_destination = candidate_destination.clone();
        move || {
            let tid = ledger
                .prepare_tid_export(&old, None, job, destination, DelimitedFormat::Csv)
                .unwrap()
                .unwrap();
            let candidates = ledger
                .prepare_candidate_export(
                    &completed,
                    None,
                    ExportJob::default(),
                    candidate_destination,
                    DelimitedFormat::Tsv,
                )
                .unwrap()
                .unwrap();
            saving_tx.send(()).unwrap();
            commit_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            (
                tid.commit().unwrap().rows,
                candidates.commit().unwrap().rows,
            )
        }
    });
    saving_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(control.stage(), ExportStage::Saving);
    assert!(ledger.clear_round(&completed));
    assert!(!ledger.clear_round(&active));
    assert!(!ledger.clear_round(&completed));
    assert!(ledger.snapshot().epoch() > old_view.epoch());
    assert!(old_view.round(&completed).is_some());
    assert!(ledger.snapshot().round(&completed).is_none());
    assert_eq!(ledger.snapshot().active().unwrap().summary.key, active);
    assert_eq!(ledger.snapshot().active().unwrap().phase, Phase::Capture);
    assert_eq!(
        ledger
            .tid_table(&TableSource::Round(other_run))
            .unwrap()
            .len(),
        2
    );
    assert_eq!(ledger.tid_table(&manual).unwrap().page(0, 100).len(), 7);
    assert_eq!(ledger.tid_table(&new).unwrap().page(0, 100).len(), 9);
    assert_eq!(
        ledger.candidates(&completed, 0, 25, Some("z")),
        CandidatePage::default()
    );
    assert!(ledger.tid_table(&old).is_none());
    assert!(
        ledger
            .copy_candidates(&completed, None, 8192)
            .unwrap()
            .is_none()
    );
    assert!(ledger.copy_tid(&old, Some(4), 8192).unwrap().is_none());
    let missing = directory.path().join("已删除.csv");
    assert!(
        ledger
            .prepare_tid_export(
                &old,
                None,
                ExportJob::default(),
                &missing,
                DelimitedFormat::Csv
            )
            .unwrap()
            .is_none()
    );
    assert!(
        ledger
            .prepare_candidate_export(
                &completed,
                None,
                ExportJob::default(),
                &missing,
                DelimitedFormat::Csv
            )
            .unwrap()
            .is_none()
    );
    assert!(!missing.exists());
    assert!(!destination.exists());
    assert!(!control.cancel());
    commit_tx.send(()).unwrap();
    assert_eq!(export.join().unwrap(), (14, 2));
    assert_eq!(control.stage(), ExportStage::Completed);
    let csv = fs::read_to_string(destination).unwrap();
    assert_eq!(
        csv.lines()
            .skip(1)
            .map(|row| row.split(',').next().unwrap().parse::<u64>().unwrap())
            .collect::<Vec<_>>(),
        (0..14).collect::<Vec<_>>()
    );
    assert!(
        fs::read_to_string(candidate_destination)
            .unwrap()
            .contains("认真")
    );
    assert_eq!(
        ledger.set_phase(&completed, Phase::Naming),
        Err(LedgerError::InactiveRound)
    );
    ledger.set_phase(&active, Phase::Naming).unwrap();
    assert_eq!(ledger.clear_history(Some("retry")), 0);
    assert_eq!(ledger.clear_history(None), 1);
    assert_eq!(ledger.tid_table(&manual).unwrap().len(), 7);
    assert_eq!(ledger.tid_table(&new).unwrap().len(), 9);
}

#[test]
fn terminal_event_has_identical_frozen_round_frame_and_stop_evidence() {
    let ledger = RunLedger::new();
    let key = RoundKey::new("guard", 1);
    let events = ledger.subscribe_terminal();
    let other_listener = ledger.subscribe_terminal();
    ledger
        .start_round(key.clone(), TaskKind::Hunt, Phase::Capture, 100, frozen())
        .unwrap();
    ledger
        .set_progress(Progress {
            key: key.clone(),
            at: 101,
            current_adv: 140,
            base_adv: 0,
            target_adv: 208,
            trigger_adv: 28,
            eta_ms: -100.0,
            target_eta_ms: None,
            adv_per_sec: Some(60.0),
        })
        .unwrap();
    ledger
        .observe(
            &key,
            RoundObservation {
                locked_adv: Some(208),
                actual_delay: Some(125),
                seed: Some([5, u64::MAX]),
                warnings: vec!["测量抖动".into()],
                research_count: Some(2),
            },
        )
        .unwrap();
    ledger
        .set_candidates(&key, Some("results-1".into()), candidate_table())
        .unwrap();
    ledger.set_phase(&key, Phase::Reverse).unwrap();
    let timeline_id = ledger
        .append_timeline(
            &key,
            102,
            TimelineKind::Result,
            "反查唯一候选".into(),
            BTreeMap::new(),
        )
        .unwrap();
    let reference = CandidateRef {
        snapshot_id: "results-1".into(),
        row_id: "row-1".into(),
        evidence_id: Some("reverse-1".into()),
    };
    ledger
        .set_reverse(
            &key,
            Some(Arc::new(ReversePanel {
                snapshot_id: "results-1".into(),
                evidence_id: "reverse-1".into(),
                match_kind: ReverseMatchKind::Unique,
                candidates: vec![reference.clone()],
            })),
        )
        .unwrap();
    // 上游已编码的 1×1 PNG 原始字节。
    let png: Arc<[u8]> = Arc::from([
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3,
        2, 0, 238, 254, 110, 31, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ]);
    let frame = Arc::new(FrameSnapshot::from_png(103, png.clone()).unwrap());
    ledger.preserve_frame(&key, frame.clone()).unwrap();
    let running = ledger.snapshot();
    assert_eq!(running.active().unwrap().summary.actual_delay, Some(125));
    assert_eq!(running.active().unwrap().summary.frozen, frozen());
    assert_eq!(
        running.active().unwrap().progress.as_ref().unwrap().eta_ms,
        -100.0
    );
    assert_eq!(
        running.active().unwrap().timeline().next().unwrap().id,
        timeline_id
    );
    assert_eq!(
        running
            .active()
            .unwrap()
            .reverse
            .as_ref()
            .unwrap()
            .match_kind,
        ReverseMatchKind::Unique
    );
    let report = StopReport {
        key: key.clone(),
        phase: Phase::Reverse,
        code: StopCode::ReverseGuard,
        title: "反查保护".into(),
        detail: "唯一候选为星闪".into(),
        evidence: vec![EvidenceItem {
            label: "判闪间隔".into(),
            value: "4.71 秒".into(),
            tone: Some(EvidenceTone::Warn),
            compare: Some(EvidenceCompare {
                measured: 4.71,
                threshold: 5.0,
                unit: "秒".into(),
                higher_means: "超过阈值判为出闪".into(),
            }),
        }],
        candidate_ids: vec!["z".into()],
        candidate_refs: vec![reference],
        suggestions: vec![Suggestion {
            label: "打开记录".into(),
            action: SuggestionAction::OpenRecord,
        }],
        outcome: None,
        inputs_stopped: Some(true),
        controller_neutral: Some(ControllerNeutral {
            status: NeutralStatus::Confirmed,
            evidence: Some(serde_json::json!({"response":"ack"})),
            reason: None,
            error_code: None,
            cleanup_error: None,
            guidance: None,
        }),
        frame_preserved: None,
        frame_path: None,
    };
    let returned = ledger
        .finish_run(105, RoundOutcome::ReverseGuard, report.clone())
        .unwrap();
    let received = events.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(received, returned);
    assert_eq!(
        other_listener.recv_timeout(Duration::from_secs(1)).unwrap(),
        returned
    );
    let view = ledger.snapshot();
    let archived = view.round(&key).unwrap();
    assert_eq!(received.seq, view.epoch());
    assert_eq!(view.last_terminal().unwrap().as_ref(), &received);
    assert!(view.active().is_none());
    assert!(Arc::ptr_eq(&received.summary, &archived.summary));
    assert!(Arc::ptr_eq(
        &received.report,
        archived.stop_report.as_ref().unwrap()
    ));
    assert!(Arc::ptr_eq(&frame, received.frame.as_ref().unwrap()));
    assert!(Arc::ptr_eq(&png, &received.frame.unwrap().png()));
    assert_eq!(archived.summary.outcome, RoundOutcome::ReverseGuard);
    assert_eq!(archived.summary.seed0.as_deref(), Some("0000000000000005"));
    assert_eq!(archived.summary.seed1.as_deref(), Some("ffffffffffffffff"));
    assert_eq!(
        ledger.candidates(&key, 0, 0, Some("z")).found_index,
        Some(0)
    );
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["runId"], "guard");
    assert_eq!(json["code"], "reverseGuard");
    assert_eq!(json["evidence"][0]["compare"]["unit"], "秒");
    assert_eq!(
        json["evidence"][0]["compare"]["higherMeans"],
        "超过阈值判为出闪"
    );
    assert_eq!(json["evidence"][0]["compare"]["measured"], 4.71);
    assert_eq!(json["evidence"][0]["compare"]["threshold"], 5.0);
    assert_eq!(json["controllerNeutral"]["status"], "confirmed");
    assert_eq!(json["controllerNeutral"]["evidence"]["response"], "ack");
    assert_eq!(json["candidateIds"][0], "z");
    assert_eq!(json["suggestions"][0]["action"]["kind"], "openRecord");
    assert_eq!(serde_json::from_value::<StopReport>(json).unwrap(), report);
    assert_eq!(
        ledger.finish_run(106, RoundOutcome::ReverseGuard, report),
        Err(LedgerError::InactiveRound)
    );
    assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert_eq!(ledger.snapshot().epoch(), view.epoch());
    assert!(ledger.clear_round(&key));
    assert!(ledger.snapshot().last_terminal().is_none());
    assert!(view.last_terminal().is_some());
    assert_eq!(
        ledger.start_round(
            RoundKey::new("guard", 2),
            TaskKind::Hunt,
            Phase::Capture,
            107,
            frozen()
        ),
        Err(LedgerError::InvalidRoundSequence)
    );
}

#[test]
fn progress_target_eta_is_optional_and_legacy_json_is_accepted() {
    let key = RoundKey::new("progress-compat", 1);
    let progress = Progress {
        key: key.clone(),
        at: 1,
        current_adv: 10,
        base_adv: 0,
        target_adv: 20,
        trigger_adv: 15,
        eta_ms: 100.0,
        target_eta_ms: None,
        adv_per_sec: Some(60.0),
    };
    let value = serde_json::to_value(&progress).unwrap();
    assert!(!value.as_object().unwrap().contains_key("targetEtaMs"));
    let restored: Progress = serde_json::from_value(value).unwrap();
    assert_eq!(restored, progress);

    let legacy = serde_json::json!({
        "runId": key.run_id,
        "round": key.round,
        "at": 1,
        "currentAdv": 10,
        "baseAdv": 0,
        "targetAdv": 20,
        "triggerAdv": 15,
        "etaMs": 100.0,
        "advPerSec": 60.0
    });
    let restored: Progress = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.target_eta_ms, None);
}

#[test]
fn compact_candidate_columns_roundtrip_arbitrary_and_search_rows() {
    use table_and_logs::ColumnStore;

    let mut state = 0x5EED_C1A1_u64;
    let mut next_u64 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        state
    };

    // 覆盖：标准搜索行、前导零 ID、row_id 缺失或与 id 不同、非 8 位大写十六进制、
    // 超过去重池哈希阈值的性格/个性、None/空/多组 matched_groups、以及重复 ID。
    let mut expected = Vec::new();
    for i in 0..96usize {
        let v = next_u64();
        let adv = (i as u64) * 3 + (v % 3);
        let synced = i % 3 == 0;
        let (id, row_id): (Box<str>, Option<Box<str>>) = match i % 5 {
            0 => {
                let s: Box<str> = if synced {
                    format!("4:{adv}:sync").into()
                } else {
                    format!("4:{adv}").into()
                };
                (s.clone(), Some(s))
            }
            1 => (format!("04:{adv}").into(), Some(format!("04:{adv}").into())),
            2 => (format!("4:reverse:{i}:{adv}").into(), Some(format!("reverse:{i}:{adv}").into())),
            3 => (format!("custom-{i}").into(), None),
            _ => ("dup-id".into(), Some("dup-row".into())),
        };
        let ec: Box<str> = match i % 4 {
            0 => format!("{:08X}", v as u32).into(),
            1 => format!("{:08x}", v as u32).into(),
            2 => format!("{:X}", v as u16).into(),
            _ => "NOTHEX!!".into(),
        };
        let pid: Box<str> = match i % 3 {
            0 => format!("{:08X}", (v >> 32) as u32).into(),
            1 => "0000000g".into(),
            _ => "".into(),
        };
        let snapshot_id: Option<Box<str>> = match i % 7 {
            0 => None,
            1..=4 => Some("run:4:1".into()),
            _ => Some("run:4:2".into()),
        };
        let matched_groups: Option<Box<[u32]>> = match i % 4 {
            0 => None,
            1 => Some(Box::from([])),
            2 => Some(Box::from([(v % 5) as u32])),
            _ => Some(Box::from([0, (v % 9) as u32, 7])),
        };
        let tags = match i % 6 {
            0 => Some(Box::from([CandidateTag::Locked]) as Box<[_]>),
            1 => Some(Box::from([]) as Box<[_]>),
            2 => Some(Box::from([CandidateTag::Matched, CandidateTag::Synced]) as Box<[_]>),
            _ => None,
        };
        expected.push(Candidate {
            id,
            row_id,
            snapshot_id,
            source: match i % 4 {
                0 => None,
                1 => Some(CandidateSource::Normal),
                2 => Some(CandidateSource::Sync),
                _ => Some(CandidateSource::Reverse),
            },
            reachable: match i % 3 {
                0 => None,
                1 => Some(true),
                _ => Some(false),
            },
            adv,
            species: (387 + (i % 10)) as u16,
            shiny: match i % 3 {
                0 => Shiny::None,
                1 => Shiny::Star,
                _ => Shiny::Square,
            },
            nature: format!("性格-{i}").into(),
            characteristic: (i % 3 != 0).then(|| format!("个性-{i}").into()),
            characteristic_id: (i % 3 != 0).then_some((i % 30) as u16),
            ivs: [
                (v & 31) as u8,
                ((v >> 5) & 31) as u8,
                ((v >> 10) & 31) as u8,
                ((v >> 15) & 31) as u8,
                ((v >> 20) & 31) as u8,
                ((v >> 25) & 31) as u8,
            ],
            ability: (v % 3) as u8,
            gender: match i % 3 {
                0 => Gender::Male,
                1 => Gender::Female,
                _ => Gender::Genderless,
            },
            ec,
            pid,
            height: (v & 255) as u8,
            weight: ((v >> 8) & 255) as u8,
            tags,
            sync_source: match i % 3 {
                0 => None,
                1 => Some(SyncSource::Sync),
                _ => Some(SyncSource::NoSync),
            },
            matched_groups,
        });
    }

    let columns = CandidateColumns::from_rows(expected.clone());
    assert_eq!(columns.len(), expected.len());
    for (i, want) in expected.iter().enumerate() {
        let got = columns.row(i);
        assert_eq!(
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(want).unwrap(),
            "index={i}"
        );
    }

    let table = CandidateTable::new(columns).unwrap();
    for want in &expected {
        let first_id = expected.iter().position(|row| row.id == want.id);
        assert_eq!(table.find_id(&want.id), first_id);
        if let Some(row_id) = want.row_id.as_deref() {
            let first_row = expected
                .iter()
                .position(|row| row.row_id.as_deref() == Some(row_id));
            assert_eq!(table.find_row(None, row_id), first_row);
            if let Some(snap) = want.snapshot_id.as_deref() {
                let first_scoped = expected.iter().position(|row| {
                    row.row_id.as_deref() == Some(row_id)
                        && row.snapshot_id.as_deref() == Some(snap)
                });
                assert_eq!(table.find_row(Some(snap), row_id), first_scoped);
            }
        }
    }
    for missing in ["", "4:9999999", "4:0:unknown", "missing-id", "dup-id "] {
        assert_eq!(table.find_id(missing), None);
        assert_eq!(table.find_row(None, missing), None);
    }

    // 校验跨轮共享静态列 + 替换行的 search_view 与导出一致性。
    let mut search_cols = CandidateColumns::with_capacity(12);
    for i in 0..12u64 {
        search_cols.push_search_row(
            SearchCandidateRow {
                round: 2,
                synced: i % 2 == 1,
                snapshot_id: Some("run:2:1"),
                source: Some(if i % 2 == 1 {
                    CandidateSource::Sync
                } else {
                    CandidateSource::Normal
                }),
                reachable: None,
                adv: i * 5,
                species: 493,
                shiny: Shiny::Star,
                nature: "固执",
                characteristic: Some("喜欢打架"),
                characteristic_id: Some(1),
                ivs: [31; 6],
                ability: 0,
                gender: Gender::Genderless,
                ec: 0x0102_0304 + i as u32,
                pid: 0xA0B0_C0D0 + i as u32,
                height: 128,
                weight: 128,
                tags: None,
                sync_source: Some(if i % 2 == 1 {
                    SyncSource::Sync
                } else {
                    SyncSource::NoSync
                }),
            },
            Some([0, 2]),
        );
    }
    let replacement = SearchCandidateRow {
        round: 2,
        synced: false,
        snapshot_id: Some("run:2:1"),
        source: Some(CandidateSource::Normal),
        reachable: Some(true),
        adv: 999,
        species: 493,
        shiny: Shiny::Square,
        nature: "内敛",
        characteristic: Some("喜欢跑来跑去"),
        characteristic_id: Some(5),
        ivs: [31, 0, 31, 31, 31, 31],
        ability: 0,
        gender: Gender::Genderless,
        ec: 0xDEAD_BEEF,
        pid: 0xCAFE_BABE,
        height: 200,
        weight: 200,
        tags: Some(&[CandidateTag::Locked]),
        sync_source: Some(SyncSource::NoSync),
    }
    .into_candidate(Some([1]));
    let view = CandidateTable::new(search_cols.search_view(
        vec![true; 12],
        Some(3),
        Some((11, 3, replacement)),
        (2, 5, "run:5:1"),
    ))
    .unwrap();
    let materialized = CandidateTable::new(CandidateColumns::from_rows(view.table().rows())).unwrap();
    for i in 0..12 {
        assert_eq!(
            serde_json::to_string(&view.table().row(i).unwrap()).unwrap(),
            serde_json::to_string(&materialized.table().row(i).unwrap()).unwrap()
        );
    }
    assert_eq!(view.find_id("5:999"), Some(3));
    assert_eq!(view.find_row(Some("run:5:1"), "5:999"), Some(3));
    assert_eq!(view.find_row(Some("run:2:1"), "5:999"), None);
    assert_eq!(view.find_id("2:999"), None);

    // 校验紧凑列视图与逐行物化表的 CSV 导出结果逐字节一致。
    let dir = tempfile::tempdir().unwrap();
    let ledger = RunLedger::new();
    let key_view = RoundKey::new("export-view", 5);
    let key_mat = RoundKey::new("export-mat", 5);
    ledger
        .start_round(key_view.clone(), TaskKind::Hunt, Phase::Search, 1, frozen())
        .unwrap();
    ledger
        .set_candidates(&key_view, Some("run:5:1".into()), Arc::new(view))
        .unwrap();
    ledger
        .finish_round(&key_view, 2, RoundOutcome::MissedTrigger)
        .unwrap();
    ledger
        .start_round(key_mat.clone(), TaskKind::Hunt, Phase::Search, 3, frozen())
        .unwrap();
    ledger
        .set_candidates(&key_mat, Some("run:5:1".into()), Arc::new(materialized))
        .unwrap();
    let path_view = dir.path().join("view.csv");
    let path_mat = dir.path().join("mat.csv");
    let prepared_view = ledger
        .prepare_candidate_export(
            &key_view,
            None,
            ExportJob::default(),
            path_view.clone(),
            DelimitedFormat::Csv,
        )
        .unwrap()
        .unwrap();
    let prepared_mat = ledger
        .prepare_candidate_export(
            &key_mat,
            None,
            ExportJob::default(),
            path_mat.clone(),
            DelimitedFormat::Csv,
        )
        .unwrap()
        .unwrap();
    assert_eq!(prepared_view.commit().unwrap().rows, 12);
    assert_eq!(prepared_mat.commit().unwrap().rows, 12);
    assert_eq!(fs::read(&path_view).unwrap(), fs::read(&path_mat).unwrap());
}

#[test]
fn prop_find_id_fast_path_matches_linear_reference_across_variants() {
    fn sample_row(round: u32, adv: u64, synced: bool, snap: &str) -> SearchCandidateRow<'_> {
        SearchCandidateRow {
            round,
            synced,
            snapshot_id: Some(snap),
            source: Some(if synced {
                CandidateSource::Sync
            } else {
                CandidateSource::Normal
            }),
            reachable: None,
            adv,
            species: 493,
            shiny: Shiny::Star,
            nature: "固执",
            characteristic: Some("喜欢打架"),
            characteristic_id: Some(1),
            ivs: [31; 6],
            ability: 0,
            gender: Gender::Genderless,
            ec: adv as u32,
            pid: (adv as u32).rotate_left(5),
            height: 128,
            weight: 128,
            tags: None,
            sync_source: Some(if synced {
                SyncSource::Sync
            } else {
                SyncSource::NoSync
            }),
        }
    }

    fn verify_table(table: &CandidateTable, extra_queries: &[&str]) {
        let rows: Vec<Candidate> = table.table().rows().collect();
        for row in &rows {
            let expected_id = rows.iter().position(|r| r.id == row.id);
            assert_eq!(table.find_id(&row.id), expected_id, "id={}", row.id);
            if let Some(row_id) = row.row_id.as_deref() {
                let expected_row = rows
                    .iter()
                    .position(|r| r.row_id.as_deref() == Some(row_id));
                assert_eq!(table.find_row(None, row_id), expected_row, "row_id={row_id}");
                if let Some(snap) = row.snapshot_id.as_deref() {
                    let expected_scoped = rows.iter().position(|r| {
                        r.row_id.as_deref() == Some(row_id)
                            && r.snapshot_id.as_deref() == Some(snap)
                    });
                    assert_eq!(
                        table.find_row(Some(snap), row_id),
                        expected_scoped,
                        "snap={snap} row_id={row_id}"
                    );
                }
            }
        }
        for &query in extra_queries {
            let expected_id = rows.iter().position(|r| r.id.as_ref() == query);
            assert_eq!(table.find_id(query), expected_id, "missing id={query}");
            let expected_row = rows.iter().position(|r| r.row_id.as_deref() == Some(query));
            assert_eq!(table.find_row(None, query), expected_row, "missing row_id={query}");
        }
    }

    let missing = [
        "",
        "0:0",
        "1:999999",
        "1:0:sync",
        "01:0",
        "1:00",
        "1:5:other",
        "9:reverse:0:5",
        "not-an-id",
    ];

    // 1. 双表同 Adv + 重复 ID（含普通/同步交错）
    let mut cols = CandidateColumns::with_capacity(60);
    for adv in 0..20u64 {
        cols.push_search_row(sample_row(2, adv, false, "run:2:1"), Some([0]));
        cols.push_search_row(sample_row(2, adv, true, "run:2:1"), Some([1]));
        if adv % 5 == 0 {
            // 故意注入同 adv 同 synced 的重复 ID，必须返回最早物理行。
            cols.push_search_row(sample_row(2, adv, false, "run:2:1"), Some([0]));
        }
    }
    let plain = CandidateTable::new(cols).unwrap();
    verify_table(&plain, &missing);

    // 2. 跨轮 search_view + 替换行（含 removed < inserted、removed > inserted 与替换重复 ID）
    for (removed, inserted, rep_adv, rep_synced) in [
        (43usize, 3usize, 999u64, false),
        (2, 30, 5, false),
        (10, 0, 0, false),
    ] {
        let rep = sample_row(2, rep_adv, rep_synced, "run:2:1").into_candidate(Some([0]));
        let view = plain.table().columns().search_view(
            vec![true; plain.table().len()],
            Some(inserted),
            Some((removed, inserted, rep)),
            (2, 7, "run:7:1"),
        );
        let view_table = CandidateTable::new(view).unwrap();
        verify_table(&view_table, &missing);

        // 3. 在 search_view 上增量追加反查行（含同 Adv 反查行与与前段重复的 ID）
        let mut rev0 = sample_row(7, 5, false, "run:7:1").into_candidate(Some([0]));
        rev0.id = "7:reverse:0:5".into();
        rev0.row_id = Some("reverse:0:5".into());
        rev0.source = Some(CandidateSource::Reverse);
        let dup_tail = sample_row(7, 0, false, "run:7:1").into_candidate(Some([0]));
        let merged = CandidateTable::new(
            view_table
                .table()
                .columns()
                .append_rows([rev0, dup_tail]),
        )
        .unwrap();
        verify_table(&merged, &missing);
    }

    // 4. 非排序 / 非常规 ID 表自动回退原排序索引
    let mut unsorted = CandidateColumns::with_capacity(6);
    unsorted.push_search_row(sample_row(1, 20, false, "s"), Some([0]));
    unsorted.push_search_row(sample_row(1, 5, false, "s"), Some([0]));
    unsorted.push_search_row(sample_row(1, 5, false, "s"), Some([0]));
    let unsorted_table = CandidateTable::new(unsorted).unwrap();
    verify_table(&unsorted_table, &missing);
}

#[test]
#[ignore = "Release 二十万候选表首次 find_id 数值二分与全表排序耗时对比"]
fn bench_find_id_first_lookup_200k() {
    use std::time::Instant;

    let count = 200_000usize;
    let build_cols = |with_raw_last: bool| {
        let mut cols = CandidateColumns::with_capacity(count);
        for i in 0..count {
            let adv = (i / 2) as u64;
            let synced = (i & 1) == 1;
            let row = SearchCandidateRow {
                round: 1,
                synced,
                snapshot_id: Some("run:1:1"),
                source: Some(if synced {
                    CandidateSource::Sync
                } else {
                    CandidateSource::Normal
                }),
                reachable: None,
                adv,
                species: 493,
                shiny: Shiny::None,
                nature: "固执",
                characteristic: Some("喜欢打架"),
                characteristic_id: Some(1),
                ivs: [31; 6],
                ability: 0,
                gender: Gender::Genderless,
                ec: i as u32,
                pid: (i as u32).rotate_left(3),
                height: 128,
                weight: 128,
                tags: None,
                sync_source: Some(if synced {
                    SyncSource::Sync
                } else {
                    SyncSource::NoSync
                }),
            };
            if with_raw_last && i + 1 == count {
                let mut raw = row.into_candidate(Some([0]));
                raw.id = "raw-trigger-fallback".into();
                cols.push(raw);
            } else {
                cols.push_search_row(row, Some([0]));
            }
        }
        cols.search_view(vec![true; count], Some(0), None, (1, 1, "run:1:1"))
    };

    let fallback_view = build_cols(true);
    let fast_view = build_cols(false);
    let target = "1:75000:sync";

    let mut old_us = [0u128; 5];
    let mut new_us = [0u128; 5];
    for sample in 0..5 {
        let fallback_table =
            CandidateTable::new(fallback_view.append_rows(std::iter::empty())).unwrap();
        let t0 = Instant::now();
        let old_idx = fallback_table.find_id(target);
        old_us[sample] = t0.elapsed().as_micros();

        let fast_table = CandidateTable::new(fast_view.append_rows(std::iter::empty())).unwrap();
        let t1 = Instant::now();
        let new_idx = fast_table.find_id(target);
        new_us[sample] = t1.elapsed().as_micros();

        assert_eq!(new_idx, old_idx);
        assert_eq!(new_idx, Some(150_001));
    }
    old_us.sort_unstable();
    new_us.sort_unstable();
    println!(
        "find_id_first_200k n=5 us(median,max) old_sort=({}, {}) new_bsearch=({}, {})",
        old_us[2], old_us[4], new_us[2], new_us[4]
    );
}
