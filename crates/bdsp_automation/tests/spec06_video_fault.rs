use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::{AutomationRunSlot, CancelToken, Clock, ReadinessChecker, StopPlan, VirtualClock};
use bdsp_actions::{
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    video_hub::{CaptureSource, CaptureStatus, FrameHub, RawFrame, VideoCapture, VideoError},
};
use bdsp_automation::ports::{AutomationContext, AutomationSink, WorkflowEvent};
use bdsp_ledger::{
    DelayStrategy, NeutralStatus, Phase, RoundFrozen, RoundKey, RoundOutcome, RunLedger, StopCode,
    StopReport, TaskKind,
};

struct FaultSource {
    trigger: mpsc::Receiver<()>,
    error: VideoError,
}

impl CaptureSource for FaultSource {
    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        match self.trigger.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(()) => Err(self.error.clone()),
            Err(_) => Err(VideoError::NoFrames),
        }
    }

    fn stop(&mut self, _: u64) -> Result<(), VideoError> {
        Ok(())
    }
}

#[derive(Default)]
struct Sink {
    events: Mutex<Vec<WorkflowEvent>>,
    logs: Mutex<Vec<String>>,
}

impl AutomationSink for Sink {
    fn on_event(&self, event: WorkflowEvent) {
        self.events.lock().unwrap().push(event);
    }

    fn on_log(&self, _: Phase, _: &'static str, _: Option<&RoundKey>, message: String) {
        self.logs.lock().unwrap().push(message);
    }
}

#[test]
fn source_lost_during_wait_blocks_the_next_game_button() {
    fault_during_wait(VideoError::SourceLost, 1, false);
}

#[test]
fn faults_at_different_wait_boundaries_preserve_the_diagnostic_and_stop_inputs() {
    for error in [
        VideoError::WindowClosed,
        VideoError::Backend("采集读取失败".into()),
    ] {
        for (fault_at, write_fails) in [(1, false), (10, false), (31, true)] {
            fault_during_wait(error.clone(), fault_at, write_fails);
        }
    }
}

fn fault_during_wait(error: VideoError, fault_at: u64, write_fails: bool) {
    let mut capture = VideoCapture::new(NonZeroUsize::MIN, 10, 80).unwrap();
    let hub = capture.hub();
    let (trigger, rx) = mpsc::channel();
    let generation = capture
        .start(
            FaultSource {
                trigger: rx,
                error: error.clone(),
            },
            1_000,
        )
        .unwrap();
    let slot = AutomationRunSlot::default();
    let permit = ReadinessChecker::<()>::default()
        .check_and_prepare(&(), &slot, StopPlan::default())
        .admission
        .unwrap();
    let controller = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    controller
        .connect_with("COM17", Box::new(mock.clone()))
        .unwrap();
    let ledger = RunLedger::new();
    let clock = Arc::new(VirtualClock::default());
    let runtime_clock: Arc<dyn Clock> = clock.clone();
    let frame_hub: Arc<dyn FrameHub> = hub.clone();
    let sink = Sink::default();
    let triggered = AtomicBool::new(false);
    let sleeper = |duration: Duration, _: &CancelToken| {
        clock.advance_by(duration);
        // SPEC-06: 采集故障发生在纯倒数阶段，设备代数仍保持原值。
        if clock.now_ms() >= fault_at && !triggered.swap(true, Ordering::Relaxed) {
            trigger.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while hub.status(generation).unwrap() != CaptureStatus::Failed(error.clone()) {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
        }
    };
    let ctx = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &runtime_clock,
        wall_now_ms: &|| clock.now_ms(),
        frame_hub: &frame_hub,
        video_generation: &|| hub.generation(),
        expected_video_gen: generation,
        controller: &controller,
        expected_controller_gen: controller.output().connection_generation,
        ocr: None,
        ledger: &ledger,
        sink: &sink,
        sleeper: Some(&sleeper),
    };
    let lease = ctx.lease().unwrap();
    let before = mock.writes();
    let result = ctx.wait_ms(fault_at).and_then(|()| {
        ctx.with_action(ctx.action_context().tap_button(&lease, SwitchButton::A, 0))
    });
    assert_eq!(mock.writes(), before, "断流后不得再发游戏按键");
    let failure = result.unwrap_err();
    assert_eq!(failure.code, StopCode::DeviceLost);
    assert!(failure.message.contains(&error.to_string()));
    lease.release_neutral().unwrap();

    // SPEC-06: 无末帧的停机保护只发归中与单次 HOME，并用账本终态携带真实诊断。
    let key = RoundKey::new(permit.run_id(), 1);
    let phase = Phase::WaitTrigger;
    ctx.start_round(
        &key,
        TaskKind::Tid,
        phase,
        RoundFrozen {
            delay: 0,
            strategy: DelayStrategy::Fixed,
            species: 0,
            target: None,
            script_wait_frames: 0,
            shiny_threshold_sec: None,
        },
    )
    .unwrap();
    if write_fails {
        mock.fail_next_write(std::io::Error::other("模拟控制器断连"));
    }
    let baseline = mock.reports().len();
    let report = ctx
        .finish_run(
            &key,
            RoundOutcome::DeviceLost,
            StopReport {
                key: key.clone(),
                phase,
                code: failure.code,
                title: "设备断开".into(),
                detail: failure.message,
                evidence: Vec::new(),
                candidate_ids: Vec::new(),
                suggestions: Vec::new(),
                outcome: None,
                inputs_stopped: None,
                controller_neutral: None,
                candidate_refs: Vec::new(),
                frame_preserved: None,
                frame_path: None,
            },
        )
        .unwrap();
    assert!(report.detail.contains(&error.to_string()));
    assert_eq!(report.code, StopCode::DeviceLost);
    assert_eq!(report.inputs_stopped, Some(true));
    let sent = mock.reports();
    let neutral = report.controller_neutral.as_ref().unwrap();
    if write_fails {
        assert_eq!(neutral.status, NeutralStatus::Failed);
        assert!(
            sent[baseline..]
                .iter()
                .all(|report| report == &SwitchReport::NEUTRAL)
        );
    } else {
        assert_eq!(neutral.status, NeutralStatus::Unconfirmed);
        assert_eq!(
            sent[baseline..],
            [
                SwitchReport::NEUTRAL,
                SwitchReport {
                    buttons: vec![SwitchButton::Home],
                    ..SwitchReport::NEUTRAL
                },
                SwitchReport::NEUTRAL
            ]
        );
    }
    assert!(
        sink.logs
            .lock()
            .unwrap()
            .iter()
            .any(|message| message.contains(&error.to_string()))
    );
    assert!(
        matches!(sink.events.lock().unwrap().last(), Some(WorkflowEvent::RunStopped { report: event }) if Arc::ptr_eq(event, &report))
    );
}
