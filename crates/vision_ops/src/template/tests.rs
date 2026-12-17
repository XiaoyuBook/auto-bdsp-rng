use super::*;
use crate::pixel::{ImageView, PixelFormat, Plane, Rect};
use std::{hint::black_box, time::Instant};

fn bytes(initial: u32, len: usize) -> Vec<u8> {
    let mut state = initial;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

#[test]
fn gray_dot_covers_lane_tails_and_full_scale_block_limits() {
    let data = bytes(42, 131_076);
    let white = vec![255; data.len()];
    for n in (0..=257).chain([65_535, 65_536, 65_537, 66_052, 131_071, 131_072, 131_073]) {
        for (a, b) in [(&data[1..], &data[3..]), (&white[..], &white[..])] {
            let expected = a[..n]
                .iter()
                .zip(&b[..n])
                .map(|(&x, &y)| u64::from(x) * u64::from(y))
                .sum::<u64>();
            assert_eq!(gray_dot(&a[..n], &b[..n]), expected, "初值 42，长度 {n}");
        }
    }
}

fn compare(search: RawImage<'_>, target: RawImage<'_>, initial: u32) {
    let stats = target.statistics();
    for method in [
        Method::SqDiff,
        Method::SqDiffNormed,
        Method::Ccorr,
        Method::CcorrNormed,
        Method::Ccoeff,
        Method::CcoeffNormed,
    ] {
        for precision in [Precision::Full, Precision::OpenCv32] {
            let bits = |hit: Match| (hit.x, hit.y, hit.score.to_bits());
            let expected = reference::find(search, target, stats, method, precision);
            let actual = find(search, target, stats, method, precision);
            assert_eq!(
                actual.map(bits),
                expected.map(bits),
                "初值 {initial}，{}×{} / {}×{}，{} 通道，{method:?}",
                search.width,
                search.height,
                target.width,
                target.height,
                search.channels,
            );
        }
    }
}

#[test]
fn strided_crops_and_rgb_labels_match_reference_bits() {
    for initial in 1..=32 {
        let w = initial % 8 + 4;
        let h = initial % 5 + 4;
        let offset = initial as usize % 7;
        let pad = initial as usize % 11;
        for (format, channels) in [
            (PixelFormat::Nv12, 1),
            (PixelFormat::Yuy2, 2),
            (PixelFormat::Bgra8, 4),
            (PixelFormat::Gray8, 1),
        ] {
            let stride = (w as usize + 2) * channels + pad;
            let first = Plane { offset, stride };
            let uv = (format == PixelFormat::Nv12).then_some(Plane {
                offset: first.offset + h as usize * stride,
                stride,
            });
            let input = bytes(initial, offset + h as usize * stride * 2);
            let frame = ImageView::new(&input, w, h, format, first, uv).unwrap();
            let search = Rect {
                x: initial & 1,
                y: initial >> 1 & 1,
                width: w - 1,
                height: h - 1,
            };
            let target = Rect::full(initial % w + 1, initial % h + 1);
            compare(
                RawImage::gray(&frame.crop_gray(search).unwrap()),
                RawImage::gray(&frame.crop_gray(target).unwrap()),
                initial,
            );
            let rgba = frame.crop_rgba(search).unwrap();
            let pattern = frame.crop_rgba(target).unwrap();
            compare(
                crate::image_label::rgb(&rgba),
                crate::image_label::rgb(&pattern),
                initial,
            );
        }
    }
}

#[test]
fn constant_windows_ties_and_threshold_neighbors_are_exact() {
    let gray = |data: Vec<u8>| GrayImage::new(data.len() as u32, 1, data).unwrap();
    let pattern = gray(vec![0, 255]);
    for values in [vec![0; 6], vec![255; 6], vec![0, 255, 0, 255]] {
        let search = gray(values);
        compare(RawImage::gray(&search), RawImage::gray(&pattern), 0);
        compare(
            RawImage::gray(&search),
            RawImage::gray(&gray(vec![0; 2])),
            0,
        );
        let hit = NccTemplate::new(pattern.clone())
            .unwrap()
            .find(&search)
            .unwrap();
        assert_eq!((hit.x, hit.y), (0, 0));
    }
    // SPEC-15：200 对黑白像素，每反转一对相关系数恰降 0.01，覆盖两类下界及样例阈值。
    let template = NccTemplate::new(gray([0, 255].repeat(200))).unwrap();
    for score in [0, 1, 2, 39, 40, 41, 79, 80, 81, 99, 100] {
        let mut input = [0, 255].repeat(200);
        input[..2 * (100 - score)].reverse();
        let search = gray(input);
        let hit = template.find(&search).unwrap();
        assert_eq!(hit.score.to_bits(), (score as f64 / 100.0).to_bits());
        compare(RawImage::gray(&search), RawImage::gray(&template.image), 0);
    }
}

fn check_windows<const CHANNELS: usize>(image: RawImage<'_>, initial: u32) {
    let old = reference::Integral::new(image).unwrap();
    let new = Integral::<CHANNELS>::new(image).unwrap();
    let old_bytes = old.entries.capacity() * size_of::<Stats>();
    let new_bytes = new.entries.capacity() * size_of::<Stats<CHANNELS>>();
    let expected_bytes = if CHANNELS == 1 {
        old_bytes / 2
    } else {
        old_bytes
    };
    assert_eq!(new_bytes, expected_bytes);
    for y in 0..image.height {
        for x in 0..image.width {
            for h in 1..=image.height - y {
                for w in 1..=image.width - x {
                    let expected = old.rect(x, y, w, h);
                    let actual = new.rect(x, y, w, h);
                    assert_eq!(
                        actual, expected,
                        "初值 {initial}，{CHANNELS} 通道，({x}, {y}) {w}×{h}"
                    );
                    // 把每个窗口单独作为搜索图，连同非最佳位置的分数也按位比对。
                    let mut cropped = Vec::new();
                    for row in y..y + h {
                        let start = (row * image.width + x) * image.step;
                        cropped.extend_from_slice(&image.bytes[start..start + w * image.step]);
                    }
                    let window = RawImage {
                        width: w,
                        height: h,
                        bytes: &cropped,
                        ..image
                    };
                    let pattern = bytes(11, cropped.len());
                    let target = RawImage {
                        bytes: &pattern,
                        ..window
                    };
                    compare(window, target, initial);
                }
            }
        }
    }
}

#[test]
fn every_integral_window_matches_for_gray_and_rgb() {
    for width in 1..=5 {
        for height in 1..=4 {
            for (step, channels) in [(1, 1), (4, 3)] {
                let len = width * height * step;
                let inputs = [
                    (0, vec![0; len]),
                    (255, vec![255; len]),
                    (42, bytes(42, len)),
                ];
                for (initial, data) in inputs {
                    let image = RawImage {
                        bytes: &data,
                        width,
                        height,
                        step,
                        channels,
                    };
                    if channels == 1 {
                        check_windows::<1>(image, initial);
                    } else {
                        check_windows::<3>(image, initial);
                    }
                }
            }
        }
    }
}

#[test]
fn integral_dimension_overflow_matches_reference() {
    for (width, height) in [(usize::MAX, 1), (1, usize::MAX), (usize::MAX / 2, 3)] {
        let image = RawImage {
            bytes: &[],
            width,
            height,
            step: 1,
            channels: 1,
        };
        let expected = reference::Integral::new(image).err();
        assert_eq!(expected, Some(TemplateError::ImageTooLarge));
        assert_eq!(Integral::<1>::new(image).err(), expected);
        assert_eq!(Integral::<3>::new(image).err(), expected);
    }
}

#[test]
#[ignore = "同进程交替构建灰度积分图并读取实际堆容量，使用 release 运行"]
fn bench_integral_paired() {
    for (width, height) in [(250, 128), (384, 216)] {
        let data = bytes(42, width * height);
        let image = RawImage {
            bytes: &data,
            width,
            height,
            step: 1,
            channels: 1,
        };
        let old = || black_box(reference::Integral::new(black_box(image)).unwrap());
        let new = || black_box(Integral::<1>::new(black_box(image)).unwrap());
        let old_bytes = old().entries.capacity() * size_of::<Stats>();
        let new_bytes = new().entries.capacity() * size_of::<Stats<1>>();
        assert_eq!(old_bytes, 2 * new_bytes);
        let mut times = [[0.0; 15]; 2];
        #[allow(clippy::needless_range_loop)]
        for i in 0..15 {
            for index in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                if index == 0 {
                    drop(old());
                } else {
                    drop(new());
                }
                times[index][i] = start.elapsed().as_secs_f64() * 1e6;
            }
        }
        for values in &mut times {
            values.sort_by(f64::total_cmp);
        }
        let [before, after] = times;
        println!(
            "integral {width}x{height} n=15 median/max us old={:.3}/{:.3} new={:.3}/{:.3} speedup={:.2}x capacity_B={old_bytes}->{new_bytes}",
            before[7],
            before[14],
            after[7],
            after[14],
            before[7] / after[7]
        );
    }
}

#[test]
#[ignore = "同进程交替运行参照、直接点积和当前自动灰度 NCC，使用 release 运行"]
fn bench_ncc_paired() {
    let input = bytes(42, (1920 * 4 + 16) * 1080);
    let frame = ImageView::new(
        &input,
        1920,
        1080,
        PixelFormat::Bgra8,
        Plane {
            offset: 0,
            stride: 1920 * 4 + 16,
        },
        None,
    )
    .unwrap();
    let cases = [
        (
            "small",
            Rect {
                x: 487,
                y: 446,
                width: 32,
                height: 44,
            },
            Rect {
                x: 495,
                y: 460,
                width: 13,
                height: 9,
            },
        ),
        (
            "regular",
            Rect {
                x: 840,
                y: 392,
                width: 250,
                height: 128,
            },
            Rect {
                x: 884,
                y: 426,
                width: 156,
                height: 63,
            },
        ),
        (
            "large",
            Rect {
                x: 840,
                y: 392,
                width: 384,
                height: 216,
            },
            Rect {
                x: 884,
                y: 426,
                width: 156,
                height: 63,
            },
        ),
    ];
    for (label, search_rect, tpl_rect) in cases {
        let target = frame.crop_gray(tpl_rect).unwrap();
        let template = NccTemplate::new(target).unwrap();
        let image = frame.crop_gray(search_rect).unwrap();
        let ref_run = || {
            reference::find(
                RawImage::gray(black_box(&image)),
                RawImage::gray(&template.image),
                template.stats,
                Method::CcoeffNormed,
                Precision::Full,
            )
            .unwrap()
        };
        let direct_run = || {
            find_with(
                RawImage::gray(black_box(&image)),
                RawImage::gray(&template.image),
                template.stats,
                Method::CcoeffNormed,
                Precision::Full,
                DotStrategy::Direct,
                None,
            )
            .unwrap()
        };
        let fft_run = || {
            find_with(
                RawImage::gray(black_box(&image)),
                RawImage::gray(&template.image),
                template.stats,
                Method::CcoeffNormed,
                Precision::Full,
                DotStrategy::Fft,
                Some(&template.spectrum),
            )
            .unwrap()
        };
        let auto_run = || template.find(black_box(&image)).unwrap();
        let bits = |h: Match| (h.x, h.y, h.score.to_bits());
        let expected = bits(ref_run());
        assert_eq!(bits(direct_run()), expected);
        assert_eq!(bits(fft_run()), expected);
        assert_eq!(bits(auto_run()), expected);
        // 预热 FFT 计划与模板频谱缓存后再交替计时。
        let mut times: [Vec<f64>; 4] = std::array::from_fn(|_| Vec::with_capacity(15));
        let runners: [&dyn Fn() -> Match; 4] = [&ref_run, &direct_run, &fft_run, &auto_run];
        for i in 0..15 {
            for offset in 0..4 {
                let index = (i + offset) % 4;
                let start = Instant::now();
                black_box(runners[index]());
                times[index].push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        for values in &mut times {
            values.sort_by(f64::total_cmp);
        }
        let [ref_t, direct_t, fft_t, auto_t] = times;
        println!(
            "NCC {label} {}x{} / {}x{} n=15 median/max ms ref={:.3}/{:.3} direct={:.3}/{:.3} fft={:.3}/{:.3} auto={:.3}/{:.3} direct->auto={:.2}x ref->auto={:.2}x",
            search_rect.width,
            search_rect.height,
            tpl_rect.width,
            tpl_rect.height,
            ref_t[7],
            ref_t[14],
            direct_t[7],
            direct_t[14],
            fft_t[7],
            fft_t[14],
            auto_t[7],
            auto_t[14],
            direct_t[7] / auto_t[7],
            ref_t[7] / auto_t[7],
        );
    }
}
