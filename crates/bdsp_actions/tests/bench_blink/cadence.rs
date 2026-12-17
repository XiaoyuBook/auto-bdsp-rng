//! 真实节拍驱动原生采集单槽、发布线程与判眼游标。按帧序号对齐各段时间戳。

use super::*;
use bdsp_actions::{
    timing::{FrameCursor, SystemActionClock},
    video_hub::{
        CaptureCancellation, CaptureSource, VideoCapture, VideoError, capture_bench, monotonic_ms,
    },
    vision_ops::{
        pixel::encode_jpeg,
        template::{FrameMatch, NccTemplate},
    },
};
use bdsp_rng::blink::{BlinkMode, is_blink_score};
use std::sync::mpsc;

#[global_allocator]
static METER: capture_bench::Meter = capture_bench::Meter;

const COUNT: u64 = 60;

// 轮询参照只替换等待方式。单独的取消信号隔离到帧通知，空读仍走采集线程的默认退避。
struct PollingReference<S> {
    source: S,
    cancel: CaptureCancellation,
}

impl<S: CaptureSource> CaptureSource for PollingReference<S> {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        Some(self.cancel.clone())
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        let started = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        while !self.cancel.is_cancelled() {
            match self.source.next_frame(0) {
                Err(VideoError::NoFrames) => {}
                result => return result,
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(VideoError::NoFrames);
            }
            self.cancel.wait(remaining.min(Duration::from_millis(5)));
        }
        Err(VideoError::SourceLost)
    }

    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        self.source.stop(timeout_ms)
    }
}

// 每 15 帧有一次单帧闭眼、连续三张相同睁眼。完整读取 60 帧会判为重复 8 次。
fn image_index(seq: u64) -> usize {
    match seq % 15 {
        7 => 1,
        3 | 4 => 0,
        _ if seq.is_multiple_of(2) => 2,
        _ => 0,
    }
}

fn inputs(format: PixelFormat) -> [Vec<u8>; 3] {
    let [open, closed, _] = frames(format);
    let mut changed = (*open).clone();
    let mut pixels = open.bytes.to_vec();
    let step = if format == PixelFormat::Nv12 { 1 } else { 4 };
    for row in REGION.y..REGION.y + 16 {
        let start = row as usize * open.planes[0].stride + REGION.x as usize * step;
        pixels[start..start + 16 * step].fill(210);
    }
    changed.bytes = pixels.into();
    [open, closed, Arc::new(changed)].map(|frame| {
        if format == PixelFormat::Rgba8 {
            let rgba = frame_image(&frame)
                .unwrap()
                .crop_rgba(Rect::full(frame.width, frame.height))
                .unwrap();
            encode_jpeg(&rgba, 80).unwrap()
        } else {
            frame.bytes.to_vec()
        }
    })
}

fn quantiles(mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    let n = times.len();
    let ms = |p: usize| times[(n * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    format!("{:.3}/{:.3}/{:.3}/{:.3}", ms(50), ms(95), ms(99), ms(100))
}

#[derive(Clone, Copy)]
enum Mode {
    PollSource,
    PollCursor,
    Notify,
}

fn replay(format: PixelFormat, fps: u32, region: Rect, mode: Mode) {
    let mut inputs = inputs(format);
    let open = capture_bench::capture_frame(format, &mut inputs[0], 1, 0).unwrap();
    let eye = frame_image(&open).unwrap().crop_gray(EYE).unwrap();
    let template = NccTemplate::new(eye).unwrap();
    drop(open);
    let (begin, start) = mpsc::sync_channel(0);
    let (sender, stamps) = mpsc::channel();
    let source = capture_bench::callback_source(move |cancel, publish| {
        start.recv().unwrap();
        let origin = Instant::now();
        let mut times = Vec::with_capacity(COUNT as usize);
        for seq in 1..=COUNT {
            // 仅用绝对节拍模拟相机帧率，避免转换耗时逐帧累加到采集时间。
            let due = Duration::from_secs_f64((seq - 1) as f64 / f64::from(fps));
            if cancel.wait(due.saturating_sub(origin.elapsed())) {
                break;
            }
            let captured = Instant::now();
            let input = &mut inputs[image_index(seq)];
            let frame = capture_bench::capture_frame(format, input, seq, monotonic_ms())?;
            times.push((captured, Instant::now()));
            publish(frame);
        }
        sender.send(times).unwrap();
        // 单槽在读者取得末帧前保持在线，停止由 VideoCapture 显式通知。
        assert!(cancel.wait(Duration::from_secs(30)), "采集线程未收到停止");
        Ok(())
    })
    .unwrap();
    let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
    let generation = if matches!(mode, Mode::PollSource) {
        let reference = PollingReference {
            source,
            cancel: CaptureCancellation::default(),
        };
        capture.start(reference, 5000).unwrap()
    } else {
        capture.start(source, 5000).unwrap()
    };
    let hub = capture.hub();
    hub.bench_record_publications(COUNT as usize);
    let mut cursor = FrameCursor::new(&*hub, generation);
    // 保留原生源轮询参照。另两组共用事件采集源，仅切换游标的 10 ms 轮询与通知等待。
    let polling = ClockFns {
        now_ms: monotonic_ms,
        sleep: std::thread::sleep,
    };
    let (mode, ctx) = match mode {
        Mode::PollSource => ("source_poll", ActionContext::new(&polling, &|| false)),
        Mode::PollCursor => ("cursor_poll", ActionContext::new(&polling, &|| false)),
        Mode::Notify => (
            "cursor_wake",
            ActionContext::new(&SystemActionClock, &|| false),
        ),
    };
    let deadline = ctx.now_ms() + 10_000;
    let mut previous = None;
    let mut seen = Vec::with_capacity(COUNT as usize);
    let (cpu, _, _) = capture_bench::process_metrics();
    let heap = capture_bench::start_heap();
    begin.send(()).unwrap();
    loop {
        let frame = cursor.next(ctx, 0, deadline).unwrap();
        let read = Instant::now();
        let roi = frame_image(&frame).unwrap().crop_gray(region).unwrap();
        let matched = template.find_frame(&roi, previous.as_ref()).unwrap();
        let blink = match matched {
            FrameMatch::Matched(hit) => {
                previous = Some(roi);
                Some(is_blink_score(BlinkMode::Player, hit.score, 0.8))
            }
            FrameMatch::DuplicateFrame => None,
        };
        seen.push((frame.frame_seq, read, Instant::now(), blink));
        if frame.frame_seq == COUNT {
            break;
        }
    }
    let peak = capture_bench::peak_heap(heap);
    let cpu_ms = (capture_bench::process_metrics().0 - cpu) as f64 / 10_000.0;
    let times = stamps.recv().unwrap();
    capture.stop(1500).unwrap();
    let published = hub.bench_publications();
    assert_eq!(times.len(), COUNT as usize);
    assert_eq!(published.len(), times.len());
    // 每次成功发布独立计时。只有发布后的三段依赖游标实际取到的帧。
    let mut bridge = Vec::new();
    for ((_, ready), at) in times.iter().zip(&published) {
        if let Some(at) = at {
            bridge.push(*at - *ready);
        }
    }
    let mut cursor = Vec::new();
    let mut compute = Vec::new();
    let mut total = Vec::new();
    let (mut hits, mut false_positives, mut duplicates) = (0, 0, 0);
    for &(seq, read, done, blink) in &seen {
        let (captured, _) = times[seq as usize - 1];
        let at = published[seq as usize - 1].expect("游标取到的帧缺少发布时间");
        cursor.push(read - at);
        compute.push(done - read);
        total.push(done - captured);
        match blink {
            None => duplicates += 1,
            Some(true) if image_index(seq) == 1 => hits += 1,
            Some(true) => false_positives += 1,
            Some(false) => {}
        }
    }
    let build = times.iter().map(|(a, b)| *b - *a).collect();
    let closed = (1..=COUNT).filter(|&seq| image_index(seq) == 1).count();
    println!(
        "capture_to_blink {mode} {format:?} fps={fps} {}x{} n(build/publish/read)={}/{}/{} gaps={} duplicates={duplicates} closed={hits}/{closed} fp={false_positives} cpu_ms={cpu_ms:.2} peak_B={peak} ms(p50/p95/p99/max) build={} ready_to_publish={} publish_to_cursor={} compute={} total={}",
        region.width,
        region.height,
        times.len(),
        bridge.len(),
        seen.len(),
        COUNT as usize - seen.len(),
        quantiles(build),
        quantiles(bridge),
        quantiles(cursor),
        quantiles(compute),
        quantiles(total),
    );
}

#[test]
#[ignore = "Windows 合成回调按真实节拍发布 1080p，使用 release 串行运行"]
fn bench_capture_to_blink() {
    let large = Rect {
        width: 384,
        height: 216,
        ..REGION
    };
    for format in [PixelFormat::Nv12, PixelFormat::Rgba8, PixelFormat::Bgra8] {
        for fps in [30, 60] {
            for region in [REGION, large] {
                for mode in [Mode::PollSource, Mode::PollCursor, Mode::Notify] {
                    replay(format, fps, region, mode);
                }
            }
        }
    }
}
