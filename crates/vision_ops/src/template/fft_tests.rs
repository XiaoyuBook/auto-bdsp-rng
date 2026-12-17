use super::{
    DotStrategy, Match, Method, NccTemplate, Precision, RawImage,
    fft::{correlate, correlate_with_bound, fft_len},
    find_with, reference,
};
use crate::pixel::{GrayImage, ImageView, PixelFormat, Plane, Rect};

fn lcg_bytes(seed: u32, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn naive_dots(search: RawImage<'_>, template: RawImage<'_>) -> Vec<u64> {
    let out_w = search.width - template.width + 1;
    let out_h = search.height - template.height + 1;
    let mut out = Vec::with_capacity(out_w * out_h);
    for y in 0..out_h {
        for x in 0..out_w {
            let mut dot = 0u64;
            for j in 0..template.height {
                for i in 0..template.width {
                    let s_off = ((y + j) * search.width + (x + i)) * search.step;
                    let t_off = (j * template.width + i) * template.step;
                    for c in 0..template.channels {
                        dot += u64::from(search.bytes[s_off + c])
                            * u64::from(template.bytes[t_off + c]);
                    }
                }
            }
            out.push(dot);
        }
    }
    out
}

fn assert_all_methods_match(search: RawImage<'_>, template: RawImage<'_>, label: &str) {
    let stats = template.statistics();
    let bits = |hit: Match| (hit.x, hit.y, hit.score.to_bits());
    for method in [
        Method::SqDiff,
        Method::SqDiffNormed,
        Method::Ccorr,
        Method::CcorrNormed,
        Method::Ccoeff,
        Method::CcoeffNormed,
    ] {
        for precision in [Precision::Full, Precision::OpenCv32] {
            let expected = reference::find(search, template, stats, method, precision).map(bits);
            let direct = find_with(
                search,
                template,
                stats,
                method,
                precision,
                DotStrategy::Direct,
                None,
            )
            .map(bits);
            let fft = find_with(
                search,
                template,
                stats,
                method,
                precision,
                DotStrategy::Fft,
                None,
            )
            .map(bits);
            assert_eq!(
                direct, expected,
                "{label} Direct vs reference 不一致，{method:?}/{precision:?}"
            );
            assert_eq!(
                fft, direct,
                "{label} Fft vs Direct 不一致，{method:?}/{precision:?}"
            );
        }
    }
}

#[test]
fn fft_len_returns_minimal_5_smooth_lengths() {
    assert_eq!(fft_len(0), 1);
    assert_eq!(fft_len(1), 1);
    assert_eq!(fft_len(7), 8);
    assert_eq!(fft_len(44), 45);
    assert_eq!(fft_len(128), 128);
    assert_eq!(fft_len(216), 216);
    assert_eq!(fft_len(250), 250);
    assert_eq!(fft_len(384), 384);
}

#[test]
fn p1_gray_fft_matches_direct_and_reference_bits() {
    for seed in 1u32..=64 {
        let sw = (seed as usize % 64) + 1;
        let sh = ((seed as usize * 7) % 64) + 1;
        let (tw, th) = match seed % 4 {
            0 => (1, 1),
            1 => (sw, sh),
            2 => ((sw / 2).max(1), (sh / 2).max(1)),
            _ => ((seed as usize * 13) % sw + 1, (seed as usize * 17) % sh + 1),
        };
        let s_bytes = lcg_bytes(seed, sw * sh);
        let t_bytes = lcg_bytes(seed ^ 0xA5A5, tw * th);
        let search = RawImage {
            bytes: &s_bytes,
            width: sw,
            height: sh,
            step: 1,
            channels: 1,
        };
        let template = RawImage {
            bytes: &t_bytes,
            width: tw,
            height: th,
            step: 1,
            channels: 1,
        };
        assert_all_methods_match(
            search,
            template,
            &format!("P1 seed={seed} {sw}x{sh}/{tw}x{th}"),
        );
    }
}

#[test]
fn p2_multichannel_rgb_and_rgba_fft_matches_direct_bits() {
    for seed in 1u32..=32 {
        let sw = (seed as usize % 24) + 2;
        let sh = ((seed as usize * 5) % 24) + 2;
        let tw = (seed as usize * 3) % sw + 1;
        let th = (seed as usize * 11) % sh + 1;
        for step in [3usize, 4usize] {
            let mut s_bytes = lcg_bytes(seed * 31 + step as u32, sw * sh * step);
            let mut t_bytes = lcg_bytes(seed * 97 + step as u32, tw * th * step);
            let search = RawImage {
                bytes: &s_bytes,
                width: sw,
                height: sh,
                step,
                channels: 3,
            };
            let template = RawImage {
                bytes: &t_bytes,
                width: tw,
                height: th,
                step,
                channels: 3,
            };
            assert_all_methods_match(
                search,
                template,
                &format!("P2 seed={seed} step={step} {sw}x{sh}/{tw}x{th}"),
            );
            if step == 4 {
                // 篡改 alpha 通道不得影响三通道匹配结果。
                let expected = correlate(search, template, None).unwrap();
                for pixel in s_bytes.chunks_exact_mut(4) {
                    pixel[3] = pixel[3].wrapping_add(137);
                }
                for pixel in t_bytes.chunks_exact_mut(4) {
                    pixel[3] = pixel[3].wrapping_add(73);
                }
                let mutated_search = RawImage {
                    bytes: &s_bytes,
                    width: sw,
                    height: sh,
                    step,
                    channels: 3,
                };
                let mutated_template = RawImage {
                    bytes: &t_bytes,
                    width: tw,
                    height: th,
                    step,
                    channels: 3,
                };
                assert_eq!(
                    correlate(mutated_search, mutated_template, None).unwrap(),
                    expected
                );
            }
        }
    }
}

#[test]
fn p3_correlate_matches_naive_dots_at_every_position() {
    for seed in 1u32..=24 {
        let sw = (seed as usize % 31) + 1;
        let sh = ((seed as usize * 3) % 29) + 1;
        let tw = (seed as usize * 5) % sw + 1;
        let th = (seed as usize * 7) % sh + 1;
        for (step, channels) in [(1, 1), (3, 3), (4, 3)] {
            let s_bytes = lcg_bytes(seed * 19 + step as u32, sw * sh * step);
            let t_bytes = lcg_bytes(seed * 41 + step as u32, tw * th * step);
            let search = RawImage {
                bytes: &s_bytes,
                width: sw,
                height: sh,
                step,
                channels,
            };
            let template = RawImage {
                bytes: &t_bytes,
                width: tw,
                height: th,
                step,
                channels,
            };
            let expected = naive_dots(search, template);
            let actual = correlate(search, template, None).expect("常规尺寸应在误差上界内");
            assert_eq!(
                actual, expected,
                "P3 seed={seed} step={step} {sw}x{sh}/{tw}x{th}"
            );
        }
    }
}

#[test]
fn p4_boundary_patterns_ties_and_1080p_crops_match_bits() {
    // 全 255、全 0、棋盘格与重复并列最大值。
    let (sw, sh, tw, th) = (32, 24, 9, 7);
    let all_255_s = vec![255u8; sw * sh];
    let all_255_t = vec![255u8; tw * th];
    assert_all_methods_match(
        RawImage {
            bytes: &all_255_s,
            width: sw,
            height: sh,
            step: 1,
            channels: 1,
        },
        RawImage {
            bytes: &all_255_t,
            width: tw,
            height: th,
            step: 1,
            channels: 1,
        },
        "P4 all-255",
    );

    let all_0_s = vec![0u8; sw * sh];
    let checker_t: Vec<u8> = (0..th)
        .flat_map(|y| (0..tw).map(move |x| if (x + y) % 2 == 0 { 0 } else { 255 }))
        .collect();
    assert_all_methods_match(
        RawImage {
            bytes: &all_0_s,
            width: sw,
            height: sh,
            step: 1,
            channels: 1,
        },
        RawImage {
            bytes: &checker_t,
            width: tw,
            height: th,
            step: 1,
            channels: 1,
        },
        "P4 all-0 search",
    );

    let checker_s: Vec<u8> = (0..sh)
        .flat_map(|y| (0..sw).map(move |x| if (x + y) % 2 == 0 { 0 } else { 255 }))
        .collect();
    let checker_search = RawImage {
        bytes: &checker_s,
        width: sw,
        height: sh,
        step: 1,
        channels: 1,
    };
    let checker_template = RawImage {
        bytes: &checker_t,
        width: tw,
        height: th,
        step: 1,
        channels: 1,
    };
    assert_all_methods_match(checker_search, checker_template, "P4 checkerboard ties");
    let hit = find_with(
        checker_search,
        checker_template,
        checker_template.statistics(),
        Method::CcoeffNormed,
        Precision::Full,
        DotStrategy::Fft,
        None,
    )
    .unwrap();
    assert_eq!((hit.x, hit.y), (0, 0), "并列最大值须取逐行扫描首位");

    // 1920x1080 BGRA 裁剪的 384x216 与 250x128 灰度搜索。
    let stride = 1920 * 4 + 16;
    let bgra = lcg_bytes(42, stride * 1080);
    let frame = ImageView::new(
        &bgra,
        1920,
        1080,
        PixelFormat::Bgra8,
        Plane { offset: 0, stride },
        None,
    )
    .unwrap();
    let tpl_gray = frame
        .crop_gray(Rect {
            x: 884,
            y: 426,
            width: 156,
            height: 63,
        })
        .unwrap();
    let big_gray = frame
        .crop_gray(Rect {
            x: 840,
            y: 392,
            width: 384,
            height: 216,
        })
        .unwrap();
    let tpl_raw = RawImage::gray(&tpl_gray);
    let big_raw = RawImage::gray(&big_gray);
    let stats = tpl_raw.statistics();
    let direct = find_with(
        big_raw,
        tpl_raw,
        stats,
        Method::CcoeffNormed,
        Precision::Full,
        DotStrategy::Direct,
        None,
    )
    .unwrap();
    let fft = find_with(
        big_raw,
        tpl_raw,
        stats,
        Method::CcoeffNormed,
        Precision::Full,
        DotStrategy::Fft,
        None,
    )
    .unwrap();
    assert_eq!(
        (fft.x, fft.y, fft.score.to_bits()),
        (direct.x, direct.y, direct.score.to_bits())
    );
    assert_eq!((fft.x, fft.y), (44, 34));
}

#[test]
fn p5_error_bound_fallback_returns_none_and_find_still_matches_direct() {
    let s_bytes = lcg_bytes(9, 32 * 24);
    let t_bytes = lcg_bytes(10, 8 * 6);
    let search = RawImage {
        bytes: &s_bytes,
        width: 32,
        height: 24,
        step: 1,
        channels: 1,
    };
    let template = RawImage {
        bytes: &t_bytes,
        width: 8,
        height: 6,
        step: 1,
        channels: 1,
    };
    assert!(
        correlate_with_bound(search, template, None, 0.0).is_none(),
        "上界压到 0 时必须返回 None 触发兜底"
    );
    let stats = template.statistics();
    let direct = find_with(
        search,
        template,
        stats,
        Method::CcoeffNormed,
        Precision::Full,
        DotStrategy::Direct,
        None,
    )
    .unwrap();
    let fft = find_with(
        search,
        template,
        stats,
        Method::CcoeffNormed,
        Precision::Full,
        DotStrategy::Fft,
        None,
    )
    .unwrap();
    assert_eq!(
        (fft.x, fft.y, fft.score.to_bits()),
        (direct.x, direct.y, direct.score.to_bits())
    );
}

#[test]
fn p6_spectrum_cache_switching_sizes_and_clone_are_exact() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NccTemplate>();

    let tpl_img = GrayImage::new(64, 32, lcg_bytes(7, 64 * 32)).unwrap();
    let s_250 = GrayImage::new(250, 128, lcg_bytes(8, 250 * 128)).unwrap();
    let s_384 = GrayImage::new(384, 216, lcg_bytes(9, 384 * 216)).unwrap();

    let tpl = NccTemplate::new(tpl_img.clone()).unwrap();
    let fresh_250 = NccTemplate::new(tpl_img.clone())
        .unwrap()
        .find(&s_250)
        .unwrap();
    let fresh_384 = NccTemplate::new(tpl_img.clone())
        .unwrap()
        .find(&s_384)
        .unwrap();

    let hit1 = tpl.find(&s_250).unwrap();
    let hit2 = tpl.find(&s_384).unwrap();
    let hit3 = tpl.find(&s_250).unwrap();
    let cloned = tpl.clone();
    let hit_clone_250 = cloned.find(&s_250).unwrap();
    let hit_clone_384 = cloned.find(&s_384).unwrap();

    let bits = |h: Match| (h.x, h.y, h.score.to_bits());
    assert_eq!(bits(hit1), bits(fresh_250));
    assert_eq!(bits(hit2), bits(fresh_384));
    assert_eq!(bits(hit3), bits(fresh_250));
    assert_eq!(bits(hit_clone_250), bits(fresh_250));
    assert_eq!(bits(hit_clone_384), bits(fresh_384));
}

#[test]
fn p7_odd_rows_and_odd_fft_lengths_match_direct_bits() {
    assert_eq!(fft_len(45), 45);
    assert_eq!(fft_len(27), 27);
    assert_eq!(fft_len(44), 45);
    assert_eq!(fft_len(25), 25);

    for (sw, sh) in [(45usize, 27usize), (44, 25)] {
        for (tw, th) in [(1usize, 1usize), (3, 2)] {
            for (step, channels) in [(1usize, 1usize), (4, 3)] {
                let s_bytes = lcg_bytes((sw * 31 + sh * 17 + step) as u32, sw * sh * step);
                let t_bytes = lcg_bytes((tw * 13 + th * 7 + step) as u32, tw * th * step);
                let search = RawImage {
                    bytes: &s_bytes,
                    width: sw,
                    height: sh,
                    step,
                    channels,
                };
                let template = RawImage {
                    bytes: &t_bytes,
                    width: tw,
                    height: th,
                    step,
                    channels,
                };
                assert_all_methods_match(
                    search,
                    template,
                    &format!("P7 odd {sw}x{sh}/{tw}x{th} step={step}"),
                );
                let dots = correlate(search, template, None).unwrap();
                assert_eq!(dots, naive_dots(search, template));
            }
        }
    }
}

#[test]
fn p8_thread_local_scratch_reuse_does_not_leak_across_sizes() {
    let tpl_img = GrayImage::new(33, 19, lcg_bytes(51, 33 * 19)).unwrap();
    let s_big = GrayImage::new(125, 81, lcg_bytes(52, 125 * 81)).unwrap();
    let s_small = GrayImage::new(45, 27, lcg_bytes(53, 45 * 27)).unwrap();
    let bits = |h: Match| (h.x, h.y, h.score.to_bits());

    // 在全新独立线程中单独计算参照结果，避免受当前线程已复用缓冲影响。
    let fresh_big = {
        let tpl = tpl_img.clone();
        let s = s_big.clone();
        std::thread::spawn(move || {
            let raw_t = RawImage::gray(&tpl);
            let raw_s = RawImage::gray(&s);
            find_with(
                raw_s,
                raw_t,
                raw_t.statistics(),
                Method::CcoeffNormed,
                Precision::Full,
                DotStrategy::Fft,
                None,
            )
            .unwrap()
        })
        .join()
        .unwrap()
    };
    let fresh_small = {
        let tpl = tpl_img.clone();
        let s = s_small.clone();
        std::thread::spawn(move || {
            let raw_t = RawImage::gray(&tpl);
            let raw_s = RawImage::gray(&s);
            find_with(
                raw_s,
                raw_t,
                raw_t.statistics(),
                Method::CcoeffNormed,
                Precision::Full,
                DotStrategy::Fft,
                None,
            )
            .unwrap()
        })
        .join()
        .unwrap()
    };

    let raw_t = RawImage::gray(&tpl_img);
    let stats = raw_t.statistics();
    for round in 0..3 {
        let hit_big = find_with(
            RawImage::gray(&s_big),
            raw_t,
            stats,
            Method::CcoeffNormed,
            Precision::Full,
            DotStrategy::Fft,
            None,
        )
        .unwrap();
        let hit_small = find_with(
            RawImage::gray(&s_small),
            raw_t,
            stats,
            Method::CcoeffNormed,
            Precision::Full,
            DotStrategy::Fft,
            None,
        )
        .unwrap();
        assert_eq!(bits(hit_big), bits(fresh_big), "round={round} big");
        assert_eq!(bits(hit_small), bits(fresh_small), "round={round} small");
    }
}
