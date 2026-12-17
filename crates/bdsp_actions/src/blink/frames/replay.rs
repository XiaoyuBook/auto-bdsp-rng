//! 同一采集序列驱动单槽参照和生产观察入口。虚拟时间只计节拍、轮询和注入的停顿。

use super::*;
use crate::timing::ActionClock;
use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use video_hub::{FrameWake, LatestFrameHub, PixelFormat, PlaneLayout};
use vision_ops::pixel::{RgbaImage, decode_image, encode_jpeg};

// 小图使用实际 YUV 布局或 JPEG 往返。眼睛下半部变成背景色，相关系数约为 0.7。
fn picture(format: PixelFormat, width: u32, height: u32, closed: bool) -> RawFrame {
    let step = match format {
        PixelFormat::Nv12 => 1,
        PixelFormat::Yuy2 => 2,
        _ => 4,
    };
    let stride = width as usize * step;
    let mut bytes = vec![128; stride * height as usize];
    for (i, pixel) in bytes.chunks_exact_mut(step).enumerate() {
        if closed && i >= (width * height / 2) as usize {
            break;
        }
        let value = if i % 4 < 2 { 32 } else { 220 };
        pixel[..if step == 4 { 3 } else { 1 }].fill(value);
    }
    let mut planes = vec![PlaneLayout { offset: 0, stride }];
    if format == PixelFormat::Nv12 {
        planes.push(PlaneLayout {
            offset: bytes.len(),
            stride,
        });
        bytes.resize(bytes.len() * 3 / 2, 128);
    } else if format == PixelFormat::Rgba8 {
        let image = RgbaImage::new(width, height, bytes).unwrap();
        let jpeg = encode_jpeg(&image, 80).unwrap();
        bytes = decode_image(&jpeg).unwrap().into_bytes();
    }
    RawFrame {
        source_id: "节拍回放".into(),
        frame_id: 1,
        frame_seq: 1,
        video_generation: 1,
        captured_at_ms: 0,
        width,
        height,
        pixel_format: format,
        planes,
        bytes: bytes.into(),
    }
}

// 通过纯单槽总线保留原有的 10 ms 轮询和覆盖行为。
struct LatestOnly<'a>(&'a LatestFrameHub);
impl FrameHub for LatestOnly<'_> {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.0.publish(frame)
    }
    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.0.latest(generation)
    }
}

struct Replay<'a> {
    hub: LatestFrameHub,
    frames: &'a [Arc<RawFrame>],
    now: AtomicU64,
    stall_at: u64,
    stall: u64,
}

impl<'a> Replay<'a> {
    fn new(frames: &'a [Arc<RawFrame>], phase: u64, stall: u64) -> Self {
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        hub.publish(frames[0].clone()).unwrap();
        Self {
            hub,
            frames,
            now: AtomicU64::new(0),
            stall_at: 1000 - phase,
            stall,
        }
    }

    fn advance(&self, duration: Duration, wake: bool) {
        let now = self.now_ms();
        let next = self.frames.partition_point(|f| f.captured_at_ms <= now);
        let mut until = now + duration.as_millis() as u64;
        if wake && let Some(frame) = self.frames.get(next) {
            until = until.min(frame.captured_at_ms);
        }
        if now < self.stall_at && self.stall_at <= until {
            until = until.max(self.stall_at + self.stall);
        }
        for frame in &self.frames[next..] {
            if frame.captured_at_ms > until {
                break;
            }
            self.now.store(frame.captured_at_ms, Ordering::Relaxed);
            self.hub.publish(frame.clone()).unwrap();
        }
        self.now.store(until, Ordering::Relaxed);
    }
}

impl ActionClock for Replay<'_> {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }
    fn sleep(&self, duration: Duration) {
        self.advance(duration, false);
    }
    fn try_wait_frame(&self, _: &FrameWake, _: u64, budget: Duration) -> bool {
        self.advance(budget, true);
        true
    }
}

#[derive(Default)]
struct Measures {
    latency: Vec<u64>,
    gaps: u64,
    overflows: u64,
    hits: u64,
    duplicates: usize,
}

fn observe(
    pictures: &[Arc<RawFrame>],
    template: &EyeTemplate,
    phase: u64,
    stall: u64,
    buffered: bool,
    measures: &mut Measures,
) {
    // 逐项计时和完整计眨各跑一次，同一时钟与帧序列，避免为测量扩展 Sample 桌面契约。
    for measure_latency in [true, false] {
        let replay = Replay::new(pictures, phase, stall);
        let reference = LatestOnly(&replay.hub);
        let capture = BlinkCapture {
            ctx: ActionContext::new(&replay, &|| false),
            hub: if buffered { &replay.hub } else { &reference },
            video_generation: 1,
            template,
            config: BlinkCaptureConfig {
                region: Rect::full(16, 16),
                threshold: 0.9,
                entry: BlinkEntryMode::ManualOrConfigTest,
                timeout_ms: 2000,
            },
            keepalive: None,
        };
        if measure_latency {
            let mut ignore = |_| {};
            let mut reader = EyeFrames::new(&capture, 0, &mut ignore).unwrap();
            let mut last = None;
            loop {
                let (at, roi) = reader.next(&capture).unwrap();
                assert!(last.is_none_or(|prev| at > prev));
                last = Some(at);
                measures.latency.push(replay.now_ms() - at);
                let index = pictures.partition_point(|f| f.captured_at_ms < at);
                let expected = frame_image(&pictures[index])
                    .unwrap()
                    .crop_gray(capture.config.region)
                    .unwrap();
                assert_eq!(roi.bytes(), expected.bytes());
                if at == 2000 {
                    break;
                }
            }
        } else {
            let mut hits = Vec::new();
            let mut stats = None;
            // 只有一次真实闭眼。要求两眨使检测持续至片尾，重复计数会暴露为第二次进度。
            let result = capture_player_blinks(&capture, 2, |event| match event {
                BlinkEvent::Progress(p) => hits.push(p.timestamp_sec),
                BlinkEvent::Diagnostics {
                    skipped_frames,
                    ring_overflows,
                } => stats = Some((skipped_frames, ring_overflows)),
                _ => {}
            });
            assert_eq!(result, Err(BlinkActionError::Action(ActionError::TimedOut)));
            let (gaps, overflows) = stats.unwrap();
            measures.gaps += gaps;
            measures.overflows += overflows;
            measures.hits += u64::from(!hits.is_empty());
            measures.duplicates += hits.len().saturating_sub(1);
            assert!(hits.is_empty() || hits == [1.0]);
        }
    }
}

const FORMATS: [PixelFormat; 4] = [
    PixelFormat::Nv12,
    PixelFormat::Yuy2,
    PixelFormat::Rgba8,
    PixelFormat::Bgra8,
];

#[test]
fn timeout_before_processing_the_tenth_closure_sends_no_button_in_either_path() {
    use controller_port::{ControllerPort, MockEasyConTransport};

    for format in FORMATS {
        let open = picture(format, 16, 16, false);
        let closed = picture(format, 16, 16, true);
        let region = Rect::full(16, 16);
        let template =
            EyeTemplate::new(frame_image(&open).unwrap().crop_gray(region).unwrap()).unwrap();
        let mut frames = vec![Arc::new(open.clone())];
        for i in 1..=10 {
            for (time, image) in [(2000 * i, &closed), (2000 * i + 800, &open)] {
                let mut frame = image.clone();
                frame.captured_at_ms = time;
                frame.frame_id = frames.len() as u64 + 1;
                frame.frame_seq = frame.frame_id;
                frames.push(Arc::new(frame));
            }
        }
        for stall in [20, 50, 100, 200] {
            for buffered in [false, true] {
                let mut replay = Replay::new(&frames, 1, stall);
                replay.stall_at = 19_999;
                let reference = LatestOnly(&replay.hub);
                let port = ControllerPort::new();
                let pad = MockEasyConTransport::new();
                port.connect_with("COM20", Box::new(pad.clone())).unwrap();
                let lease = port.acquire().unwrap();
                let base = pad.reports().len();
                let capture = BlinkCapture {
                    ctx: ActionContext::new(&replay, &|| false),
                    hub: if buffered { &replay.hub } else { &reference },
                    video_generation: 1,
                    template: &template,
                    config: BlinkCaptureConfig {
                        region,
                        threshold: 0.9,
                        entry: BlinkEntryMode::Automated,
                        timeout_ms: 20_005,
                    },
                    keepalive: Some(&lease),
                };
                let mut done = 0;
                let result = capture_player_blinks(&capture, 20, |event| {
                    if let BlinkEvent::Progress(p) = event {
                        done = p.done;
                    }
                });
                assert_eq!(result, Err(BlinkActionError::Action(ActionError::TimedOut)));
                assert_eq!(done, 9);
                assert_eq!(pad.reports().len(), base);
            }
        }
    }
}

#[test]
#[ignore = "合成眼睛区域的全相位停顿矩阵，使用 release 串行运行"]
fn bench_eye_stall_matrix() {
    for format in FORMATS {
        let open = picture(format, 16, 16, false);
        let closed = picture(format, 16, 16, true);
        let eye = frame_image(&open)
            .unwrap()
            .crop_gray(Rect::full(16, 16))
            .unwrap();
        let template = EyeTemplate::new(eye).unwrap();
        for fps in [30_u64, 60] {
            let frames: Vec<_> = (0..=fps * 2)
                .map(|i| {
                    let mut f = if i == fps {
                        closed.clone()
                    } else {
                        open.clone()
                    };
                    f.captured_at_ms = (i * 1000 + fps / 2) / fps;
                    f.frame_seq = i + 1;
                    f.frame_id = i + 1;
                    Arc::new(f)
                })
                .collect();
            let phases = 1000 - frames[fps as usize - 1].captured_at_ms;
            for stall in [0, 20, 50, 100, 200] {
                let mut totals = [Measures::default(), Measures::default()];
                for phase in 1..=phases {
                    for (i, stats) in totals.iter_mut().enumerate() {
                        observe(&frames, &template, phase, stall, i == 1, stats);
                    }
                }
                assert!(totals[1].hits >= totals[0].hits);
                assert_eq!(totals[1].gaps, 0);
                for (i, mut stats) in totals.into_iter().enumerate() {
                    let count = stats.latency.len();
                    assert_eq!(
                        count as u64 + stats.gaps + stats.overflows,
                        phases * (fps * 2 + 1)
                    );
                    assert_eq!(stats.duplicates, 0);
                    if stall == 0 || (i == 1 && stats.overflows == 0) {
                        assert_eq!(stats.hits, phases);
                    }
                    stats.latency.sort_unstable();
                    let p = |n: usize| stats.latency[(count * n).div_ceil(100) - 1];
                    println!(
                        "eye {format:?} {fps} {stall} ring={i} n={count} ms={}/{} gaps={} overflow={} hits={}/{phases} duplicates={}",
                        p(95),
                        p(99),
                        stats.gaps,
                        stats.overflows,
                        stats.hits,
                        stats.duplicates
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "1080p 合成帧，同步裁剪和入环成本，使用 release 串行运行"]
fn bench_eye_hook() {
    for format in FORMATS {
        let mut frame = picture(format, 1920, 1080, false);
        for (width, height) in [(250, 128), (384, 216)] {
            let task = Arc::new(EyeTask {
                generation: 1,
                region: Rect {
                    x: 840,
                    y: 392,
                    width,
                    height,
                },
                start: 0,
                deadline: 1000,
            });
            let ring = Mutex::new(EyeRing::default());
            let mut micros = Vec::new();
            for seq in 1..=201 {
                frame.frame_seq = seq;
                let start = Instant::now();
                task.publish(&ring, &frame);
                let elapsed = start.elapsed().as_secs_f64() * 1e6;
                if seq > 1 {
                    micros.push(elapsed);
                }
                let item = ring.lock().unwrap().entries.pop_front().unwrap();
                assert_eq!(item.image.unwrap().bytes().len(), (width * height) as usize);
            }
            micros.sort_by(f64::total_cmp);
            println!(
                "eye_hook {format:?} {width}x{height} n=200 us(p50/p95/p99)={:.2}/{:.2}/{:.2}",
                micros[99], micros[189], micros[197]
            );
        }
    }
}
