//! 合成采集基准共用计量。只有测试可执行文件安装分配计数器。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use crate::{CaptureCancellation, CaptureSource, RawFrame, VideoError, worker::NativeSource};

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

thread_local! {
    // 只计当前线程从原始缓冲生成共享帧的申请次数、字节数，含 realloc 的新容量。
    static ALLOCATIONS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

fn count(size: usize) {
    let live = LIVE.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(live, Relaxed);
    let _ = ALLOCATIONS.try_with(|stats| {
        if let Some((calls, bytes)) = stats.get() {
            stats.set(Some((calls + 1, bytes + size)));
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

/// 单次调用的返回值、Rust 堆申请次数和累计字节数。系统编解码器内部的申请由系统管理。
#[cfg(test)]
pub(crate) fn allocations<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    ALLOCATIONS.set(Some((0, 0)));
    let result = run();
    let (calls, bytes) = ALLOCATIONS.replace(None).unwrap();
    (result, calls, bytes)
}

/// 计时覆盖后端取像素和构造 Arc<RawFrame>，分配单独采样。拷贝按实际行宽和共享缓冲长度核算。
#[cfg(test)]
pub(crate) fn measure(
    name: &str,
    row_copy_bytes: usize,
    mut read: impl FnMut() -> Result<crate::pixels::Pixels, VideoError>,
) {
    use std::{hint::black_box, time::Instant};

    let mut capture = || Arc::new(read().unwrap().frame("bench", 1, 1, 0));
    capture().validate_layout().unwrap();
    let (frame, calls, bytes) = allocations(&mut capture);
    // 所有入口均有一次切片或 Vec 到 Arc 的整块复制。RGB24 展宽、JPEG 解码、清零不算拷贝。
    let copies = row_copy_bytes + frame.bytes.len();
    drop(frame);
    let mut samples = [0.0; 15];
    for sample in &mut samples {
        let start = Instant::now();
        let frame = black_box(capture());
        *sample = start.elapsed().as_secs_f64() * 1000.0;
        drop(frame);
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "capture {name} 1080p n={} median={:.3}ms max={:.3}ms allocs={calls} alloc_B={bytes} copy_B={copies}",
        samples.len(),
        samples[7],
        samples[14]
    );
}
