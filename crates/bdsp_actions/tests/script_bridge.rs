use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
use controller_port::{
    ControllerError, ControllerPort, HatDir, MockEasyConTransport, StickPos, SwitchButton,
    SwitchReport,
};
use ecs_runtime::{
    AdapterError, GamepadSink, ImageLabel, ScriptInput, ScriptProgress, ScriptRuntime,
    VirtualClock, compile_text,
};
use video_hub::{
    CaptureSource, FrameHub, LatestFrameHub, RawFrame, VideoError,
    synthetic::{Fault, SyntheticSource},
};
use vision_ops::{
    image_label::ExtendedMode,
    ocr::{MockOcrEngine, OcrPath},
    pixel::{RgbaImage, encode_png},
};

struct CountingHub {
    inner: LatestFrameHub,
    reads: AtomicUsize,
}

impl CountingHub {
    fn empty() -> Self {
        Self {
            inner: LatestFrameHub::new(NonZeroUsize::MIN),
            reads: AtomicUsize::new(0),
        }
    }

    fn with_color_bars() -> Self {
        let hub = Self::empty();
        let generation = hub.inner.generation();
        let mut source =
            SyntheticSource::color_bars("测试彩条", generation, 8, 2, 60, Fault::None).unwrap();
        hub.publish(source.next_frame(100).unwrap()).unwrap();
        hub
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

impl FrameHub for CountingHub {
    fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
        self.inner.publish(frame)
    }

    fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.latest(generation)
    }
}

fn connected() -> (ControllerPort, MockEasyConTransport) {
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    port.connect_with("COM17", Box::new(mock.clone())).unwrap();
    (port, mock)
}

fn report(buttons: &[SwitchButton], left_stick: StickPos) -> SwitchReport {
    SwitchReport {
        buttons: buttons.to_vec(),
        left_stick,
        ..SwitchReport::NEUTRAL
    }
}

fn label(name: &str, method: i32, content: String) -> ImageLabel {
    ImageLabel {
        name: name.into(),
        search_method: method,
        image_base64: content,
        range_x: 0,
        range_y: 0,
        range_width: 8,
        range_height: 2,
        target_x: 1,
        target_y: 1,
        target_width: 1,
        target_height: 1,
        extra: Default::default(),
    }
}

#[test]
fn hat_chords_and_partial_releases_survive_pause_without_reviving_a_direction() {
    // SPEC-29/30：按归档 EasyCon 的四个独立开关求方向。反向互抵，释放斜向清掉两轴，
    // 即使某一轴之前单独按下也不再保留。等待时暂停、恢复不得复活已松开的方向。
    use HatDir::*;
    let keys = [
        "UP",
        "UPRIGHT",
        "RIGHT",
        "DOWNRIGHT",
        "DOWN",
        "DOWNLEFT",
        "LEFT",
        "UPLEFT",
    ];
    let expected = |a: &str, b: &str, release: &str| {
        let on = |part: &str| {
            i32::from((a.contains(part) || b.contains(part)) && !release.contains(part))
        };
        let x = on("RIGHT") - on("LEFT");
        let y = on("DOWN") - on("UP");
        [
            [UpLeft, Up, UpRight],
            [Left, Center, Right],
            [DownLeft, Down, DownRight],
        ][(y + 1) as usize][(x + 1) as usize]
    };
    let (port, mock) = connected();
    let hub = CountingHub::empty();
    let assets = BTreeMap::new();
    let mut labels = VisionLabelEvaluator::new(&hub, hub.inner.generation(), &assets);
    for a in keys {
        for b in keys {
            let text = format!("{a} DOWN\n{b} 100\nWAIT 1000\nA 1");
            let program = compile_text("方向.ecs", &text).unwrap();
            let clock = VirtualClock::default();
            let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
            let mut runtime =
                ScriptRuntime::new("方向", program, clock.clone(), &mut pad, &mut labels);
            assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(100));
            assert_eq!(
                mock.reports().last().unwrap().hat,
                expected(a, b, ""),
                "按下 {a}/{b}"
            );
            clock.advance(100);
            assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(1000));
            let remaining = expected(a, b, b);
            assert_eq!(
                mock.reports().last().unwrap().hat,
                remaining,
                "松开 {a}/{b}"
            );
            runtime.pause().unwrap();
            assert_eq!(mock.reports().last(), Some(&SwitchReport::NEUTRAL));
            runtime.resume().unwrap();
            assert_eq!(
                mock.reports().last().unwrap().hat,
                remaining,
                "恢复 {a}/{b}"
            );
            clock.advance(1000);
            assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(1));
            let report = mock.reports().last().unwrap().clone();
            assert_eq!(report.buttons, [SwitchButton::A]);
            assert_eq!(report.hat, remaining);
            clock.advance(1);
            assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Finished);
            assert_eq!(mock.reports().last(), Some(&SwitchReport::NEUTRAL));
            assert!(!port.output().lease_active);
        }
    }
}

#[test]
fn pause_during_wait_keeps_lease_and_resume_resends_held_input_in_order() {
    let (port, mock) = connected();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let baseline = mock.reports().len();
    let hub = CountingHub::empty();
    let assets = BTreeMap::new();
    let mut labels = VisionLabelEvaluator::new(&hub, hub.inner.generation(), &assets);
    let program = compile_text("pause.ecs", "A DOWN\nLS LEFT\nWAIT 100\nA UP\nLS RESET").unwrap();
    let clock = VirtualClock::default();
    let mut runtime = ScriptRuntime::new("pause", program, clock.clone(), &mut pad, &mut labels);

    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(100));
    clock.advance(27);
    let snapshot = runtime.pause().unwrap();
    assert_eq!(snapshot.wait_left_ms, Some(73));
    assert_eq!(runtime.pause().unwrap(), snapshot);
    assert!(matches!(port.acquire(), Err(ControllerError::Busy)));
    assert_eq!(mock.reports().last(), Some(&SwitchReport::NEUTRAL));

    clock.advance(3_000);
    runtime.resume().unwrap();
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(73));
    clock.advance(73);
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Finished);
    drop(runtime);
    drop(pad);

    let left = StickPos { x: 0, y: 128 };
    let a = [SwitchButton::A];
    assert_eq!(
        &mock.reports()[baseline..],
        &[
            report(&a, StickPos::CENTER),
            report(&a, left),
            SwitchReport::NEUTRAL,
            report(&a, StickPos::CENTER),
            report(&a, left),
            report(&[], left),
            SwitchReport::NEUTRAL,
        ],
    );
    assert!(!port.output().lease_active);
    assert_eq!(hub.reads(), 0);
}

#[test]
fn first_input_rejection_releases_without_emitting_serial_bytes() {
    let (port, mock) = connected();
    let lease = Arc::new(port.acquire().unwrap());
    let mut pad = LeaseGamepadSink::new(Arc::clone(&lease));
    // 控制器接管时已完成归中。从脚本开始计数，首键拒绝不能再产生任何报文。
    let baseline = mock.writes();
    let hub = CountingHub::empty();
    let assets = BTreeMap::new();
    let mut labels = VisionLabelEvaluator::new(&hub, hub.inner.generation(), &assets);
    let script = compile_text("late.ecs", "A DOWN\nWAIT 10").unwrap();
    let mut runtime = ScriptRuntime::new(
        "late",
        script,
        VirtualClock::default(),
        &mut pad,
        &mut labels,
    )
    .with_before_first_input(|_| {
        Err(AdapterError {
            code: "TOO_LATE".into(),
            message: "首键迟到".into(),
        })
    });

    let error = runtime.poll(32).unwrap_err();
    assert_eq!(error.code, "TOO_LATE");
    assert_eq!(error.location.line, 1);
    assert_eq!(mock.writes(), baseline);
    assert!(!port.output().lease_active);
    assert_eq!(
        lease.send_report(SwitchReport::NEUTRAL),
        Err(ControllerError::LeaseExpired)
    );
    drop(runtime);
    drop(pad);
    drop(lease);
    assert_eq!(mock.writes(), baseline);
    assert_eq!(hub.reads(), 0);
}

#[test]
fn unreachable_vision_branch_performs_zero_reads_even_with_invalid_asset() {
    let (port, mock) = connected();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let before = mock.writes();
    let hub = CountingHub::empty();
    let assets = BTreeMap::from([("占位".into(), label("占位", 5, "非法模板".into()))]);
    let ocr = MockOcrEngine::new(|_, _| panic!("未进入视觉分支"));
    let mut labels =
        VisionLabelEvaluator::new(&hub, hub.inner.generation(), &assets).with_ocr(&ocr);
    let script = compile_text(
        "lazy.ecs",
        "IF FALSE AND @占位 > 0\n  A DOWN\nENDIF\nWAIT 1",
    )
    .unwrap();
    let clock = VirtualClock::default();
    let mut runtime = ScriptRuntime::new("lazy", script, clock.clone(), &mut pad, &mut labels);

    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(1));
    clock.advance(1);
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Finished);
    drop(runtime);
    drop(pad);
    assert_eq!(hub.reads(), 0);
    assert_eq!(mock.writes(), before);
    assert!(!port.output().lease_active);
}

#[test]
fn reached_image_and_text_labels_use_real_crops_and_compatibility_scores() {
    let (port, mock) = connected();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let baseline = mock.reports().len();
    let hub = CountingHub::with_color_bars();
    let yellow = RgbaImage::new(1, 1, vec![255, 255, 0, 255]).unwrap();
    let encoded = STANDARD.encode(encode_png(&yellow).unwrap());
    let assets = BTreeMap::from([
        ("画面".into(), label("画面", 6, encoded)),
        ("文字".into(), label("文字", 107, "宝可梦".into())),
    ]);
    let ocr = MockOcrEngine::new(|roi, path| {
        assert_eq!(path, OcrPath::DetRec);
        assert_eq!((roi.width(), roi.height()), (1, 1));
        assert_eq!(roi.bytes(), [255, 255, 0, 255]);
        Ok(("  宝可梦\n".into(), 0.75))
    });
    let mut labels = VisionLabelEvaluator::new(&hub, hub.inner.generation(), &assets)
        .with_ocr(&ocr)
        .with_extended_mode(ExtendedMode::Enabled { random_seed: 1 });
    let script = compile_text(
        "labels.ecs",
        "IF @画面 == 100 AND @文字 == 75\n  UPLEFT DOWN\n  A DOWN\n  A UP\n  UPLEFT UP\nENDIF",
    )
    .unwrap();
    let mut runtime = ScriptRuntime::new(
        "labels",
        script,
        VirtualClock::default(),
        &mut pad,
        &mut labels,
    );
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Finished);
    assert_eq!(hub.reads(), 2);
    assert_eq!(
        &mock.reports()[baseline..],
        &[
            SwitchReport {
                hat: HatDir::UpLeft,
                ..SwitchReport::NEUTRAL
            },
            SwitchReport {
                hat: HatDir::UpLeft,
                buttons: vec![SwitchButton::A],
                ..SwitchReport::NEUTRAL
            },
            SwitchReport {
                hat: HatDir::UpLeft,
                ..SwitchReport::NEUTRAL
            },
            SwitchReport::NEUTRAL,
        ],
    );
}

#[test]
fn stale_video_label_fails_at_the_script_line_and_releases_held_key() {
    let (port, mock) = connected();
    let mut pad = LeaseGamepadSink::new(port.acquire().unwrap());
    let baseline = mock.reports().len();
    let hub = CountingHub::with_color_bars();
    let generation = hub.inner.generation();
    let assets = BTreeMap::from([("文字".into(), label("文字", 107, "宝可梦".into()))]);
    let ocr = MockOcrEngine::new(|_, _| panic!("旧代在 OCR 前已失效"));
    let mut labels = VisionLabelEvaluator::new(&hub, generation, &assets).with_ocr(&ocr);
    let script =
        compile_text("stale.ecs", "A DOWN\nWAIT 1\nIF @文字 > 0\n  B DOWN\nENDIF").unwrap();
    let clock = VirtualClock::default();
    let mut runtime = ScriptRuntime::new("stale", script, clock.clone(), &mut pad, &mut labels);
    assert_eq!(runtime.poll(32).unwrap(), ScriptProgress::Waiting(1));
    hub.inner.advance_generation();
    clock.advance(1);

    let error = runtime.poll(32).unwrap_err();
    assert_eq!(error.location.line, 3);
    assert_eq!(error.code, "FRAME_EXPIRED");
    assert_eq!(hub.reads(), 1);
    assert_eq!(
        &mock.reports()[baseline..],
        &[
            report(&[SwitchButton::A], StickPos::CENTER),
            SwitchReport::NEUTRAL
        ]
    );
    assert!(!port.output().lease_active);
}

#[test]
fn stale_controller_cannot_emit_or_release_new_generations_lease() {
    let (port, _) = connected();
    let old = port.acquire().unwrap();
    let mut pad = LeaseGamepadSink::new(old);
    let new_mock = MockEasyConTransport::new();
    port.connect_with("COM18", Box::new(new_mock.clone()))
        .unwrap();
    let _new_lease = port.acquire().unwrap();
    let baseline = new_mock.writes();

    let error = pad
        .apply(&ScriptInput::Button {
            key: "A".into(),
            pressed: true,
        })
        .unwrap_err();
    assert_eq!(error.code, "CONTROLLER_LOST");
    let error = pad.release_after_run(true, false).unwrap_err();
    assert_eq!(error.code, "CONTROLLER_LOST");
    assert!(port.output().lease_active);
    assert_eq!(new_mock.writes(), baseline);
}
