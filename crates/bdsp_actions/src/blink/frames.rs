//! 观测作用域内的灰度帧。采集线程裁剪，识别线程取出后再做匹配。

use super::*;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use video_hub::{PublishGuard, RawFrame};

const CAPACITY: usize = 8;

// 每次 observe 独立分配，Arc 身份区分同一代、同一识别框的多次任务。
struct EyeTask {
    generation: u64,
    region: Rect,
    start: u64,
    deadline: u64,
}

struct EyeRoiEntry {
    task: Arc<EyeTask>,
    seq: u64,
    at: u64,
    size: (u32, u32),
    image: Result<GrayImage, ActionError>,
}

impl EyeTask {
    fn crop(self: &Arc<Self>, frame: &RawFrame) -> EyeRoiEntry {
        let image = frame_image(frame)
            .and_then(|view| view.crop_gray(self.region).map_err(ActionError::from));
        EyeRoiEntry {
            task: self.clone(),
            seq: frame.frame_seq,
            at: frame.captured_at_ms,
            size: (frame.width, frame.height),
            image,
        }
    }

    fn publish(self: &Arc<Self>, ring: &Mutex<EyeRing>, frame: &RawFrame) {
        // SPEC-06：旧任务注销前可能已换源，异代画面连尺寸检查也不能影响本任务。
        if frame.video_generation != self.generation
            || !(self.start..=self.deadline).contains(&frame.captured_at_ms)
        {
            return;
        }
        let entry = self.crop(frame);
        // 只在裁剪完成后拿环锁。Mutex 持久记录中毒，错误由观察者返回，采集线程继续服务其他读者。
        let Ok(mut ring) = ring.lock() else {
            return;
        };
        ring.push(entry);
    }
}

#[derive(Default)]
struct EyeRing {
    entries: VecDeque<EyeRoiEntry>,
    last_seq: Option<u64>,
    skipped_frames: u64,
    overflows: u64,
}

impl EyeRing {
    fn push(&mut self, entry: EyeRoiEntry) {
        // SPEC-15：分辨率缩小时保留首项裁剪错误和原帧尺寸，后续有效帧不能掩盖任务错误。
        if self.entries.front().is_some_and(|old| old.image.is_err()) {
            return;
        }
        if let Some(last) = self.last_seq {
            if entry.seq <= last {
                return;
            }
            // 上游跳号按入环序号统计，容量淘汰只计一次溢出。
            self.skipped_frames = self.skipped_frames.saturating_add(entry.seq - last - 1);
        }
        self.last_seq = Some(entry.seq);
        if self.entries.len() == CAPACITY {
            self.entries.pop_front();
            self.overflows = self.overflows.saturating_add(1);
        }
        self.entries.push_back(entry);
    }
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> ActionError {
    ActionError::Video(VideoError::Backend("眨眼采集缓存锁中毒".into()))
}

pub(super) struct EyeFrames<'a> {
    task: Arc<EyeTask>,
    ring: Arc<Mutex<EyeRing>>,
    hook: Option<PublishGuard<'a>>,
    cursor: FrameCursor<'a>,
    pub(super) on_event: &'a mut dyn FnMut(BlinkEvent),
}

impl<'a> EyeFrames<'a> {
    pub(super) fn new(
        capture: &'a BlinkCapture<'_>,
        start: u64,
        on_event: &'a mut dyn FnMut(BlinkEvent),
    ) -> Result<Self, BlinkActionError> {
        let task = Arc::new(EyeTask {
            generation: capture.video_generation,
            region: capture.config.region,
            start,
            deadline: start.saturating_add(capture.config.timeout_ms),
        });
        let ring = Arc::new(Mutex::new(EyeRing {
            entries: VecDeque::with_capacity(CAPACITY),
            ..EyeRing::default()
        }));
        let writer = ring.clone();
        let source = task.clone();
        let hook = capture
            .hub
            .on_publish(
                task.generation,
                Box::new(move |frame| source.publish(&writer, frame)),
            )
            .map_err(ActionError::Video)?;
        // SPEC-15：首帧已知时先完成入口校验，非法区域不启动采样或发事件。
        let initial = ring
            .lock()
            .map_err(poisoned)?
            .entries
            .front()
            .map(|entry| entry.size);
        if let Some(size) = initial {
            if let Err(error) = capture.template.validate_region(task.region, size) {
                drop(hook);
                return Err(error);
            }
        }
        Ok(Self {
            cursor: FrameCursor::new(capture.hub, task.generation),
            task,
            ring,
            hook,
            on_event,
        })
    }

    pub(super) fn next(
        &mut self,
        capture: &BlinkCapture<'_>,
    ) -> Result<(u64, GrayImage), BlinkActionError> {
        let task = &self.task;
        let entry = if self.hook.is_some() {
            self.cursor.next_from(
                capture.ctx,
                task.start,
                || task.deadline,
                |_| {
                    // 只取一项。锁外再做设备检查、参数校验、NCC 和事件回调。
                    let mut ring = self.ring.lock().map_err(poisoned)?;
                    let entry = ring.entries.pop_front();
                    Ok(entry.map(|entry| (entry.seq, entry.at, entry)))
                },
            )?
        } else {
            // 回放桩可能在 latest 中推进队列，探测能力时不得额外读帧。
            let frame = self.cursor.next(capture.ctx, task.start, task.deadline)?;
            task.crop(&frame)
        };
        capture
            .template
            .validate_region(entry.task.region, entry.size)?;
        Ok((entry.at, entry.image?))
    }

    pub(super) fn check(&self, capture: &BlinkCapture<'_>) -> Result<(), ActionError> {
        capture.ctx.check()?;
        // SPEC-06/18：识别或进度回调期间可能过期、换代或断流。积压帧不能触发迟到的 L。
        if self.hook.is_some() {
            if capture.ctx.peek_ms() > self.task.deadline {
                return Err(ActionError::TimedOut);
            }
            capture
                .hub
                .latest(self.task.generation)
                .map_err(ActionError::Video)?;
        }
        Ok(())
    }
}

impl Drop for EyeFrames<'_> {
    fn drop(&mut self) {
        // 先注销并等在途钩子结束，再移走环内剩余项，锁外析构像素和记录本次诊断。
        let hooked = self.hook.is_some();
        drop(self.hook.take());
        let ring = {
            // 消费端已将中毒报告为动作错误，收尾仍需取回诊断并释放剩余图像。
            let mut ring = self.ring.lock().unwrap_or_else(|error| error.into_inner());
            std::mem::take(&mut *ring)
        };
        let skipped_frames = if hooked {
            ring.skipped_frames
        } else {
            self.cursor.skipped_frames()
        };
        let ring_overflows = ring.overflows;
        drop(ring);
        (self.on_event)(BlinkEvent::Diagnostics {
            skipped_frames,
            ring_overflows,
        });
    }
}

#[cfg(test)]
mod replay;

#[cfg(test)]
mod tests {
    use super::*;
    use video_hub::{PixelFormat, PlaneLayout};

    fn sample(seq: u64) -> RawFrame {
        RawFrame {
            source_id: "入环".into(),
            frame_seq: seq,
            frame_id: seq,
            video_generation: 1,
            captured_at_ms: seq,
            width: 4,
            height: 2,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 4,
            }],
            bytes: Arc::new((0..8).map(|p| (p + seq) as u8).collect()),
        }
    }

    #[test]
    fn only_capacity_evicts_valid_samples_and_gaps_exclude_evictions() {
        for x in 0..=2 {
            for count in 1..=24 {
                for stride in 1..=3 {
                    let task = Arc::new(EyeTask {
                        generation: 1,
                        region: Rect {
                            x,
                            y: 0,
                            width: 2,
                            height: 2,
                        },
                        start: 10,
                        deadline: 10 + (count - 1) * stride,
                    });
                    let ring = Mutex::new(EyeRing::default());
                    task.publish(&ring, &sample(9));
                    for i in 0..count {
                        let seq = 10 + i * stride;
                        for repeated in [seq, seq - 1, seq] {
                            task.publish(&ring, &sample(repeated));
                        }
                    }
                    task.publish(&ring, &sample(task.deadline + 1));
                    let mut foreign = sample(10);
                    foreign.video_generation = 2;
                    task.publish(&ring, &foreign);
                    let ring = ring.into_inner().unwrap();
                    let lost = count.saturating_sub(8);
                    assert_eq!(ring.overflows, lost);
                    assert_eq!(ring.skipped_frames, (count - 1) * (stride - 1));
                    assert_eq!(ring.entries.len() as u64, count - lost);
                    for (entry, i) in ring.entries.into_iter().zip(lost..count) {
                        let seq = 10 + i * stride;
                        assert_eq!((entry.seq, entry.at), (seq, seq));
                        assert!(Arc::ptr_eq(&entry.task, &task));
                        let expected = frame_image(&sample(seq))
                            .unwrap()
                            .crop_gray(task.region)
                            .unwrap();
                        assert_eq!(entry.image.unwrap().bytes(), expected.bytes());
                    }
                }
            }
        }
    }

    #[test]
    fn invalid_region_keeps_earlier_valid_entries_in_fifo_order() {
        let valid_task = Arc::new(EyeTask {
            generation: 1,
            region: Rect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            start: 0,
            deadline: 100,
        });
        let invalid_task = Arc::new(EyeTask {
            generation: 1,
            region: Rect {
                x: 3,
                y: 0,
                width: 2,
                height: 2,
            },
            start: 0,
            deadline: 100,
        });
        let ring = Mutex::new(EyeRing::default());
        valid_task.publish(&ring, &sample(10));
        invalid_task.publish(&ring, &sample(11));
        valid_task.publish(&ring, &sample(12));
        let ring = ring.into_inner().unwrap();
        assert_eq!(ring.entries.len(), 3);
        assert_eq!(ring.entries[0].seq, 10);
        assert!(ring.entries[0].image.is_ok());
        assert_eq!(ring.entries[1].seq, 11);
        assert!(ring.entries[1].image.is_err());
        assert_eq!(ring.entries[2].seq, 12);
        assert!(ring.entries[2].image.is_ok());
    }

    #[test]
    fn poisoned_ring_fails_the_consumer_without_unwinding_the_producer() {
        let task = Arc::new(EyeTask {
            generation: 1,
            region: Rect::full(2, 2),
            start: 0,
            deadline: 100,
        });
        let ring = Mutex::new(EyeRing::default());
        let poison = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _lock = ring.lock().unwrap();
                    panic!("注入持锁线程异常");
                })
                .join()
        });
        assert!(poison.is_err());
        task.publish(&ring, &sample(1));
        assert!(matches!(
            ring.lock().map_err(poisoned),
            Err(ActionError::Video(VideoError::Backend(_)))
        ));
    }
}
