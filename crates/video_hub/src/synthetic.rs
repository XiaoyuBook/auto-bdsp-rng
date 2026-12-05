//! 无外设彩条与录制序列回放。图像解码在打开阶段完成。

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    CaptureCancellation, CaptureSource, PixelFormat, PlaneLayout, RawFrame, VideoError,
    monotonic_ms, pixels::Pixels, worker::backend,
};

/// 单张录制帧的文件编码。裸像素的行步长、平面偏移均以字节计。
#[derive(Clone, Debug)]
pub enum Encoding {
    /// 从文件内容识别 PNG 或 JPEG，解码为 RGBA。
    Image,
    /// 按所给尺寸（像素）及平面布局读取文件全部字节。
    Raw {
        width: u32,
        height: u32,
        format: PixelFormat,
        planes: Vec<PlaneLayout>,
    },
}

/// 回放文件及其可选采集时间。序列内时间从回放起点起算，单位毫秒。
#[derive(Clone, Debug)]
pub struct Recording {
    pub path: PathBuf,
    pub encoding: Encoding,
    pub at_ms: Option<u64>,
}

/// 从零基帧下标开始触发的回放故障，适用于运行时取消与断流演练。
#[derive(Clone, Copy, Debug, Default)]
pub enum Fault {
    #[default]
    None,
    /// 无新帧，读取仍遵守指定超时。
    NoFramesAfter(u64),
    /// 源已断开，之后的读取立即返回 `SourceLost`。
    DisconnectAfter(u64),
    /// 模拟阻塞驱动，读取忽略超时，收到跨线程取消信号后才结束。
    StallAfter(u64),
}

/// 已打开的离线源。`stop` 后不可继续播放，重新构造即可重开。
pub struct SyntheticSource {
    source_id: String,
    generation: u64,
    frames: Vec<(Duration, Pixels)>,
    duration: Duration,
    looping: bool,
    fault: Fault,
    read: u64,
    start: Instant,
    clock_ms: u64,
    cancel: CaptureCancellation,
}

fn period(fps: u32) -> Result<Duration, VideoError> {
    if !(1..=1000).contains(&fps) {
        return Err(backend("回放帧率应在 1 至 1000 FPS 之间"));
    }
    Ok(Duration::from_secs_f64(1.0 / f64::from(fps)))
}

impl SyntheticSource {
    /// 创建持续的内存 BGRA 彩条源。宽高以像素计，FPS 取 1 至 1000；无效布局返回 `InvalidFrame`。
    pub fn color_bars(
        source_id: impl Into<String>,
        generation: u64,
        width: u32,
        height: u32,
        fps: u32,
        fault: Fault,
    ) -> Result<Self, VideoError> {
        let stride = (width as usize)
            .checked_mul(4)
            .ok_or(VideoError::InvalidFrame)?;
        let size = stride
            .checked_mul(height as usize)
            .filter(|size| *size != 0)
            .ok_or(VideoError::InvalidFrame)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(backend)?;
        let colors = [
            [255, 255, 255],
            [0, 255, 255],
            [255, 255, 0],
            [0, 255, 0],
            [255, 0, 255],
            [0, 0, 255],
            [255, 0, 0],
            [0, 0, 0],
        ];
        for _ in 0..height {
            for x in 0..width {
                let [b, g, r] = colors[(u64::from(x) * 8 / u64::from(width)) as usize];
                bytes.extend_from_slice(&[b, g, r, 255]);
            }
        }
        let pixels = Pixels {
            width,
            height,
            format: PixelFormat::Bgra8,
            planes: vec![PlaneLayout { offset: 0, stride }],
            bytes: bytes.into(),
        };
        Ok(Self::new(
            source_id.into(),
            generation,
            vec![(Duration::ZERO, pixels)],
            period(fps)?,
            true,
            fault,
        ))
    }

    /// 预读并校验按给定顺序排列的文件。未指定采集时间的帧按 FPS 顺延，首次缺省为 0 毫秒。
    /// 指定的时间必须严格递增。每轮结束后加一个缺省帧间隔；单次播放结束后返回 `NoFrames`。
    pub fn recordings(
        source_id: impl Into<String>,
        generation: u64,
        frames: &[Recording],
        fps: u32,
        looping: bool,
        fault: Fault,
    ) -> Result<Self, VideoError> {
        if frames.is_empty() {
            return Err(VideoError::InvalidFrame);
        }
        let interval = period(fps)?;
        let source_id = source_id.into();
        let mut output = Vec::with_capacity(frames.len());
        let mut prev: Option<Duration> = None;
        for record in frames {
            let time = match record.at_ms {
                Some(time) => Duration::from_millis(time),
                None => match prev {
                    None => Duration::ZERO,
                    Some(last) => last.checked_add(interval).ok_or(VideoError::InvalidFrame)?,
                },
            };
            if prev.is_some_and(|previous| time <= previous) {
                return Err(VideoError::InvalidFrame);
            }
            let bytes = std::fs::read(&record.path).map_err(backend)?;
            let pixels = match &record.encoding {
                Encoding::Image => Pixels::from_image(&bytes, None)?,
                Encoding::Raw {
                    width,
                    height,
                    format,
                    planes,
                } => Pixels {
                    width: *width,
                    height: *height,
                    format: *format,
                    planes: planes.clone(),
                    bytes: bytes.into(),
                },
            };
            pixels
                .frame(&source_id, 1, generation, 0)
                .validate_layout()?;
            output.push((time, pixels));
            prev = Some(time);
        }
        let duration = prev
            .unwrap()
            .checked_add(interval)
            .ok_or(VideoError::InvalidFrame)?;
        Ok(Self::new(
            source_id, generation, output, duration, looping, fault,
        ))
    }

    fn new(
        source_id: String,
        generation: u64,
        frames: Vec<(Duration, Pixels)>,
        duration: Duration,
        looping: bool,
        fault: Fault,
    ) -> Self {
        Self {
            source_id,
            generation,
            frames,
            duration,
            looping,
            fault,
            read: 0,
            start: Instant::now(),
            clock_ms: monotonic_ms(),
            cancel: CaptureCancellation::default(),
        }
    }
}

impl CaptureSource for SyntheticSource {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        Some(self.cancel.clone())
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        if self.cancel.is_cancelled() {
            return Err(VideoError::SourceLost);
        }
        let timeout = Duration::from_millis(timeout_ms);
        let no_frames = |wait| {
            if self.cancel.wait(wait) {
                Err(VideoError::SourceLost)
            } else {
                Err(VideoError::NoFrames)
            }
        };
        match self.fault {
            Fault::NoFramesAfter(n) if self.read >= n => return no_frames(timeout),
            Fault::DisconnectAfter(n) if self.read >= n => return Err(VideoError::SourceLost),
            Fault::StallAfter(n) if self.read >= n => {
                while !self.cancel.wait(Duration::from_secs(60)) {}
                return Err(VideoError::SourceLost);
            }
            _ => {}
        }
        let len = self.frames.len() as u64;
        let cycle = self.read / len;
        if cycle > 0 && !self.looping {
            return no_frames(timeout);
        }
        let (offset, pixels) = &self.frames[(self.read % len) as usize];
        let scheduled_ns = self
            .duration
            .as_nanos()
            .checked_mul(u128::from(cycle))
            .and_then(|time| time.checked_add(offset.as_nanos()))
            .ok_or(VideoError::InvalidFrame)?;
        let seconds =
            u64::try_from(scheduled_ns / 1_000_000_000).map_err(|_| VideoError::InvalidFrame)?;
        let scheduled = Duration::new(seconds, (scheduled_ns % 1_000_000_000) as u32);
        let delay = scheduled.saturating_sub(self.start.elapsed());
        if delay > timeout {
            return no_frames(timeout);
        }
        if self.cancel.wait(delay) {
            return Err(VideoError::SourceLost);
        }
        self.read = self.read.checked_add(1).ok_or(VideoError::InvalidFrame)?;
        Ok(Arc::new(
            pixels.frame(
                &self.source_id,
                self.read,
                self.generation,
                self.clock_ms
                    .saturating_add(u64::try_from(scheduled.as_millis()).unwrap_or(u64::MAX)),
            ),
        ))
    }

    fn stop(&mut self, _timeout_ms: u64) -> Result<(), VideoError> {
        self.cancel.cancel();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_recordings_with_controlled_timing_and_loop() {
        let folder = std::env::temp_dir().join(format!("影像 样例 {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let png = folder.join("帧 一.png");
        let jpeg = folder.join("帧 二.jpg");
        let raw = folder.join("帧 三.raw");
        let sample = image::RgbImage::from_pixel(2, 2, image::Rgb([30, 60, 90]));
        sample.save(&png).unwrap();
        sample.save(&jpeg).unwrap();
        std::fs::write(&raw, [16, 235, 16, 235, 128, 128]).unwrap();
        let frames = [
            Recording {
                path: png,
                encoding: Encoding::Image,
                at_ms: Some(0),
            },
            Recording {
                path: jpeg,
                encoding: Encoding::Image,
                at_ms: Some(7),
            },
            Recording {
                path: raw,
                encoding: Encoding::Raw {
                    width: 2,
                    height: 2,
                    format: PixelFormat::Nv12,
                    planes: vec![
                        PlaneLayout {
                            offset: 0,
                            stride: 2,
                        },
                        PlaneLayout {
                            offset: 4,
                            stride: 2,
                        },
                    ],
                },
                at_ms: None,
            },
        ];
        let check = |looping| {
            let mut source =
                SyntheticSource::recordings("sequence", 2, &frames, 100, looping, Fault::None)
                    .unwrap();
            let first = source.next_frame(100).unwrap();
            let second = source.next_frame(100).unwrap();
            let third = source.next_frame(100).unwrap();
            assert_eq!(&first.bytes[..4], &[30, 60, 90, 255]);
            assert_eq!(second.captured_at_ms - first.captured_at_ms, 7);
            assert_eq!(third.captured_at_ms - first.captured_at_ms, 17);
            if looping {
                let fourth = source.next_frame(100).unwrap();
                assert_eq!(fourth.captured_at_ms - first.captured_at_ms, 27);
                assert!(Arc::ptr_eq(&first.bytes, &fourth.bytes));
            } else {
                assert_eq!(source.next_frame(0).unwrap_err(), VideoError::NoFrames);
            }
        };
        check(true);
        check(false);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
