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
