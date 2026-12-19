use bdsp_automation::starter::{STARTER_INITIAL_ADV, StarterSeed, starter_target_is_reachable};
use bdsp_rng::prng::SeedPair64;

fn seed(base_adv: u64, measured_at_sec: f64) -> StarterSeed {
    StarterSeed {
        seed: SeedPair64(1, 2),
        base_adv,
        measured_at_sec,
        menu_close: false,
    }
}

#[test]
fn nineteenth_tick_is_late_from_starter_adv_one() {
    // SPEC-08: 旧筛选按 19 拍的整数 Adv 余量放行，首拍实际已在测量时刻用掉。
    assert_eq!(STARTER_INITIAL_ADV, 1);
    let start = seed(STARTER_INITIAL_ADV, 100.0);
    assert!(!starter_target_is_reachable(&start, 239, 100.0));
    assert!(starter_target_is_reachable(&start, 241, 100.0));
    assert!(!starter_target_is_reachable(&start, 242, 100.0));
}

#[test]
fn spec08_preparation_boundary_holds_for_each_monotonic_origin() {
    // SPEC-08：测种 200 秒、目标 243、当前 201.170 秒时余量恰为 19.190 秒，必须跳过。
    // 用整数微秒生成三个相邻时刻，避免参考值与被测逻辑复用浮点加法的舍入误差。
    for origin_us in [
        200_000_000_u64,
        0,
        123_456,
        12_345_678,
        65_536_000_000,
        1_000_000_000_000,
        10_000_000_000_000,
    ] {
        let measured = seed(STARTER_INITIAL_ADV, origin_us as f64 / 1_000_000.0);
        for ticks in [21_u64, 20, 80, 1_000, 499_999_899] {
            let target = (201 + 2 * ticks) as u32;
            let boundary = origin_us + (ticks - 1) * 1_018_000 - 19_190_000;
            for now_us in [boundary - 1, boundary, boundary + 1] {
                let now = now_us as f64 / 1_000_000.0;
                assert_eq!(
                    starter_target_is_reachable(&measured, target, now),
                    now_us < boundary,
                    "测种 {origin_us}μs，目标 {target}，当前 {now_us}μs"
                );
                assert!(!starter_target_is_reachable(&measured, target + 1, now));
            }
        }
    }
}

#[test]
fn reachable_requires_correct_parity_and_strict_preparation_window() {
    for base in [1, 3, 13, 214] {
        for ticks in [20, 21, 80, 1_000] {
            let start = seed(base, 300.0);
            let target = (200 + base + 2 * ticks) as u32;
            let boundary = 300.0 + (ticks - 1) as f64 * 1.018 - 19.190;
            assert!(starter_target_is_reachable(
                &start,
                target,
                boundary - 0.000_001
            ));
            assert!(!starter_target_is_reachable(
                &start,
                target,
                boundary + 0.000_001
            ));
            assert!(!starter_target_is_reachable(
                &start,
                target + 1,
                boundary - 0.1
            ));
        }
    }
    let exactly = seed(STARTER_INITIAL_ADV, 19.190);
    assert!(!starter_target_is_reachable(&exactly, 203, 0.0));
    assert!(!starter_target_is_reachable(&exactly, 199, 0.0));
    assert!(!starter_target_is_reachable(&exactly, 255, f64::NAN));
}

#[test]
fn zoom_recovery_failure_stops_before_starter_dialogue() {
    use std::{num::NonZeroUsize, sync::Arc};

    use arbiter::{AutomationRunSlot, Clock, ReadinessChecker, StopPlan, VirtualClock};
    use bdsp_actions::{
        controller_port::{ControllerPort, MockEasyConTransport},
        video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame},
        vision_ops::ocr::{MockOcrEngine, OcrEngine, OcrError},
    };
    use bdsp_automation::{
        ports::{AutomationContext, AutomationSink, WorkflowEvent},
        starter::StarterRecipe,
    };
    use bdsp_ledger::{Phase, RoundKey, RunLedger, StopCode};

    struct Sink;
    impl AutomationSink for Sink {
        fn on_event(&self, _: WorkflowEvent) {}
        fn on_log(
            &self,
            _: Phase,
            _: &'static str,
            _: Option<&RoundKey>,
            _: bdsp_automation::ports::AutomationLogLevel,
            _: String,
        ) {
        }
    }

    let controller = ControllerPort::new();
    let transport = MockEasyConTransport::new();
    let controller_gen = controller
        .connect_with("COM17", Box::new(transport.clone()))
        .unwrap();
    let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
    let video_generation = hub.generation();
    hub.publish(Arc::new(RawFrame {
        source_id: "zoom-test".into(),
        frame_id: 1,
        frame_seq: 1,
        video_generation,
        captured_at_ms: 0,
        width: 2,
        height: 2,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 2,
        }],
        bytes: vec![0, 64, 128, 255].into(),
    }))
    .unwrap();
    let hub: Arc<dyn FrameHub> = hub;
    let slot = AutomationRunSlot::default();
    let permit = ReadinessChecker::<()>::default()
        .check_and_prepare(&(), &slot, StopPlan::default())
        .admission
        .unwrap();
    let key = RoundKey::new(permit.run_id(), 1);
    let clock: Arc<dyn Clock> = Arc::new(VirtualClock::default());
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::new(|image, _| {
        // 这张图只会进入整帧缩放检查，无法裁出有效的御三家对话区。
        assert_eq!((image.width(), image.height()), (2, 2));
        Err(OcrError::InvalidOptions)
    }));
    let ctx = AutomationContext {
        permit: &permit,
        slot: &slot,
        clock: &clock,
        wall_now_ms: &|| 0,
        frame_hub: &hub,
        video_generation: &|| video_generation,
        expected_video_gen: video_generation,
        controller: &controller,
        expected_controller_gen: controller_gen,
        ocr: Some(&ocr),
        ledger: &RunLedger::new(),
        sink: &Sink,
        sleeper: None,
    };

    // SPEC-01 / SPEC-08: 进入对话配方后先处理缩放，恢复失败不可打开对话观察或按 A。
    for (species, delay) in [(387, 0), (390, 40), (393, 77)] {
        let recipe = StarterRecipe::new(species, delay).unwrap();
        let err = recipe.run(&ctx, &key, seed(1, 0.0), 201).unwrap_err();
        assert_eq!(err.code, StopCode::ScriptError);
        assert!(err.message.contains("OCR 选项无效"));
    }
    assert!(transport.reports().iter().all(|r| r.buttons.is_empty()));
}
