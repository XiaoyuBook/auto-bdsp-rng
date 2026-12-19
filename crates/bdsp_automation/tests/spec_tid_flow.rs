use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use arbiter::{
    AutomationRunSlot, CancelToken, Clock, ReadinessChecker, RunSlotState, StopPlan, VirtualClock,
};
use bdsp_actions::{
    blink::{BLINK_WAKE_SETTLE_MS, BlinkCaptureConfig, BlinkEntryMode, EyeTemplate},
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    video_hub::{FrameHub, PixelFormat, PlaneLayout, RawFrame, VideoError},
    vision_ops::{
        ocr::{MockOcrEngine, OcrEngine, OcrPath},
        pixel::{GrayImage, Rect},
    },
};
use bdsp_automation::{
    ports::{
        AutomationContext, AutomationLogLevel, AutomationSink, NamingResultWire, NamingStatus,
        VideoClock, WorkflowEvent, WorkflowFailure,
    },
    scripts::FrozenScript,
    tid::{TidRunFrozen, TidRunner},
};
use bdsp_config_store::configs::{LoopMode, StartPoint, TidConfig};
use bdsp_ledger::{Phase, RoundKey, RunLedger, StopCode, StopReport, TimelineKind};
use bdsp_rng::{
    generator::{IdFilter, ScanRange, generate_ids},
    munchlax::MunchlaxAdvanceCounter,
    prng::{SeedPair64, Xorshift128},
};
use ecs_runtime::ScriptBundle;

const SEED: SeedPair64 = SeedPair64(0x1111111122222222, 0x3333333344444444);
const OPEN: [u8; 4] = [0, 0, 255, 255];
const CLOSED: [u8; 4] = [0, 128, 128, 255];
const KEEPALIVE_WRITE_ERROR: &str = "模拟保活串口写入失败";
const WAKE_OFFSET_MS: u64 = 100 + BLINK_WAKE_SETTLE_MS;

#[derive(Clone, Copy)]
enum Capture {
    Timeout,
    BadSeed,
    Good,
}

// SPEC-18: 接管归中在首个进度事件之前，和按眨次触发的 L 写入分开注入。
enum KeepaliveFault {
    None,
    LeaseTimeout,
    LeaseBusy,
    CancelOnNeutral,
    VideoChangedOnNeutral,
    Blink(u32),
}

/// 从已知末眨种子回推 63 个间隔。坏样本收齐 64 眨，但每个间隔都超出求解窗。
fn frames(mode: Capture) -> Vec<(u64, bool)> {
    let mut frames = vec![(0, false)];
    if matches!(mode, Capture::Timeout) {
        return frames;
    }
    frames.extend([(100, true), (850, false)]);
    let mut rng = Xorshift128::new(SEED);
    rng.rewind(63);
    let mut time = 2.0_f64;
    for index in 0..64 {
        let at = WAKE_OFFSET_MS + (time * 1000.0).round() as u64;
        frames.push((at, true));
        if index != 63 {
            frames.push((at + 710, false));
        }
        time += if matches!(mode, Capture::Good) {
            rng.rangefloat(100.0, 370.0) / 30.0 - 0.048
        } else {
            13.0
        };
    }
    frames
}

struct Replay {
    clock: Arc<VirtualClock>,
    frames: Vec<Vec<(u64, bool)>>,
    origin: AtomicU64,
    captures: AtomicUsize,
    reads: AtomicUsize,
    screen: AtomicBool,
}

impl FrameHub for Replay {
    fn publish(&self, _: Arc<RawFrame>) -> Result<(), VideoError> {
        unreachable!("回放帧由单调时钟生成")
    }

    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.reads.fetch_add(1, Relaxed);
        let now = self.clock.now_ms();
        let origin = self.origin.load(Relaxed);
        let capture = self.captures.load(Relaxed);
        let (index, at, closed) = if self.screen.load(Relaxed) {
            (0, now, false)
        } else if capture == 0 {
            (0, 0, false)
        } else {
            let frames = &self.frames[(capture - 1).min(self.frames.len() - 1)];
            let index = frames.partition_point(|&(ms, _)| ms <= now - origin) - 1;
            let (at, closed) = frames[index];
            (index, origin + at, closed)
        };
        let id = at * 256 + index as u64 + 1;
        Ok(Arc::new(RawFrame {
            source_id: "tid-spec".into(),
            frame_id: id,
            frame_seq: id,
            video_generation: generation,
            captured_at_ms: at,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 2,
            }],
            bytes: Vec::from(if closed { CLOSED } else { OPEN }).into(),
        }))
    }
}

#[derive(Default)]
struct Lag {
    // SPEC-14/22：只在搜索分块检查时推进虚拟毫秒，避免用机器负载判定是否扫描了无用尾段。
    search_poll_ms: u64,
    search_fault: Option<StopCode>,
    solve_ms: u64,
    before_script_ms: u64,
    first_input_ms: u64,
    // SPEC-14：指定取名解释器完成准备时距第 64 眨的微秒数，消除采样轮询误差。
    ready_us: Option<u64>,
    compare_rows: bool,
}

// 记录阶段、事件码、轮次和玩家可见说明，供回放比较失败顺序。
type ReplayLog = (
    Phase,
    &'static str,
    Option<RoundKey>,
    AutomationLogLevel,
    String,
);

struct Events<'a> {
    replay: &'a Replay,
    mock: &'a MockEasyConTransport,
    lag: &'a Lag,
    fail_keepalive_at: Option<u32>,
    logs: Mutex<Vec<ReplayLog>>,
    zoom: &'a AtomicUsize,
    zoom_at_capture: Mutex<Vec<usize>>,
    observed: Mutex<Vec<WorkflowEvent>>,
    searching: AtomicBool,
    reads_at_search: AtomicUsize,
    writes_at_search: AtomicUsize,
    measured_at: AtomicU64,
    solve_started: OnceLock<Instant>,
    lock_us: AtomicU64,
    naming_started: AtomicBool,
}

impl AutomationSink for Events<'_> {
    fn on_event(&self, event: WorkflowEvent) {
        match &event {
            WorkflowEvent::CaptureProgress { done: 0, .. } => {
                self.zoom_at_capture
                    .lock()
                    .unwrap()
                    .push(self.zoom.load(Relaxed));
                self.replay
                    .origin
                    .store(self.replay.clock.now_ms(), Relaxed);
                self.replay.captures.fetch_add(1, Relaxed);
            }
            WorkflowEvent::CaptureProgress { done: 64, .. } => {
                self.solve_started.get_or_init(Instant::now);
                let capture = self.replay.captures.load(Relaxed);
                let frames = &self.replay.frames[(capture - 1).min(self.replay.frames.len() - 1)];
                let measured = self.replay.origin.load(Relaxed) + frames.last().unwrap().0;
                self.measured_at.store(measured, Relaxed);
                // SPEC-14: 最终闭眼时间已锁定，此处模拟求解消耗的单调时间。
                self.replay
                    .clock
                    .advance_by(Duration::from_millis(self.lag.solve_ms));
            }
            WorkflowEvent::PhaseChanged {
                phase: Phase::Search,
                ..
            } => self.searching.store(true, Relaxed),
            WorkflowEvent::TidRowsPublished { .. } => {
                let elapsed = self.solve_started.get().unwrap().elapsed();
                self.lock_us.store(elapsed.as_micros() as u64, Relaxed);
                self.searching.store(false, Relaxed);
                self.reads_at_search
                    .store(self.replay.reads.load(Relaxed), Relaxed);
                self.writes_at_search
                    .store(self.mock.writes().len(), Relaxed);
            }
            WorkflowEvent::PhaseChanged {
                phase: Phase::Naming,
                ..
            } => {
                self.replay
                    .clock
                    .advance_by(Duration::from_millis(self.lag.before_script_ms));
            }
            WorkflowEvent::PhaseChanged {
                phase: Phase::Ocr, ..
            } => {
                // 回放可读的新屏幕帧，使旧实现确实调用一次屏幕 OCR。
                self.replay.screen.store(true, Relaxed);
            }
            _ => {}
        }
        if let WorkflowEvent::CaptureProgress { done, .. } = &event
            && self.fail_keepalive_at == Some(*done)
        {
            // SPEC-18: 动作层先发布进度，随后发送同一眨的 L 保活。
            self.mock
                .fail_next_write(io::Error::other(KEEPALIVE_WRITE_ERROR));
        }
        self.observed.lock().unwrap().push(event);
    }

    fn on_log(
        &self,
        phase: Phase,
        source: &'static str,
        key: Option<&RoundKey>,
        level: AutomationLogLevel,
        text: String,
    ) {
        self.logs
            .lock()
            .unwrap()
            .push((phase, source, key.cloned(), level, text));
    }

    fn on_script_output(
        &self,
        _: bool,
        message: &str,
        _: &ecs_runtime::ScriptLocation,
        _: Option<&RoundKey>,
    ) {
        if message == "tid-naming-start" {
            self.naming_started.store(true, Relaxed);
            if let Some(offset) = self.lag.ready_us {
                assert!(
                    self.replay
                        .clock
                        .advance_to_us(self.measured_at.load(Relaxed) * 1000 + offset)
                );
            }
        }
    }
}

fn config(targets: Vec<u32>) -> TidConfig {
    TidConfig {
        targets,
        start: StartPoint::Capture,
        range: 13,
        delay: 2,
        ..TidConfig::default()
    }
}

fn freeze(
    config: TidConfig,
    seed_script: bool,
    timeout_ms: u64,
    wait_ms: u64,
) -> Result<TidRunFrozen, WorkflowFailure> {
    let script = |name, text| FrozenScript::compile(&ScriptBundle::standalone(name, text)).unwrap();
    TidRunFrozen::new(
        config,
        EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap(),
        BlinkCaptureConfig {
            region: Rect::full(2, 2),
            threshold: 0.9,
            entry: BlinkEntryMode::ManualOrConfigTest,
            timeout_ms,
        },
        seed_script.then(|| script("seed.ecs", "B 100\n".to_owned())),
        script(
            "name.ecs",
            format!("PRINT 'tid-naming-start'\nWAIT {wait_ms}\nA 100\n"),
        ),
    )
}

struct ResultWire {
    report: Arc<StopReport>,
    events: Vec<WorkflowEvent>,
    logs: Vec<ReplayLog>,
    zoom_at_capture: Vec<usize>,
    seed_runs: usize,
    reads_after_search: usize,
    ocr_calls: usize,
    writes_after_search: usize,
    keepalive_writes: usize,
    sent_game_input: bool,
    measured_at: u64,
    lock_us: u64,
    retained: allocations::Stats,
    naming_started: bool,
}

impl ResultWire {
    fn naming(&self) -> &NamingResultWire {
        self.events
            .iter()
            .find_map(|event| match event {
                WorkflowEvent::NamingFinished { result } => Some(result),
                _ => None,
            })
            .expect("需要取名结果")
    }

    fn entered_naming(&self) -> bool {
        self.events.iter().any(|event| {
            matches!(
                event,
                WorkflowEvent::PhaseChanged {
                    phase: Phase::Naming,
                    ..
                }
            )
        })
    }
}

/// 运行真实采集、求解、冻结脚本和租约，只替换视频、串口及共享单调时钟。
fn run(config: TidConfig, seed: bool, captures: &[Capture], lag: Lag) -> ResultWire {
    run_with_keepalive_fault(config, seed, captures, lag, KeepaliveFault::None)
}

fn run_with_keepalive_fault(
    config: TidConfig,
    seed: bool,
    captures: &[Capture],
    lag: Lag,
    fault: KeepaliveFault,
) -> ResultWire {
    let timeout = if captures.iter().all(|c| matches!(c, Capture::Timeout)) {
        40
    } else {
        900_000
    };
    let frozen = freeze(config, seed, timeout, lag.first_input_ms).unwrap();
    let clock = Arc::new(VirtualClock::default());
    // 非零原点保证 TID Anchoring 没有混用进程时间或墙钟。
    clock.advance_by(Duration::from_secs(50));
    let replay = Arc::new(Replay {
        clock: clock.clone(),
        frames: captures.iter().copied().map(frames).collect(),
        origin: 0.into(),
        captures: 0.into(),
        reads: 0.into(),
        screen: false.into(),
    });
    let slot = AutomationRunSlot::default();
    let permit = ReadinessChecker::<()>::default()
        .check_and_prepare(&(), &slot, StopPlan::default())
        .admission
        .unwrap();
    let controller = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    let controller_generation = controller
        .connect_with("COM17", Box::new(mock.clone()))
        .unwrap();
    let _reservation = matches!(fault, KeepaliveFault::LeaseBusy).then(|| {
        controller
            .reserve_for_automation(controller_generation)
            .unwrap()
    });
    let video_generation = Arc::new(AtomicU64::new(1));
    let fail_keepalive_at = match fault {
        KeepaliveFault::None | KeepaliveFault::LeaseBusy => None,
        KeepaliveFault::LeaseTimeout => {
            mock.fail_next_write(io::ErrorKind::TimedOut.into());
            None
        }
        // SPEC-18: 在归中已写出、租约复查前确定性地触发取消或换代。
        KeepaliveFault::CancelOnNeutral => {
            let token = permit.cancel_token();
            mock.observe_reports(move |_| {
                token.cancel();
            });
            None
        }
        KeepaliveFault::VideoChangedOnNeutral => {
            let generation = video_generation.clone();
            mock.observe_reports(move |_| generation.store(2, Relaxed));
            None
        }
        KeepaliveFault::Blink(blink) => Some(blink),
    };
    let zoom = Arc::new(AtomicUsize::new(0));
    let ocr_calls = Arc::new(AtomicUsize::new(0));
    let sink = Events {
        replay: &replay,
        mock: &mock,
        lag: &lag,
        fail_keepalive_at,
        logs: Mutex::default(),
        zoom: &zoom,
        zoom_at_capture: Mutex::default(),
        observed: Mutex::default(),
        searching: false.into(),
        reads_at_search: 0.into(),
        writes_at_search: 0.into(),
        measured_at: 0.into(),
        solve_started: OnceLock::new(),
        lock_us: 0.into(),
        naming_started: false.into(),
    };
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new({
        let (zoom, calls) = (zoom.clone(), ocr_calls.clone());
        move |_, path| {
            calls.fetch_add(1, Relaxed);
            if path == OcrPath::DetRec {
                zoom.fetch_add(1, Relaxed);
            }
            Ok(("065781".to_owned(), 0.99))
        }
    }));
    let runtime_clock: Arc<dyn Clock> = clock.clone();
    let hub: Arc<dyn FrameHub> = replay.clone();
    let ledger = RunLedger::new();
    let search_polls = AtomicUsize::new(0);
    let ctx = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &runtime_clock,
        wall_now_ms: &|| 1_700_000_000_000 + clock.now_ms(),
        frame_hub: &hub,
        video_generation: &|| {
            // SPEC-14：在生产任务检查设备的分块边界注入计算耗时，求解和取名仍走各自的原时钟。
            if sink.searching.load(Relaxed) {
                clock.advance_by(Duration::from_millis(lag.search_poll_ms));
                if search_polls.fetch_add(1, Relaxed) == 0 {
                    match lag.search_fault {
                        Some(StopCode::UserStopped) => {
                            permit.cancel_token().cancel();
                        }
                        Some(StopCode::DeviceLost) => video_generation.store(2, Relaxed),
                        _ => {}
                    }
                }
            }
            video_generation.load(Relaxed)
        },
        expected_video_gen: 1,
        controller: &controller,
        expected_controller_gen: controller_generation,
        ocr: Some(&ocr),
        ledger: &ledger,
        sink: &sink,
        sleeper: Some(&|duration: Duration, _: &CancelToken| {
            clock.advance_by(duration);
        }),
    };
    let report = TidRunner.run(&ctx, &frozen).unwrap();
    assert_eq!(slot.state(), RunSlotState::Idle);
    assert!(!controller.output().lease_active);
    if lag.compare_rows {
        let snapshot = ledger.snapshot();
        let round = snapshot.round(&RoundKey::new(permit.run_id(), 1)).unwrap();
        let rows = round.tid_rows.as_ref().unwrap();
        compare_text_schedule(rows, frozen.config(), sink.measured_at.load(Relaxed));
    }
    let reports = mock.reports();
    ResultWire {
        report,
        events: sink.observed.into_inner().unwrap(),
        logs: sink.logs.into_inner().unwrap(),
        zoom_at_capture: sink.zoom_at_capture.into_inner().unwrap(),
        seed_runs: reports
            .iter()
            .filter(|r| r.buttons == [SwitchButton::B])
            .count(),
        reads_after_search: replay.reads.load(Relaxed) - sink.reads_at_search.load(Relaxed),
        ocr_calls: ocr_calls.load(Relaxed),
        writes_after_search: mock.writes().len() - sink.writes_at_search.load(Relaxed),
        keepalive_writes: reports
            .iter()
            .filter(|report| report.buttons == [SwitchButton::L])
            .count(),
        sent_game_input: reports.iter().any(|r| *r != SwitchReport::NEUTRAL),
        measured_at: sink.measured_at.load(Relaxed),
        lock_us: sink.lock_us.load(Relaxed),
        retained: allocations::sample(),
        naming_started: sink.naming_started.load(Relaxed),
    }
}

fn run_lease_fault(fault: KeepaliveFault) -> ResultWire {
    let result = run_with_keepalive_fault(
        config(vec![65_781]),
        false,
        &[Capture::Good],
        Lag::default(),
        fault,
    );
    assert!(!result.sent_game_input);
    assert!(
        !result
            .events
            .iter()
            .any(|event| matches!(event, WorkflowEvent::CaptureProgress { .. }))
    );
    result
}

#[test]
fn keepalive_lease_failures_are_reported_before_capture() {
    // SPEC-18: 接管归中超时和占锁失败时尚无眨次，保留底层原因与原停机码。
    for (fault, code, reason) in [
        (
            KeepaliveFault::LeaseTimeout,
            StopCode::DeviceLost,
            "CONTROLLER_LOST",
        ),
        (
            KeepaliveFault::LeaseBusy,
            StopCode::ScriptError,
            "CONTROLLER_BUSY",
        ),
    ] {
        let result = run_lease_fault(fault);
        assert_eq!(result.report.code, code);
        assert_eq!(result.report.detail, reason);
        assert_keepalive_warning(&result, "保活租约失败", reason);
    }
}

#[test]
fn cancellation_or_video_change_during_takeover_has_no_keepalive_warning() {
    // SPEC-18: 归中成功后运行才失效，要沿用停止原因，不能给玩家报串口故障。
    for (fault, code) in [
        (KeepaliveFault::CancelOnNeutral, StopCode::UserStopped),
        (KeepaliveFault::VideoChangedOnNeutral, StopCode::DeviceLost),
    ] {
        let result = run_lease_fault(fault);
        assert_eq!(result.report.code, code);
        assert!(
            !result
                .logs
                .iter()
                .any(|(_, _, _, _, text)| text.contains("保活"))
        );
        assert!(!result.events.iter().any(|event| {
            matches!(event, WorkflowEvent::TimelineAppended { item }
                if item.kind == TimelineKind::Warn && item.text.contains("保活"))
        }));
    }
}

#[test]
fn tenth_blink_write_failure_is_reported_before_device_loss() {
    // SPEC-18: 固定反例。L 写入失败引发换代，停机说明仍是设备失联，告警须保留原始原因。
    assert_keepalive_failure_is_reported(10);
}

#[test]
fn every_scheduled_tid_keepalive_reports_failure_and_final_blink_sends_no_keepalive() {
    // SPEC-18: 枚举 64 眨的所有保活点，确保每个眨次都保留写入错误。
    for blink in (10..64).step_by(10) {
        assert_keepalive_failure_is_reported(blink);
    }
    // 无故障时收满 64 眨，包含采集前唤醒和十至六十眨保活，末眨不补按。
    let mut settings = config(ids(4, 0));
    settings.delay = 4;
    let result = run(settings, false, &[Capture::Good], Lag::default());
    assert_eq!(result.report.code, StopCode::Completed);
    assert!(
        result
            .events
            .iter()
            .any(|event| matches!(event, WorkflowEvent::CaptureProgress { done: 64, .. }))
    );
    assert_eq!(result.keepalive_writes, 7);
}

fn assert_keepalive_failure_is_reported(blink: u32) {
    let result = run_with_keepalive_fault(
        config(vec![65_781]),
        false,
        &[Capture::Good],
        Lag::default(),
        KeepaliveFault::Blink(blink),
    );
    assert_eq!(result.report.code, StopCode::DeviceLost);
    assert_eq!(result.report.detail, "控制器已经断开或换代");
    assert_keepalive_warning(
        &result,
        &format!("第 {blink} 眨保活失败"),
        KEEPALIVE_WRITE_ERROR,
    );
    let last_blink = result
        .events
        .iter()
        .filter_map(|event| match event {
            WorkflowEvent::CaptureProgress { done, .. } => Some(*done),
            _ => None,
        })
        .next_back();
    assert_eq!(last_blink, Some(blink));
    assert_eq!(result.keepalive_writes, (blink / 10) as usize);
}

// SPEC-18: 日志与停机前的警告时间线都应携带当前轮次及底层失败原因，且各出现一次。
fn assert_keepalive_warning(result: &ResultWire, prefix: &str, reason: &str) {
    let matches_warning = |text: &str| text.contains(prefix) && text.contains(reason);
    let timeline = result
        .events
        .iter()
        .take_while(|event| !matches!(event, WorkflowEvent::RunStopped { .. }))
        .filter(|event| match event {
            WorkflowEvent::TimelineAppended { item } => {
                item.kind == TimelineKind::Warn
                    && item.key == result.report.key
                    && matches_warning(&item.text)
            }
            _ => false,
        })
        .count();
    let log = result
        .logs
        .iter()
        .filter(|(phase, source, key, _level, text)| {
            *phase == Phase::Capture
                && *source == "tid"
                && key.as_ref() == Some(&result.report.key)
                && matches_warning(text)
        })
        .count();
    assert!(result.logs.iter().any(|(phase, source, key, level, text)| {
        *phase == Phase::Capture
            && *source == "tid"
            && key.as_ref() == Some(&result.report.key)
            && *level == AutomationLogLevel::Warn
            && matches_warning(text)
    }));
    assert_eq!(
        (timeline, log),
        (1, 1),
        "{prefix}，停机说明：{}",
        result.report.detail
    );
}

#[test]
fn capture_timeout_with_zero_legacy_retries_restarts_counted_round() {
    // SPEC-13: 固定反例，旧实现第 1 轮就以 CaptureExhausted 停机。
    let mut config = config(vec![65_781]);
    config.loop_mode = LoopMode::Count { count: 2 };
    config.capture_retries = 0;
    let result = run(config, true, &[Capture::Timeout], Lag::default());
    assert_eq!(result.report.code, StopCode::CaptureExhausted);
    assert_eq!(result.report.key.round, 2);
    assert_eq!(result.seed_runs, 1);
    assert_eq!(result.zoom_at_capture, [0, 1]);
}

#[test]
fn range_above_old_million_cap_freezes() {
    // SPEC-22: 固定反例，前端和存储均接受的范围必须能冻结运行。
    let mut config = config(vec![65_781]);
    config.range = 1_500_000;
    assert!(freeze(config, false, 40, 0).is_ok());
}

#[test]
fn legacy_screen_ocr_setting_does_not_read_after_naming() {
    // SPEC-24: 固定反例，历史开关和可用 OCR 同时存在也不能接管取名后的画面。
    for mode in [
        LoopMode::Once,
        LoopMode::Count { count: 2 },
        LoopMode::Infinite,
    ] {
        for enabled in [false, true] {
            let mut settings = config(vec![65_781]);
            settings.loop_mode = mode;
            let mut legacy = serde_json::to_value(settings).unwrap();
            legacy["ocrEnabled"] = enabled.into();
            let result = run(
                serde_json::from_value(legacy).unwrap(),
                true,
                &[Capture::Good],
                Lag::default(),
            );
            assert_eq!(result.report.code, StopCode::Completed);
            assert_eq!(result.report.key.round, 1);
            assert_eq!(result.naming().status, NamingStatus::Done);
            assert_eq!(result.ocr_calls, 0);
            assert_eq!(result.reads_after_search, 0);
            assert_eq!(result.seed_runs, 0);
        }
    }
}

#[test]
fn capture_and_solver_failures_follow_round_policy() {
    // SPEC-13 / SPEC-LOOP: 兼容字段的值不影响尝试轮次，且没有脚本就停在本轮。
    for (mode, has_seed, expected) in [
        (LoopMode::Once, true, 1),
        (LoopMode::Count { count: 1 }, true, 1),
        (LoopMode::Count { count: 3 }, true, 3),
        (LoopMode::Count { count: 3 }, false, 1),
        (LoopMode::Infinite, false, 1),
    ] {
        for retries in [0, 1, 99] {
            let mut settings = config(vec![65_781]);
            settings.loop_mode = mode;
            settings.capture_retries = retries;
            let result = run(settings, has_seed, &[Capture::Timeout], Lag::default());
            assert_eq!(result.report.code, StopCode::CaptureExhausted);
            assert_eq!(result.report.key.round, expected);
            assert_eq!(result.seed_runs, (expected - 1) as usize);
            assert_eq!(
                result.zoom_at_capture,
                (0..expected as usize).collect::<Vec<_>>()
            );
        }
    }

    // 64 眨齐全也可能求解失败。无限模式在重开后成功取名即停机。
    let mut settings = config(vec![65_781]);
    settings.loop_mode = LoopMode::Infinite;
    let result = run(
        settings,
        true,
        &[Capture::BadSeed, Capture::Good],
        Lag::default(),
    );
    assert_eq!(result.report.code, StopCode::Completed);
    assert_eq!(result.report.key.round, 2);
    assert_eq!(result.seed_runs, 1);
    assert_eq!(result.zoom_at_capture, [0, 1]);
    assert!(result.events.iter().any(|event| matches!(event,
        WorkflowEvent::TimelineAppended { item } if item.text.contains("眨眼求解失败")
    )));
}

#[test]
fn first_script_start_checks_zoom_before_capture() {
    // SPEC-01: 启动测种脚本与重开一致，首轮直接捕获的行为由轮次用例锁定。
    let mut settings = config(vec![65_781]);
    settings.start = StartPoint::Script;
    let result = run(settings, true, &[Capture::Timeout], Lag::default());
    assert_eq!(result.seed_runs, 1);
    assert_eq!(result.zoom_at_capture, [1]);
}

fn ids(from: u64, extra: u64) -> Vec<u32> {
    generate_ids(
        SEED,
        ScanRange {
            initial_adv: from,
            extra_adv: extra,
            offset: 0,
        },
        IdFilter::default(),
        None,
    )
    .unwrap()
    .into_iter()
    .map(|row| row.display_tid)
    .collect()
}

#[test]
fn range_bounds_and_large_scan_reach_final_candidate() {
    // SPEC-22: 范围与 ID 空间独立，隔离大范围表的内存占用。
    for (range, valid) in [
        (0, true),
        (999_999, true),
        (1_000_000, true),
        (2_000_000, true),
        (1_000_000_000, true),
        (1_000_000_001, false),
        (u32::MAX, false),
    ] {
        let mut settings = config(vec![65_781]);
        settings.range = range;
        assert_eq!(
            freeze(settings, false, 40, 0).is_ok(),
            valid,
            "range={range}"
        );
    }
    const END: u32 = 2_000_000;
    let target = ids(u64::from(END), 0)[0];
    let mut settings = config(vec![65_781, target]);
    settings.range = END;
    settings.delay = END;
    let result = run(settings, false, &[Capture::Good], Lag::default());
    assert_eq!(result.report.code, StopCode::Completed);
    assert_eq!(result.naming().target_adv, u64::from(END));
    assert_eq!(result.naming().trigger_adv, 0);
    assert!(result.events.iter().any(|event| matches!(event,
        WorkflowEvent::TidRowsPublished { total: 8193, matches, .. } if matches.contains(&u64::from(END))
    )));
}

#[test]
fn earliest_pool_match_must_have_nonnegative_trigger() {
    // SPEC-22: 枚举 Delay 边界及池顺序。结果只按可达 Adv 排序，与输入顺序无关。
    let rows = ids(0, 13);
    for delay in [0, 4, 5, 13, 14] {
        for pool in [[rows[4], rows[13]], [rows[13], rows[4]]] {
            let mut settings = config(pool.into());
            settings.delay = delay;
            let result = run(settings, false, &[Capture::Good], Lag::default());
            let expected = rows
                .iter()
                .enumerate()
                .skip(delay as usize)
                .find(|(_, tid)| pool.contains(tid));
            if let Some((adv, tid)) = expected {
                assert_eq!(result.report.code, StopCode::Completed);
                assert_eq!(result.naming().target_tid, *tid);
                assert_eq!(result.naming().target_adv, adv as u64);
                assert_eq!(result.naming().trigger_adv, adv as i64 - i64::from(delay));
            } else {
                assert_eq!(result.report.code, StopCode::NoCandidate);
                assert_eq!(result.writes_after_search, 0);
            }
        }
    }
}

#[test]
fn desktop_clock_keeps_submillisecond_time_on_the_video_origin() {
    // SPEC-08/14：手柄将写入时要复核微秒，不能退回 Clock 缺省的整毫秒乘 1000。
    // 用两次视频读数夹住同一桌面时钟，不假设宿主调度必须在特定时长内完成。
    let mut fine = false;
    for _ in 0..4096 {
        let before = bdsp_actions::video_hub::monotonic_ms();
        let us = VideoClock.now_us();
        let after = bdsp_actions::video_hub::monotonic_ms();
        assert!((before..=after).contains(&(us / 1000)));
        fine |= !us.is_multiple_of(1000);
    }
    assert!(fine, "生产时钟丢失了所有毫秒以下读数");
}

#[test]
fn tid_first_input_rejects_the_first_microsecond_after_the_next_blink() {
    // SPEC-14：归档 Xorshift 的首字 0xdd444c44，低 23 位插值得下一眨 7482802.44801074 μs。
    // 在同一毫秒内跨过边界，实际串口从一次 A 按下和松开变为零输入。
    for (us, expected, writes) in [
        (7_482_802, StopCode::Completed, 2),
        (7_482_803, StopCode::MissedTrigger, 0),
        (7_482_900, StopCode::MissedTrigger, 0),
    ] {
        let mut settings = config(vec![757060]);
        settings.range = 0;
        settings.delay = 0;
        let result = run(
            settings,
            false,
            &[Capture::Good],
            Lag {
                ready_us: Some(us),
                ..Lag::default()
            },
        );
        assert_eq!(result.report.code, expected, "{us} μs");
        assert_eq!(result.writes_after_search, writes);
        assert_eq!(result.naming().actual_adv, u64::from(writes == 0));
        assert!((result.naming().waited_ms * 1000.0 - us as f64).abs() < 0.001);
    }
}

#[test]
fn measured_at_last_blink_is_shared_by_both_late_fences() {
    let target = ids(4, 0)[0];
    // SPEC-14: 目标触发 Adv=0。分别在测种求解、脚本准备、解释器首键之前跨过下一眨。
    for lag in [
        Lag::default(),
        Lag {
            solve_ms: 13_000,
            ..Lag::default()
        },
        Lag {
            before_script_ms: 13_000,
            ..Lag::default()
        },
        Lag {
            first_input_ms: 13_000,
            ..Lag::default()
        },
        Lag {
            solve_ms: 35_000,
            ..Lag::default()
        },
    ] {
        let inserted = lag.solve_ms + lag.before_script_ms + lag.first_input_ms;
        let entered_naming = lag.solve_ms == 0;
        let script_started = entered_naming && lag.before_script_ms == 0;
        let mut settings = config(vec![target]);
        settings.delay = 4;
        let result = run(settings, false, &[Capture::Good], lag);
        let naming = result.naming();
        let mut counter =
            MunchlaxAdvanceCounter::new(SEED.into(), 0, result.measured_at as f64 / 1000.0)
                .unwrap();
        let now = (result.measured_at as f64 + naming.waited_ms) / 1000.0;
        counter.advance_to(now).unwrap();
        assert_eq!(naming.trigger_adv, 0);
        assert_eq!(naming.actual_adv, counter.current_advances());
        assert!((inserted as f64..=inserted as f64 + 15.0).contains(&naming.waited_ms));
        assert_eq!(result.entered_naming(), entered_naming);
        assert_eq!(result.naming_started, script_started);
        if inserted == 0 {
            assert_eq!(result.report.code, StopCode::Completed);
            assert_eq!(naming.actual_adv, 0);
        } else {
            assert_eq!(result.report.code, StopCode::MissedTrigger);
            assert_eq!(naming.status, NamingStatus::SkippedLate);
            assert!(naming.actual_adv > 0);
            assert_eq!(result.writes_after_search, 0);
        }
    }
}

#[test]
fn sparse_search_ends_after_the_preview_and_earliest_reachable_target() {
    // SPEC-14/22：首眨在 7482.802 ms。每个搜索检查点模拟 40 ms，扫完 245 块必然错过触发 0。
    // 首块里其它命中仍要展示。目标在第二块时只追加锁定行，不能被首块内的负触发帧抢占。
    let reference = ids(0, 8194);
    assert_eq!(reference[2], 809900);
    for (end, lock, expected_rows) in [
        (2_000_000, 2, 8192),
        (2_000_000, 8193, 8193),
        (8194, 2, 8195),
    ] {
        let pool = vec![
            reference[8194],
            reference[8193],
            reference[8191],
            reference[2],
            reference[0],
        ];
        let mut cfg = config(pool.clone());
        cfg.range = end;
        cfg.delay = lock;
        let result = run(
            cfg,
            false,
            &[Capture::Good],
            Lag {
                search_poll_ms: 40,
                ..Lag::default()
            },
        );
        let naming = result.naming();
        assert_eq!(
            result.report.code,
            StopCode::Completed,
            "范围 {end}，锁定 {lock}，实际 {}",
            naming.actual_adv
        );
        assert_eq!(
            (naming.target_adv, naming.trigger_adv, naming.actual_adv),
            (u64::from(lock), 0, 0)
        );
        assert_eq!(naming.target_tid, reference[lock as usize]);
        assert!(result.naming_started && naming.waited_ms > 0.0);
        assert_eq!(result.writes_after_search, 2);
        let expected: Vec<_> = reference
            .iter()
            .enumerate()
            .filter(|(i, id)| {
                (*i < 8192 || *i == lock as usize || end == 8194) && pool.contains(id)
            })
            .map(|(i, _)| i as u64)
            .collect();
        assert!(result.events.iter().any(|event| matches!(event,
            WorkflowEvent::TidRowsPublished { total, matches, .. }
                if *total == expected_rows && matches == &expected
        )));
    }
}

#[test]
fn sparse_search_checks_stop_and_video_before_publishing_a_hit() {
    // SPEC-06/14：进入首块后用户取消或视频换代，不能发布目标、取名或留下控制器租约。
    for code in [StopCode::UserStopped, StopCode::DeviceLost] {
        let mut cfg = config(vec![809900]);
        cfg.range = 2_000_000;
        let result = run(
            cfg,
            false,
            &[Capture::Good],
            Lag {
                search_fault: Some(code),
                ..Lag::default()
            },
        );
        assert_eq!(result.report.code, code);
        assert!(
            !result
                .events
                .iter()
                .any(|event| matches!(event, WorkflowEvent::TidRowsPublished { .. }))
        );
        assert!(!result.entered_naming() && !result.naming_started);
        assert_eq!(result.keepalive_writes, 7);
    }
}

#[test]
#[ignore = "Release 自动 TID 百万帧基准"]
fn bench_tid_million() {
    use std::hint::black_box;

    const FRAMES: u64 = 1_000_000;
    let measure = |name: &str, run: &dyn Fn()| {
        run();
        let mut times = [Duration::ZERO; 9];
        for time in &mut times {
            let start = Instant::now();
            run();
            *time = start.elapsed();
        }
        times.sort_unstable();
        println!(
            "{name} frames={FRAMES} median={:?} max={:?} n={}",
            times[times.len() / 2],
            times.last().unwrap(),
            times.len()
        );
    };
    // 按自动搜索的分块生成并释放完整 ID 行，包含每条六位文本的分配成本。
    measure("generate_ids", &|| {
        for from in (0..FRAMES).step_by(8192) {
            let count = (FRAMES - from).min(8192);
            let rows = generate_ids(
                SEED,
                ScanRange {
                    initial_adv: from,
                    extra_adv: count - 1,
                    offset: 0,
                },
                IdFilter::default(),
                None,
            )
            .unwrap();
            assert_eq!(black_box(rows).len(), count as usize);
        }
    });

    // SPEC-14/22：实跑虚拟视频、求解、搜索、排程与取名。触发在第 0 帧，仍须发布全部行。
    let mut settings = config(ids(4, 0));
    settings.range = FRAMES as u32 - 1;
    settings.delay = 4;
    measure("auto_tid replay", &|| {
        let result = run(settings.clone(), false, &[Capture::Good], Lag::default());
        assert_eq!(result.report.code, StopCode::Completed);
        assert_eq!(result.naming().trigger_adv, 0);
        assert!(result.events.iter().any(|event| matches!(event,
            WorkflowEvent::TidRowsPublished { total, matches, .. }
                if *total == FRAMES as usize && matches.contains(&4)
        )));
    });
}

#[path = "support/allocations.rs"]
pub mod allocations;

#[test]
#[ignore = "Release TID 全表边界和首眨余量"]
fn bench_search_memory_tid() {
    // SPEC-14/22：将同一个第 4 帧目标锁在第 0 帧，闭区间多一帧即切换到首块预览。
    for (range, rows) in [
        (999_999, 1_000_000),
        (1_999_999, 2_000_000),
        (2_000_000, 8192),
    ] {
        let mut setup = config(ids(4, 0));
        setup.range = range;
        setup.delay = 4;
        let sample = || {
            let result = run(setup.clone(), false, &[Capture::Good], Lag::default());
            assert_eq!(result.report.code, StopCode::Completed);
            assert_eq!(result.naming().actual_adv, 0);
            assert_eq!(result.writes_after_search, 2);
            assert!(result.events.iter().any(|event| matches!(event,
                WorkflowEvent::TidRowsPublished { total, matches, .. }
                    if *total == rows && matches.contains(&4)
            )));
            result
        };
        let warm = sample();
        let anchor = warm.measured_at as f64 / 1000.;
        let next = MunchlaxAdvanceCounter::new(SEED.into(), 0, anchor)
            .unwrap()
            .next_tick_at();
        let margin = (next - anchor) * 1e6 - warm.naming().waited_ms * 1000.;
        let mut locks = [0; 5];
        let mut peak = [0; 5];
        let mut history = [0; 5];
        let mut residual = [0; 5];
        let mut counts = [0; 5];
        for i in 0..5 {
            let timed = sample();
            locks[i] = timed.lock_us;
            assert_eq!(
                timed.naming().waited_ms.to_bits(),
                warm.naming().waited_ms.to_bits()
            );
            allocations::begin();
            let stats = sample().retained;
            residual[i] = allocations::end().live;
            peak[i] = stats.peak;
            history[i] = stats.live;
            counts[i] = stats.allocations;
        }
        fn stats<T: Copy + Ord>(mut values: [T; 5]) -> (T, T) {
            values.sort_unstable();
            (values[2], values[4])
        }
        let temporary = std::array::from_fn(|i| peak[i] - history[i]);
        println!(
            "tid rows={rows} range={range} n=5 (median,max) lock_us={:?} margin_us={margin:.3} missed={} allocations={:?} peak_B={:?} history_B={:?} temporary_B={:?} residual_B={:?}",
            stats(locks),
            warm.naming().actual_adv - u64::try_from(warm.naming().trigger_adv).unwrap(),
            stats(counts),
            stats(peak),
            stats(history),
            stats(temporary),
            stats(residual),
        );
    }
}

// SPEC-14/22：逐帧从六位文本入口重放数值和计时，以第 64 眨为墙钟与单调钟共同原点。
fn compare_text_schedule(table: &bdsp_ledger::TidTable, settings: &TidConfig, measured_ms: u64) {
    let anchor = measured_ms as f64 / 1000.;
    let mut schedule = MunchlaxAdvanceCounter::new(SEED.into(), 0, anchor).unwrap();
    let mut actual = table.rows();
    let end = u64::from(settings.range);
    let sparse = end >= 2_000_000;
    let lock = u64::from(settings.delay);
    let last = if sparse { lock.max(8191) } else { end };
    for from in (0..=last).step_by(8192) {
        let reference = generate_ids(
            SEED,
            ScanRange {
                initial_adv: from,
                extra_adv: (last - from).min(8191),
                offset: 0,
            },
            IdFilter::default(),
            None,
        )
        .unwrap();
        for row in reference {
            let adv = row.advances;
            assert_eq!(schedule.current_advances(), adv);
            if !sparse || adv < 8192 || adv == lock {
                let arrival = schedule.last_tick_at().unwrap_or(anchor);
                let elapsed = ((arrival - anchor) * 1000.).round() as i64;
                assert_eq!(
                    actual.next().unwrap(),
                    bdsp_ledger::TidRow {
                        adv,
                        tid: row.tid,
                        sid: row.sid,
                        tsv: row.tsv,
                        display: row.display_tid,
                        elapsed_ms: Some(elapsed),
                        arrival_at: Some(1_700_000_000_000 + measured_ms + elapsed as u64),
                    },
                    "range={end} lock={lock}"
                );
            }
            if adv < last {
                schedule.advance_to(schedule.next_tick_at()).unwrap();
            }
        }
    }
    assert!(actual.next().is_none());
}

#[test]
fn spec14_numeric_search_keeps_every_timestamp_and_sparse_lock() {
    for (end, lock) in [
        (0, 0),
        (8191, 8191),
        (8192, 8192),
        (1_999_999, 4),
        (2_000_000, 4),
        (2_000_000, 16_385),
    ] {
        let mut settings = config(ids(u64::from(lock), 0));
        settings.delay = lock;
        settings.range = end;
        let result = run(
            settings,
            false,
            &[Capture::Good],
            Lag {
                compare_rows: true,
                ..Lag::default()
            },
        );
        assert_eq!(result.report.code, StopCode::Completed);
        assert_eq!(result.naming().target_adv, u64::from(lock));
        assert_eq!(result.naming().trigger_adv, 0);
        assert_eq!(result.writes_after_search, 2);
    }
}
