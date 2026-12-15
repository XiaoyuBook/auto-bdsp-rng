//! 合成采集基准共用计量。只有测试可执行文件安装分配计数器。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use crate::{CaptureCancellation, CaptureSource, RawFrame, VideoError, worker::NativeSource};
#[cfg(test)]
use crate::{PixelFormat, PlaneLayout, pixels::Pixels};

/// 测试进程专用系统分配器，跨线程累计在用字节和峰值。
pub struct Meter;

#[cfg(test)]
#[global_allocator]
static ALLOCATOR: Meter = Meter;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// 串行测量开始时清除峰值，返回进程当前 Rust 在用堆字节数，供结束时扣除。
pub fn start_heap() -> usize {
    let baseline = LIVE.load(Relaxed);
    PEAK.store(baseline, Relaxed);
    baseline
}

/// 读取自本轮开始以来，进程 Rust 在用堆超过基线的峰值字节数。
pub fn peak_heap(baseline: usize) -> usize {
    PEAK.load(Relaxed).saturating_sub(baseline)
}

/// Windows 当前进程的 CPU 时间（100 ns）、工作集和峰值工作集（字节）。查询失败直接终止基准。
pub fn process_metrics() -> (u64, usize, usize) {
    use windows::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // 当前进程伪句柄无需释放。所有输出指针都指向本次调用栈上的同类型对象。
    unsafe {
        let process = GetCurrentProcess();
        GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user).unwrap();
        let size = counters.cb;
        GetProcessMemoryInfo(process, &mut counters, size).unwrap();
    }
    let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    (
        ticks(user) + ticks(kernel),
        counters.WorkingSetSize,
        counters.PeakWorkingSetSize,
    )
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct Sample {
    calls: usize,
    bytes: usize,
    frame_size: usize,
    frame_allocs: usize,
    frame_bytes: usize,
    copied: usize,
}

#[cfg(test)]
thread_local! {
    // 只计采样线程从原始缓冲生成共享帧的申请，含 realloc 的新容量。
    static SAMPLE: std::cell::Cell<Option<Sample>> = const { std::cell::Cell::new(None) };
}

fn count(size: usize) {
    let live = LIVE.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(live, Relaxed);
    #[cfg(test)]
    let _ = SAMPLE.try_with(|stats| {
        if let Some(mut sample) = stats.get() {
            sample.calls += 1;
            sample.bytes += size;
            if size >= sample.frame_size {
                sample.frame_allocs += 1;
                sample.frame_bytes += size;
            }
            stats.set(Some(sample));
        }
    });
}

// 安全性：原样转发给系统分配器，成功后只访问原子整数和无析构的线程局部整数。
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            count(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let result = unsafe { System.realloc(ptr, layout, size) };
        if !result.is_null() {
            LIVE.fetch_sub(layout.size(), Relaxed);
            count(size);
        }
        result
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// 用合成回调驱动原生单槽。回调终止时的 `NoFrames` 按断开报告，其余错误原样传给读取方。
pub fn callback_source(
    run: impl FnOnce(CaptureCancellation, &dyn Fn(Arc<RawFrame>)) -> Result<(), VideoError>
    + Send
    + 'static,
) -> Result<impl CaptureSource, VideoError> {
    NativeSource::open("bench-camera", 5000, move |inbox, cancel, ready| {
        ready.send(Ok(())).map_err(crate::worker::backend)?;
        match run(cancel, &|frame| inbox.publish(frame)) {
            // 回调已结束，持久空读会让等待过期后直接重试的采集线程忙等。
            Err(VideoError::NoFrames) => Err(VideoError::SourceLost),
            result => result,
        }
    })
}

#[cfg(test)]
#[test]
fn terminal_callback_error_stops_capture_without_busy_retry() {
    use crate::{FrameHub, VideoCapture, worker::tests::LIMIT};
    use std::num::NonZeroUsize;

    for (error, expected) in [
        (VideoError::NoFrames, VideoError::SourceLost),
        (VideoError::WindowClosed, VideoError::WindowClosed),
        (VideoError::InvalidFrame, VideoError::InvalidFrame),
    ] {
        let source = callback_source(move |_, _| Err(error)).unwrap();
        let stopped = source.cancellation().unwrap();
        let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
        let generation = capture.start(source, 5000).unwrap();
        // 首帧前驱动已结束，采集线程须主动离开读取循环并停止源。
        assert!(stopped.wait(LIMIT), "采集线程仍在重试已结束的回调");
        assert_eq!(capture.hub().hard_fault(generation), Some(expected.clone()));
        assert_eq!(capture.stop(3000), Err(expected));
    }
}

/// 将 1080p NV12、MJPG（解码为 RGBA）或 BGRA 送入后端。时间为单调毫秒，失败返回原始错误。
pub fn capture_frame(
    format: crate::PixelFormat,
    input: &mut [u8],
    seq: u64,
    at_ms: u64,
) -> Result<Arc<RawFrame>, VideoError> {
    use crate::PixelFormat;
    let pixels = match format {
        PixelFormat::Nv12 => crate::msmf::bench_nv12(input)?,
        PixelFormat::Rgba8 => {
            crate::pixels::Pixels::from_image(input, Some(image::ImageFormat::Jpeg))?
        }
        PixelFormat::Bgra8 => crate::wgc::bench_bgra(
            input,
            1920 * 4 + 16,
            crate::RectPx {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
        )?,
        _ => return Err(VideoError::InvalidFrame),
    };
    Ok(Arc::new(pixels.frame("bench", seq, 1, at_ms)))
}

/// 只在实际复制同内容的切片后记账。格式展开、解码和清零不计入复制。
#[cfg(test)]
pub(crate) fn record_copy(input: &[u8]) {
    if let Some(mut sample) = SAMPLE.get() {
        sample.copied += input.len();
        SAMPLE.set(Some(sample));
    }
}

#[cfg(test)]
fn sample<T>(frame_size: usize, run: impl FnOnce() -> T) -> (T, Sample) {
    SAMPLE.set(Some(Sample {
        frame_size,
        ..Sample::default()
    }));
    let result = run();
    (result, SAMPLE.replace(None).unwrap())
}

/// 单次调用的返回值、Rust 堆申请次数和累计字节数。系统编解码器内部的申请由系统管理。
#[cfg(test)]
pub(crate) fn allocations<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    let (result, stats) = sample(usize::MAX, run);
    (result, stats.calls, stats.bytes)
}

/// 以旧的 Vec → Arc 切片为参照，核对完整缓冲、成帧共享和实际复制量。
#[cfg(test)]
pub(crate) fn check_capture(
    read: impl FnOnce() -> Result<Pixels, VideoError>,
    expected: Vec<u8>,
    copied: usize,
) -> RawFrame {
    let reference: Arc<[u8]> = expected.into();
    let (pixels, stats) = sample(reference.len(), || read().unwrap());
    let frame = pixels.frame("test", 1, 2, 3);
    frame.validate_layout().unwrap();
    assert_eq!(&frame.bytes[..], &*reference);
    assert!(Arc::ptr_eq(&pixels.bytes, &frame.bytes));
    assert_eq!(stats.copied, copied);
    frame
}

/// MF 和 DirectShow 都要保留 JPEG 解码器给出的 RGBA 原字节和解码错误。
#[cfg(test)]
pub(crate) fn check_mjpg(read: impl Fn(&mut [u8]) -> Result<Pixels, VideoError>) {
    use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};

    for (width, height) in [(1, 1), (7, 5), (16, 9)] {
        let rgb: Vec<_> = (0..width * height * 3).map(|i| (i * 47) as u8).collect();
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .unwrap();
        let expected = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8()
            .into_raw();
        let frame = check_capture(|| read(&mut jpeg), expected, 0);
        assert_eq!((frame.width, frame.height), (width, height));
        assert_eq!(frame.pixel_format, PixelFormat::Rgba8);
        assert_eq!(frame.planes[0].stride, width as usize * 4);
    }
    let mut broken = [0xff, 0xd8, 0xff];
    let error = image::load_from_memory_with_format(&broken, ImageFormat::Jpeg).unwrap_err();
    assert_eq!(read(&mut broken).err(), Some(crate::worker::backend(error)));
}

#[test]
fn shared_frame_keeps_the_original_pixel_buffer() {
    for len in [1, 17, 4096, 1920 * 1080 * 4] {
        let mut bytes = Vec::with_capacity(len + 31);
        bytes.resize(len, 91);
        let source = bytes.as_ptr();
        let pixels = Pixels {
            width: len as u32,
            height: 1,
            format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: len,
            }],
            bytes: crate::pixels::share(bytes),
        };
        let frame = pixels.frame("test", 1, 2, 3);
        assert_eq!(frame.bytes.as_ptr(), source);
        assert_eq!(frame.bytes.len(), len);
        assert!(frame.bytes.iter().all(|&byte| byte == 91));
    }
}

#[test]
#[ignore = "同进程交替测量写入 Vec 和共享像素的总耗时，使用 release 运行"]
fn bench_shared_pixels_paired() {
    use std::{hint::black_box, time::Instant};

    // 两边都从同一份输入写入 Vec，分别覆盖带行尾填充的 NV12 和紧凑 BGRA。
    for size in [(1920 + 64) * 1620, 1920 * 1080 * 4] {
        let input: Vec<_> = (0..size).map(|i| (i * 23) as u8).collect();
        let old = || Arc::<[u8]>::from(input.clone());
        let new = || crate::pixels::share(input.clone());
        assert!(old()[..] == new()[..]);
        let mut times = [[0.0; 15]; 2];
        for i in 0..15 {
            for index in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                if index == 0 {
                    black_box(old());
                } else {
                    black_box(new());
                }
                times[index][i] = start.elapsed().as_secs_f64() * 1000.0;
            }
        }
        for values in &mut times {
            values.sort_by(f64::total_cmp);
        }
        let [before, after] = times;
        println!(
            "share bytes={size} n=15 median/max ms old={:.3}/{:.3} new={:.3}/{:.3} speedup={:.2}x",
            before[7],
            before[14],
            after[7],
            after[14],
            before[7] / after[7]
        );
    }
}

/// 计时覆盖后端取像素和构造 Arc<RawFrame>。独立采样复制和申请，按实际帧长统计大块申请。
#[cfg(test)]
pub(crate) fn measure(name: &str, mut read: impl FnMut() -> Result<Pixels, VideoError>) {
    use std::{hint::black_box, time::Instant};

    let mut capture = || Arc::new(read().unwrap().frame("bench", 1, 1, 0));
    let first = capture();
    first.validate_layout().unwrap();
    let size = first.bytes.len();
    drop(first);
    let (_, stats) = sample(size, &mut capture);
    assert_eq!((stats.frame_allocs, stats.frame_bytes), (1, size), "{name}");
    let mut samples = [0.0; 15];
    for sample in &mut samples {
        let start = Instant::now();
        let frame = black_box(capture());
        *sample = start.elapsed().as_secs_f64() * 1000.0;
        drop(frame);
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "capture {name} 1080p n={} median={:.3}ms max={:.3}ms allocs={} alloc_B={} copy_B={} frame_allocs={} frame_B={}",
        samples.len(),
        samples[7],
        samples[14],
        stats.calls,
        stats.bytes,
        stats.copied,
        stats.frame_allocs,
        stats.frame_bytes,
    );
}
