use std::{
    collections::VecDeque,
    fs,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bdsp_actions::{
    blink::{
        BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        EyeTemplate, capture_player_blinks, capture_seed_40, capture_seed_munchlax_64,
        probe_template_match, reidentify_seed,
    },
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton, SwitchReport},
    timing::{ActionClock, ActionContext, ActionError},
    video_hub::{
        CaptureSource, FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame,
        synthetic::{Encoding, Fault, Recording, SyntheticSource},
    },
    vision_ops::pixel::{GrayImage, Rect},
};
use bdsp_rng::{
    blink::{BlinkObservation, PLAYER_PERIOD_SEC, ReidentifyMode},
    prng::SeedState32,
};
use serde_json::Value;

const OPEN: [u8; 4] = [0, 0, 255, 255];
const REGION: Rect = Rect::full(2, 2);

fn seed(value: &Value) -> SeedState32 {
    SeedState32(std::array::from_fn(|i| {
        u32::from_str_radix(value[i].as_str().unwrap(), 16).unwrap()
    }))
}

fn ms(seconds: f64) -> u64 {
    (seconds * 1000.0).round() as u64
}

/// 用经过 SyntheticSource 布局校验的帧回放离线采集时间，避免测试实等数百秒。
fn pixels(generation: u64, bytes: &[u8]) -> RawFrame {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let path: PathBuf =
        std::env::temp_dir().join(format!("bdsp-actions-{}-{id}.gray", std::process::id()));
    fs::write(&path, bytes).unwrap();
    let source = SyntheticSource::recordings(
        "replay",
        generation,
        &[Recording {
            path: path.clone(),
            encoding: Encoding::Raw {
                width: 2,
                height: 2,
                format: PixelFormat::Gray8,
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride: 2,
                }],
            },
            at_ms: Some(0),
        }],
        60,
        false,
        Fault::None,
    );
    fs::remove_file(path).unwrap();
    let mut source = source.unwrap();
    (*source.next_frame(100).unwrap()).clone()
}

struct Replay<'a> {
    now: AtomicU64,
    hub: &'a LatestFrameHub,
    frames: Mutex<VecDeque<RawFrame>>,
    mock: Option<&'a MockEasyConTransport>,
    reports: Mutex<(usize, Vec<(u64, SwitchReport)>)>,
}

impl<'a> Replay<'a> {
    fn new(
        hub: &'a LatestFrameHub,
        start: u64,
        frames: &[(u64, bool)],
        mock: Option<&'a MockEasyConTransport>,
    ) -> Self {
        let generation = hub.generation();
        let samples = [
            pixels(generation, &OPEN),
            pixels(generation, &[0, 128, 128, 255]),
            pixels(generation, &[1, 128, 128, 254]),
        ];
        let frames = frames
            .iter()
            .enumerate()
            .map(|(i, &(at, closed))| RawFrame {
                captured_at_ms: start + at,
                frame_seq: i as u64 + 1,
                frame_id: i as u64 + 1,
                ..samples[if closed { 1 + i % 2 } else { 0 }].clone()
            })
            .collect();
        let replay = Self {
            now: AtomicU64::new(start),
            hub,
            frames: Mutex::new(frames),
            mock,
            reports: Mutex::new((mock.map_or(0, |mock| mock.reports().len()), Vec::new())),
        };
        replay.publish_due();
        replay
    }

    fn publish_due(&self) {
        let mut frames = self.frames.lock().unwrap();
        while frames
            .front()
            .is_some_and(|f| f.captured_at_ms <= self.now_ms())
        {
            self.hub
                .publish(frames.pop_front().unwrap().into())
                .unwrap();
        }
    }

    fn sample_reports(&self) {
        if let Some(mock) = self.mock {
            let mut recorded = self.reports.lock().unwrap();
            let reports = mock.reports();
            let first = recorded.0;
            recorded
                .1
                .extend(reports[first..].iter().cloned().map(|r| (self.now_ms(), r)));
            recorded.0 = reports.len();
        }
    }
}

impl ActionClock for Replay<'_> {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }
    fn sleep(&self, duration: Duration) {
        self.sample_reports();
        self.now
            .fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
        self.publish_due();
    }
}

fn samples(fixture: &Value) -> Vec<(u64, bool)> {
    fixture["frameScores"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                ms(pair[0].as_f64().unwrap()),
                pair[1].as_f64().unwrap() < 0.9,
            )
        })
        .collect()
}

fn config(entry: BlinkEntryMode) -> BlinkCaptureConfig {
    BlinkCaptureConfig {
        region: REGION,
        threshold: 0.9,
        entry,
        timeout_ms: 900_000,
    }
}

fn hub() -> LatestFrameHub {
    LatestFrameHub::new(NonZeroUsize::new(1).unwrap())
}
fn eye() -> EyeTemplate {
    EyeTemplate::new(GrayImage::new(2, 2, OPEN.into()).unwrap()).unwrap()
}

fn assert_keepalives(clock: &Replay<'_>, counts: &[usize], progress: &[(usize, u64)]) {
    clock.sample_reports();
    let recorded = clock.reports.lock().unwrap();
    assert_eq!(recorded.1.len(), counts.len() * 2);
    for (&blink, pair) in counts.iter().zip(recorded.1.chunks_exact(2)) {
        assert_eq!(pair[0].1.buttons, [SwitchButton::L]);
        assert_eq!(pair[1].1, SwitchReport::NEUTRAL);
        let timestamp = progress.iter().find(|(done, _)| *done == blink).unwrap().1;
        assert!((timestamp..=timestamp + 9).contains(&pair[0].0));
        assert_eq!(pair[1].0 - pair[0].0, 100);
    }
}

#[test]
fn player_40_matches_golden_stops_and_reconnects() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_40_seed.json")).unwrap();
    let expected: BlinkObservation =
        serde_json::from_value(fixture["observation"].clone()).unwrap();
    let frames = samples(&fixture);
    let hub = hub();
    let eye = eye();
    let port = ControllerPort::new();
    let first_transport = MockEasyConTransport::new();
    let first_gen = port
        .connect_with("COM19", Box::new(first_transport.clone()))
        .unwrap();
    let first = port.acquire().unwrap();
    let stop = AtomicBool::new(false);
    let stop_requested = || stop.load(Ordering::Relaxed);
    let clock = Replay::new(&hub, 0, &frames, Some(&first_transport));
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &stop_requested),
        hub: &hub,
        video_generation: hub.generation(),
        template: &eye,
        config: config(BlinkEntryMode::ManualOrConfigTest),
        keepalive: Some(&first),
    };
    let probe = probe_template_match(&hub, capture.video_generation, REGION, &eye).unwrap();
    assert_eq!(probe.hit, REGION);
    assert!((probe.score - 1.0).abs() < 1e-9);
    let cancelled = capture_seed_40(&capture, 0, |event| {
        if matches!(event, BlinkEvent::Progress(p) if p.done == 10) {
            stop.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(
        cancelled,
        Err(BlinkActionError::Action(ActionError::Cancelled))
    );
    clock.sample_reports();
    assert!(clock.reports.lock().unwrap().1.is_empty());
    drop(first);
    port.disconnect();
    hub.advance_generation();
    let mock = MockEasyConTransport::new();
    let next_gen = port.connect_with("COM19", Box::new(mock.clone())).unwrap();
    assert_ne!(next_gen, first_gen);
    let second = port.acquire().unwrap();
    let clock = Replay::new(&hub, 0, &frames, Some(&mock));
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &|| false),
        hub: &hub,
        keepalive: Some(&second),
        video_generation: hub.generation(),
        template: &eye,
        config: config(BlinkEntryMode::ManualOrConfigTest),
    };
    let mut progress = Vec::new();
    let found = capture_seed_40(&capture, 0, |event| {
        if let BlinkEvent::Progress(p) = event {
            progress.push((p.done, ms(p.timestamp_sec)));
        }
    })
    .unwrap();
    assert_eq!(found.observation.blinks, expected.blinks);
    assert_eq!(found.observation.intervals, expected.intervals);
    assert_eq!(ms(found.observation.offset_time), ms(expected.offset_time));
    assert_eq!(found.anchor.state, seed(&fixture["recoveredState"]));
    assert_eq!(found.anchor.advances, 0);
    assert_keepalives(&clock, &[10, 20, 30], &progress);

    hub.advance_generation();
    let clock = Replay::new(&hub, 0, &frames, None);
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &|| false),
        video_generation: hub.generation(),
        keepalive: None,
        ..capture
    };
    assert_eq!(
        capture_seed_40(&capture, 0, |_| {}).unwrap().anchor.state,
        found.anchor.state
    );
}

#[test]
fn identical_open_roi_after_final_blink_still_closes_the_window() {
    let hub = hub();
    let frames = [(500, true), (600, false), (1300, false)];
    let clock = Replay::new(&hub, 0, &frames, None);
    let eye = eye();
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &|| false),
        hub: &hub,
        video_generation: hub.generation(),
        template: &eye,
        config: config(BlinkEntryMode::ManualOrConfigTest),
        keepalive: None,
    };
    let obs = capture_player_blinks(&capture, 1, |_| {}).unwrap();
    assert_eq!(obs.blinks, [0]);
    assert_eq!(ms(obs.offset_time), 500);
    assert_eq!(clock.now_ms(), 1300);
}

#[test]
fn first_blink_entry_differences_match_the_golden_boundary() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../test_corpus/actions/first_blink_entry_diff.json"
    ))
    .unwrap();
    let start = 73_942_619_u64;
    for case in fixture["cases"].as_array().unwrap() {
        for (entry, names) in [
            (
                BlinkEntryMode::ManualOrConfigTest,
                &["manual_seed", "configuration_test"][..],
            ),
            (
                BlinkEntryMode::Automated,
                &["hunt_seed_script", "hunt_direct_capture", "hunt_reidentify"][..],
            ),
        ] {
            let hub = hub();
            let clock = Replay::new(&hub, start, &samples(case), None);
            let eye = eye();
            let capture = BlinkCapture {
                ctx: ActionContext::new(&clock, &|| false),
                hub: &hub,
                video_generation: hub.generation(),
                template: &eye,
                config: config(entry),
                keepalive: None,
            };
            let mut progress = Vec::new();
            let found = capture_player_blinks(
                &capture,
                fixture["count"].as_u64().unwrap() as usize,
                |event| {
                    if let BlinkEvent::Progress(p) = event {
                        progress.push((ms(p.timestamp_sec) - start, p.done, p.total));
                    }
                },
            )
            .unwrap();
            for name in names {
                let expected = &case["observations"][name];
                assert_eq!(
                    found.blinks,
                    serde_json::from_value::<Vec<u8>>(expected["blinks"].clone()).unwrap()
                );
                assert_eq!(
                    found.intervals,
                    serde_json::from_value::<Vec<u64>>(expected["intervals"].clone()).unwrap()
                );
                assert_eq!(
                    ms(found.offset_time) - start,
                    ms(expected["offsetTimeSec"].as_f64().unwrap())
                );
                let expected: Vec<(f64, usize, usize)> =
                    serde_json::from_value(expected["progress"].clone()).unwrap();
                assert_eq!(
                    progress,
                    expected
                        .into_iter()
                        .map(|(s, done, total)| (ms(s), done, total))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
}

#[test]
fn munchlax_64_and_counter_match_golden() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_64_munchlax.json")).unwrap();
    let hub = hub();
    let eye = eye();
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    port.connect_with("COM20", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let clock = Replay::new(&hub, 0, &samples(&fixture), Some(&mock));
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &|| false),
        hub: &hub,
        video_generation: hub.generation(),
        template: &eye,
        config: config(BlinkEntryMode::Automated),
        keepalive: Some(&lease),
    };
    let mut progress = Vec::new();
    let mut found = capture_seed_munchlax_64(&capture, |event| {
        if let BlinkEvent::Progress(p) = event {
            progress.push((p.done, ms(p.timestamp_sec)));
        }
    })
    .unwrap();
    assert_eq!(found.anchor.state, seed(&fixture["recoveredState"]));
    let intervals: Vec<f64> =
        serde_json::from_value(fixture["observation"]["intervals"].clone()).unwrap();
    assert_eq!(found.observation.intervals.len(), intervals.len());
    assert!(
        found
            .observation
            .intervals
            .iter()
            .zip(intervals)
            .all(|(actual, expected)| (actual - expected).abs() <= 0.0011)
    );
    let counter = &fixture["counter"];
    let start = counter["startSec"].as_f64().unwrap();
    let advances = counter["startAdvances"].as_u64().unwrap();
    for tick in counter["ticks"].as_array().unwrap() {
        let now = found.anchor.measured_at_sec + (tick["nowSec"].as_f64().unwrap() - start);
        // 两个时钟原点的浮点相加可能损失 1ulp，补小量向前对齐临界 tick。
        assert_eq!(
            found.counter.advance_to(now + 1.0e-9),
            tick["advanced"].as_u64()
        );
        assert_eq!(
            found.counter.current_advances() + advances,
            tick["currentAdvances"].as_u64().unwrap()
        );
    }
    assert_keepalives(&clock, &[10, 20, 30, 40, 50, 60], &progress);
}

#[test]
fn reidentify_replays_7_20_and_inclusive_fallback() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_reidentify.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let observation: BlinkObservation =
            serde_json::from_value(case["observation"].clone()).unwrap();
        let mut when = 2.0;
        let mut frames = vec![(0, false)];
        for (&interval, &blink) in observation.intervals.iter().zip(&observation.blinks) {
            when += interval as f64 * PLAYER_PERIOD_SEC;
            frames.push((ms(when), true));
            if blink == 1 {
                frames.push((ms(when + 0.32), true));
            }
            frames.push((ms(when + 0.71), false));
        }
        let hub = hub();
        let clock = Replay::new(&hub, 0, &frames, None);
        let eye = eye();
        let capture = BlinkCapture {
            ctx: ActionContext::new(&clock, &|| false),
            hub: &hub,
            video_generation: hub.generation(),
            template: &eye,
            config: config(BlinkEntryMode::Automated),
            keepalive: None,
        };
        let mode = if observation.blinks.len() == 7 {
            ReidentifyMode::Regular { npc: 0 }
        } else {
            ReidentifyMode::OnePokemonNpc
        };
        let expected = case["attempts"].as_array().unwrap().last().unwrap();
        let found = reidentify_seed(
            &capture,
            seed(&case["seed"]),
            case["hint"].as_u64(),
            mode,
            |_| {},
        )
        .unwrap();
        assert_eq!(found.advances, expected["advances"].as_u64().unwrap());
        assert_eq!(found.state, seed(&expected["state"]));
        assert_eq!(ms(found.measured_at_sec), ms(when));
    }
}

#[test]
fn spec15_repeated_open_frames_preserve_each_player_blink() {
    // SPEC-15/18：第一眨后很快睁眼，0.7 秒窗口结束时画面仍相同。去重只能省掉匹配，
    // 不能把几秒后的独立闭眼并成上一眨。窗口内第二次闭眼仍只升级为双眨。
    for double in [false, true] {
        for opened in [50, 100, 250] {
            let mut frames = vec![(2000, true), (2000 + opened, false)];
            if double {
                frames.extend([(2350, true), (2500, false)]);
            }
            frames.extend([
                (2710, false),
                (3000, false),
                (4000, true),
                (4100, false),
                (4710, false),
            ]);
            let hub = hub();
            let clock = Replay::new(&hub, 0, &frames, None);
            let eye = eye();
            let capture = BlinkCapture {
                ctx: ActionContext::new(&clock, &|| false),
                hub: &hub,
                video_generation: hub.generation(),
                template: &eye,
                config: BlinkCaptureConfig {
                    timeout_ms: 5000,
                    ..config(BlinkEntryMode::ManualOrConfigTest)
                },
                keepalive: None,
            };
            let mut progress = Vec::new();
            let mut samples = 0;
            let obs = capture_player_blinks(&capture, 2, |event| match event {
                BlinkEvent::Progress(p) => progress.push(ms(p.timestamp_sec)),
                BlinkEvent::Sample(_) => samples += 1,
                _ => {}
            });
            assert_eq!(
                progress,
                [2000, 4000],
                "double={double} opened={opened} {obs:?}"
            );
            let obs = obs.unwrap();
            assert_eq!(obs.blinks, [u8::from(double), 0]);
            assert_eq!(obs.intervals, [2, 2]);
            assert_eq!(ms(obs.offset_time), 4000);
            assert_eq!(samples, if double { 6 } else { 4 });
            assert_eq!(clock.now_ms(), 4710);
        }
    }
}

#[test]
fn spec23_repeated_open_frames_keep_all_64_closures_and_the_seed() {
    // SPEC-14/23：沿用已知 64 眨闭眼时刻，在第一次或每次闭眼后提前出现一帧相同睁眼图。
    // 计数、间隔、Seed 与 Adv 0 不得移动，末次无需等下一帧。
    let fixture: Value =
        serde_json::from_str(include_str!("../../test_corpus/rng/blink_64_munchlax.json")).unwrap();
    let raw = samples(&fixture);
    let closures: Vec<_> = raw
        .iter()
        .filter_map(|&(at, closed)| closed.then_some(at))
        .collect();
    assert_eq!(closures.len(), 64);
    for repeat in [1, 64] {
        let mut frames = raw.clone();
        frames.extend(closures.iter().take(repeat).map(|at| (at + 100, false)));
        frames.sort();
        let hub = hub();
        let eye = eye();
        let clock = Replay::new(&hub, 0, &frames, None);
        let capture = BlinkCapture {
            ctx: ActionContext::new(&clock, &|| false),
            hub: &hub,
            video_generation: hub.generation(),
            template: &eye,
            config: config(BlinkEntryMode::Automated),
            keepalive: None,
        };
        let mut progress = Vec::new();
        let result = capture_seed_munchlax_64(&capture, |event| {
            if let BlinkEvent::Progress(p) = event {
                progress.push(ms(p.timestamp_sec))
            }
        });
        assert_eq!(progress, closures, "repeat={repeat}");
        let found = result.unwrap();
        assert_eq!(found.anchor.state, seed(&fixture["recoveredState"]));
        assert_eq!(found.anchor.advances, 0);
        assert_eq!(ms(found.anchor.measured_at_sec), closures[63]);
        assert_eq!(ms(found.observation.offset_time), closures[63]);
    }
}

#[test]
fn spec15_repeated_closed_frames_do_not_invent_a_double_or_another_blink() {
    // SPEC-15/23：闭眼画面被重复采到 0.3 秒和 0.7 秒之后，不能重放同一闭眼分数。
    let hub = hub();
    let clock = Replay::new(
        &hub,
        0,
        &[
            (2000, true),
            (2350, true),
            (2810, true),
            (2900, false),
            (4000, true),
            (4710, false),
        ],
        None,
    );
    {
        let mut frames = clock.frames.lock().unwrap();
        for i in [1, 2] {
            frames[i].bytes = frames[0].bytes.clone();
        }
    }
    let eye = eye();
    let capture = BlinkCapture {
        ctx: ActionContext::new(&clock, &|| false),
        hub: &hub,
        video_generation: hub.generation(),
        template: &eye,
        config: config(BlinkEntryMode::ManualOrConfigTest),
        keepalive: None,
    };
    let mut times = Vec::new();
    let obs = capture_player_blinks(&capture, 2, |event| {
        if let BlinkEvent::Progress(p) = event {
            times.push(ms(p.timestamp_sec))
        }
    })
    .unwrap();
    assert_eq!(times, [2000, 4000]);
    assert_eq!(obs.blinks, [0, 0]);
}
