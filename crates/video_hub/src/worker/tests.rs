//! 用真实单槽和条件变量回放检查与休眠之间的竞态，墙钟只限制测试失败等待。

use super::*;
use crate::{
    FrameHub, PixelFormat, PlaneLayout, VideoCapture,
    synthetic::{Fault, SyntheticSource},
};
use std::{
    num::NonZeroUsize,
    sync::{OnceLock, atomic::AtomicU64},
};

pub(crate) const LIMIT: Duration = Duration::from_secs(3);
pub(crate) const WAIT: Duration = Duration::from_secs(15);

pub(crate) struct Sleep {
    pub(crate) thread: thread::ThreadId,
    pub(crate) notifications: u64,
    started: Instant,
    remaining: Duration,
}

#[derive(Default)]
pub(super) struct Probe {
    sleeps: OnceLock<mpsc::Sender<Sleep>>,
    writes: Mutex<Option<mpsc::Sender<()>>>,
    resume: Mutex<Option<mpsc::Receiver<()>>>,
    notifications: AtomicU64,
    elapsed_ms: AtomicU64,
    frozen_remaining: OnceLock<Duration>,
    pub(super) after_fault: OnceLock<mpsc::SyncSender<()>>,
}

impl Probe {
    fn pause_once(&self) {
        let (tx, rx) = mpsc::channel();
        *self.writes.lock().unwrap() = Some(tx);
        *self.resume.lock().unwrap() = Some(rx);
    }

    fn watch(&self) -> mpsc::Receiver<Sleep> {
        let (tx, rx) = mpsc::channel();
        self.sleeps.set(tx).unwrap();
        rx
    }

    pub(super) fn before_lock(&self) {
        if let Some(tx) = self.writes.lock().unwrap().take() {
            tx.send(()).unwrap();
        }
    }

    pub(super) fn notified(&self) {
        // 在取消锁内计数，区分真正发出的通知和条件变量自身的虚假唤醒。
        self.notifications.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn sleeping(&self, started: Instant, remaining: Duration) {
        if let Some(tx) = self.sleeps.get() {
            tx.send(Sleep {
                thread: thread::current().id(),
                notifications: self.notifications.load(Ordering::Relaxed),
                started,
                remaining,
            })
            .unwrap();
        }
        // 只在第一次即将放锁时等写方。虚假唤醒后不可持锁再等同一写方。
        let resume = self.resume.lock().unwrap().take();
        if let Some(rx) = resume {
            rx.recv_timeout(LIMIT).unwrap();
        }
    }

    pub(super) fn elapsed(&self, real: Duration) -> Duration {
        real + Duration::from_millis(self.elapsed_ms.load(Ordering::Acquire))
    }

    pub(super) fn remaining(&self, real: Duration) -> Duration {
        self.frozen_remaining.get().copied().unwrap_or(real)
    }
}

#[test]
fn preparing_gate_allows_spurious_wakes_before_writer_gets_lock() {
    let probe = Probe::default();
    probe.pause_once();
    probe.before_lock();
    // 写方只发一次放行。等待者在写方抢到锁前可任意多次醒来、复查再入睡。
    let started = Instant::now();
    for _ in 0..4 {
        probe.sleeping(started, WAIT);
    }
}

#[test]
fn test_clock_advances_relative_to_real_elapsed_time() {
    let probe = Probe::default();
    for offset in [0, 4000, 9000] {
        probe.elapsed_ms.store(offset, Ordering::Release);
        for real in [0, 1, 1000] {
            assert_eq!(
                probe.elapsed(Duration::from_millis(real)),
                Duration::from_millis(real + offset)
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum When {
    Before,
    Preparing,
    Asleep,
}

pub(crate) const MOMENTS: [When; 3] = [When::Before, When::Preparing, When::Asleep];

pub(crate) fn interleave<T: Send>(
    signal: &CaptureCancellation,
    when: When,
    read: impl FnOnce() -> T + Send,
    write: impl FnOnce(),
) -> T {
    let probe = &signal.0.probe;
    let sleeps = probe.watch();
    if when == When::Before {
        write();
        let result = read();
        assert!(sleeps.try_recv().is_err(), "已有事件时仍入睡");
        return result;
    }
    if when == When::Preparing {
        // 等待者持锁完成最后一次检查，直到写方准备争用同一把锁。
        probe.pause_once();
    }
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        scope.spawn(move || tx.send(read()).unwrap());
        let remaining = sleeps.recv_timeout(LIMIT).unwrap().remaining;
        assert!(remaining > LIMIT, "应等待整个剩余预算，实际 {remaining:?}");
        if when == When::Asleep {
            // 成功重新取得互斥锁，证明读方已经原子地放锁并等待。
            assert!(!signal.is_cancelled());
        }
        write();
        rx.recv_timeout(LIMIT).expect("通知未唤醒等待者")
    })
}

pub(crate) fn watch_waits(signal: &CaptureCancellation) -> mpsc::Receiver<Sleep> {
    signal.0.probe.watch()
}

pub(crate) fn source() -> NativeSource {
    NativeSource::open("单槽回放", 3000, |_, cancel, ready| {
        ready.send(Ok(())).unwrap();
        assert!(cancel.wait(WAIT), "驱动未收到停止");
        Ok(())
    })
    .unwrap()
}

pub(crate) fn frame(seq: u64) -> Arc<RawFrame> {
    Arc::new(RawFrame {
        source_id: "回放".into(),
        frame_id: seq,
        frame_seq: seq,
        video_generation: 1,
        captured_at_ms: seq * 17,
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
fn frame_fault_and_cancel_cover_every_wait_boundary() {
    for when in MOMENTS {
        for event in [
            Ok(frame(5)),
            Err(VideoError::WindowMinimized),
            Err(VideoError::SourceLost),
        ] {
            let mut source = source();
            let inbox = source.inbox.clone();
            let result = interleave(
                &inbox.cancel,
                when,
                || source.next_frame(WAIT.as_millis() as u64),
                || match &event {
                    Ok(frame) => inbox.publish(frame.clone()),
                    Err(VideoError::SourceLost) => inbox.cancel.cancel(),
                    Err(error) => inbox.fail(error.clone()),
                },
            );
            match event {
                Ok(expected) => {
                    assert!(Arc::ptr_eq(&expected, &result.unwrap()));
                    assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
                }
                Err(expected) => assert_eq!(result.unwrap_err(), expected, "{when:?}"),
            }
            assert_eq!(source.stop(3000), Ok(()));
            assert_eq!(source.stop(0), Ok(()));
        }
    }
}

#[test]
fn newest_frame_wins_once_for_all_short_callback_orders() {
    let mut source = source();
    // 穷举 4 个序号的 4 次到达，包括重复和迟到的慢回调。
    for code in 0..256_u64 {
        let frames = [0, 2, 4, 6].map(|shift| frame(4 * code + 1 + ((code >> shift) & 3)));
        let mut newest = &frames[0];
        for current in &frames {
            if current.frame_seq > newest.frame_seq {
                newest = current;
            }
            source.inbox.publish(current.clone());
        }
        let received = source.next_frame(0).unwrap();
        assert!(Arc::ptr_eq(newest, &received), "回调顺序 {code}");
        source.inbox.publish(frame(newest.frame_seq));
        assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
    }
    // 同一个序号只接收第一次写入的帧。并发写入结束后仍只交付最大的新序号。
    thread::scope(|scope| {
        for seq in 1025..=1032 {
            let inbox = source.inbox.clone();
            scope.spawn(move || inbox.publish(frame(seq)));
        }
    });
    assert_eq!(source.next_frame(0).unwrap().frame_seq, 1032);
    assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
    source.stop(3000).unwrap();
}

#[test]
fn stale_callbacks_do_not_notify_a_waiting_reader() {
    let mut source = source();
    let inbox = source.inbox.clone();
    inbox.publish(frame(5));
    assert_eq!(source.next_frame(0).unwrap().frame_seq, 5);
    let probe = &inbox.cancel.0.probe;
    let sleeps = probe.watch();
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        let reader = &mut source;
        scope.spawn(move || tx.send(reader.next_frame(15_000)).unwrap());
        let asleep = sleeps.recv_timeout(LIMIT).unwrap();
        assert!(!inbox.cancel.is_cancelled());
        for seq in [5, 4, 1, 5] {
            inbox.publish(frame(seq));
            // 核对写方的实际通知次数，条件变量自行重入不计作回调通知。
            assert_eq!(
                probe.notifications.load(Ordering::Relaxed),
                asleep.notifications
            );
            assert!(rx.try_recv().is_err());
        }
        let next = frame(6);
        inbox.publish(next.clone());
        let delivered = rx.recv_timeout(LIMIT).unwrap().unwrap();
        assert!(Arc::ptr_eq(&delivered, &next));
        assert_eq!(
            probe.notifications.load(Ordering::Relaxed),
            asleep.notifications + 1
        );
    });
    source.stop(3000).unwrap();
}

fn wait_until_finished(source: &NativeSource) {
    let worker = source.worker.as_ref().unwrap();
    source
        .inbox
        .cancel
        .wait_for(LIMIT, |_, interval| {
            *interval = TICK;
            worker.is_finished().then_some(())
        })
        .expect("线程未完成收尾");
}

#[test]
fn simultaneous_cancel_fault_frame_and_exit_keep_priority() {
    for mask in 0..16 {
        let mut source = if mask & 1 != 0 {
            let (source, release) = paused_exit(Some(Ok(())));
            release.send(()).unwrap();
            wait_until_finished(&source);
            source
        } else {
            source()
        };
        let inbox = source.inbox.clone();
        if mask & 2 != 0 {
            inbox.publish(frame(42));
        }
        if mask & 4 != 0 {
            inbox.fail(VideoError::WindowClosed);
        }
        if mask & 8 != 0 {
            inbox.cancel.cancel();
        }
        let expected = match mask {
            8..=15 => Err(VideoError::SourceLost),
            4..=7 => Err(VideoError::WindowClosed),
            2..=3 => Ok(42),
            1 => Err(VideoError::SourceLost),
            _ => Err(VideoError::NoFrames),
        };
        assert_eq!(
            source.next_frame(0).map(|f| f.frame_seq),
            expected,
            "{mask}"
        );
        if mask == 3 {
            assert_eq!(source.next_frame(0).unwrap_err(), VideoError::SourceLost);
        }
        source.stop(3000).unwrap();
    }
}

#[test]
fn unrelated_notifications_keep_deadline_and_late_frame_for_next_read() {
    let mut source = source();
    let signal = source.inbox.cancel.clone();
    let probe = &signal.0.probe;
    let sleeps = probe.watch();
    assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
    assert!(sleeps.try_recv().is_err());
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let reader = &mut source;
        scope.spawn(move || tx.send(reader.next_frame(15_000)).unwrap());
        let mut observations = Vec::new();
        let mut offset = 0;
        for (round, next) in [0, 4000, 4000, 9000, 9000, 15_000].into_iter().enumerate() {
            let start = Instant::now();
            let sleep = loop {
                let sleep = sleeps
                    .recv_timeout(LIMIT.saturating_sub(start.elapsed()))
                    .unwrap();
                if sleep.notifications == round as u64 {
                    break sleep;
                }
            };
            observations.push((offset, sleep.started.elapsed(), sleep));
            offset = next;
            probe.elapsed_ms.store(next, Ordering::Release);
            signal.notify();
        }
        assert_eq!(
            rx.recv_timeout(LIMIT).unwrap().unwrap_err(),
            VideoError::NoFrames
        );
        // 同一读取只取一次起点。保留实际耗时，虚拟时钟只额外推进时间。
        let origin = observations[0].2.started;
        for (offset, elapsed, sleep) in observations {
            assert_eq!(origin, sleep.started);
            let budget = WAIT - Duration::from_millis(offset);
            assert!(sleep.remaining <= budget);
            assert!(sleep.remaining >= budget.saturating_sub(elapsed));
        }
    });
    source.inbox.publish(frame(7));
    assert_eq!(source.next_frame(0).unwrap().frame_seq, 7);
    assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
    source.stop(3000).unwrap();
}

#[test]
fn worker_return_error_and_panic_wake_reader_and_preserve_join_result() {
    for when in MOMENTS {
        for (last, outcome) in [
            (None, Some(Ok(()))),
            (None, Some(Err(VideoError::WindowClosed))),
            (None, Some(Err(VideoError::StopTimedOut))),
            (None, None),
            (Some(frame(7)), Some(Ok(()))),
            (Some(frame(7)), None),
        ] {
            let (leave, finish) = mpsc::channel();
            let result = outcome.clone();
            let pending = last.clone();
            let mut source = NativeSource::open("驱动退出", 3000, move |inbox, _, ready| {
                ready.send(Ok(())).unwrap();
                finish.recv_timeout(WAIT).unwrap();
                if let Some(frame) = pending {
                    inbox.publish(frame);
                }
                result.expect("模拟回调线程异常")
            })
            .unwrap();
            let signal = source.cancellation().unwrap();
            let read_to_exit = |source: &mut NativeSource, budget| {
                // SPEC-06：正常退出和异常展开都必须先交付尚未取过的末帧。
                if let Some(expected) = &last {
                    assert!(Arc::ptr_eq(&source.next_frame(budget).unwrap(), expected));
                }
                source.next_frame(budget)
            };
            let read = if when == When::Before {
                leave.send(()).unwrap();
                wait_until_finished(&source);
                read_to_exit(&mut source, 0)
            } else {
                interleave(
                    &signal,
                    when,
                    || read_to_exit(&mut source, WAIT.as_millis() as u64),
                    || leave.send(()).unwrap(),
                )
            };
            let reported = match &outcome {
                Some(Err(error)) => error.clone(),
                _ => VideoError::SourceLost,
            };
            let joined = outcome.unwrap_or_else(|| Err(backend("视频线程异常终止")));
            assert_eq!(read.unwrap_err(), reported);
            assert_eq!(source.stop(3000), joined);
            assert!(source.worker.is_none());
            assert_eq!(source.stop(0), joined);
        }
    }
}

fn paused_exit(outcome: Option<Result<(), VideoError>>) -> (NativeSource, mpsc::Sender<()>) {
    let inbox = Arc::new(Inbox::default());
    let writer = inbox.clone();
    let (release, finish) = mpsc::channel();
    let (sent, notified) = mpsc::channel();
    let worker = spawn("回执窗口", move || {
        // 固定在退出守卫已通知、线程仍未把回执交给 JoinHandle 的窗口。
        drop(WorkerExit(&writer));
        sent.send(()).unwrap();
        finish.recv_timeout(WAIT).unwrap();
        outcome.expect("模拟回调线程异常")
    })
    .unwrap();
    notified.recv_timeout(LIMIT).unwrap();
    let source = NativeSource {
        inbox,
        worker: Some(worker),
        stopped: None,
        delivered: 0,
        fault_delivered: false,
    };
    (source, release)
}

#[test]
fn first_zero_budget_stop_after_source_lost_preserves_worker_receipt() {
    for outcome in [Some(Ok(())), None] {
        let (mut source, release) = paused_exit(outcome.clone());
        assert!(!source.worker.as_ref().unwrap().is_finished());
        for budget in [0, 1] {
            assert_eq!(source.next_frame(budget).unwrap_err(), VideoError::NoFrames);
        }
        // 收尾期间无第二次退出通知，读方仍须在剩余预算内发现真正的线程结束。
        let sleeps = watch_waits(&source.inbox.cancel);
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let reader = &mut source;
            scope.spawn(move || tx.send(reader.next_frame(15_000)).unwrap());
            let sleep = sleeps.recv_timeout(LIMIT).unwrap();
            release.send(()).unwrap();
            assert!(sleep.remaining <= TICK);
            assert_eq!(
                rx.recv_timeout(LIMIT).unwrap().unwrap_err(),
                VideoError::SourceLost
            );
        });
        assert!(source.worker.as_ref().unwrap().is_finished());
        let joined = outcome.unwrap_or_else(|| Err(backend("视频线程异常终止")));
        assert_eq!(source.stop(0), joined);
        assert_eq!(source.stop(3000), joined);
    }
}

#[test]
fn direct_stop_during_exit_detaches_and_caches_timeout() {
    for outcome in [Some(Ok(())), None] {
        let (mut source, release) = paused_exit(outcome);
        assert_eq!(source.stop(0), Err(VideoError::StopTimedOut));
        release.send(()).unwrap();
        assert!(source.worker.is_none());
        assert_eq!(source.stop(3000), Err(VideoError::StopTimedOut));
    }
}

#[test]
fn only_delivered_fault_keeps_unfinished_worker_for_receipt() {
    for fault in [
        VideoError::WindowClosed,
        VideoError::SourceLost,
        VideoError::StopTimedOut,
        backend("驱动报错"),
    ] {
        for read in [true, false] {
            // 零容量通道固定在真实驱动已返回、故障已通知、退出守卫尚未执行的窗口。
            let (gate, release) = mpsc::sync_channel(0);
            let error = fault.clone();
            let mut source = NativeSource::open("故障回执", 3000, move |_, signal, ready| {
                signal.0.probe.after_fault.set(gate).unwrap();
                ready.send(Ok(())).unwrap();
                Err(error)
            })
            .unwrap();
            let signal = source.cancellation().unwrap();
            signal
                .wait_for(LIMIT, |_, _| {
                    (signal.0.probe.notifications.load(Ordering::Relaxed) > 0).then_some(())
                })
                .unwrap();
            assert!(!source.inbox.exited.load(Ordering::Acquire));
            assert!(!source.worker.as_ref().unwrap().is_finished());
            if read {
                assert_eq!(source.next_frame(0).unwrap_err(), fault);
            }
            for budget in [0, 0, 1] {
                assert_eq!(source.stop(budget), Err(VideoError::StopTimedOut));
            }
            let retained = source.worker.is_some();
            release.recv_timeout(LIMIT).unwrap();
            let expected = if read {
                fault.clone()
            } else {
                VideoError::StopTimedOut
            };
            assert_eq!(source.stop(3000), Err(expected.clone()));
            assert_eq!(retained, read);
            assert!(source.worker.is_none());
            assert_eq!(source.stop(0), Err(expected));
        }
    }
}

#[test]
fn zero_budget_stop_detaches_a_driver_that_has_not_reported_exit() {
    let (release, finish) = mpsc::channel();
    let mut source = NativeSource::open("阻塞回放", 3000, move |_, _, ready| {
        ready.send(Ok(())).unwrap();
        finish.recv_timeout(WAIT).unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(source.stop(0), Err(VideoError::StopTimedOut));
    assert!(source.worker.is_none());
    release.send(()).unwrap();
    let inbox = &source.inbox;
    inbox
        .cancel
        .wait_for(LIMIT, |_, _| {
            inbox.exited.load(Ordering::Acquire).then_some(())
        })
        .unwrap();
    assert_eq!(source.stop(3000), Err(VideoError::StopTimedOut));
}

#[test]
fn boxed_native_failure_preserves_only_the_last_valid_frame() {
    for (outcome, fault, receipt) in [
        (
            Some(Err(VideoError::WindowClosed)),
            VideoError::WindowClosed,
            Err(VideoError::WindowClosed),
        ),
        (
            None,
            VideoError::SourceLost,
            Err(backend("视频线程异常终止")),
        ),
    ] {
        let (leave, finish) = mpsc::channel();
        let last = frame(1);
        let pending = last.clone();
        let native = NativeSource::open("断流回放", 3000, move |inbox, _, ready| {
            inbox.publish(pending);
            ready.send(Ok(())).unwrap();
            finish.recv_timeout(WAIT).unwrap();
            outcome.expect("模拟回调线程异常")
        })
        .unwrap();
        let signal = native.cancellation().unwrap();
        let sleeps = watch_waits(&signal);
        let boxed: Box<dyn CaptureSource> = Box::new(native);
        let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
        let generation = capture.start(boxed, 5000).unwrap();
        let hub = capture.hub();
        // 首帧在打开握手前已就绪，下一次等待证明总线已接收该帧。
        sleeps.recv_timeout(LIMIT).unwrap();
        assert!(Arc::ptr_eq(&hub.latest(generation).unwrap(), &last));
        leave.send(()).unwrap();
        assert!(signal.wait(LIMIT), "采集线程未在写入故障后停止源");
        // SPEC-06：实时接口报告硬故障，保护动作仍可取得同代的最后有效帧。
        assert_eq!(hub.hard_fault(generation), Some(fault.clone()));
        assert_eq!(hub.latest(generation).unwrap_err(), fault);
        let cached = hub.last_valid_frame(generation).unwrap();
        assert!(Arc::ptr_eq(&cached, &last));
        assert_eq!(capture.stop(3000), receipt);
        assert!(hub.last_valid_frame(generation).is_none());
    }
}

#[test]
fn capture_stop_wakes_boxed_native_source_and_isolates_late_callbacks() {
    let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
    let native = source();
    let old = native.inbox.clone();
    // 冻结本次读取的剩余预算，必须由外部取消唤醒，不能靠空读后自行 stop。
    old.cancel.0.probe.frozen_remaining.set(WAIT).unwrap();
    let sleeps = old.cancel.0.probe.watch();
    let boxed: Box<dyn CaptureSource> = Box::new(native);
    assert!(boxed.waits_on_no_frames());
    let generation = capture.start(boxed, 5000).unwrap();
    assert!(sleeps.recv_timeout(LIMIT).unwrap().remaining > LIMIT);
    assert!(!old.cancel.is_cancelled());
    capture.stop(3000).unwrap();
    assert!(old.cancel.is_cancelled());
    assert!(old.exited.load(Ordering::Acquire));

    let synthetic =
        SyntheticSource::color_bars("回放", 1, 64, 24, 60, Fault::NoFramesAfter(0)).unwrap();
    assert!(!synthetic.waits_on_no_frames());
    let next = capture.start(synthetic, 5000).unwrap();
    old.publish(frame(99));
    old.fail(VideoError::WindowClosed);
    let hub = capture.hub();
    assert_eq!(
        hub.latest(generation).unwrap_err(),
        VideoError::FrameExpired
    );
    assert_eq!(hub.latest(next).unwrap_err(), VideoError::NoFrames);
    assert_eq!(hub.hard_fault(next), None);
    assert!(hub.last_valid_frame(next).is_none());
    capture.stop(3000).unwrap();
}
