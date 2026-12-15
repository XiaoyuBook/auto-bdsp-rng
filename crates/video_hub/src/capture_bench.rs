//! 合成采集基准共用计量。只在 Windows 单元测试可执行文件中安装分配计数器。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
    sync::Arc,
    time::Instant,
};

use crate::{VideoError, pixels::Pixels};

struct Meter;

#[global_allocator]
static ALLOCATOR: Meter = Meter;

thread_local! {
    // 只计当前线程从原始缓冲生成共享帧的申请次数、字节数，含 realloc 的新容量。
    static ALLOCATIONS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

fn count(size: usize) {
    let _ = ALLOCATIONS.try_with(|stats| {
        if let Some((calls, bytes)) = stats.get() {
            stats.set(Some((calls + 1, bytes + size)));
        }
    });
}

// 安全性：四种操作原样转发给系统分配器，计数只访问无析构的线程局部整数。
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// 单次调用的返回值、Rust 堆申请次数和累计字节数。系统编解码器内部的申请由系统管理。
pub(crate) fn allocations<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    ALLOCATIONS.set(Some((0, 0)));
    let result = run();
    let (calls, bytes) = ALLOCATIONS.replace(None).unwrap();
    (result, calls, bytes)
}

/// 计时覆盖后端取像素和构造 Arc<RawFrame>，分配单独采样。拷贝按实际行宽和共享缓冲长度核算。
pub(crate) fn measure(
    name: &str,
    row_copy_bytes: usize,
    mut read: impl FnMut() -> Result<Pixels, VideoError>,
) {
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
