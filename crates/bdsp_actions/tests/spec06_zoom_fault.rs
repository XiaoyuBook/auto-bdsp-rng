use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bdsp_actions::{
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    timing::{ActionContext, ActionError, ClockFns},
    video_hub::{PixelFormat, PlaneLayout, RawFrame},
    vision_ops::ocr::{MockOcrEngine, OcrEngine, OcrError},
    zoom::{ZoomError, detect_zoom_geometry, park_to_switch_home_after_video_fault},
};

fn cached_frame(has_indicator: bool) -> RawFrame {
    let (width, height) = (64, 48);
    let mut bytes = vec![120; width * height];
    if has_indicator {
        // SPEC-06: 黑边与亮框可在单帧误中几何检测，用来验证停机只认 OCR。
        for row in bytes.chunks_exact_mut(width) {
            row[..5].fill(0);
            row[width - 5..].fill(0);
        }
        for y in 27..37 {
            for x in 44..58 {
                if y == 27 || y == 36 || x == 44 || x == 57 {
                    bytes[y * width + x] = 255;
                }
            }
        }
    }
    RawFrame {
        source_id: "断流回放".into(),
        frame_id: 1,
        frame_seq: 1,
        video_generation: 1,
        captured_at_ms: 0,
        width: width as u32,
        height: height as u32,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: width,
        }],
        bytes: bytes.into(),
    }
}

#[test]
fn cached_zoom_detection_selects_home_sequence_and_timing() {
    let ordinary = cached_frame(false);
    let indicator = cached_frame(true);
    assert!(!detect_zoom_geometry(&ordinary).unwrap());
    assert!(detect_zoom_geometry(&indicator).unwrap());

    // SPEC-06: 无帧、普通帧和命中几何的帧都遵守同一属性，只有末帧 OCR 确认才多按两次 HOME。
    for frame in [None, Some(&ordinary), Some(&indicator)] {
        for (ocr_state, confirmed) in [
            (None, false),
            (Some(Ok("设置")), false),
            (Some(Err(OcrError::Unreadable)), false),
            (Some(Err(OcrError::Inference("模拟推理失败".into()))), false),
            (Some(Ok("缩 放")), true),
            (Some(Ok("縮 放")), true),
            (Some(Ok("锁定")), true),
            (Some(Ok("鎖定")), true),
            (Some(Ok("重新调整")), true),
            (Some(Ok("重新調整")), true),
        ] {
            assert_home_sequence(frame, ocr_state, frame.is_some() && confirmed);
        }
    }
}

fn assert_home_sequence(
    frame: Option<&RawFrame>,
    ocr_state: Option<Result<&'static str, OcrError>>,
    zoomed: bool,
) {
    let controller = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    controller
        .connect_with("COM17", Box::new(mock.clone()))
        .unwrap();
    let lease = controller.acquire_neutral().unwrap();
    lease
        .send_report(SwitchReport {
            buttons: vec![SwitchButton::A],
            ..SwitchReport::NEUTRAL
        })
        .unwrap();
    let baseline = mock.reports().len();
    let calls = Arc::new(AtomicU64::new(0));
    let ocr = ocr_state.clone().map(|reading| {
        let mock = mock.clone();
        let calls = calls.clone();
        MockOcrEngine::new(move |_, _| {
            // SPEC-06: 即使 OCR 阻塞，也必须在识别前释放正在按下的键。
            assert_eq!(mock.reports()[baseline..], [SwitchReport::NEUTRAL]);
            calls.fetch_add(1, Ordering::Relaxed);
            reading.clone().map(|text| (text.into(), 1.0))
        })
    });
    let now = AtomicU64::new(0);
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |duration: Duration| {
            let at = now.fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
            let pressed = mock
                .reports()
                .last()
                .is_some_and(|report| report.buttons.contains(&SwitchButton::Home));
            let expected_pressed = if zoomed {
                at < 100 || (200..300).contains(&at) || at >= 800
            } else {
                at < 100
            };
            assert_eq!(pressed, expected_pressed, "虚拟时钟 {at}ms 的 HOME 状态");
        },
    };
    let ctx = ActionContext::new(&clock, &|| false);
    let warning = park_to_switch_home_after_video_fault(
        ctx,
        &lease,
        frame,
        ocr.as_ref().map(|engine| engine as &dyn OcrEngine),
    )
    .unwrap();
    let home_report = SwitchReport {
        buttons: vec![SwitchButton::Home],
        ..SwitchReport::NEUTRAL
    };
    let mut expected = vec![SwitchReport::NEUTRAL];
    for _ in 0..if zoomed { 3 } else { 1 } {
        expected.extend([home_report.clone(), SwitchReport::NEUTRAL]);
    }
    assert_eq!(&mock.reports()[baseline..], expected.as_slice());
    assert_eq!(now.load(Ordering::Relaxed), if zoomed { 900 } else { 100 });
    assert_eq!(
        calls.load(Ordering::Relaxed),
        u64::from(frame.is_some() && ocr.is_some())
    );
    let expected_warning = match ocr_state {
        Some(Err(error @ OcrError::Inference(_))) if frame.is_some() => Some(ZoomError::Ocr(error)),
        _ => None,
    };
    assert_eq!(warning, expected_warning);
    lease.release_neutral().unwrap();
}

#[test]
fn failed_initial_neutral_prevents_home_write() {
    let controller = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    controller
        .connect_with("COM17", Box::new(mock.clone()))
        .unwrap();
    let lease = controller.acquire_neutral().unwrap();
    let baseline = mock.reports().len();
    mock.fail_next_write(std::io::Error::other("模拟串口写失败"));
    let clock = ClockFns {
        now_ms: || 0,
        sleep: |_| panic!("初次归中失败后不得开始按 HOME"),
    };
    let result = park_to_switch_home_after_video_fault(
        ActionContext::new(&clock, &|| false),
        &lease,
        None,
        None,
    );
    assert!(matches!(result, Err(ActionError::Controller(_))));
    assert!(
        mock.reports()[baseline..]
            .iter()
            .all(|report| report == &SwitchReport::NEUTRAL)
    );
}
