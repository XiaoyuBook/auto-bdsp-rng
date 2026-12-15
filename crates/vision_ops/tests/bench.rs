//! 固定几何和像素序列，帧生成、模板裁剪与 NCC 模板构造均在计时之外。

use std::{hint::black_box, time::Instant};

use vision_ops::{
    image_label::{ExtendedMode, LabelError, SearchMethod, match_image_label},
    pixel::{ImageView, PixelFormat, Plane, Rect},
    template::NccTemplate,
};

// frontend/src/sample/backend.ts 的 config_cave.json 和 EYE_TEMPLATE。
const REGION: Rect = Rect {
    x: 840,
    y: 392,
    width: 250,
    height: 128,
};
const TARGET: Rect = Rect {
    x: 884,
    y: 426,
    width: 156,
    height: 63,
};

fn pixels() -> Vec<u8> {
    let mut state = 42_u32;
    (0..(1920 * 4 + 16) * 1080)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        })
        .collect()
}

fn view(bytes: &[u8], format: PixelFormat) -> ImageView<'_> {
    let channels = match format {
        PixelFormat::Nv12 => 1,
        PixelFormat::Yuy2 => 2,
        _ => 4,
    };
    let first = Plane {
        offset: 0,
        stride: 1920 * channels + 16,
    };
    let uv = (format == PixelFormat::Nv12).then_some(Plane {
        offset: first.stride * 1080,
        stride: first.stride,
    });
    ImageView::new(bytes, 1920, 1080, format, first, uv).unwrap()
}

// 快算子成批计时，报告每次调用的批内均值在 15 轮中的中位数和最大值。
fn measure<T>(name: &str, batch: usize, run: impl Fn() -> T) {
    black_box(run());
    let mut times = [0.0; 15];
    for time in &mut times {
        let start = Instant::now();
        for _ in 0..batch {
            black_box(run());
        }
        *time = start.elapsed().as_secs_f64() * 1e6 / batch as f64;
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{name} n={}x{batch} median={:.3}us max={:.3}us",
        times.len(),
        times[7],
        times[14]
    );
}

#[test]
#[ignore = "1080p 眼部区域裁灰度和 RGBA 盒式缩放，使用 release 运行"]
fn bench_crop_gray_and_resize() {
    let bytes = pixels();
    for format in [PixelFormat::Nv12, PixelFormat::Yuy2, PixelFormat::Bgra8] {
        let frame = view(&bytes, format);
        measure(&format!("crop_gray {format:?} 250x128"), 32, || {
            frame.crop_gray(black_box(REGION)).unwrap()
        });
        // 奇数起点需要保留原图色度网格。尺寸取自配置语料中的 view。
        let small = Rect {
            x: 487,
            y: 446,
            width: 32,
            height: 44,
        };
        measure(&format!("crop_gray {format:?} 32x44"), 256, || {
            frame.crop_gray(black_box(small)).unwrap()
        });
    }
    let image = view(&bytes, PixelFormat::Bgra8).crop_rgba(REGION).unwrap();
    measure("resize_box 250x128 -> 125x64", 32, || {
        black_box(&image).resize_box(125, 64).unwrap()
    });
}

#[test]
#[ignore = "典型、大范围 NCC 滑窗，使用 release 运行"]
fn bench_ncc() {
    let bytes = pixels();
    let frame = view(&bytes, PixelFormat::Bgra8);
    let template = NccTemplate::new(frame.crop_gray(TARGET).unwrap()).unwrap();
    let large = Rect {
        width: 384,
        height: 216,
        ..REGION
    };
    for region in [REGION, large] {
        let search = frame.crop_gray(region).unwrap();
        let name = format!("NCC {}x{} / 156x63", region.width, region.height);
        let hit = template.find(&search).unwrap();
        assert_eq!((hit.x, hit.y), (TARGET.x - region.x, TARGET.y - region.y));
        measure(&name, 1, || template.find(black_box(&search)).unwrap());
    }
}

#[test]
#[ignore = "逐方法图像标签评分，使用 release 运行"]
fn bench_image_label() {
    let bytes = pixels();
    let frame = view(&bytes, PixelFormat::Bgra8);
    // 几何取自 script/ImgLabel/艾姆利多在202路.IL，保留非零命中位置。
    let range = Rect {
        x: 1478,
        y: 218,
        width: 75,
        height: 69,
    };
    let target = Rect {
        x: 1501,
        y: 241,
        width: 25,
        height: 25,
    };
    let template = frame.crop_rgba(target).unwrap();
    let mode = ExtendedMode::Enabled { random_seed: 42 };
    for id in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 107] {
        let method = SearchMethod::try_from(id).unwrap();
        let run = || match_image_label(frame, range, &template, black_box(method), mode);
        // 保留方法和文字方法只量入口开销，其余方法都要实际评分。
        match method {
            SearchMethod::Reserved14 => assert_eq!(run().unwrap().location, (-1, -1)),
            SearchMethod::TesserDetect => assert_eq!(run(), Err(LabelError::TextMethod)),
            _ => assert!(run().unwrap().score.is_finite()),
        }
        let batch = if id >= 14 { 1024 } else { 1 };
        measure(&format!("label {id} {method:?} 75x69 / 25x25"), batch, run);
    }
    // 同尺寸单窗口把模板准备开销与大范围滑窗区分开。
    measure("label SqDiffNormed 25x25 / 25x25", 128, || {
        match_image_label(frame, target, &template, SearchMethod::SqDiffNormed, mode).unwrap()
    });
}
