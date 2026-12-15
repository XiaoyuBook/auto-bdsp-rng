//! 回放完整判眼循环。合成帧、模板和时钟在计时前准备，跳过真实相机等待。

use std::{
    hint::black_box,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bdsp_actions::{
    blink::{
        BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent, EyeTemplate,
        capture_player_blinks,
    },
    timing::{ActionContext, ClockFns, frame_image},
    video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame},
    vision_ops::pixel::Rect,
};

// 样例 config_cave.json 与 EYE_TEMPLATE 的原图坐标。
const REGION: Rect = Rect {
    x: 840,
    y: 392,
    width: 250,
    height: 128,
};
const EYE: Rect = Rect {
    x: 884,
    y: 426,
    width: 156,
    height: 63,
};

fn frames(format: PixelFormat) -> [Arc<RawFrame>; 3] {
    let step = match format {
        PixelFormat::Nv12 => 1,
        PixelFormat::Yuy2 => 2,
        PixelFormat::Bgra8 | PixelFormat::Rgba8 => 4,
        _ => unreachable!(),
    };
    let stride = 1920 * step + 16;
    let mut planes = vec![PlaneLayout { offset: 0, stride }];
    let mut bytes = vec![128; stride * 1080];
    if format == PixelFormat::Nv12 {
        planes.push(PlaneLayout {
            offset: bytes.len(),
            stride,
        });
        bytes.resize(bytes.len() + 540 * stride, 128);
    }
    let mut state = 42_u32;
    for y in EYE.y..EYE.y + EYE.height {
        for x in EYE.x..EYE.x + EYE.width {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let start = y as usize * stride + x as usize * step;
            let colors = if step == 4 { 3 } else { 1 };
            bytes[start..start + colors].fill((state >> 24) as u8);
        }
    }
    let open: Arc<[u8]> = bytes.clone().into();
    // 遮住下半模板，闭眼的相关系数约为 0.7，落在 SPEC-15 的主角闭眼区间内。
    bytes[(EYE.y + EYE.height / 2) as usize * stride..].fill(128);
    let frame = |id, captured_at_ms, bytes| {
        Arc::new(RawFrame {
            source_id: "bench".into(),
            frame_id: id,
            frame_seq: id,
            video_generation: 1,
            captured_at_ms,
            width: 1920,
            height: 1080,
            pixel_format: format,
            planes: planes.clone(),
            bytes,
        })
    };
    [
        frame(1, 0, open.clone()),
        frame(2, 1020, bytes.into()),
        frame(3, 1740, open),
    ]
}

#[test]
#[ignore = "1080p 采集游标、裁灰度、NCC、判眼及事件逐帧回放，使用 release 运行"]
fn bench_blink_capture() {
    for format in [PixelFormat::Nv12, PixelFormat::Yuy2, PixelFormat::Bgra8] {
        let frames = frames(format);
        let image = frame_image(&frames[0]).unwrap();
        let template = EyeTemplate::new(image.crop_gray(EYE).unwrap()).unwrap();
        let replay = || {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            hub.publish(frames[0].clone()).unwrap();
            let now = AtomicU64::new(0);
            let clock = ClockFns {
                now_ms: || now.load(Ordering::Relaxed),
                sleep: |duration: Duration| {
                    let delta = duration.as_millis() as u64;
                    let before = now.fetch_add(delta, Ordering::Relaxed);
                    for frame in &frames[1..] {
                        if before < frame.captured_at_ms && frame.captured_at_ms <= before + delta {
                            hub.publish(frame.clone()).unwrap();
                        }
                    }
                },
            };
            let capture = BlinkCapture {
                ctx: ActionContext::new(&clock, &|| false),
                hub: &hub,
                video_generation: hub.generation(),
                template: &template,
                config: BlinkCaptureConfig {
                    region: REGION,
                    threshold: 0.8,
                    entry: BlinkEntryMode::ManualOrConfigTest,
                    timeout_ms: 2000,
                },
                keepalive: None,
            };
            let mut samples = Vec::with_capacity(frames.len());
            let start = Instant::now();
            let observation = capture_player_blinks(&capture, 1, |event| {
                if let BlinkEvent::Sample(sample) = black_box(event) {
                    samples.push(sample.blinking);
                }
            })
            .unwrap();
            let elapsed = start.elapsed();
            assert_eq!(samples, [false, true, false]);
            assert_eq!(observation.blinks, [0]);
            elapsed.as_secs_f64() * 1000.0 / frames.len() as f64
        };
        replay();
        let mut times = [0.0; 15];
        for time in &mut times {
            *time = replay();
        }
        times.sort_by(f64::total_cmp);
        println!(
            "blink {format:?} 250x128 / 156x63 n={}x3 median={:.3}ms/frame max={:.3}ms/frame",
            times.len(),
            times[7],
            times[14]
        );
    }
}

#[cfg(all(windows, feature = "capture-bench"))]
#[path = "bench_blink/cadence.rs"]
mod cadence;
