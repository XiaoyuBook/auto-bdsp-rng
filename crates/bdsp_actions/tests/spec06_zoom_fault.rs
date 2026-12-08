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
    zoom::park_to_switch_home_after_video_fault,
};

#[test]
fn cached_zoom_detection_selects_home_sequence_and_timing() {
    for (has_frame, text, zoomed) in [
        (true, Some(Ok("设置")), false),
        (true, Some(Ok("縮 放")), true),
        (true, Some(Ok("重新调整")), true),
        (true, Some(Err(OcrError::Unreadable)), false),
        (true, None, false),
        (false, Some(Ok("缩放")), false),
    ] {
        let frame = RawFrame {
            source_id: "断流回放".into(),
            frame_id: 1,
            frame_seq: 1,
            video_generation: 1,
            captured_at_ms: 0,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 2,
            }],
            bytes: Arc::from([120; 4]),
        };
        let controller = ControllerPort::new();
        let mock = MockEasyConTransport::new();
        controller
            .connect_with("COM17", Box::new(mock.clone()))
            .unwrap();
        let lease = controller.acquire_neutral().unwrap();
        let baseline = mock.reports().len();
        let ocr = text.map(|text| {
            let mock = mock.clone();
            MockOcrEngine::new(move |_, _| {
                // SPEC-06: 即使 OCR 阻塞，也必须在识别前释放正在按下的键。
                assert_eq!(mock.reports()[baseline..], [SwitchReport::NEUTRAL]);
                text.clone().map(|text| (text.into(), 1.0))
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
        park_to_switch_home_after_video_fault(
            ctx,
            &lease,
            has_frame.then_some(&frame),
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
        lease.release_neutral().unwrap();
    }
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
