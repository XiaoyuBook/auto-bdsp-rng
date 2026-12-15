use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bdsp_actions::{
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    timing::{
        ActionContext, ActionError, ClockFns, DialogStage, FadeInDetector, FrameCursor,
        contains_dialog_keyword, dark_fraction, measure_dialog_interval,
    },
    video_hub::{FrameHub, PixelFormat, PlaneLayout, RawFrame, VideoError},
    zoom::{
        ZoomError, ZoomOutcome, detect_zoom_geometry, detect_zoom_overlay, recover_zoom_overlay,
    },
};

const W: usize = 64;
const H: usize = 48;

struct ZoomFrames<'a> {
    now: &'a AtomicU64,
    until_ms: u64,
    zoomed: Arc<Vec<u8>>,
    normal: Arc<Vec<u8>>,
}

impl<'a> ZoomFrames<'a> {
    fn new(now: &'a AtomicU64, until_ms: u64) -> Self {
        let mut normal = vec![0; W * H];
        for row in normal.chunks_exact_mut(W) {
            row[5..W - 5].fill(120);
        }
        let mut zoomed = normal.clone();
        for y in 27..37 {
            for x in 44..58 {
                if y == 27 || y == 36 || x == 44 || x == 57 {
                    zoomed[y * W + x] = 255;
                }
            }
        }
        Self {
            now,
            until_ms,
            zoomed: zoomed.into(),
            normal: normal.into(),
        }
    }
}

impl FrameHub for ZoomFrames<'_> {
    fn publish(&self, _: Arc<RawFrame>) -> Result<(), VideoError> {
        unreachable!()
    }

    fn latest(&self, video_generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        let time = self.now.load(Ordering::Relaxed);
        let seq = time + 1;
        let bytes = if time < self.until_ms {
            &self.zoomed
        } else {
            &self.normal
        };
        Ok(Arc::new(RawFrame {
            source_id: "zoom-replay".into(),
            frame_id: seq,
            frame_seq: seq,
            video_generation,
            captured_at_ms: time,
            width: W as u32,
            height: H as u32,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: W,
            }],
            bytes: Arc::clone(bytes),
        }))
    }
}

#[test]
fn zoom_recovers_with_both_home_edges_even_during_slow_write() {
    let now = AtomicU64::new(0);
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |duration: Duration| {
            now.fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
        },
    };
    let frames = ZoomFrames::new(&now, 3_300);
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    port.connect_with("COM22", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let base = mock.reports().len();
    let gate = mock.block_next_write();
    let ctx = ActionContext::new(&clock, &|| false);
    std::thread::scope(|scope| {
        let recovery = scope.spawn(|| {
            recover_zoom_overlay(
                ctx,
                &mut FrameCursor::new(&frames, 7),
                &lease,
                120,
                |frame| detect_zoom_overlay(frame, None),
            )
        });
        assert!(gate.wait_until_entered(Instant::now() + Duration::from_secs(2)));
        assert_eq!(now.load(Ordering::Relaxed), 2_100);
        gate.release();
        assert_eq!(recovery.join().unwrap().unwrap(), ZoomOutcome::Recovered);
    });
    let home = SwitchReport {
        buttons: vec![SwitchButton::Home],
        ..SwitchReport::NEUTRAL
    };
    assert_eq!(
        &mock.reports()[base..],
        &[
            home.clone(),
            SwitchReport::NEUTRAL,
            home,
            SwitchReport::NEUTRAL
        ]
    );
    assert_eq!(now.load(Ordering::Relaxed), 3_450);
}

#[test]
fn zoom_needs_two_frames_and_can_stop_between_them() {
    let now = AtomicU64::new(0);
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |duration: Duration| {
            now.fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
        },
    };
    let frames = ZoomFrames::new(&now, 30);
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    port.connect_with("COM22", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let base = mock.reports().len();
    let detect = |frame: &RawFrame| Ok(detect_zoom_geometry(frame)?);
    assert_eq!(
        recover_zoom_overlay(
            ActionContext::new(&clock, &|| false),
            &mut FrameCursor::new(&frames, 7),
            &lease,
            120,
            detect
        ),
        Ok(ZoomOutcome::NotDetected)
    );
    assert_eq!(mock.reports().len(), base);

    now.store(0, Ordering::Relaxed);
    let cancel = || now.load(Ordering::Relaxed) >= 50;
    let ctx = ActionContext::new(&clock, &cancel);
    assert_eq!(
        recover_zoom_overlay(ctx, &mut FrameCursor::new(&frames, 7), &lease, 120, detect),
        Err(ZoomError::Action(ActionError::Cancelled))
    );
    assert_eq!(mock.reports().len(), base);
}

#[test]
fn dialog_stages_use_capture_time_and_fade_requires_two_clear_frames() {
    let now = AtomicU64::new(0);
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |duration: Duration| {
            now.fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
        },
    };
    let frames = ZoomFrames::new(&now, 30);
    let ctx = ActionContext::new(&clock, &|| false);
    let measured = measure_dialog_interval(
        ctx,
        &mut FrameCursor::new(&frames, 1),
        500,
        |stage, frame| {
            let (at, word, tokens) = match stage {
                DialogStage::First => (20, "皮卡丘出 現了!", &["出现了！"][..]),
                DialogStage::Second => (120, "上 吧！", &["去吧", "上吧"][..]),
            };
            Ok::<_, ActionError>(
                frame.captured_at_ms >= at && contains_dialog_keyword(word, tokens),
            )
        },
    )
    .unwrap();
    assert_eq!(
        (
            measured.first_ms,
            measured.second_ms,
            measured.suggested_threshold_ms()
        ),
        (20, 120, 120)
    );
    assert_eq!(ctx.wait_until(115), Ok(5));

    let mut black = (*frames.latest(1).unwrap()).clone();
    black.bytes = vec![0; W * H].into();
    let lit = frames.latest(1).unwrap();
    let dark = dark_fraction(&black, None, 24).unwrap();
    let bright = dark_fraction(&lit, None, 24).unwrap();
    let mut detector = FadeInDetector::new(0.95).unwrap();
    assert_eq!(detector.observe(130, bright), None);
    assert_eq!(detector.observe(140, dark), None);
    assert_eq!(detector.observe(150, bright), None);
    assert_eq!(detector.observe(160, dark), None);
    assert_eq!(detector.observe(170, bright), None);
    assert_eq!(detector.observe(180, bright), Some(170));
}
