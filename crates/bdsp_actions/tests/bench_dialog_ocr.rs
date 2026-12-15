//! 合成对话框定位与真实模型推理分段测量，支持只读使用已安装的发布包资源。

#![cfg(all(windows, feature = "capture-bench"))]

use bdsp_actions::{
    timing::{find_bdsp_dialog_box, frame_image},
    video_hub::{PixelFormat, PlaneLayout, RawFrame, capture_bench},
    vision_ops::{
        ocr::{OcrBackend, OcrConstraint, OcrEngine, OcrPath, OrtPaddleOcrEngine},
        pixel::{Rect, RgbaImage},
    },
};
use std::{env, path::PathBuf, time::Instant};

#[global_allocator]
static METER: capture_bench::Meter = capture_bench::Meter;

const DIALOG: Rect = Rect {
    x: 160,
    y: 780,
    width: 1600,
    height: 180,
};

fn dialog() -> RawFrame {
    // 5×7 点阵的六个数字，第二行逆序。单行、双行和全帧均从同一画面取得。
    let glyphs = [
        [4, 12, 4, 4, 4, 4, 14],
        [14, 17, 1, 2, 4, 8, 31],
        [30, 1, 1, 14, 1, 1, 30],
        [2, 6, 10, 18, 31, 2, 2],
        [31, 16, 16, 30, 1, 1, 30],
        [14, 16, 16, 30, 17, 17, 14],
    ];
    let mut bytes = vec![0; 1920 * 1080 * 4];
    for y in DIALOG.y..DIALOG.y + DIALOG.height {
        for x in DIALOG.x..DIALOG.x + DIALOG.width {
            let start = (y * 1920 + x) as usize * 4;
            bytes[start..start + 4].fill(255);
        }
    }
    for line in 0..2 {
        for i in 0..6 {
            let digit = glyphs[if line == 0 { i } else { 5 - i }];
            for y in 0..49 {
                for x in 0..35 {
                    if digit[y / 7] & (16 >> (x / 7)) != 0 {
                        let pos = (810 + line * 72 + y) * 1920 + 194 + i * 42 + x;
                        bytes[pos * 4..pos * 4 + 3].fill(0);
                    }
                }
            }
        }
    }
    RawFrame {
        source_id: "bench".into(),
        frame_id: 1,
        frame_seq: 1,
        video_generation: 1,
        captured_at_ms: 0,
        width: 1920,
        height: 1080,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 1920 * 4,
        }],
        bytes: bytes.into(),
    }
}

fn summary(mut ms: [f64; 5]) -> String {
    ms.sort_by(f64::total_cmp);
    format!("{:.3}/{:.3}", ms[2], ms[4])
}

fn measure(engine: &OrtPaddleOcrEngine, preferred: OcrBackend, path: OcrPath, image: RgbaImage) {
    let infer = || {
        engine
            .recognize_owned(image.clone(), path, OcrConstraint::FreeText, 0.0)
            .unwrap()
    };
    let heap = capture_bench::start_heap();
    let first = infer();
    let cold_peak = capture_bench::peak_heap(heap);
    let timing = first.timing.unwrap();
    let mut queue = [0.0; 5];
    let mut inference = [0.0; 5];
    let heap = capture_bench::start_heap();
    for i in 0..5 {
        let reading = infer();
        assert_eq!(reading.raw_text, first.raw_text);
        assert_eq!(reading.backend, first.backend);
        let timing = reading.timing.unwrap();
        queue[i] = timing.queue.as_secs_f64() * 1000.0;
        inference[i] = timing.inference.as_secs_f64() * 1000.0;
    }
    let hot_peak = capture_bench::peak_heap(heap);
    let (_, working, peak) = capture_bench::process_metrics();
    println!(
        "dialog_ocr {preferred:?}->{:?} {path:?} {}x{} first_ms(queue/infer)={:.3}/{:.3} n=5 median/max queue_ms={} infer_ms={} first/hot_peak_B={cold_peak}/{hot_peak} hot_ws_B={working} process_peak_ws_B={peak} text={:?}",
        first.backend.unwrap(),
        image.width(),
        image.height(),
        timing.queue.as_secs_f64() * 1000.0,
        timing.inference.as_secs_f64() * 1000.0,
        summary(queue),
        summary(inference),
        first.raw_text,
    );
}

#[test]
#[ignore = "Windows 真实 OCR 模型及运行时，使用 release 串行运行"]
fn bench_dialog_ocr() {
    let frame = dialog();
    let heap = capture_bench::start_heap();
    let elapsed = std::array::from_fn(|_| {
        let start = Instant::now();
        assert_eq!(find_bdsp_dialog_box(&frame).unwrap(), Some(DIALOG));
        start.elapsed().as_secs_f64() * 1000.0
    });
    let peak = capture_bench::peak_heap(heap);
    println!(
        "dialog_box 1080p n=5 median/max ms={} peak_B={peak}",
        summary(elapsed)
    );
    let directory = env::var_os("VISION_TEST_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("APPDATA").unwrap()).join("org.xiaoyubook.auto-bdsp-rng/ocr")
        });
    let runtime = env::var_os("VISION_TEST_ORT_LIB")
        .map(PathBuf::from)
        .unwrap_or_else(|| directory.join("onnxruntime.dll"));
    let line = Rect {
        x: 180,
        y: 798,
        width: 280,
        height: 72,
    };
    let page = Rect {
        height: 144,
        ..line
    };
    let view = frame_image(&frame).unwrap();
    for preferred in [OcrBackend::DirectMl, OcrBackend::Cpu] {
        let engine = OrtPaddleOcrEngine::open(&directory, &runtime, preferred).unwrap();
        for (path, rect) in [
            (OcrPath::RecOnly, line),
            (OcrPath::DetRec, page),
            (OcrPath::DetRec, Rect::full(1920, 1080)),
        ] {
            measure(&engine, preferred, path, view.crop_rgba(rect).unwrap());
        }
    }
}
