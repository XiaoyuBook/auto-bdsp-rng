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
        BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent, EyeTemplate,
        capture_player_blinks, capture_seed_munchlax_64,
    },
    controller_port::{ControllerLease, ControllerPort, MockEasyConTransport, SwitchButton},
    timing::{ActionClock, ActionContext},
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
                        bytes: if closed { CLOSED.into() } else { OPEN.into() },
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
