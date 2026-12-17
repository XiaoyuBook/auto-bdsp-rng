//! 对照逐像素参照，交替换源、换格式和行距，检查缓存能否逐帧覆盖。

use super::*;

const FORMATS: [PixelFormat; 5] = [
    PixelFormat::Nv12,
    PixelFormat::Yuy2,
    PixelFormat::Bgra8,
    PixelFormat::Rgba8,
    PixelFormat::Gray8,
];

fn generated_frame(format: PixelFormat, w: usize, h: usize, seed: u32) -> RawFrame {
    let mut frame = sample_frame(format, w, h);
    frame.video_generation = u64::from(seed);
    let mut state = seed;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    let mut len = 0;
    for (index, plane) in frame.planes.iter_mut().enumerate() {
        let row_bytes = match format {
            PixelFormat::Nv12 | PixelFormat::Gray8 => w,
            PixelFormat::Yuy2 => w * 2,
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => w * 4,
        };
        let rows = if index == 0 { h } else { h / 2 };
        plane.offset = len + usize::from(next() % 13);
        plane.stride = row_bytes + usize::from(next() % 17);
        // 最后一行只存有效字节，平面间空隙和每行填充也用随机值。
        len = plane.offset + (rows - 1) * plane.stride + row_bytes;
    }
    frame.bytes = (0..len).map(|_| next()).collect::<Vec<_>>().into();
    frame
}

#[test]
fn sampled_bytes_match_for_all_small_sizes_layouts_and_reconnects() {
    let mut buffer = PreviewBuffer::default();
    for w in 1..=10 {
        for h in 1..=8 {
            for format in FORMATS {
                if (format == PixelFormat::Nv12 && h % 2 != 0)
                    || (matches!(format, PixelFormat::Nv12 | PixelFormat::Yuy2) && w % 2 != 0)
                {
                    continue;
                }
                let frames = [42, 1003].map(|seed| generated_frame(format, w, h, seed));
                for width in 1..=w as u32 {
                    for height in 1..=h as u32 {
                        for frame in &frames {
                            let reference = reference::rgb_at_size(frame, width, height).unwrap();
                            let actual = buffer.rgb_at_size(frame, width, height).unwrap();
                            assert_eq!(
                                actual, reference,
                                "种子 {}，{format:?} {w}×{h} → {width}×{height}",
                                frame.video_generation
                            );
                        }
                    }
                }
                let mut broken = frames[0].clone();
                broken.planes.last_mut().unwrap().offset += 1;
                let expected = reference::rgb_at_size(&broken, w as u32, h as u32).unwrap_err();
                assert_eq!(
                    buffer.rgb_at_size(&broken, w as u32, h as u32),
                    Err(expected)
                );
            }
        }
    }
}

#[test]
fn jpeg_bytes_match_across_format_orientation_and_size_changes() {
    let mut buffer = PreviewBuffer::default();
    for (w, h) in [(72, 48), (1440, 84), (66, 1440)] {
        for format in FORMATS {
            let frame = generated_frame(format, w, h, 42);
            let (width, height) = preview_size(frame.width, frame.height);
            let old = reference::rgb_at_size(&frame, width, height).unwrap();
            let new = buffer.sampler.rgb_at_size(&frame, width, height).unwrap();
            let check = |before: Arc<[u8]>, after: Arc<[u8]>| {
                // JPEG 逐字节一致时解码像素误差为零，强于 PSNR ≥ 40 dB。
                assert!(before == after, "种子 42，{format:?} {w}×{h}");
                let decoded = image::load_from_memory(&after).unwrap();
                assert_eq!((decoded.width(), decoded.height()), (width, height));
            };
            check(
                portable_jpeg(&old, width, height, 80).unwrap(),
                portable_jpeg(new, width, height, 80).unwrap(),
            );
            #[cfg(windows)]
            {
                let before =
                    wic::encode_uncached_via_read(&frame, width, height, 80, || Ok(&old)).unwrap();
                let bgr = buffer.sampler.bgr_for_wic(&frame, width, height).unwrap();
                let after =
                    wic::encode(&mut buffer.wic, &frame, width, height, 80, || Ok(bgr)).unwrap();
                if format == PixelFormat::Rgba8 && (frame.width, frame.height) != (width, height) {
                    // Rgba8 缩小采用 6 位定点双线性直出 BGR24，与 WIC Linear 存在末位取整差异，校验 PSNR ≥ 30 dB。
                    let decoded = image::load_from_memory(&after).unwrap();
                    assert_eq!((decoded.width(), decoded.height()), (width, height));
                    let psnr = jpeg_psnr_db(&before, &after);
                    assert!(
                        psnr >= 30.0,
                        "Rgba8 {w}×{h} -> {width}×{height}: PSNR={psnr:.2}dB < 30 dB"
                    );
                } else {
                    check(before, after);
                }
            }
        }
    }
}

#[cfg(windows)]
fn jpeg_psnr_db(reference: &[u8], candidate: &[u8]) -> f64 {
    let a = image::load_from_memory(reference).unwrap().to_rgb8();
    let b = image::load_from_memory(candidate).unwrap().to_rgb8();
    assert_eq!(a.dimensions(), b.dimensions());
    let mse: f64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / a.as_raw().len() as f64;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

#[cfg(windows)]
#[test]
fn wic_reused_context_and_hglobal_bytes_match_uncached_across_all_formats_and_tiers() {
    let mut buffer = PreviewBuffer::default();
    for (seed, (w, h)) in [(11, (1920, 1080)), (23, (1080, 1920)), (37, (640, 360))] {
        for format in FORMATS {
            let frame = generated_frame(format, w, h, seed);
            for max_edge in PREVIEW_MAX_EDGE_TIERS {
                let (tw, th) = preview_size_for(frame.width, frame.height, max_edge);
                let expected = wic::encode_uncached_via_read(&frame, tw, th, 80, || {
                    reference::rgb_at_size(&frame, tw, th)
                })
                .unwrap();
                let (actual, aw, ah) =
                    preview_jpeg_sized(&frame, max_edge, 80, &mut buffer).unwrap();
                assert_eq!((aw, ah), (tw, th));
                if format == PixelFormat::Rgba8 && (frame.width, frame.height) != (tw, th) {
                    let psnr = jpeg_psnr_db(&expected, &actual);
                    assert!(
                        psnr >= 30.0,
                        "{format:?} {w}x{h} max_edge={max_edge}: PSNR={psnr:.2}dB < 30 dB"
                    );
                } else {
                    assert!(
                        actual == expected,
                        "{format:?} {w}x{h} max_edge={max_edge}: 复用 WIC 输出与旧路径字节不一致"
                    );
                }
            }
        }
        // 模拟无订阅休眠时重置 PreviewBuffer（释放 COM 工厂并退出 MTA）后再次编码。
        buffer = PreviewBuffer::default();
    }
}

#[cfg(windows)]
#[test]
fn rgba_bilinear_bgr24_preserves_channels_and_matches_exact_at_same_size() {
    let mut sampler = SampleBuffer::default();
    for (seed, (w, h)) in [(5, (1, 1)), (9, (7, 5)), (17, (32, 18)), (29, (64, 48))] {
        let frame = generated_frame(PixelFormat::Rgba8, w, h, seed);
        // 同尺寸时与逐像素 BGR 采样完全逐字节一致（同时验证 R/B 通道未颠倒）。
        let exact_bgr = sampler.bgr_at_size(&frame, w as u32, h as u32).unwrap().to_vec();
        let lin_same = sampler
            .bgr_bilinear_at_size(&frame, w as u32, h as u32)
            .unwrap();
        assert_eq!(lin_same, exact_bgr.as_slice());
        // 缩小到任意子尺寸均保持有效字节长度，且纯色画面输出精确不变。
        let solid = Pixels {
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: w * 4,
            }],
            bytes: Arc::new([12_u8, 134, 245, 77].repeat(w * h)),
        }
        .frame("solid", 1, 1, 0);
        for (tw, th) in [(1, 1), ((w as u32).div_ceil(2), (h as u32).div_ceil(2))] {
            let out = sampler.bgr_bilinear_at_size(&solid, tw, th).unwrap();
            assert_eq!(out, [245_u8, 134, 12].repeat((tw * th) as usize));
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "同进程交替运行旧采样与复用缓冲的 WIC 编码，使用 release 运行"]
fn bench_wic_paired() {
    use crate::capture_bench::allocations;
    use std::{hint::black_box, time::Instant};

    for format in [PixelFormat::Nv12, PixelFormat::Yuy2] {
        let frame = sample_frame(format, 1920, 1080);
        let (w, h) = preview_size(frame.width, frame.height);
        let mut buffer = PreviewBuffer::default();
        let old = || {
            wic::encode_uncached_via_read(&frame, w, h, 80, || reference::rgb_at_size(&frame, w, h))
        };
        let mut new = || {
            wic::encode(&mut buffer.wic, &frame, w, h, 80, || {
                buffer.sampler.bgr_at_size(&frame, w, h)
            })
        };
        assert!(old().unwrap() == new().unwrap());
        let (_, old_calls, old_bytes) = allocations(|| old().unwrap());
        let (_, new_calls, new_bytes) = allocations(|| new().unwrap());
        let mut times = [[0.0; 15]; 2];
        for i in 0..15 {
            for index in [i % 2, 1 - i % 2] {
                let started = Instant::now();
                let jpeg = if index == 0 { old() } else { new() };
                black_box(jpeg.unwrap());
                times[index][i] = started.elapsed().as_secs_f64() * 1000.0;
            }
        }
        for values in &mut times {
            values.sort_by(f64::total_cmp);
        }
        let [before, after] = times;
        println!(
            "WIC {format:?} 1080p q=80 n=15 median/max ms old={:.3}/{:.3} new={:.3}/{:.3} speedup={:.2}x allocs={old_calls}->{new_calls} alloc_B={old_bytes}->{new_bytes}",
            before[7],
            before[14],
            after[7],
            after[14],
            before[7] / after[7]
        );
    }
}
