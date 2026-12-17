//! 使用独立 OpenCV 4.10 样本和已知布局验证公共契约。

use vision_ops::{image_label::*, ocr::*, pixel::*, template::*};

fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}
fn plane(offset: usize, stride: usize) -> Plane {
    Plane { offset, stride }
}

#[test]
fn bgra_padding_offset_and_gray_formula() {
    let bytes = [
        99, 33, 11, 215, 41, 1, 2, 3, 4, 88, 77, 20, 30, 40, 50, 9, 179, 93, 91,
    ];
    let view = ImageView::new(&bytes, 2, 2, PixelFormat::Bgra8, plane(1, 10), None).unwrap();
    assert_eq!(
        view.crop_rgba(rect(1, 0, 1, 2)).unwrap().bytes(),
        &[3, 2, 1, 4, 93, 179, 9, 91]
    );
    assert_eq!(
        view.crop_gray(rect(0, 0, 2, 2)).unwrap().bytes(),
        &[75, 2, 32, 134]
    );
    assert_eq!(rgb_to_gray(255, 0, 0), 76);
    assert_eq!(rgb_to_gray(0, 255, 0), 150);
    assert_eq!(rgb_to_gray(0, 0, 255), 29);
    assert_eq!(
        view.crop_rgba(rect(u32::MAX, 0, 3, 1)),
        Err(PixelError::InvalidRegion)
    );
    assert!(ImageView::new(&bytes[..18], 2, 2, PixelFormat::Bgra8, plane(1, 10), None).is_err());
    assert!(ImageView::new(&bytes, 1, 2, PixelFormat::Gray8, plane(usize::MAX, 1), None).is_err());
}

#[test]
fn yuy2_and_nv12_non_aligned_crops_use_source_chroma() {
    let yuy = [
        7, 16, 128, 235, 128, 81, 90, 81, 240, 4, 5, 235, 128, 16, 128, 145, 54, 145, 34,
    ];
    let packed = ImageView::new(&yuy, 4, 2, PixelFormat::Yuy2, plane(1, 10), None).unwrap();
    // yuv 和 OpenCV 的 YUV 固定点系数精度不同。每通道容许 1 个色阶。
    assert_channels_close(
        packed.crop_rgba(rect(1, 0, 2, 2)).unwrap().bytes(),
        &[
            255, 255, 255, 255, 254, 0, 0, 255, 0, 0, 0, 255, 0, 255, 1, 255,
        ],
    );
    assert_eq!(packed.crop_gray(rect(2, 0, 1, 1)).unwrap().bytes(), &[76]);

    let nv12 = [
        0, 0, 16, 235, 81, 81, 91, 92, 235, 16, 81, 81, 94, 95, 16, 235, 145, 145, 96, 97, 128,
        128, 90, 240, 31, 32, 33, 128, 128, 54, 34,
    ];
    let planar = ImageView::new(
        &nv12,
        4,
        3,
        PixelFormat::Nv12,
        plane(2, 6),
        Some(plane(20, 7)),
    )
    .unwrap();
    assert_channels_close(
        planar.crop_rgba(rect(1, 1, 2, 2)).unwrap().bytes(),
        &[
            0, 0, 0, 255, 254, 0, 0, 255, 255, 255, 255, 255, 0, 255, 1, 255,
        ],
    );
    assert_channels_close(
        planar.crop_gray(rect(2, 2, 2, 1)).unwrap().bytes(),
        &[150, 150],
    );
}

fn assert_channels_close(actual: &[u8], reference: &[u8]) {
    assert_eq!(actual.len(), reference.len());
    assert!(
        actual
            .iter()
            .zip(reference)
            .all(|(&a, &b)| a.abs_diff(b) <= 1),
        "{actual:?} vs {reference:?}"
    );
}

#[test]
fn hsv_wrap_white_components_and_codec() {
    assert_eq!(rgb_to_hsv(255, 0, 5), [179, 255, 255]);
    assert_eq!(rgb_to_hsv(255, 0, 3), [0, 255, 255]);
    assert_eq!(rgb_to_hsv(17, 123, 242), [106, 237, 242]);
    assert_eq!(rgb_to_hsv(12, 12, 12), [0, 0, 12]);
    let source = RgbaImage::new(
        3,
        2,
        vec![
            255, 0, 5, 255, 255, 255, 255, 255, 80, 80, 80, 255, 0, 255, 0, 255, 255, 0, 0, 255,
            255, 255, 255, 255,
        ],
    )
    .unwrap();
    let hsv = source.to_hsv();
    let red = hsv
        .mask(HsvRange {
            low: [175, 200, 210],
            high: [4, 255, 255],
        })
        .unwrap();
    assert_eq!(red.bytes(), &[255, 0, 0, 0, 255, 0]);
    assert_eq!(
        connected_components(&red, Connectivity::Eight, 2),
        vec![Component {
            bounds: rect(0, 0, 2, 2),
            area: 2
        }]
    );
    assert_eq!(connected_components(&red, Connectivity::Four, 1).len(), 2);
    let white = hsv
        .mask(HsvRange {
            low: [0, 0, 248],
            high: [179, 3, 255],
        })
        .unwrap();
    assert_eq!(
        connected_components(&white, Connectivity::Eight, 1)[0].bounds,
        rect(1, 0, 2, 2)
    );
    assert_eq!(decode_image(&encode_png(&source).unwrap()).unwrap(), source);
    let solid = RgbaImage::new(8, 8, [60, 70, 85, 255].repeat(64)).unwrap();
    let jpeg = decode_image(&encode_jpeg(&solid, 90).unwrap()).unwrap();
    assert!(
        jpeg.bytes()[0..4]
            .iter()
            .zip([60, 70, 85, 255])
            .all(|(a, b)| a.abs_diff(b) <= 3)
    );
    assert_eq!(source.resize_box(8, 4).unwrap().bytes().len(), 8 * 4 * 4);
}

#[test]
fn ncc_matches_opencv_with_brightness_shift_and_duplicate_shortcut() {
    let samples = [41, 58, 72, 51, 63, 75, 61, 80, 89];
    let gray = |pixels: Vec<u8>| GrayImage::new(3, 3, pixels).unwrap();
    let pattern = gray(samples.to_vec());
    let template = NccTemplate::new(pattern.clone()).unwrap();
    let search = GrayImage::new(
        5,
        4,
        vec![
            25, 53, 73, 90, 12, 32, 55, 85, 75, 22, 50, 65, 105, 73, 49, 15, 30, 38, 50, 30,
        ],
    )
    .unwrap();
    let result = template.find(&search).unwrap();
    assert_eq!((result.x, result.y), (0, 0));
    assert!((result.score - 0.942427).abs() < 1e-5);
    assert_eq!(
        template.find_frame(&search, Some(&search.clone())).unwrap(),
        FrameMatch::DuplicateFrame
    );
    assert_eq!(
        template
            .find(&gray(samples.iter().map(|p| p + 73).collect()))
            .unwrap()
            .score,
        1.0
    );
    assert_eq!(template.find(&gray(vec![200; 9])).unwrap().score, 0.0);
    for data in [vec![0; 9], vec![255; 9], vec![5, 5, 5, 5, 5, 5, 5, 5, 6]] {
        assert!(matches!(
            NccTemplate::new(gray(data)),
            Err(TemplateError::LowTexture { .. })
        ));
    }
    let mut almost = samples;
    for (delta, reference, threshold, above) in [
        (20, 0.90000814, 0.9, true),
        (21, 0.88782424, 0.9, false),
        (23, 0.86108875, 0.85, true),
        (24, 0.84656012, 0.85, false),
    ] {
        almost[0] = samples[0] + delta;
        let score = template.find(&gray(almost.to_vec())).unwrap().score;
        assert!((score - reference).abs() < 1e-5, "{score} vs {reference}");
        assert_eq!(score > threshold, above);
    }
}

fn rgba(width: u32, height: u32, pixels: &[u8]) -> RgbaImage {
    RgbaImage::new(
        width,
        height,
        pixels.iter().flat_map(|&p| [p, p, p, 255]).collect(),
    )
    .unwrap()
}

fn view(image: &RgbaImage) -> ImageView<'_> {
    ImageView::new(
        image.bytes(),
        image.width(),
        image.height(),
        PixelFormat::Rgba8,
        plane(0, image.width() as usize * 4),
        None,
    )
    .unwrap()
}

#[test]
fn image_label_legacy_methods_and_extended_mode() {
    let all = rgba(
        5,
        4,
        &[
            25, 53, 73, 90, 12, 32, 55, 85, 75, 22, 50, 65, 105, 73, 49, 15, 30, 38, 50, 30,
        ],
    );
    let frame = view(&all);
    let region = rect(1, 1, 3, 3);
    let template = frame.crop_rgba(region).unwrap();
    let values = [55.0, 85.0, 75.0, 65.0, 105.0, 73.0, 30.0, 38.0, 50.0];
    let sum = values.iter().sum::<f64>();
    let square = values.iter().map(|&p| p * p).sum::<f64>();
    for (id, points) in [
        (0, 100.0),
        (1, 100.0),
        (2, 3.0 * square * 100.0),
        (3, 100.0),
        (4, (3.0 * (square - sum * sum / 9.0) + 1.0) * 50.0),
        (5, 100.0),
        (11, 100.0),
        (12, 100.0),
    ] {
        let result = match_image_label(
            frame,
            region,
            &template,
            SearchMethod::try_from(id).unwrap(),
            ExtendedMode::Compatible,
        )
        .unwrap();
        assert_eq!(result.location, (0, 0));
        assert!(
            (result.score - points).abs() < 1e-6,
            "method {id}: {result:?}"
        );
    }
    for id in [6, 7, 8, 9, 13] {
        let method = SearchMethod::try_from(id).unwrap();
        assert_eq!(
            match_image_label(frame, region, &template, method, ExtendedMode::default()).unwrap(),
            ImageLabelMatch {
                location: (-1, -1),
                score: 0.0
            }
        );
        assert_eq!(
            match_image_label(
                frame,
                region,
                &template,
                method,
                ExtendedMode::Enabled { random_seed: 3 }
            )
            .unwrap(),
            ImageLabelMatch {
                location: (0, 0),
                score: 100.0
            }
        );
    }
    assert_eq!(
        SearchMethod::try_from(10),
        Err(LabelError::UnknownMethod(10))
    );
    let other = rgba(2, 1, &[10, 20]);
    let mixed = RgbaImage::new(2, 1, vec![10, 10, 10, 255, 100, 100, 100, 0]).unwrap();
    let test = |method| {
        match_image_label(
            view(&other),
            Rect::full(2, 1),
            &mixed,
            method,
            ExtendedMode::Enabled { random_seed: 0 },
        )
        .unwrap()
    };
    assert_eq!(test(SearchMethod::StrictMatch).location, (-1, -1));
    assert_eq!(test(SearchMethod::OpacityDiff).score, 100.0);
    assert!(test(SearchMethod::SimilarMatch).score < 100.0);
    let repeat = rgba(3, 1, &[10, 10, 10]);
    let target = rgba(1, 1, &[10]);
    let locations: std::collections::BTreeSet<_> = (0..64)
        .map(|random_seed| {
            match_image_label(
                view(&repeat),
                Rect::full(3, 1),
                &target,
                SearchMethod::StrictMatchRandom,
                ExtendedMode::Enabled { random_seed },
            )
            .unwrap()
            .location
        })
        .collect();
    assert_eq!(locations, [(0, 0), (1, 0), (2, 0)].into_iter().collect());
}

#[test]
fn image_label_matches_opencv_reference_coordinates_and_scores() {
    // OpenCV 4.10 对同一 RGB 样本的 minMaxLoc 结果。灰度边缘分别对裁剪范围和模板处理。
    let pixels = |width, height, rgb: &[u8]| {
        RgbaImage::new(
            width,
            height,
            rgb.chunks_exact(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        )
        .unwrap()
    };
    let source = pixels(
        7,
        5,
        &[
            42, 237, 126, 166, 19, 113, 117, 19, 120, 100, 101, 129, 69, 139, 192, 110, 190, 6,
            236, 224, 177, 191, 154, 62, 174, 20, 141, 46, 242, 72, 139, 232, 66, 242, 43, 218, 8,
            137, 55, 52, 152, 238, 8, 192, 226, 26, 242, 2, 145, 163, 133, 170, 133, 194, 72, 109,
            85, 183, 230, 252, 111, 60, 179, 145, 190, 174, 200, 65, 234, 88, 129, 217, 138, 14,
            63, 7, 244, 143, 160, 250, 245, 124, 190, 162, 75, 194, 198, 82, 118, 233, 216, 183,
            131, 1, 142, 164, 240, 117, 188, 68, 136, 37, 152, 107, 157,
        ],
    );
    let pattern = pixels(
        3,
        3,
        &[
            139, 232, 66, 242, 43, 218, 8, 137, 55, 170, 133, 194, 70, 122, 159, 183, 230, 252,
            138, 14, 63, 7, 244, 143, 160, 250, 245,
        ],
    );
    let cases = [
        (0, (3, 1), -564_800.0),
        (1, (3, 1), 99.223_382_724_449_04),
        (2, (3, 1), 72_463_500.0),
        (3, (3, 1), 99.621_886_014_938_35),
        (4, (3, 1), 8_184_700.0),
        (5, (3, 1), 99.250_498_414_039_61),
        (11, (3, 1), 87.417_501_211_166_38),
        (12, (4, 2), 87.796_446_681_022_64),
        (13, (3, 1), 77.500_000_596_046_45),
    ];
    for (id, location, expected) in cases {
        let result = match_image_label(
            view(&source),
            Rect::full(7, 5),
            &pattern,
            SearchMethod::try_from(id).unwrap(),
            ExtendedMode::Enabled { random_seed: 0 },
        )
        .unwrap();
        assert_eq!(result.location, location, "method {id}");
        assert!(
            (result.score - expected).abs() < 0.0001,
            "method {id}: {result:?}"
        );
    }
}

#[test]
fn ocr_constraints_and_text_label_107() {
    assert_eq!(
        score_text_label("皮卡丘", " 皮卡\n", 0.75)
            .unwrap()
            .points(),
        50
    );
    assert_eq!(score_text_label("", "", 1.0).unwrap().points(), 100);
    assert_eq!(score_text_label("", "x", 1.0).unwrap().points(), 0);
    assert_eq!(score_text_label("x", "", 1.0).unwrap().points(), 0);
    assert_eq!(score_text_label("x", "x", 0.799).unwrap().points(), 79);
    assert_eq!(
        score_text_label("x", "x", f64::NAN),
        Err(LabelError::InvalidConfidence)
    );
    let img = rgba(1, 1, &[0]);
    let digits = OcrConstraint::DigitsOnly {
        min_len: 6,
        max_len: 6,
    };
    let mock = MockOcrEngine::fixed(" １２3456 ", 0.91);
    let reading = mock.recognize(&img, OcrPath::RecOnly, digits, 0.9).unwrap();
    assert_eq!(reading.text, "123456");
    assert_eq!(reading.raw_text, " １２3456 ");
    assert_eq!(
        MockOcrEngine::fixed("１２345", 1.0).recognize(&img, OcrPath::RecOnly, digits, 0.9),
        Err(OcrError::Unreadable)
    );
    assert_eq!(
        MockOcrEngine::fixed("12x3456", 1.0).recognize(&img, OcrPath::RecOnly, digits, 0.9),
        Err(OcrError::Unreadable)
    );
    let dictionary = |words| OcrConstraint::DictionaryFuzzy { candidates: words };
    assert_eq!(
        apply_constraint(
            "测试样".into(),
            0.85,
            dictionary(&["测试样本", "远处"]),
            0.8
        )
        .unwrap()
        .text,
        "测试样本"
    );
    assert_eq!(
        apply_constraint(
            "测试样".into(),
            0.85,
            dictionary(&["测试样本", "测试样例"]),
            0.8
        ),
        Err(OcrError::Unreadable)
    );
    assert_eq!(
        apply_constraint("文字".into(), 0.79, OcrConstraint::FreeText, 0.8),
        Err(OcrError::Unreadable)
    );
    assert_eq!(
        apply_constraint("\n".into(), 1.0, OcrConstraint::FreeText, 0.8),
        Err(OcrError::Unreadable)
    );
}

#[test]
fn detrec_warmup_callback_observes_cancellation_and_success() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mock = MockOcrEngine::fixed("", 1.0).with_warmup(move |cancelled| {
        seen.fetch_add(1, Ordering::Relaxed);
        if cancelled() {
            Err(OcrError::Cancelled)
        } else {
            Ok(())
        }
    });
    assert_eq!(mock.warm_up_det_rec(&|| false), Ok(()));
    assert_eq!(mock.warm_up_det_rec(&|| true), Err(OcrError::Cancelled));
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn owned_ocr_submission_preserves_reading_and_measures_copy_savings() {
    use std::{hint::black_box, time::Instant};

    // 属性：所有权转移路径与借用路径必须得到完全相同的约束后读数。
    let image = rgba(8, 8, &[17; 64]);
    let constraint = OcrConstraint::FreeText;
    let mock = MockOcrEngine::fixed("稳定读数", 0.99);
    let borrowed = mock
        .recognize(&image, OcrPath::RecOnly, constraint, 0.8)
        .unwrap();
    let owned = mock
        .recognize_owned(image.clone(), OcrPath::RecOnly, constraint, 0.8)
        .unwrap();
    assert_eq!(owned, borrowed);

    // 同条件测量图像准备。baseline 模拟旧请求的 RGBA clone 后再做 RGB 转换，
    // optimized 只保留模型仍需的 RGB 转换，避免把 Mock OCR 当成推理性能证据。
    let width = 1920;
    let height = 1080;
    let source = rgba(width, height, &vec![31; (width * height) as usize]);
    let rounds = 5;
    let mut baseline_samples = Vec::new();
    let mut optimized_samples = Vec::new();
    for round in 0..rounds {
        let started = Instant::now();
        let mut baseline_bytes = 0usize;
        for _ in 0..8 {
            let cloned = black_box(source.clone());
            let rgb = image::RgbImage::from_raw(
                width,
                height,
                cloned
                    .bytes()
                    .chunks_exact(4)
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect(),
            )
            .unwrap();
            baseline_bytes = baseline_bytes.wrapping_add(black_box(rgb).as_raw().len());
        }
        let baseline = started.elapsed();
        baseline_samples.push(baseline.as_secs_f64() * 1000.0);

        let started = Instant::now();
        let mut optimized_bytes = 0usize;
        for _ in 0..8 {
            let rgb = image::RgbImage::from_raw(
                width,
                height,
                source
                    .bytes()
                    .chunks_exact(4)
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect(),
            )
            .unwrap();
            optimized_bytes = optimized_bytes.wrapping_add(black_box(rgb).as_raw().len());
        }
        let optimized = started.elapsed();
        optimized_samples.push(optimized.as_secs_f64() * 1000.0);
        assert_eq!(baseline_bytes, optimized_bytes);
        eprintln!(
            "OCR 图像预处理 round={} {}x{}，旧 clone+RGBA→RGB {:.3}ms，owned RGBA→RGB {:.3}ms",
            round + 1,
            width,
            height,
            baseline_samples[round],
            optimized_samples[round]
        );
    }
    let median = |samples: &mut Vec<f64>| {
        samples.sort_by(f64::total_cmp);
        samples[samples.len() / 2]
    };
    let baseline_median = median(&mut baseline_samples);
    let optimized_median = median(&mut optimized_samples);
    eprintln!(
        "OCR 图像预处理中位数/范围：旧 {:.3}ms ({:.3}–{:.3})，owned {:.3}ms ({:.3}–{:.3})",
        baseline_median,
        baseline_samples[0],
        baseline_samples[rounds - 1],
        optimized_median,
        optimized_samples[0],
        optimized_samples[rounds - 1]
    );
}
#[test]
fn missing_models_report_path_before_loading_runtime() {
    let unique = std::env::temp_dir().join(format!("不存在的 OCR 模型 {}", std::process::id()));
    assert!(
        matches!(OrtPaddleOcrEngine::open(&unique, "missing-runtime", OcrBackend::Cpu),
        Err(OcrError::ModelNotFound { path }) if path == unique.join("det.onnx"))
    );
}

#[test]
#[ignore = "需要真实 PP-OCR 模型、运行时和 ROI 图像"]
fn real_onnx_inference() {
    let runtime = std::env::var_os("VISION_TEST_ORT_LIB").expect("VISION_TEST_ORT_LIB");
    let directory = std::env::var_os("VISION_TEST_MODEL_DIR").expect("VISION_TEST_MODEL_DIR");
    let prefer = if std::env::var_os("VISION_TEST_DIRECTML").is_some() {
        OcrBackend::DirectMl
    } else {
        OcrBackend::Cpu
    };
    let engine = OrtPaddleOcrEngine::open(directory, runtime, prefer).unwrap();
    for (mode, image_env, text_env) in [
        (
            OcrPath::RecOnly,
            "VISION_TEST_LINE",
            "VISION_TEST_LINE_TEXT",
        ),
        (OcrPath::DetRec, "VISION_TEST_PAGE", "VISION_TEST_PAGE_TEXT"),
    ] {
        let path = std::env::var_os(image_env).expect(image_env);
        let expected = std::env::var(text_env).expect(text_env);
        let image = decode_image(&std::fs::read(path).unwrap()).unwrap();
        for run in 0..3 {
            let result = engine
                .recognize(&image, mode, OcrConstraint::FreeText, 0.5)
                .unwrap();
            println!("{mode:?} ({run}) => {result:?}");
            assert_eq!(result.text, expected, "{mode:?}");
            // SPEC-27：同一像素经两条提交路径必须得到同样的原文、约束读数和实际后端。
            // 复制测试夹具仅用于交付所有权，队列和推理时长读取引擎计时，不包含夹具复制。
            let owned = engine
                .recognize_owned(image.clone(), mode, OcrConstraint::FreeText, 0.5)
                .unwrap();
            println!("{mode:?} owned ({run}) => {owned:?}");
            assert_eq!(owned.text, expected);
            assert_eq!(owned.raw_text, result.raw_text);
            assert_eq!(owned.backend, result.backend);
            assert!(owned.timing.is_some() && result.timing.is_some());
            if let Ok(backend) = std::env::var("VISION_TEST_EXPECT_BACKEND") {
                let expected_backend = match backend.as_str() {
                    "cpu" => OcrBackend::Cpu,
                    "directml" => OcrBackend::DirectMl,
                    _ => panic!("VISION_TEST_EXPECT_BACKEND 必须为 cpu 或 directml"),
                };
                assert_eq!(result.backend, Some(expected_backend));
            }
        }
    }
}
