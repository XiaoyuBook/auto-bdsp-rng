use arbiter::{
    AdmissionError, AutomationRunSlot, DrainFailure, NeutralOperation, NeutralReceipt,
    ReadinessChecker, StopPlan,
};
use controller_port::{
    ControllerError, ControllerLease, ControllerPort, MockEasyConTransport, SwitchReport,
};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tauri_shell::host::updater::{UpdateCoordinator, UpdateError, UpdateNeutral};

const TEST_BUDGET: Duration = Duration::from_secs(5);

fn neutral_receipt(lease: &ControllerLease, deadline: Instant) -> NeutralReceipt {
    match lease.release_with_deadline(deadline) {
        controller_port::NeutralReceipt::SerialWrite {
            connection_generation,
        } => NeutralReceipt::SerialWrite {
            connection_generation,
        },
        controller_port::NeutralReceipt::DeviceAck {
            connection_generation,
        } => NeutralReceipt::DeviceAck {
            connection_generation,
        },
        controller_port::NeutralReceipt::Failed {
            connection_generation,
            error,
        } => {
            let code = if error == ControllerError::TimedOut {
                "timed_out"
            } else {
                "neutral_failed"
            };
            NeutralReceipt::Failed {
                connection_generation,
                failure: DrainFailure::new("controller", code, error.to_string()),
            }
        }
    }
}

#[test]
fn update_waits_for_neutral_and_running_work_then_owns_install_and_restart() {
    let slot = AutomationRunSlot::default();
    let jobs = slot.background_jobs();
    let job = jobs.register("export").unwrap();
    let job_cancel = job.cancel_token();
    let updater = UpdateCoordinator::new(slot.drain_gate());
    let controller = ControllerPort::new();
    let transport = MockEasyConTransport::new();
    let generation = controller
        .connect_with("mock", Box::new(transport.clone()))
        .unwrap();
    let lease = controller.acquire().unwrap();
    let stop = StopPlan::new(
        Some(NeutralOperation::new(generation, move |context| {
            neutral_receipt(&lease, context.deadline())
        })),
        vec![],
    );
    let run = ReadinessChecker::default()
        .check_and_prepare(&(), &slot, stop)
        .admission
        .unwrap();
    assert!(slot.mark_running(&run));
    let reports_before = transport.reports().len();
    let neutral_write = transport.block_next_write();
    let (send_event, events) = mpsc::channel();
    let (finish_install, installation) = mpsc::channel();
    let competing_updater = updater.clone();
    let deadline = Instant::now() + TEST_BUDGET;

    thread::scope(|scope| {
        let update = scope.spawn(move || {
            updater.install_and_restart(
                deadline,
                Some(UpdateNeutral::new(generation, |_| {
                    panic!("排空应复用同代会话的归中操作")
                })),
                vec![],
                || {
                    send_event.send("install").unwrap();
                    installation.recv_timeout(TEST_BUDGET).unwrap();
                    Ok(())
                },
                || {
                    send_event.send("restart").unwrap();
                    Ok(())
                },
            )
        });
        assert!(neutral_write.wait_until_entered(deadline));
        assert!(run.cancel_token().is_cancelled());
        assert!(matches!(jobs.register("new"), Err(AdmissionError::Closed)));
        assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));

        neutral_write.release();
        assert!(transport.wait_for_reports(reports_before + 1, deadline));
        assert_eq!(
            transport.reports()[reports_before..],
            [SwitchReport::NEUTRAL]
        );
        assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));

        job.complete();
        assert_eq!(events.recv_timeout(TEST_BUDGET).unwrap(), "install");
        assert!(job_cancel.is_cancelled());
        let competing_update = competing_updater.install_and_restart(
            deadline,
            None,
            vec![],
            || panic!("重复请求不得安装"),
            || panic!("重复请求不得重启"),
        );
        assert!(matches!(competing_update, Err(UpdateError::AlreadyClaimed)));
        finish_install.send(()).unwrap();
        assert_eq!(events.recv_timeout(TEST_BUDGET).unwrap(), "restart");
        let outcome = update.join().unwrap().unwrap();
        assert_eq!(
            outcome.neutral,
            Some(NeutralReceipt::SerialWrite {
                connection_generation: generation
            })
        );
        assert!(outcome.report.failures.is_empty());
    });
}

#[test]
fn update_timeout_blocks_install_and_restart_even_if_the_write_is_later_released() {
    let slot = AutomationRunSlot::default();
    let updater = UpdateCoordinator::new(slot.drain_gate());
    let controller = ControllerPort::new();
    let transport = MockEasyConTransport::new();
    let generation = controller
        .connect_with("mock", Box::new(transport.clone()))
        .unwrap();
    let lease = controller.acquire().unwrap();
    let reports_before = transport.reports().len();
    let neutral_write = transport.block_next_write();

    let result = updater.install_and_restart(
        Instant::now() + Duration::from_millis(200),
        Some(UpdateNeutral::new(generation, move |context| {
            neutral_receipt(&lease, context.deadline())
        })),
        vec![],
        || panic!("归中超时后不得安装"),
        || panic!("归中超时后不得重启"),
    );
    let Err(UpdateError::DrainBlocked(outcome)) = result else {
        panic!("应返回归中超时报告，实际为 {result:?}");
    };
    assert!(outcome.report.timed_out);
    assert!(matches!(
        &outcome.neutral,
        Some(NeutralReceipt::Failed { connection_generation, failure })
            if *connection_generation == generation && failure.code == "timed_out"
    ));
    neutral_write.release();
    assert_eq!(transport.reports().len(), reports_before);
    assert!(slot.drain_gate().is_closed());
}

#[test]
fn install_failure_blocks_restart_and_closes_admission() {
    let slot = AutomationRunSlot::default();
    let updater = UpdateCoordinator::new(slot.drain_gate());
    let result = updater.install_and_restart(
        Instant::now() + TEST_BUDGET,
        None,
        vec![],
        || Err("测试安装失败".into()),
        || panic!("安装失败后不得重启"),
    );
    assert!(matches!(result, Err(UpdateError::Install(reason)) if reason == "测试安装失败"));
    assert!(slot.drain_gate().is_closed());
}

#[test]
fn a_closed_gate_does_not_transfer_shutdown_permission_to_the_installer() {
    let slot = AutomationRunSlot::default();
    let gate = slot.drain_gate();
    let deadline = Instant::now() + TEST_BUDGET;
    assert!(
        gate.drain(deadline, None, vec![])
            .report
            .failures
            .is_empty()
    );
    let updater = UpdateCoordinator::new(gate);
    let result = updater.install_and_restart(
        deadline,
        None,
        vec![],
        || panic!("其他流程关闭的排空门不得授权安装"),
        || panic!("其他流程关闭的排空门不得授权重启"),
    );
    assert!(matches!(result, Err(UpdateError::AlreadyDraining)));
}
