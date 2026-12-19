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
        BLINK_WAKE_SETTLE_MS, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate, capture_player_blinks,
    },
    controller_port::{ControllerLease, ControllerPort, MockEasyConTransport, SwitchButton},
    timing::{ActionClock, ActionContext},
    video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame},
    vision_ops::pixel::{GrayImage, Rect},
};

const OPEN: [u8; 4] = [0, 0, 255, 255];
const CLOSED: [u8; 4] = [0, 128, 128, 255];
const WAKE_OFFSET_MS: u64 = 100 + BLINK_WAKE_SETTLE_MS;
const BLINK_INTERVAL_MS: u64 = 2_030;
const CLOSED_HOLD_MS: u64 = 800;

struct Replay {
    now: AtomicU64,
    frames: Mutex<VecDeque<(u64, bool)>>,
    hub: LatestFrameHub,
    sequence: AtomicU64,
    eye: EyeTemplate,
}

impl Replay {
    fn new(frames: impl IntoIterator<Item = (u64, bool)>) -> Self {
        let replay = Self {
            now: AtomicU64::new(0),
            frames: Mutex::new(frames.into_iter().collect()),
            hub: LatestFrameHub::new(NonZeroUsize::MIN),
            sequence: AtomicU64::new(1),
            eye: EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap(),
        };
        replay.publish_due();
        replay
    }

    fn publish_due(&self) {
        let mut frames = self.frames.lock().unwrap();
        while frames.front().is_some_and(|&(at, _)| at <= self.now_ms()) {
            let (captured_at_ms, closed) = frames.pop_front().unwrap();
            let id = self.sequence.fetch_add(1, Ordering::Relaxed);
            self.hub
                .publish(
                    RawFrame {
                        source_id: "blink-wake-property".into(),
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
                timeout_ms: 10_000,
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

fn blink_frames(dark_from_ms: u64, dark_for_ms: u64) -> Vec<(u64, bool)> {
    // 暗屏（会被识别成闭眼）落在唤醒等待期间，之后沿用实测的 2030ms 间隔和 800ms 闭眼节奏。
    let first = WAKE_OFFSET_MS + BLINK_INTERVAL_MS;
    let second = first + BLINK_INTERVAL_MS;
    vec![
        (0, false),
        (dark_from_ms, true),
        (dark_from_ms + dark_for_ms, false),
        (first, true),
        (first + CLOSED_HOLD_MS, false),
        (second, true),
        (second + CLOSED_HOLD_MS, false),
    ]
}

struct Outcome {
    progress: Vec<u64>,
    buttons: Vec<Vec<SwitchButton>>,
    wake_warnings: usize,
}

fn run_case(
    entry: BlinkEntryMode,
    lease: bool,
    fail_wake: bool,
    frames: Vec<(u64, bool)>,
) -> Outcome {
    let replay = Replay::new(frames);
    let mock = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM20", Box::new(mock.clone())).unwrap();
    let lease = lease.then(|| port.acquire().unwrap());
    if fail_wake {
        mock.fail_next_write(std::io::Error::other("唤醒写入失败"));
    }
    let mut progress = Vec::new();
    let mut wake_warnings = 0;
    let capture = replay.capture(entry, lease.as_ref());
    let observation = capture_player_blinks(&capture, 2, |event| match event {
        BlinkEvent::Progress(value) => progress.push((value.timestamp_sec * 1000.0).round() as u64),
        BlinkEvent::KeepAliveFailed { blink: 0, .. } => wake_warnings += 1,
        _ => {}
    })
    .unwrap();
    assert_eq!(observation.intervals, [2, 2]);
    Outcome {
        progress,
        buttons: mock
            .reports()
            .into_iter()
            .map(|report| report.buttons)
            .collect(),
        wake_warnings,
    }
}

/// 可重放的 xorshift64；失败信息带种子。
fn rng(seed: u64) -> impl FnMut(u64) -> u64 {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    move |bound| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    }
}

#[test]
fn automated_wake_precedes_counted_blinks_and_excludes_dark_frames() {
    // 属性：唤醒期间任意位置、任意长度的暗屏都不计眨；计入的眨眼与无暗屏时一致；
    // 采集前恰好按一次 L，且是第一份非中立报告。
    let first = WAKE_OFFSET_MS + BLINK_INTERVAL_MS;
    let second = first + BLINK_INTERVAL_MS;
    let mut cases = vec![(1, 99), (1, WAKE_OFFSET_MS - 2), (WAKE_OFFSET_MS - 2, 1)];
    for seed in 1..=200 {
        let mut next = rng(seed);
        let from = 1 + next(WAKE_OFFSET_MS - 2);
        let length = 1 + next(WAKE_OFFSET_MS - from - 1);
        cases.push((from, length));
    }
    for (from, length) in cases {
        let outcome = run_case(
            BlinkEntryMode::AutomatedWake,
            true,
            false,
            blink_frames(from, length),
        );
        let context = format!("暗屏 {from}ms 起持续 {length}ms");
        assert_eq!(outcome.progress, vec![first, second], "{context}");
        assert_eq!(
            outcome.buttons.iter().find(|b| !b.is_empty()),
            Some(&vec![SwitchButton::L]),
            "{context}"
        );
        assert_eq!(
            outcome
                .buttons
                .iter()
                .filter(|b| **b == [SwitchButton::L])
                .count(),
            1,
            "{context}"
        );
        assert_eq!(outcome.wake_warnings, 0, "{context}");
    }
}

#[test]
fn wake_write_failure_warns_once_and_capture_continues() {
    let first = WAKE_OFFSET_MS + BLINK_INTERVAL_MS;
    let outcome = run_case(
        BlinkEntryMode::AutomatedWake,
        true,
        true,
        blink_frames(10, 500),
    );
    assert_eq!(outcome.wake_warnings, 1);
    assert_eq!(outcome.progress, vec![first, first + BLINK_INTERVAL_MS]);
}

#[test]
fn only_automated_wake_with_lease_presses_before_capture() {
    // 手动/试测、关闭唤醒的自动入口、没有租约的唤醒入口：采集前都不发任何按键，行为与原来一致。
    for (entry, lease) in [
        (BlinkEntryMode::ManualOrConfigTest, true),
        (BlinkEntryMode::Automated, true),
        (BlinkEntryMode::Automated, false),
        (BlinkEntryMode::AutomatedWake, false),
    ] {
        let frames = vec![
            (0, false),
            (BLINK_INTERVAL_MS, true),
            (BLINK_INTERVAL_MS + CLOSED_HOLD_MS, false),
            (2 * BLINK_INTERVAL_MS, true),
            (2 * BLINK_INTERVAL_MS + CLOSED_HOLD_MS, false),
            (3 * BLINK_INTERVAL_MS, true),
            (3 * BLINK_INTERVAL_MS + CLOSED_HOLD_MS, false),
        ];
        let outcome = run_case(entry, lease, false, frames);
        assert!(
            outcome.buttons.iter().all(|b| b.is_empty()),
            "{entry:?} lease={lease} 不应按键"
        );
        assert_eq!(outcome.wake_warnings, 0);
    }
}
