use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bdsp_actions::{
    blink::{
        BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate, capture_player_blinks, capture_seed_munchlax_64,
    },
    controller_port::{ControllerLease, ControllerPort, MockEasyConTransport, SwitchButton},
    timing::{ActionClock, ActionContext, ActionError},
    video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame},
    vision_ops::pixel::{GrayImage, Rect},
};
use serde_json::Value;

const OPEN: [u8; 4] = [0, 0, 255, 255];
const CLOSED: [u8; 4] = [0, 128, 128, 255];

// 重放相机毫秒时钟，最终闭眼后可故意不提供任何后续帧。
struct Replay {
    now: AtomicU64,
    frames: Mutex<VecDeque<(u64, bool)>>,
    hub: LatestFrameHub,
    sequence: AtomicU64,
    eye: EyeTemplate,
}

impl Replay {
    fn new(frames: impl IntoIterator<Item = (u64, bool)>) -> Self {
        let result = Self {
            now: AtomicU64::new(0),
            frames: Mutex::new(frames.into_iter().collect()),
            hub: LatestFrameHub::new(NonZeroUsize::MIN),
            sequence: AtomicU64::new(1),
            eye: EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap(),
        };
        result.publish_due();
        result
    }

    fn publish_due(&self) {
        let mut frames = self.frames.lock().unwrap();
        while frames.front().is_some_and(|&(at, _)| at <= self.now_ms()) {
            let (captured_at_ms, closed) = frames.pop_front().unwrap();
            let id = self.sequence.fetch_add(1, Ordering::Relaxed);
            self.hub
                .publish(
                    RawFrame {
                        source_id: "blink-replay".into(),
                        frame_id: id,
                        frame_seq: id,
                        video_generation: self.hub.generation(),
                        captured_at_ms,
                        width: 2,
                        height: 2,
                        pixel_format: PixelFormat::Gray8,
                        planes: vec![PlaneLayout {
                            offset: 0,
                            stride: 2,
                        }],
                        bytes: Vec::from(if closed { CLOSED } else { OPEN }).into(),
                    }
                    .into(),
                )
                .unwrap();
        }
    }

    fn capture<'a>(
        &'a self,
        entry: BlinkEntryMode,
        keepalive: Option<&'a ControllerLease>,
        timeout_ms: u64,
    ) -> BlinkCapture<'a> {
        BlinkCapture {
            ctx: ActionContext::new(self, &|| false),
            hub: &self.hub,
            video_generation: self.hub.generation(),
            template: &self.eye,
            config: BlinkCaptureConfig {
                region: Rect::full(2, 2),
                threshold: 0.9,
                entry,
                timeout_ms,
            },
            keepalive,
        }
    }
}

impl ActionClock for Replay {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }

    fn sleep(&self, duration: Duration) {
        self.now
            .fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
        self.publish_due();
    }
}

#[test]
fn manual_capture_and_probe_share_pixel_boundaries() {
    use bdsp_actions::blink::probe_template_match;

    let replay = Replay::new([]);
    let bytes: Vec<u8> = (0..4096).map(|index| (index * 17 % 251) as u8).collect();
    let template =
        EyeTemplate::new(GrayImage::new(16, 16, bytes[..256].to_vec()).unwrap()).unwrap();
    replay
        .hub
        .publish(
            RawFrame {
                source_id: "blink-replay".into(),
                frame_id: 1,
                frame_seq: 1,
                video_generation: replay.hub.generation(),
                captured_at_ms: 0,
                width: 64,
                height: 64,
                pixel_format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 64,
                }],
                bytes: bytes.into(),
            }
            .into(),
        )
        .unwrap();
    for (x, y, width, height, reason) in [
        (0, 0, 8, 8, "宽度"),
        (48, 48, 16, 16, ""),
        (48, 48, 15, 16, "宽度"),
        (48, 48, 16, 15, "高度"),
        (49, 48, 16, 16, "当前视频画面"),
        (48, 49, 16, 16, "当前视频画面"),
    ] {
        let mut capture = replay.capture(BlinkEntryMode::ManualOrConfigTest, None, 10);
        capture.template = &template;
        capture.config.region = Rect {
            x,
            y,
            width,
            height,
        };
        let probe = probe_template_match(
            &replay.hub,
            replay.hub.generation(),
            capture.config.region,
            &template,
        );
        if reason.is_empty() {
            // 识别区与模板同尺寸时，NCC 必须能完成匹配。
            assert!(probe.is_ok());
        } else {
            let error = probe.unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
            let manual = capture_player_blinks(&capture, 7, |_| panic!("非法识别区不得采样"));
            assert!(manual.err().unwrap().to_string().contains(reason));
        }
    }
}

fn automated_keepalive_case(entry: BlinkEntryMode, total: usize, fail_at: Option<usize>) {
    let frames = std::iter::once((0, false)).chain((1..=total as u64).flat_map(|i| {
        let close = 2_030 * i;
        [(close, true), (close + 800, false)]
    }));
    let replay = Replay::new(frames);
    let mock = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM20", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let mut warnings = Vec::new();
    let capture = replay.capture(entry, Some(&lease), 150_000);
    let result = capture_player_blinks(&capture, total, |event| match event {
        BlinkEvent::Progress(progress) if Some(progress.done) == fail_at => {
            mock.fail_next_write(std::io::Error::other("保活写入失败"));
        }
        BlinkEvent::KeepAliveFailed { blink, .. } => warnings.push(blink),
        _ => {}
    });
    assert_eq!(result.unwrap().blinks.len(), total);
    // 控制器在首次写入失败后撤销租约；其后每次到期保活仍各产生一条告警。
    let (failed, sent): (Vec<_>, Vec<_>) = (10..total)
        .step_by(10)
        .partition(|&done| fail_at.is_some_and(|first_failure| done >= first_failure));
    assert_eq!(warnings, failed);
    assert_eq!(
        mock.reports()
            .iter()
            .filter(|report| report.buttons == [SwitchButton::L])
            .count(),
        sent.len()
    );
}

#[test]
fn automated_20_warns_on_failed_tenth_blink_and_completes() {
    automated_keepalive_case(BlinkEntryMode::Automated, 20, Some(10));
}

#[test]
fn spec18_backlog_and_delayed_progress_never_send_l_after_timeout() {
    for entry in [
        BlinkEntryMode::ManualOrConfigTest,
        BlinkEntryMode::Automated,
    ] {
        for during_progress in [false, true] {
            for late in [1, 20, 50, 100, 200] {
                let frames = (1..=10).flat_map(|n| [(2000 * n, true), (2000 * n + 800, false)]);
                let replay = Replay::new(frames);
                let pad = MockEasyConTransport::new();
                let port = ControllerPort::new();
                port.connect_with("COM20", Box::new(pad.clone())).unwrap();
                let lease = port.acquire().unwrap();
                let deadline = 20_050;
                let capture = replay.capture(entry, Some(&lease), deadline);
                let mut progress = 0;
                let mut diagnostics = 0;
                let result = capture_player_blinks(&capture, 20, |event| {
                    let delay = match event {
                        BlinkEvent::Progress(p) => {
                            progress = p.done;
                            during_progress && p.done == 10
                        }
                        BlinkEvent::Sample(s) => !during_progress && !s.blinking && progress == 9,
                        BlinkEvent::Diagnostics { .. } => {
                            diagnostics += 1;
                            false
                        }
                        _ => panic!("超时后不应尝试保活"),
                    };
                    if delay {
                        // 第十眨在期限前采集。分别阻塞上一帧识别和第十眨进度回调。
                        replay.sleep(Duration::from_millis(deadline + late - replay.now_ms()));
                    }
                });
                assert_eq!(result, Err(BlinkActionError::Action(ActionError::TimedOut)));
                assert_eq!(progress, if during_progress { 10 } else { 9 });
                assert_eq!(diagnostics, 1);
                assert_eq!(replay.now_ms(), deadline + late);
                assert!(
                    pad.reports()
                        .iter()
                        .all(|r| !r.buttons.contains(&SwitchButton::L))
                );
            }
        }
    }
}

#[test]
fn spec18_virtual_backlog_after_deadline_returns_timeout_without_l() {
    for late_ms in [1, 10, 100] {
        check_late_keepalive(late_ms);
    }
}

#[test]
fn accepted_final_frame_survives_processing_after_deadline() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_64_munchlax.json")).unwrap();
    let progress = fixture["progress"].as_array().unwrap();
    let deadline = (progress.last().unwrap()[0].as_f64().unwrap() * 1000.0).round() as u64;
    let frames = fixture["frameScores"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|pair| {
            let at = (pair[0].as_f64().unwrap() * 1000.0).round() as u64;
            (at <= deadline).then_some((at, pair[1].as_f64().unwrap() < 0.9))
        });
    let replay = Replay::new(frames);
    let mut capture = replay.capture(BlinkEntryMode::ManualOrConfigTest, None, deadline);
    capture.config.timeout_ms = deadline;
    let mut final_progress_callbacks = 0;
    let result = capture_seed_munchlax_64(&capture, |event| {
        if matches!(event, BlinkEvent::Progress(progress) if progress.done == 64) {
            final_progress_callbacks += 1;
            replay.now.fetch_add(1, Ordering::Relaxed);
        }
    });
    assert_eq!(final_progress_callbacks, 1, "done == 64 回调次数");
    assert!(
        result.is_ok(),
        "已按期限接纳的末帧不应被回调后的时钟复查撤销：{result:?}"
    );
}

fn check_late_keepalive(late_ms: u64) {
    // SPEC-18：第十眨回调阻塞期间，另一张已按采集时间入环的帧会留在积压中。
    // 回调恢复后当前时钟已越过 deadline，观察器必须先报 TimedOut，不能取出该帧再发送 L。
    let frames = (1..=10).flat_map(|n| {
        let close = 2_000 * n;
        let open = close + if n == 10 { 10 } else { 800 };
        [(close, true), (open, false)]
    });
    let replay = Replay::new(frames);
    let pad = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM20", Box::new(pad.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let capture = replay.capture(BlinkEntryMode::ManualOrConfigTest, Some(&lease), 20_050);
    let result = capture_player_blinks(&capture, 20, |event| {
        if matches!(event, BlinkEvent::Progress(progress) if progress.done == 10) {
            replay.sleep(Duration::from_millis(20_050 + late_ms - replay.now_ms()));
        }
    });
    assert_eq!(result, Err(BlinkActionError::Action(ActionError::TimedOut)));
    assert!(
        pad.reports()
            .iter()
            .all(|report| !report.buttons.contains(&SwitchButton::L))
    );
}

#[test]
fn keepalive_failures_are_warnings_at_every_scheduled_blink() {
    // SPEC-18: 仅计入的非末眨触发保活，任一写入失败都上报且采集可继续。
    for entry in [
        BlinkEntryMode::Automated,
        BlinkEntryMode::ManualOrConfigTest,
    ] {
        for total in [7, 20, 40, 64] {
            automated_keepalive_case(entry, total, None);
            for at in (10..total).step_by(10) {
                automated_keepalive_case(entry, total, Some(at));
            }
        }
    }
}

#[test]
fn munchlax_64_stops_on_the_last_closed_frame_and_hands_off_adv_zero() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_64_munchlax.json")).unwrap();
    let last_sec = fixture["progress"].as_array().unwrap().last().unwrap()[0]
        .as_f64()
        .unwrap();
    let last_ms = (last_sec * 1000.0).round() as u64;
    for entry in [
        BlinkEntryMode::Automated,
        BlinkEntryMode::ManualOrConfigTest,
    ] {
        for shift_ms in [0, 500, 11_000] {
            let frames = fixture["frameScores"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|pair| {
                    let at = (pair[0].as_f64().unwrap() * 1000.0).round() as u64;
                    let closed = pair[1].as_f64().unwrap() < 0.9;
                    // 起始暖机眨眼只在原点处的自动入口保留，由采集器按入口规则丢弃。
                    let keep_warmup = entry == BlinkEntryMode::Automated && shift_ms == 0;
                    (at <= last_ms && (keep_warmup || !closed || at > 1_000))
                        .then_some((at + shift_ms, closed))
                });
            let replay = Replay::new(frames);
            let measured = last_ms + shift_ms;
            let found =
                capture_seed_munchlax_64(&replay.capture(entry, None, measured + 15), |_| {})
                    .unwrap();
            assert_eq!(found.observation.intervals.len(), 64);
            assert_eq!(found.anchor.advances, 0);
            assert_eq!(found.anchor.measured_at_sec, measured as f64 / 1000.0);
            assert_eq!(found.counter.current_advances(), 0);
            assert!(replay.now_ms() <= measured + 10);
            let next = found.counter.next_tick_at();
            let mut counter = found.counter;
            assert_eq!(counter.advance_to(next - 1e-6), Some(0));
            assert_eq!(counter.advance_to(next), Some(1));
        }
    }
}

#[test]
fn blink_capture_emits_live_samples_matching_project_xs_state() {
    use bdsp_rng::blink::{BlinkMode, is_blink_score};

    // 构造 16x16 画面与偏移 ROI (3, 5, 6, 4)，在绝对坐标 (5, 6) 放入 2x2 眼睛模板。
    let roi = Rect {
        x: 3,
        y: 5,
        width: 6,
        height: 4,
    };
    let make_frame = |closed: bool| -> Vec<u8> {
        let mut buf = vec![40u8; 16 * 16];
        let patch = if closed { CLOSED } else { OPEN };
        for dy in 0..2 {
            for dx in 0..2 {
                buf[(6 + dy) * 16 + (5 + dx)] = patch[dy * 2 + dx];
            }
        }
        buf
    };
    let template = EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap();

    // 1. 主角眨眼采集：验证每帧 Sample 的坐标映射、模板尺寸与 Project_Xs 闭眼状态不变量。
    for threshold in [0.85, 0.9] {
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        let clock = Replay::new([]);
        let schedule: Vec<(u64, bool)> = std::iter::once((0, false))
            .chain((1..=7u64).flat_map(|i| [(2_030 * i, true), (2_030 * i + 800, false)]))
            .collect();
        let queue = Mutex::new(VecDeque::from(schedule));
        let seq = AtomicU64::new(1);
        let publish_due = |now_ms: u64| {
            let mut q = queue.lock().unwrap();
            while q.front().is_some_and(|&(at, _)| at <= now_ms) {
                let (at, closed) = q.pop_front().unwrap();
                let id = seq.fetch_add(1, Ordering::Relaxed);
                hub.publish(
                    RawFrame {
                        source_id: "sample-prop".into(),
                        frame_id: id,
                        frame_seq: id,
                        video_generation: hub.generation(),
                        captured_at_ms: at,
                        width: 16,
                        height: 16,
                        pixel_format: PixelFormat::Gray8,
                        planes: vec![PlaneLayout {
                            offset: 0,
                            stride: 16,
                        }],
                        bytes: make_frame(closed).into(),
                    }
                    .into(),
                )
                .unwrap();
            }
        };
        publish_due(0);
        let sample_clock = bdsp_actions::timing::ClockFns {
            now_ms: || clock.now_ms(),
            sleep: |d| {
                clock.sleep(d);
                publish_due(clock.now_ms());
            },
        };
        let capture = BlinkCapture {
            ctx: ActionContext::new(&sample_clock, &|| false),
            hub: &hub,
            video_generation: hub.generation(),
            template: &template,
            config: BlinkCaptureConfig {
                region: roi,
                threshold,
                entry: BlinkEntryMode::ManualOrConfigTest,
                timeout_ms: 40_000,
            },
            keepalive: None,
        };
        let mut samples = Vec::new();
        let mut progress_count = 0usize;
        let obs = capture_player_blinks(&capture, 7, |event| match event {
            BlinkEvent::Sample(sample) => samples.push(sample),
            BlinkEvent::Progress(p) => progress_count = p.done,
            _ => {}
        })
        .unwrap();
        assert_eq!(obs.blinks.len(), 7);
        assert_eq!(progress_count, 7);
        assert!(samples.len() >= 14, "每帧采样都应上报 Sample");
        let mut saw_open = false;
        let mut saw_blink = false;
        for s in &samples {
            assert_eq!(s.roi, roi);
            assert_eq!((s.hit.width, s.hit.height), (2, 2));
            assert!(s.hit.x >= roi.x && s.hit.x + s.hit.width <= roi.x + roi.width);
            assert!(s.hit.y >= roi.y && s.hit.y + s.hit.height <= roi.y + roi.height);
            assert!((s.threshold - threshold).abs() <= f64::EPSILON);
            assert_eq!(
                s.blinking,
                is_blink_score(BlinkMode::Player, s.score, threshold)
            );
            if !s.blinking {
                saw_open = true;
                assert_eq!((s.hit.x, s.hit.y), (5, 6), "睁眼帧内框应命中真实眼睛坐标");
                assert!(s.score >= 0.99);
            } else {
                saw_blink = true;
            }
        }
        assert!(saw_open && saw_blink);
    }

    // 2. 小卡比兽 64 眨采集：验证 Sample 使用 Pokemon 下界 (0.40) 且每帧不变量成立。
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_64_munchlax.json")).unwrap();
    let last_sec = fixture["progress"].as_array().unwrap().last().unwrap()[0]
        .as_f64()
        .unwrap();
    let last_ms = (last_sec * 1000.0).round() as u64;
    let frames = fixture["frameScores"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|pair| {
            let at = (pair[0].as_f64().unwrap() * 1000.0).round() as u64;
            let closed = pair[1].as_f64().unwrap() < 0.9;
            (at <= last_ms && (!closed || at > 1_000)).then_some((at, closed))
        });
    let replay = Replay::new(frames);
    let mut munchlax_samples = Vec::new();
    capture_seed_munchlax_64(
        &replay.capture(BlinkEntryMode::ManualOrConfigTest, None, last_ms + 15),
        |event| {
            if let BlinkEvent::Sample(sample) = event {
                munchlax_samples.push(sample);
            }
        },
    )
    .unwrap();
    assert!(!munchlax_samples.is_empty());
    assert!(munchlax_samples.iter().any(|s| !s.blinking));
    assert!(munchlax_samples.iter().any(|s| s.blinking));
    for s in munchlax_samples {
        assert_eq!(s.roi, Rect::full(2, 2));
        assert_eq!((s.hit.width, s.hit.height), (2, 2));
        assert_eq!(
            s.blinking,
            is_blink_score(BlinkMode::Pokemon, s.score, s.threshold)
        );
    }
}

#[test]
fn virtual_seal_published_after_empty_read_needs_no_extra_tick() {
    use bdsp_actions::video_hub::FrameWake;

    // SPEC-15：末眨已计数，时钟先到封存点。刻意等游标空读并复查版本后才让采集线程交付。
    struct Frozen<'a>(&'a Replay);

    impl ActionClock for Frozen<'_> {
        fn now_ms(&self) -> u64 {
            self.0.now_ms()
        }

        fn sleep(&self, _: Duration) {
            let wake = self.0.hub.frame_wake().unwrap();
            let version = wake.version();
            self.0.publish_due();
            assert_ne!(wake.version(), version, "封存帧入环后仍要求额外推进时钟");
        }

        fn try_wait_frame(&self, wake: &FrameWake, version: u64, _: Duration) -> bool {
            self.0.publish_due();
            assert!(wake.wait(version, Duration::ZERO, std::future::pending()));
            true
        }
    }

    for offset in [820, 701, 702, 999] {
        for tail in [0, 1, 7] {
            let samples = std::iter::once((0, true)).chain((0..=tail).map(|i| (offset + i, false)));
            let replay = Replay::new(samples);
            let clock = Frozen(&replay);
            let mut capture = replay.capture(BlinkEntryMode::ManualOrConfigTest, None, 2000);
            capture.ctx = ActionContext::new(&clock, &|| false);
            let mut progress = Vec::new();
            let mut stats = None;
            let result = capture_player_blinks(&capture, 1, |event| match event {
                BlinkEvent::Progress(p) => {
                    progress.push(p.done);
                    replay.now.store(offset + tail, Ordering::Relaxed);
                }
                BlinkEvent::Diagnostics {
                    skipped_frames,
                    ring_overflows,
                } => stats = Some((skipped_frames, ring_overflows)),
                _ => {}
            });
            assert_eq!(result.unwrap().blinks, [0]);
            assert_eq!(progress, [1]);
            assert_eq!(stats, Some((0, 0)));
            assert_eq!(clock.now_ms(), offset + tail);
        }
    }
}
