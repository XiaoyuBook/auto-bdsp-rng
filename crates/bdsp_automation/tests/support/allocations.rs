//! 仅供集成测试进程使用。线程计数可并行跑断言，全进程计量只在单测试线程的基准中启用。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed},
};

struct Meter;
#[global_allocator]
static ALLOCATOR: Meter = Meter;

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub bytes: usize,
    pub allocations: usize,
    pub reallocations: usize,
    pub matching_allocations: usize,
    pub live: isize,
    pub peak: isize,
}

thread_local! {
    static LOCAL: Cell<Option<Stats>> = const { Cell::new(None) };
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static REALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static WATCH_SIZE: AtomicUsize = AtomicUsize::new(0);
static MATCHING: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

fn count(old: usize, new: usize) {
    // realloc 按新容量计申请量，按新旧容量差计存量。区间内可能释放更早分配的对象。
    let delta = new as isize - old as isize;
    let _ = LOCAL.try_with(|local| {
        if let Some(mut stats) = local.get() {
            stats.bytes = stats.bytes.saturating_add(new);
            stats.allocations += usize::from(old == 0);
            stats.reallocations += usize::from(old != 0 && new != 0);
            stats.live += delta;
            stats.peak = stats.peak.max(stats.live);
            local.set(Some(stats));
        }
    });
    if ENABLED.load(Relaxed) {
        if new != 0 {
            BYTES.fetch_add(new, Relaxed);
            if old == 0 {
                ALLOCATIONS.fetch_add(1, Relaxed);
                if new == WATCH_SIZE.load(Relaxed) {
                    MATCHING.fetch_add(1, Relaxed);
                }
            } else {
                REALLOCATIONS.fetch_add(1, Relaxed);
            }
        }
        let live = LIVE.fetch_add(delta, Relaxed) + delta;
        if delta > 0 {
            PEAK.fetch_max(live, Relaxed);
        }
    }
}

// 安全性：指针、布局和容量原样转交 System。计数只用原子整数和无析构的线程局部值，不分配内存。
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(0, layout.size());
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(layout.size(), 0);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(ptr, layout, size) };
        if !next.is_null() {
            count(layout.size(), size);
        }
        next
    }
}

/// 只测当前线程的一次调用，排除并发测试和建库。
pub fn measured<T>(run: impl FnOnce() -> T) -> (T, Stats) {
    LOCAL.set(Some(Stats::default()));
    let result = run();
    (result, LOCAL.replace(None).unwrap())
}

/// 从当前存量开始计全进程净增字节，包含 Rayon 分块和回放线程。
pub fn begin() {
    assert!(!ENABLED.load(Relaxed));
    BYTES.store(0, Relaxed);
    ALLOCATIONS.store(0, Relaxed);
    REALLOCATIONS.store(0, Relaxed);
    MATCHING.store(0, Relaxed);
    WATCH_SIZE.store(0, Relaxed);
    LIVE.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    ENABLED.store(true, Relaxed);
}

/// 从此刻起单计指定字节数的新申请，排除已有数组扩容。
pub fn watch_size(bytes: usize) {
    WATCH_SIZE.store(bytes, Relaxed);
}

/// 在阶段边界读取计数，单位为字节和次数。
pub fn sample() -> Stats {
    Stats {
        bytes: BYTES.load(Relaxed),
        allocations: ALLOCATIONS.load(Relaxed),
        reallocations: REALLOCATIONS.load(Relaxed),
        matching_allocations: MATCHING.load(Relaxed),
        live: LIVE.load(Relaxed),
        peak: PEAK.load(Relaxed),
    }
}

/// 结束全进程计量并返回最后一个样本。
pub fn end() -> Stats {
    ENABLED.store(false, Relaxed);
    sample()
}
