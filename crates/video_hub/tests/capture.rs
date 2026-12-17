use std::{
    num::NonZeroUsize,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use video_hub::{
    CaptureSource, CaptureStatus, FrameHub, LatestFrameHub, PinnedFrames, RawFrame, VideoCapture,
    VideoError,
    synthetic::{Fault, SyntheticSource},
};

fn bars(fault: Fault) -> SyntheticSource {
    SyntheticSource::color_bars("bars", 1, 64, 24, 60, fault).unwrap()
}

fn capture() -> VideoCapture {
    VideoCapture::new(NonZeroUsize::new(2).unwrap(), 15, 80).unwrap()
}

fn wait_for<T>(mut value: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = value() {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(4));
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn abandoned_slow_previews_drop_old_frames_and_unsubscribed_does_not_encode() {
    let mut capture = capture();
    let generation = capture.start(bars(Fault::None), 300).unwrap();
    let hub = capture.hub();
    let mut a = hub.subscribe();
    let mut b = hub.subscribe();
    let raw = wait_for(|| a.try_next().unwrap());
    let fixed = bars(Fault::NoFramesAfter(1)).next_frame(0).unwrap();
    let isolated = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
    isolated.publish(fixed.clone()).unwrap();
    let left = isolated.subscribe().try_next().unwrap().unwrap();
    let right = isolated.subscribe().try_next().unwrap().unwrap();
    assert!(Arc::ptr_eq(&left, &right));
    let _ = b.try_next().unwrap();
    wait_for(|| (hub.latest(generation).ok()?.frame_seq >= raw.frame_seq + 5).then_some(()));
    assert_eq!(capture.preview_encodes(), 0);

    let mut slow = capture.subscribe_preview();
    let first = wait_for(|| slow.try_next().unwrap());
    let pinned = slow.pin_frame(&first).unwrap();
    assert_eq!(pinned, first.key);
    wait_for(|| (hub.latest(generation).ok()?.frame_seq >= first.frame_seq + 15).then_some(()));
    let newer = wait_for(|| slow.try_next().unwrap());
    assert!(newer.frame_seq > first.frame_seq + 1);
    assert_eq!(hub.get(pinned).unwrap().frame_seq, first.frame_seq);
    assert_eq!(image::load_from_memory(&newer.bytes).unwrap().width(), 64);
    drop(slow);
    let encodes = capture.preview_encodes();
    let last = hub.latest(generation).unwrap().frame_seq;
    wait_for(|| (hub.latest(generation).ok()?.frame_seq >= last + 6).then_some(()));
    assert_eq!(capture.preview_encodes(), encodes);
    capture.stop(500).unwrap();
}

#[test]
fn no_frames_alerts_for_first_and_running_timeouts_then_tracks_disconnect() {
    let mut capture = capture();
    let generation = capture.start(bars(Fault::NoFramesAfter(0)), 20).unwrap();
    let hub = capture.hub();
    wait_for(|| (hub.status(generation).unwrap() == CaptureStatus::NoFrames).then_some(()));
    assert!(matches!(hub.latest(generation), Err(VideoError::NoFrames)));
    capture.stop(300).unwrap();

    let generation = capture.start(bars(Fault::NoFramesAfter(1)), 300).unwrap();
    wait_for(|| (hub.status(generation).unwrap() == CaptureStatus::Live).then_some(()));
    let first_observed = Instant::now();
    wait_for(|| (hub.status(generation).unwrap() == CaptureStatus::NoFrames).then_some(()));
    assert!(first_observed.elapsed() >= Duration::from_millis(900));
    // SPEC-06: 一秒是预览告警门槛。五秒内恢复帧仍应重新进入 Live。
    assert_eq!(hub.hard_fault(generation), None);
    let last = hub.latest(generation).unwrap();
    hub.publish(Arc::new(RawFrame {
        frame_id: last.frame_id + 1,
        frame_seq: last.frame_seq + 1,
        ..last.as_ref().clone()
    }))
    .unwrap();
    assert_eq!(hub.status(generation), Ok(CaptureStatus::Live));
    capture.stop(300).unwrap();

    let generation = capture.start(bars(Fault::DisconnectAfter(1)), 300).unwrap();
    wait_for(|| {
        (hub.status(generation).unwrap() == CaptureStatus::Failed(VideoError::SourceLost))
            .then_some(())
    });
}

#[test]
fn latest_reports_disconnect_even_with_a_cached_frame() {
    let mut capture = capture();
    let generation = capture.start(bars(Fault::DisconnectAfter(1)), 300).unwrap();
    let hub = capture.hub();
    wait_for(|| {
        (hub.status(generation).unwrap() == CaptureStatus::Failed(VideoError::SourceLost))
            .then_some(())
    });
    // SPEC-06: 失去视频后，采集游标立即见到故障，不会反复读到旧帧并误判超时。
    assert!(matches!(
        hub.latest(generation),
        Err(VideoError::SourceLost)
    ));
    assert_eq!(hub.hard_fault(generation), Some(VideoError::SourceLost));
    assert_eq!(hub.last_valid_frame(generation).unwrap().frame_seq, 1);
}

#[test]
fn hard_fault_and_cached_frame_belong_only_to_the_faulted_generation() {
    struct BrokenSource {
        frames: Vec<Arc<RawFrame>>,
        error: VideoError,
    }
    impl CaptureSource for BrokenSource {
        fn next_frame(&mut self, _: u64) -> Result<Arc<RawFrame>, VideoError> {
            self.frames.pop().ok_or_else(|| self.error.clone())
        }
        fn stop(&mut self, _: u64) -> Result<(), VideoError> {
            Ok(())
        }
    }

    for error in [
        VideoError::WindowClosed,
        VideoError::Backend("读取失败".into()),
    ] {
        for frame_count in [0, 1, 3] {
            let mut source = bars(Fault::None);
            let frames: Vec<_> = (0..frame_count)
                .map(|_| source.next_frame(100).unwrap())
                .collect();
            let last = frames.last().cloned();
            let mut capture = capture();
            let generation = capture
                .start(
                    BrokenSource {
                        frames: frames.into_iter().rev().collect(),
                        error: error.clone(),
                    },
                    300,
                )
                .unwrap();
            let hub = capture.hub();
            wait_for(|| {
                (hub.status(generation).unwrap() == CaptureStatus::Failed(error.clone()))
                    .then_some(())
            });
            assert_eq!(hub.latest(generation).err(), Some(error.clone()));
            assert_eq!(hub.hard_fault(generation), Some(error.clone()));
            match (hub.last_valid_frame(generation), last) {
                (None, None) => {}
                (Some(actual), Some(expected)) => assert!(Arc::ptr_eq(&actual, &expected)),
                _ => panic!("缓存末帧应与断流前的最后一次发布一致"),
            }
            // SPEC-06: 主动断开换代后，旧故障和旧画面不能泄漏给新连接。
            capture.stop(300).unwrap();
            assert_eq!(hub.latest(generation).err(), Some(VideoError::FrameExpired));
            for generation_to_check in [generation, hub.generation()] {
                assert_eq!(hub.hard_fault(generation_to_check), None);
                assert!(hub.last_valid_frame(generation_to_check).is_none());
            }
        }
    }
}

#[test]
fn stalled_read_cancels_and_reopens_generation() {
    let mut capture = capture();
    let generation = capture.start(bars(Fault::StallAfter(1)), 300).unwrap();
    let hub = capture.hub();
    let frame = wait_for(|| hub.latest(generation).ok());
    let id = hub.pin_latest(frame.key()).unwrap();
    let old_preview = capture.subscribe_preview();
    assert!(Arc::ptr_eq(&hub.get(id).unwrap(), &frame));
    thread::sleep(Duration::from_millis(25));
    capture.stop(300).unwrap();
    assert!(matches!(hub.get(id), Err(VideoError::FrameExpired)));
    assert!(matches!(
        hub.latest(generation),
        Err(VideoError::FrameExpired)
    ));
    let gen2 = capture.start(bars(Fault::None), 300).unwrap();
    assert!(gen2 > generation);
    let r = wait_for(|| hub.latest(gen2).ok());
    assert_eq!(r.video_generation, gen2);
    let preview_encodes = capture.preview_encodes();
    wait_for(|| (hub.latest(gen2).ok()?.frame_seq >= r.frame_seq + 6).then_some(()));
    assert_eq!(capture.preview_encodes(), preview_encodes);
    drop(old_preview);
    assert_eq!(hub.pin(r).unwrap().video_generation, gen2);
}

#[test]
fn evicted_id_never_resolves_again() {
    let hub = LatestFrameHub::new(NonZeroUsize::MIN);
    let mut source = bars(Fault::None);
    let first = source.next_frame(100).unwrap();
    let next = source.next_frame(100).unwrap();
    let id = hub.pin(first.clone()).unwrap();
    let next_id = hub.pin(next.clone()).unwrap();
    assert!(matches!(hub.get(id), Err(VideoError::FrameExpired)));
    assert_eq!(hub.pin(first), Err(VideoError::FrameExpired));
    assert!(Arc::ptr_eq(&hub.get(next_id).unwrap(), &next));
    hub.release(next_id);
    assert!(matches!(hub.get(next_id), Err(VideoError::FrameExpired)));
}

#[test]
fn noncooperative_reader_is_detached_at_deadline_and_late_result_cannot_publish() {
    struct Hung {
        entered: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
        frame: Arc<RawFrame>,
    }
    impl CaptureSource for Hung {
        fn next_frame(&mut self, _: u64) -> Result<Arc<RawFrame>, VideoError> {
            self.entered.send(()).unwrap();
            self.resume.recv().unwrap();
            Ok(self.frame.clone())
        }
        fn stop(&mut self, _: u64) -> Result<(), VideoError> {
            Ok(())
        }
    }
    let (entered, waiting) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let mut capture = capture();
    let frame = bars(Fault::None).next_frame(0).unwrap();
    let generation = capture
        .start(
            Hung {
                entered,
                resume,
                frame,
            },
            300,
        )
        .unwrap();
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    assert_eq!(capture.stop(15), Err(VideoError::StopTimedOut));
    assert!(start.elapsed() < Duration::from_millis(250));
    assert_eq!(capture.stop(15), Err(VideoError::StopTimedOut));
    let gen2 = capture.start(bars(Fault::NoFramesAfter(0)), 20).unwrap();
    release.send(()).unwrap();
    let hub = capture.hub();
    wait_for(|| (hub.status(gen2).unwrap() == CaptureStatus::NoFrames).then_some(()));
    assert!(matches!(
        hub.latest(generation),
        Err(VideoError::FrameExpired)
    ));
    assert!(matches!(hub.latest(gen2), Err(VideoError::NoFrames)));
}

// SPEC-15：静止帧允许再次定格。按固定种子对照容量淘汰、重复释放和换代后的原图身份。
#[test]
fn explicit_release_allows_static_recapture_but_eviction_is_final() {
    let hub = LatestFrameHub::new(NonZeroUsize::new(12).unwrap());
    let mut base = (*bars(Fault::None).next_frame(100).unwrap()).clone();
    let mut seed = 0x9142_u32;
    for _ in 0..4 {
        let generation = hub.generation();
        base.video_generation = generation;
        let mut fifo = Vec::new();
        let mut expired = 0;
        for step in 0..160 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let id = match step {
                0..=2 => 42,
                3..=14 => step + 40,
                _ => 40 + u64::from(seed % 40),
            };
            base.frame_id = id;
            base.frame_seq = id;
            let key = base.key();
            if step == 1 || (step > 14 && seed & 256 != 0) {
                hub.release(key);
                hub.release(key);
                fifo.retain(|&held| held != id);
            } else {
                let result = hub.pin(Arc::new(base.clone()));
                if fifo.contains(&id) {
                    assert_eq!(result, Ok(key));
                } else if id <= expired {
                    assert_eq!(result, Err(VideoError::FrameExpired));
                } else {
                    assert_eq!(result, Ok(key), "step={step} seed={seed}");
                    fifo.push(id);
                    if fifo.len() > 12 {
                        expired = expired.max(fifo.remove(0));
                    }
                }
            }
            for frame_id in 40..80 {
                let actual = hub.get(video_hub::FrameKey {
                    video_generation: generation,
                    frame_id,
                });
                assert_eq!(
                    actual.is_ok(),
                    fifo.contains(&frame_id),
                    "step={step} seed={seed}"
                );
            }
        }
        hub.advance_generation();
        assert_eq!(
            hub.pin(Arc::new(base.clone())),
            Err(VideoError::FrameExpired)
        );
    }
}

#[test]
fn preview_max_edge_uses_highest_active_tier_and_shares_identical_bytes() {
    for valid in video_hub::PREVIEW_MAX_EDGE_TIERS {
        assert_eq!(video_hub::parse_preview_max_edge(valid), Some(valid));
    }
    for invalid in [0, 1, 479, 481, 720, 1080, 1281, 1920, u32::MAX] {
        assert_eq!(video_hub::parse_preview_max_edge(invalid), None);
    }

    let capture = VideoCapture::new(NonZeroUsize::new(2).unwrap(), 240, 80).unwrap();
    let hub = capture.hub();
    let generation = hub.generation();
    let mut source =
        SyntheticSource::color_bars("hd", generation, 1920, 1080, 30, Fault::None).unwrap();
    let publish_next = |source: &mut SyntheticSource, seq: u64| {
        let mut frame = (*source.next_frame(100).unwrap()).clone();
        frame.frame_id = seq;
        frame.frame_seq = seq;
        hub.publish(Arc::new(frame)).unwrap();
    };

    // 同时存在 800 和 1280 两个订阅时，共享编码按 1280 档位输出，同帧字节逐位一致。
    let sub_800 = capture.subscribe_preview_with_max_edge(800);
    let sub_1280 = capture.subscribe_preview_with_max_edge(1280);
    publish_next(&mut source, 1);
    let frame_a = sub_800
        .wait_at_least(1, Duration::from_secs(4))
        .unwrap()
        .expect("800 订阅应收到首帧");
    let frame_b = sub_1280
        .wait_at_least(1, Duration::from_secs(4))
        .unwrap()
        .expect("1280 订阅应收到首帧");
    assert_eq!((frame_a.width, frame_a.height), (1280, 720));
    assert_eq!((frame_b.width, frame_b.height), (1280, 720));
    assert_eq!(frame_a.bytes.as_ref(), frame_b.bytes.as_ref());
    let decoded = image::load_from_memory(&frame_a.bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1280, 720));

    // 释放 1280 订阅、仅剩 800 订阅时，下一帧按 800 档位编码；两个 800 订阅同帧字节逐位一致。
    drop(sub_1280);
    let sub_800_peer = capture.subscribe_preview_with_max_edge(800);
    publish_next(&mut source, 2);
    let f2_a = sub_800
        .wait_at_least(2, Duration::from_secs(4))
        .unwrap()
        .expect("800 订阅应收到第二帧");
    let f2_b = sub_800_peer
        .wait_at_least(2, Duration::from_secs(4))
        .unwrap()
        .expect("同档位另一订阅应收到第二帧");
    assert_eq!((f2_a.width, f2_a.height), (800, 450));
    assert_eq!((f2_b.width, f2_b.height), (800, 450));
    assert_eq!(f2_a.bytes.as_ref(), f2_b.bytes.as_ref());
    let decoded = image::load_from_memory(&f2_a.bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (800, 450));
}
