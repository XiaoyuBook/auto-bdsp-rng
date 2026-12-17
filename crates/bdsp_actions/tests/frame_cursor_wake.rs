//! 帧游标回放。用检查点精确插入发布、换代和取消，避免靠调度时间猜测是否唤醒。

use bdsp_actions::{
    timing::{ActionClock, ActionContext, ActionError, ClockFns, FrameCursor},
    video_hub::{FrameHub, LatestFrameHub, PixelFormat, PlaneLayout, RawFrame, VideoError},
};
use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

fn frame(seq: u64, at: u64) -> Arc<RawFrame> {
    Arc::new(RawFrame {
        source_id: "游标回放".into(),
        frame_id: seq,
        frame_seq: seq,
        video_generation: 1,
        captured_at_ms: at,
        width: 1,
        height: 1,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 1,
        }],
        bytes: Arc::new(vec![seq as u8]),
    })
}

#[test]
fn a_change_between_read_and_sleep_retries_without_spending_a_poll_budget() {
    for event in ["发布", "换代", "取消"] {
        for at in [0, 1, 9, 10] {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let mut cursor = FrameCursor::new(&hub, 1);
            let now = AtomicU64::new(at);
            let clock = ClockFns {
                now_ms: || now.load(Ordering::Relaxed),
                sleep: |duration: Duration| {
                    now.fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
                },
            };
            let checks = AtomicU64::new(0);
            let cancel = || {
                // 最小反例：latest 已空读，检查停止信号时恰好发布第一帧。
                let check = checks.fetch_add(1, Ordering::Relaxed);
                if check == 1 {
                    match event {
                        "发布" => hub.publish(frame(1, at)).unwrap(),
                        "换代" => assert_eq!(hub.advance_generation(), 2),
                        _ => {}
                    }
                }
                event == "取消" && check >= 1
            };
            let result = cursor.next(ActionContext::new(&clock, &cancel), at, at + 10);
            match event {
                "发布" => assert_eq!(result.unwrap().frame_seq, 1),
                "换代" => {
                    assert_eq!(
                        result.unwrap_err(),
                        ActionError::Video(VideoError::FrameExpired)
                    )
                }
                _ => assert_eq!(result.unwrap_err(), ActionError::Cancelled),
            }
            assert_eq!(now.load(Ordering::Relaxed), at, "{event}");
        }
    }
}

#[test]
fn each_cursor_accounts_only_for_gaps_between_its_accepted_frames() {
    for stride in 1..=8 {
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        let clock = ClockFns {
            now_ms: || 0,
            sleep: |_| panic!("已有新帧或已到截止毫秒"),
        };
        let ctx = ActionContext::new(&clock, &|| false);
        let mut fast = FrameCursor::new(&hub, 1);
        let mut slow = FrameCursor::new(&hub, 1);
        for i in 0..=32 {
            let seq = 10 + 2 * i;
            hub.publish(frame(seq, 0)).unwrap();
            assert_eq!(fast.next(ctx, 0, 0).unwrap().frame_seq, seq);
            assert_eq!(fast.next(ctx, 0, 0).unwrap_err(), ActionError::TimedOut);
            assert_eq!(fast.skipped_frames(), i);
            if i % stride == 0 {
                assert_eq!(slow.next(ctx, 0, 0).unwrap().frame_seq, seq);
                assert_eq!(slow.skipped_frames(), 2 * i - i / stride);
            }
        }
    }
}

#[test]
fn dynamic_cutoff_rechecks_after_each_injected_wait_and_keeps_both_endpoints() {
    for cutoff in 10..=31 {
        for at in [cutoff - 1, cutoff, cutoff + 1] {
            let hub = LatestFrameHub::new(NonZeroUsize::MIN);
            let now = AtomicU64::new(0);
            let deadline = AtomicU64::new(u64::MAX);
            let clock = ClockFns {
                now_ms: || now.load(Ordering::Relaxed),
                sleep: |duration: Duration| {
                    assert!((1..=10).contains(&duration.as_millis()));
                    let step = duration.as_millis() as u64;
                    let time = now.fetch_add(step, Ordering::Relaxed) + step;
                    deadline.store(cutoff, Ordering::Relaxed);
                    if time == cutoff {
                        hub.publish(frame(1, at)).unwrap();
                    }
                },
            };
            let mut cursor = FrameCursor::new(&hub, 1);
            let result =
                cursor.next_with_deadline(ActionContext::new(&clock, &|| false), cutoff, || {
                    deadline.load(Ordering::Relaxed)
                });
            if at == cutoff {
                assert_eq!(result.unwrap().captured_at_ms, cutoff);
            } else {
                assert_eq!(result.unwrap_err(), ActionError::TimedOut);
            }
            assert_eq!(now.load(Ordering::Relaxed), cutoff);
        }
    }
}

#[test]
fn empty_read_uses_one_advancing_clock_read_and_a_peek_for_remaining_budget() {
    struct CountedClock {
        now_reads: AtomicU64,
        peek_reads: AtomicU64,
    }

    impl ActionClock for CountedClock {
        fn now_ms(&self) -> u64 {
            self.now_reads.fetch_add(1, Ordering::Relaxed);
            if self.now_reads.load(Ordering::Relaxed) == 1 {
                0
            } else {
                10
            }
        }

        fn peek_ms(&self) -> u64 {
            self.peek_reads.fetch_add(1, Ordering::Relaxed);
            0
        }

        fn sleep(&self, _: Duration) {
            panic!("空读等待应使用帧等待器");
        }

        fn try_wait_frame(&self, _: &video_hub::FrameWake, _: u64, _: Duration) -> bool {
            true
        }
    }

    let hub = LatestFrameHub::new(NonZeroUsize::MIN);
    let clock = CountedClock {
        now_reads: AtomicU64::new(0),
        peek_reads: AtomicU64::new(0),
    };
    let result = FrameCursor::new(&hub, 1).next(ActionContext::new(&clock, &|| false), 0, 10);
    assert!(matches!(result, Err(ActionError::TimedOut)));
    assert_eq!(clock.now_reads.load(Ordering::Relaxed), 2);
    assert_eq!(clock.peek_reads.load(Ordering::Relaxed), 1);
}
