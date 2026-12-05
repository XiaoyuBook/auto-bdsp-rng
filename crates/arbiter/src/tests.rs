use super::*;
use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn prepare(slot: &AutomationRunSlot, plan: StopPlan) -> RunPermit {
    ReadinessChecker::default()
        .check_and_prepare(&(), slot, plan)
        .admission
        .unwrap()
}

fn written(generation: u64) -> NeutralReceipt {
    NeutralReceipt::SerialWrite {
        connection_generation: generation,
    }
}

#[test]
fn virtual_clock_has_shared_origin_and_never_rewinds() {
    let clock = Arc::new(VirtualClock::default());
    let origin = clock.now_instant();
    let others = (0..4)
        .map(|_| {
            let clock = clock.clone();
            thread::spawn(move || {
                for _ in 0..250 {
                    assert!(clock.advance_by(Duration::from_micros(1)));
                }
            })
        })
        .collect::<Vec<_>>();
    for other in others {
        other.join().unwrap();
    }
    assert_eq!(clock.now_ms(), 1);
    assert_eq!(clock.now_us(), 1_000);
    assert_eq!(clock.now_instant() - origin, Duration::from_millis(1));
    assert!(clock.advance_to(1));
    assert!(!clock.advance_to_us(999));
    assert!(clock.advance_to_us(1_050));
    assert!(!clock.advance_to(1));
    let production = SystemClock::default();
    assert!(production.clone().now_instant() <= production.now_instant());
}

struct CountWake(AtomicUsize);
impl Wake for CountWake {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn parent_cancel_wakes_async_and_sync_descendants() {
    let source = CancelSource::new();
    let parent = source.token();
    let child = parent.child_token();
    let grandchild = child.child_token();
    drop(child); // 中间所有者离开不切断仍存活的后代。
    let independent = parent.child_token();
    assert!(independent.cancel());
    assert!(!parent.is_cancelled());
    assert!(!grandchild.is_cancelled());
    assert!(!parent.wait_cancelled_until(Instant::now()));

    let counter = Arc::new(CountWake(AtomicUsize::new(0)));
    let waker = Waker::from(counter.clone());
    let mut context = Context::from_waker(&waker);
    let mut a = pin!(grandchild.cancelled());
    let mut b = pin!(grandchild.cancelled());
    assert_eq!(a.as_mut().poll(&mut context), Poll::Pending);
    assert_eq!(b.as_mut().poll(&mut context), Poll::Pending);
    thread::scope(|scope| {
        let waiter = scope.spawn(|| grandchild.wait_cancelled());
        assert!(source.cancel());
        waiter.join().unwrap();
    });
    assert_eq!(counter.0.load(Ordering::Relaxed), 2);
    assert_eq!(a.poll(&mut context), Poll::Ready(()));
    assert_eq!(b.poll(&mut context), Poll::Ready(()));
    assert!(parent.child_token().is_cancelled());
    assert!(!source.cancel());
    assert!(!CancelToken::default().is_cancelled());
}

#[test]
fn run_goes_through_four_states_and_excludes_interactive_both_ways() {
    let slot = AutomationRunSlot::default();
    let tools = slot.interactive_tools();
    assert_eq!(slot.state(), RunSlotState::Idle);
    let interactive = tools.try_acquire().unwrap();
    assert!(tools.is_occupied());
    let blocked = ReadinessChecker::default().check_and_prepare(&(), &slot, StopPlan::default());
    assert!(matches!(
        blocked.admission,
        Err(ReadinessRejection::Admission(
            AdmissionError::InteractiveBusy
        ))
    ));
    interactive.complete();
    assert!(!tools.is_occupied());

    let (started, seen_started) = mpsc::sync_channel(1);
    let (finish, wait_finish) = mpsc::sync_channel(1);
    let plan = StopPlan::new(
        Some(NeutralOperation::new(2, move |_| {
            started.send(()).unwrap();
            wait_finish.recv().unwrap();
            written(2)
        })),
        vec![],
    );
    let permit = prepare(&slot, plan);
    assert_eq!(slot.state(), RunSlotState::Preparing);
    assert!(matches!(
        tools.try_acquire(),
        Err(AdmissionError::AutomationBusy)
    ));
    assert!(slot.mark_running(&permit));
    assert_eq!(slot.state(), RunSlotState::Running);
    let _read_only = tools.read_only();
    assert!(matches!(
        tools.try_acquire(),
        Err(AdmissionError::AutomationBusy)
    ));

    let time = deadline();
    let first = slot.request_stop(&permit, time).unwrap();
    seen_started.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(permit.cancel_token().is_cancelled());
    assert_eq!(slot.state(), RunSlotState::Stopping);
    assert!(matches!(
        tools.try_acquire(),
        Err(AdmissionError::AutomationBusy)
    ));
    assert!(first.try_outcome().is_none());
    assert!(!slot.mark_running(&permit));
    let repeated = slot.request_stop_current(Instant::now()).unwrap();
    finish.send(()).unwrap();
    let outcome = first.wait_until(time).unwrap();
    assert!(Arc::ptr_eq(&outcome, &repeated.wait()));
    assert_eq!(outcome.neutral, Some(written(2)));
    assert!(outcome.report.failures.is_empty());
    assert_eq!(slot.state(), RunSlotState::Idle);
    let next = prepare(&slot, StopPlan::default());
    assert_ne!(permit.run_id(), next.run_id());
    assert_eq!(permit.session_epoch() + 1, next.session_epoch());
    assert!(Arc::ptr_eq(
        &outcome,
        &slot.request_stop(&permit, time).unwrap().wait()
    ));
    assert!(!slot.mark_running(&permit));
    assert!(
        AutomationRunSlot::default()
            .request_stop(&permit, time)
            .is_none()
    );
    slot.request_stop(&next, time).unwrap().wait();
}

#[test]
fn disconnect_and_pending_write_failure_survive_stop() {
    let slot = AutomationRunSlot::default();
    let lost = DrainFailure::new("controller", "controller_lost", "连接在归中前断开");
    let write = DrainFailure::new("config", "write_failed", "配置文件磁盘已满");
    let (release_error, flush_error) = (lost.clone(), write.clone());
    let permit = prepare(
        &slot,
        StopPlan::new(
            Some(NeutralOperation::new(4, move |_| NeutralReceipt::Failed {
                connection_generation: 4,
                failure: release_error,
            })),
            vec![FlushHook::new("config", move |_| Err(flush_error))],
        ),
    );
    let end = slot.request_stop(&permit, deadline()).unwrap().wait();
    assert_eq!(slot.state(), RunSlotState::Idle);
    assert_eq!(end.report.run_id, permit.run_id());
    assert_eq!(end.report.failures, vec![write.clone(), lost.clone()]);
    assert_eq!(
        end.flush,
        vec![FlushOutcome {
            resource: "config".into(),
            result: Err(write)
        }]
    );
    assert_eq!(
        end.neutral,
        Some(NeutralReceipt::Failed {
            connection_generation: 4,
            failure: lost
        })
    );
}

#[test]
fn release_receipt_cannot_belong_to_a_new_connection() {
    let slot = AutomationRunSlot::default();
    let permit = prepare(
        &slot,
        StopPlan::new(Some(NeutralOperation::new(4, |_| written(5))), vec![]),
    );
    let end = slot.request_stop(&permit, deadline()).unwrap().wait();
    assert!(matches!(
        end.neutral,
        Some(NeutralReceipt::Failed {
            connection_generation: 4,
            ..
        })
    ));
    assert_eq!(end.report.failures[0].code, "connection_changed");
    assert_eq!(slot.state(), RunSlotState::Idle);
}

#[test]
fn jobs_cancel_concurrently_and_do_not_claim_hardware() {
    let slot = AutomationRunSlot::default();
    let jobs = slot.background_jobs();
    let tools = slot.interactive_tools();
    let interactive = tools.try_acquire().unwrap();
    let job = jobs.register("offline-search").unwrap();
    let id = job.job_id();
    let progress = JobProgress {
        completed: 2,
        total: Some(8),
    };
    job.set_progress(progress);
    let barrier = Barrier::new(5);
    let count = thread::scope(|scope| {
        let contenders = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    jobs.cancel(id)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        contenders
            .into_iter()
            .map(|thread| usize::from(thread.join().unwrap()))
            .sum::<usize>()
    });
    assert_eq!(count, 1);
    assert!(job.cancel_token().is_cancelled());
    assert_eq!(
        jobs.snapshots(),
        vec![JobSnapshot {
            job_id: id,
            kind: "offline-search".into(),
            progress,
            cancelled: true
        }]
    );
    job.complete();
    assert!(jobs.snapshots().is_empty());
    assert!(!jobs.cancel(id));
    assert!(jobs.register("export").unwrap().job_id() > id);
    assert!(tools.is_occupied());
    interactive.complete();
}

fn item(id: &str, required: bool, status: ReadinessCheckStatus) -> ReadinessCheckItem {
    ReadinessCheckItem {
        id: id.into(),
        label: id.into(),
        required,
        status,
        why: "测试说明".into(),
        fix: Some("测试建议".into()),
    }
}

#[test]
fn readiness_only_blocks_required_missing_and_signs_atomically() {
    let slot = AutomationRunSlot::default();
    let mut checker = ReadinessChecker::default();
    checker.register(|ready: &bool| {
        Some(item(
            "required",
            true,
            if *ready {
                ReadinessCheckStatus::Ok
            } else {
                ReadinessCheckStatus::Missing
            },
        ))
    });
    checker.register(|_| Some(item("warning", true, ReadinessCheckStatus::Warn)));
    checker.register(|_| Some(item("optional", false, ReadinessCheckStatus::Missing)));
    checker.register(|_| None);
    let blocked = checker.check_and_prepare(&false, &slot, StopPlan::default());
    assert_eq!(blocked.items.len(), 3);
    assert_eq!(
        ReadinessItem::from(&blocked.items[0]).status,
        ReadinessStatus::Blocked
    );
    assert_eq!(
        ReadinessItem::from(&blocked.items[1]).status,
        ReadinessStatus::Ok
    );
    assert!(matches!(
        blocked.admission,
        Err(ReadinessRejection::MissingRequired)
    ));
    assert_eq!(slot.state(), RunSlotState::Idle);
    let barrier = Barrier::new(3);
    let admissions = thread::scope(|scope| {
        let contenders = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    checker
                        .check_and_prepare(&true, &slot, StopPlan::default())
                        .admission
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        contenders
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(admissions.iter().filter(|x| x.is_ok()).count(), 1);
    assert!(admissions.iter().any(|x| matches!(
        x,
        Err(ReadinessRejection::Admission(
            AdmissionError::AutomationBusy
        ))
    )));
    let permit = admissions.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(permit.session_epoch(), 1);
    slot.request_stop(&permit, deadline()).unwrap().wait();
}

#[test]
fn drain_seals_every_admission_broadcasts_and_flushes_after_jobs() {
    let slot = AutomationRunSlot::default();
    let tools = slot.interactive_tools();
    let jobs = slot.background_jobs();
    let gate = slot.drain_gate();
    let interactive = tools.try_acquire().unwrap();
    let job = jobs.register("export").unwrap();
    let writers_finished = Arc::new(AtomicUsize::new(0));
    let worker_counter = writers_finished.clone();
    let worker = thread::spawn(move || {
        interactive.cancel_token().wait_cancelled();
        job.cancel_token().wait_cancelled();
        worker_counter.fetch_add(1, Ordering::Relaxed);
        interactive.complete();
        job.complete();
    });
    let flushed = writers_finished.clone();
    let outcome = gate.drain(
        deadline(),
        Some(NeutralOperation::new(9, |_| written(9))),
        vec![FlushHook::new("samples", move |_| {
            assert_eq!(flushed.fetch_add(1, Ordering::Relaxed), 1);
            Ok(())
        })],
    );
    worker.join().unwrap();
    assert!(outcome.report.failures.is_empty());
    assert!(!outcome.report.timed_out);
    assert_eq!(outcome.neutral, Some(written(9)));
    assert_eq!(
        outcome.flush,
        vec![FlushOutcome {
            resource: "samples".into(),
            result: Ok(())
        }]
    );
    assert_eq!(writers_finished.load(Ordering::Relaxed), 2);
    assert!(gate.is_closed());
    assert!(matches!(tools.try_acquire(), Err(AdmissionError::Closed)));
    assert!(matches!(
        jobs.register("export"),
        Err(AdmissionError::Closed)
    ));
    assert!(matches!(
        ReadinessChecker::default()
            .check_and_prepare(&(), &slot, StopPlan::default())
            .admission,
        Err(ReadinessRejection::Admission(AdmissionError::Closed))
    ));
    let _read_only = tools.read_only();
    assert!(Arc::ptr_eq(
        &outcome,
        &gate.drain(Instant::now(), None, vec![])
    ));
}

#[test]
fn drain_reuses_in_flight_run_neutral_for_the_same_generation() {
    let slot = AutomationRunSlot::default();
    let gate = slot.drain_gate();
    let (started, seen_started) = mpsc::sync_channel(1);
    let (finish, wait_finish) = mpsc::sync_channel(1);
    let plan = StopPlan::new(
        Some(NeutralOperation::new(9, move |_| {
            started.send(()).unwrap();
            wait_finish.recv().unwrap();
            written(9)
        })),
        vec![],
    );
    let permit = prepare(&slot, plan);
    let end = slot.request_stop(&permit, deadline()).unwrap();
    seen_started.recv_timeout(Duration::from_secs(5)).unwrap();
    let (flushed, seen_flushed) = mpsc::sync_channel(1);
    let unused = Arc::new(AtomicUsize::new(0));
    let attempts = unused.clone();
    let outcome = gate.drain(
        Instant::now() + Duration::from_millis(100),
        Some(NeutralOperation::new(9, move |_| {
            attempts.fetch_add(1, Ordering::Relaxed);
            written(9)
        })),
        vec![FlushHook::new("log", move |_| {
            flushed.send(()).unwrap();
            Ok(())
        })],
    );
    assert!(outcome.report.timed_out);
    assert!(matches!(
        outcome.neutral,
        Some(NeutralReceipt::Failed {
            connection_generation: 9,
            ..
        })
    ));
    assert_eq!(outcome.report.run_id, permit.run_id());
    assert!(seen_flushed.try_recv().is_err());
    assert_eq!(unused.load(Ordering::Relaxed), 0);
    finish.send(()).unwrap();
    assert_eq!(end.wait().neutral, Some(written(9)));
    assert_eq!(slot.state(), RunSlotState::Idle);
}

#[test]
fn drain_deadline_bounds_uncooperative_io_and_reports_remaining_jobs() {
    let slot = AutomationRunSlot::default();
    let job = slot.background_jobs().register("export").unwrap();
    let (unblock, block) = mpsc::sync_channel::<()>(1);
    let start = Instant::now();
    let outcome = slot.drain_gate().drain(
        start + Duration::from_millis(100),
        Some(NeutralOperation::new(11, move |_| {
            let _ = block.recv();
            written(11)
        })),
        vec![FlushHook::new("log", |_| panic!("不得在预算耗尽后调用"))],
    );
    drop(unblock);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(outcome.report.timed_out);
    assert!(job.cancel_token().is_cancelled());
    assert!(matches!(
        outcome.neutral,
        Some(NeutralReceipt::Failed {
            connection_generation: 11,
            ..
        })
    ));
    assert_eq!(
        outcome
            .report
            .failures
            .iter()
            .map(|f| (f.resource.as_str(), f.code.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("controller", "timed_out"),
            ("job:1", "timed_out"),
            ("log", "timed_out")
        ]
    );
}

#[test]
fn stop_deadline_releases_slot_with_a_failed_receipt() {
    let slot = AutomationRunSlot::default();
    let (unblock, block) = mpsc::sync_channel::<()>(1);
    let permit = prepare(
        &slot,
        StopPlan::new(
            Some(NeutralOperation::new(4, move |_| {
                let _ = block.recv();
                written(4)
            })),
            vec![],
        ),
    );
    let end = slot
        .request_stop(&permit, Instant::now() + Duration::from_millis(100))
        .unwrap()
        .wait_until(deadline())
        .unwrap();
    drop(unblock);
    assert!(end.report.timed_out);
    assert!(matches!(
        end.neutral,
        Some(NeutralReceipt::Failed {
            connection_generation: 4,
            ..
        })
    ));
    assert_eq!(slot.state(), RunSlotState::Idle);
}

#[test]
fn drain_seals_admission_during_an_in_flight_readiness_check() {
    let slot = AutomationRunSlot::default();
    let mut checker = ReadinessChecker::default();
    let (entered, wait_entered) = mpsc::sync_channel(1);
    let (resume, wait_resume) = mpsc::sync_channel::<()>(1);
    let wait_resume = std::sync::Mutex::new(wait_resume);
    checker.register(move |_: &()| {
        entered.send(()).unwrap();
        wait_resume
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Some(item("device", true, ReadinessCheckStatus::Ok))
    });
    thread::scope(|scope| {
        let startup = scope.spawn(|| checker.check_and_prepare(&(), &slot, StopPlan::default()));
        wait_entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let drain = slot.drain_gate().drain(deadline(), None, vec![]);
        assert!(drain.report.failures.is_empty());
        resume.send(()).unwrap();
        let decision = startup.join().unwrap();
        assert_eq!(decision.items[0].status, ReadinessCheckStatus::Ok);
        assert!(matches!(
            decision.admission,
            Err(ReadinessRejection::Admission(AdmissionError::Closed))
        ));
        assert_eq!(slot.state(), RunSlotState::Idle);
    });
}

#[test]
fn idle_connection_timeout_does_not_skip_independent_flush() {
    let slot = AutomationRunSlot::default();
    let (unblock, block) = mpsc::sync_channel::<()>(1);
    let outcome = slot.drain_gate().drain(
        Instant::now() + Duration::from_millis(200),
        Some(NeutralOperation::new(21, move |_| {
            let _ = block.recv();
            written(21)
        })),
        vec![FlushHook::new("config", |_| Ok(()))],
    );
    drop(unblock);
    assert!(outcome.report.timed_out);
    assert_eq!(outcome.report.failures.len(), 1);
    assert_eq!(outcome.report.failures[0].resource, "controller");
    assert_eq!(outcome.flush[0].result, Ok(()));
}
