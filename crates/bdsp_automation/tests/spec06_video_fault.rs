use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::{AutomationRunSlot, CancelToken, Clock, ReadinessChecker, StopPlan, VirtualClock};
use bdsp_actions::{
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    video_hub::{
        CaptureSource, CaptureStatus, FrameHub, PixelFormat, PlaneLayout, RawFrame, VideoCapture,
        VideoError,
    },
    vision_ops::ocr::{MockOcrEngine, OcrEngine},
};
use bdsp_automation::ports::{
    AutomationContext, AutomationLogLevel, AutomationSink, WorkflowEvent,
};
use bdsp_ledger::{
    DelayStrategy, NeutralStatus, Phase, RoundFrozen, RoundKey, RoundOutcome, RunLedger, StopCode,
    StopReport, TaskKind,
};

struct FaultSource {
    first: Option<Arc<RawFrame>>,
    trigger: mpsc::Receiver<()>,
    error: VideoError,
}

impl CaptureSource for FaultSource {
    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        if let Some(frame) = self.first.take() {
            return Ok(frame);
        }
        match self.trigger.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(()) => Err(self.error.clone()),
            Err(_) => Err(VideoError::NoFrames),
        }
    }

    fn stop(&mut self, _: u64) -> Result<(), VideoError> {
        Ok(())
    }
}

// SPEC-01 / SPEC-06: 黑边和高对比指示框命中几何检测，只有轮前有双帧可用于几何确认。
fn overlay_frame(at: u64, zoomed: bool) -> Arc<RawFrame> {
    let (width, height) = (64, 48);
    let mut bytes = vec![0; width * height];
    for row in bytes.chunks_exact_mut(width) {
        row[5..width - 5].fill(120);
    }
    if zoomed {
        for y in 27..37 {
            for x in 44..58 {
                if y == 27 || y == 36 || x == 44 || x == 57 {
                    bytes[y * width + x] = 255;
                }
            }
        }
    }
    Arc::new(RawFrame {
        source_id: "缩放回放".into(),
        frame_id: at + 1,
        frame_seq: at + 1,
        video_generation: 1,
        captured_at_ms: at,
        width: width as u32,
        height: height as u32,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: width,
        }],
        bytes: bytes.into(),
    })
}

#[derive(Default)]
struct Sink {
    events: Mutex<Vec<WorkflowEvent>>,
    logs: Mutex<Vec<(String, AutomationLogLevel)>>,
}

impl AutomationSink for Sink {
    fn on_event(&self, event: WorkflowEvent) {
        self.events.lock().unwrap().push(event);
    }

    fn on_log(
        &self,
        _: Phase,
        _: &'static str,
        _: Option<&RoundKey>,
        level: AutomationLogLevel,
        message: String,
    ) {
        self.logs.lock().unwrap().push((message, level));
    }
}

#[test]
fn source_lost_during_wait_blocks_the_next_game_button() {
    fault_during_wait(VideoError::SourceLost, 1, false, None, 1);
}

#[test]
fn faults_at_different_wait_boundaries_preserve_the_diagnostic_and_stop_inputs() {
    for error in [
        VideoError::WindowClosed,
        VideoError::Backend("采集读取失败".into()),
    ] {
        for (fault_at, write_fails) in [(1, false), (10, false), (31, true)] {
            fault_during_wait(error.clone(), fault_at, write_fails, None, 1);
        }
    }
}

struct ZoomReplay {
    clock: Arc<VirtualClock>,
    reads: AtomicUsize,
    period_ms: u64,
    zoom_until_ms: u64,
    frames_until_ms: u64,
}

impl FrameHub for ZoomReplay {
    fn publish(&self, _: Arc<RawFrame>) -> Result<(), VideoError> {
        unreachable!()
    }

    fn latest(&self, _: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let at = self.clock.now_ms();
        if at >= self.frames_until_ms {
            return Err(VideoError::NoFrames);
        }
        let captured_at = at / self.period_ms * self.period_ms;
        Ok(overlay_frame(captured_at, captured_at < self.zoom_until_ms))
    }
}

#[test]
fn zoom_recovery_checks_geometry_without_ocr() {
    zoom_recovery(100, 200, u64::MAX, 2, true);
}

#[test]
fn zoom_recovery_requires_distinct_frames_and_verifies_home() {
    for (period, zoom_until, frames_until, homes, verified) in [
        (120, 240, u64::MAX, 2, true),
        (50, 100, u64::MAX, 0, true),
        (100, 0, u64::MAX, 0, true),
        (100, 200, 0, 0, true),
        (100, 200, 3_000, 2, false),
        (100, u64::MAX, u64::MAX, 2, false),
    ] {
        zoom_recovery(period, zoom_until, frames_until, homes, verified);
    }
}

fn zoom_recovery(
    period_ms: u64,
    zoom_until_ms: u64,
    frames_until_ms: u64,
    homes_expected: usize,
    verified: bool,
) {
    let clock = Arc::new(VirtualClock::default());
    let runtime_clock: Arc<dyn Clock> = clock.clone();
    let replay = Arc::new(ZoomReplay {
        clock: clock.clone(),
        reads: AtomicUsize::new(0),
        period_ms,
        zoom_until_ms,
        frames_until_ms,
    });
    let frame_hub: Arc<dyn FrameHub> = replay.clone();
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
    let ctx = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &runtime_clock,
        wall_now_ms: &|| clock.now_ms(),
        frame_hub: &frame_hub,
        video_generation: &|| 1,
        expected_video_gen: 1,
        controller: &controller,
        expected_controller_gen: controller.output().connection_generation,
        ocr: None,
        ledger: &RunLedger::new(),
        sink: &Sink::default(),
        sleeper: Some(&|duration, _| {
            clock.advance_by(duration);
        }),
    };

    // SPEC-01: 无 OCR 时也应读取间隔 100 ms 的放大帧，双按 HOME 并读取复验帧。
    let result = ctx.recover_zoom();
    let homes = mock
        .reports()
        .iter()
        .filter(|r| r.buttons == [SwitchButton::Home])
        .count();
    let reads = replay.reads.load(Ordering::Relaxed);
    assert_eq!(
        homes, homes_expected,
        "几何确认后才允许恢复缩放（读帧 {reads} 次）"
    );
    assert_eq!(result.is_ok(), verified, "{result:?}");
    if homes == 2 {
        assert!(reads >= 4);
    } else if frames_until_ms == 0 || zoom_until_ms == 0 {
        assert_eq!(clock.now_ms(), 0, "缺帧或非放大画面无需等待第二帧");
    }
}

// SPEC-06: 使用同样的几何命中末帧断流，只有 OCR 确认缩放才在回桌面前双按 HOME。
#[test]
fn sustained_no_frames_without_ocr_sends_one_home() {
    fault_during_wait(VideoError::NoFrames, 6_100, false, None, 1);
}

#[test]
fn sustained_no_frames_without_ocr_confirmation_sends_one_home() {
    fault_during_wait(VideoError::NoFrames, 6_100, false, Some("设置"), 1);
}

#[test]
fn sustained_no_frames_with_ocr_confirmation_sends_three_homes() {
    fault_during_wait(VideoError::NoFrames, 6_100, false, Some("縮 放"), 3);
}

fn fault_during_wait(
    error: VideoError,
    fault_at: u64,
    write_fails: bool,
    ocr_text: Option<&'static str>,
    homes_expected: usize,
) {
    let sustained = error == VideoError::NoFrames;
    let diagnostic = if sustained {
        "连续 5 秒无新帧".to_owned()
    } else {
        error.to_string()
    };
    let mut capture = VideoCapture::new(NonZeroUsize::MIN, 10, 80).unwrap();
    let hub = capture.hub();
    let (trigger, rx) = mpsc::channel();
    let generation = capture
        .start(
            FaultSource {
                first: sustained.then(|| overlay_frame(0, true)),
                trigger: rx,
                error: error.clone(),
            },
            1_000,
        )
        .unwrap();
    if sustained {
        let deadline = Instant::now() + Duration::from_secs(2);
        while hub.latest(generation).is_err() {
            assert!(Instant::now() < deadline, "采集线程未发布首帧");
            thread::yield_now();
        }
    }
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
    let ocr =
        ocr_text.map(|text| -> Arc<dyn OcrEngine> { Arc::new(MockOcrEngine::fixed(text, 1.0)) });
    let triggered = AtomicBool::new(false);
    let sleeper = |duration: Duration, _: &CancelToken| {
        clock.advance_by(duration);
        // SPEC-06: 采集故障发生在纯倒数阶段，设备代数仍保持原值。
        if clock.now_ms() >= fault_at && !triggered.swap(true, Ordering::Relaxed) {
            if sustained {
                // SPEC-06: 等待最后一帧满 6.1 秒；真实采集线程持续返回 NoFrames。
                thread::sleep(Duration::from_millis(fault_at));
                return;
            }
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
        ocr: ocr.as_ref(),
        ledger: &ledger,
        sink: &sink,
        sleeper: Some(&sleeper),
    };
    let lease = ctx.lease().unwrap();
    let before = mock.writes();
    let result = ctx.wait_ms(fault_at).and_then(|()| {
        ctx.with_action(ctx.action_context().tap_button(&lease, SwitchButton::A, 0))
    });
    assert_eq!(
        mock.writes(),
        before,
        "断流后不得再发游戏按键：{:?}",
        mock.reports()
    );
    let failure = result.unwrap_err();
    assert_eq!(failure.code, StopCode::DeviceLost);
    assert!(failure.message.ends_with(&diagnostic));
    if sustained {
        assert_eq!(
            hub.hard_fault(generation),
            Some(VideoError::NoFramesTimeout(5))
        );
        assert_eq!(
            hub.latest(generation).unwrap_err(),
            VideoError::NoFramesTimeout(5)
        );
        let last = hub.last_valid_frame(generation).unwrap();
        assert_eq!(last.frame_seq, 1);
        assert_eq!(
            hub.publish(overlay_frame(200, false)),
            Err(VideoError::FrameExpired)
        );
    }
    lease.release_neutral().unwrap();

    // SPEC-06: 先归中。仅 OCR 确认末帧处于缩放时双 HOME 退出，再单按 HOME 回桌面。
    let key = RoundKey::new(permit.run_id(), 1);
    let phase = Phase::WaitTrigger;
    ctx.start_round(
        &key,
        TaskKind::Tid,
        phase,
        RoundFrozen {
            delay: 0,
            delay_revision: None,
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
    assert!(
        report
            .detail
            .starts_with(&format!("视频采集硬故障：{diagnostic}"))
    );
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
        let home = SwitchReport {
            buttons: vec![SwitchButton::Home],
            ..SwitchReport::NEUTRAL
        };
        assert_eq!(
            sent[baseline..].iter().filter(|r| **r == home).count(),
            homes_expected,
            "OCR 模拟结果为 {ocr_text:?} 时停机发出的 HOME 次数"
        );
        let mut expected = vec![SwitchReport::NEUTRAL];
        for _ in 0..homes_expected {
            expected.extend([home.clone(), SwitchReport::NEUTRAL]);
        }
        assert_eq!(sent[baseline..], expected);
    }
    assert!(sink.logs.lock().unwrap().iter().any(
        |(message, level)| message.contains(&diagnostic) && *level == AutomationLogLevel::Warn
    ));
    assert!(
        matches!(sink.events.lock().unwrap().last(), Some(WorkflowEvent::RunStopped { report: event }) if Arc::ptr_eq(event, &report))
    );
}
