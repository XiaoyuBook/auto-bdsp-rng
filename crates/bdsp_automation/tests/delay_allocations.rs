//! 用真实首轮冻结入口测量 Delay 计算。将此测试原样复制到历史版本可作同口径对照。

use bdsp_automation::hunt::StoreRoundConfigProvider;
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntDelay},
    delay_store::{DelayStore, DelayStrategy},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    fs,
    io::Write,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
#[cfg(not(debug_assertions))]
use std::{hint::black_box, time::Instant};

struct Meter;
#[global_allocator]
static ALLOCATOR: Meter = Meter;

thread_local! {
    // 只累计测试线程本次调用的新申请字节（含 realloc 新容量），排除并发测试和建库。
    static BYTES: Cell<Option<usize>> = const { Cell::new(None) };
}

fn count(bytes: usize) {
    let _ = BYTES.try_with(|total| {
        if let Some(value) = total.get() {
            total.set(Some(value.saturating_add(bytes)));
        }
    });
}

// 安全性：原样转交系统分配器；计数器只访问无析构的线程局部整数，不分配内存。
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

fn measured<T>(run: impl FnOnce() -> T) -> (T, usize) {
    BYTES.set(Some(0));
    let result = run();
    (result, BYTES.replace(None).unwrap())
}

// SPEC-9C：读取真实格式的快照，生产入口从只读基线与当前模式的有序样本取值。
fn history(length: usize, invalid_tail: bool) -> Mutex<DelayStore> {
    // 并发性能与属性测试会构造相同长度的库，目录归每次调用独占。
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "bdsp-delay-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    let dir = root.join("automation");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("delay-samples-v1.json");
    let mut output = std::io::BufWriter::new(fs::File::create_new(&path).unwrap());
    output
        .write_all(br#"{"version":1,"legacy_baselines":{},"modes":{"387":{"normal":["#)
        .unwrap();
    for round in 1..=length {
        if round > 1 {
            write!(output, ",").unwrap();
        }
        let candidates = if invalid_tail && round > 5 {
            "1,2"
        } else {
            "72"
        };
        write!(output, r#"{{"round_number":{round},"observed_at":"2026-12-13T00:00:00Z","candidates":[{candidates}],"excluded":false}}"#).unwrap();
    }
    output.write_all(b"]}}}").unwrap();
    output.flush().unwrap();
    drop(output);
    let store = DelayStore::open(&root).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
    fs::remove_dir(root).unwrap();
    Mutex::new(store)
}

fn config(strategy: DelayStrategy) -> HuntConfig {
    let mut config = HuntConfig::default();
    config.target.species = 387;
    config.delays_by_species.insert(
        387,
        HuntDelay {
            strategy,
            window: 5,
            ..HuntDelay::default()
        },
    );
    config
}

#[test]
fn history_outside_the_window_and_ignored_candidates_allocate_nothing() {
    let store = ConfigStore::new(std::env::temp_dir().join("bdsp-delay-unused"));
    let short = history(5, false);
    let long = history(1_000, false);
    let ambiguous = history(1_000, true);
    // 同一有效窗口之前的历史、被跳过的多候选尾部及其时间文本均不应产生额外分配。
    for strategy in [
        DelayStrategy::Fixed,
        DelayStrategy::Last,
        DelayStrategy::Mean,
        DelayStrategy::Median,
        DelayStrategy::Mode,
        DelayStrategy::DenseInterval,
        DelayStrategy::TrimmedMean,
        DelayStrategy::Ema,
    ] {
        let input = config(strategy);
        let freeze = |history| {
            let provider = StoreRoundConfigProvider::new(&store, history);
            measured(|| provider.freeze_first_round(&input).unwrap().delay)
        };
        let expected = freeze(&short);
        assert_eq!(
            expected.0,
            match strategy {
                DelayStrategy::Fixed => 100,
                DelayStrategy::Ema => 73,
                _ => 72,
            }
        );
        assert_eq!(freeze(&long), expected, "{strategy:?} 窗口之外");
        assert_eq!(freeze(&ambiguous), expected, "{strategy:?} 多候选尾部");
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn release_first_round_cost() {
    let store = ConfigStore::new(std::env::temp_dir().join("bdsp-delay-unused"));
    for length in [10, 1_000, 100_000] {
        let samples = history(length, false);
        let provider = StoreRoundConfigProvider::new(&store, &samples);
        for strategy in [
            DelayStrategy::Fixed,
            DelayStrategy::Last,
            DelayStrategy::Mean,
        ] {
            let input = config(strategy);
            let freeze = || {
                black_box(
                    provider
                        .freeze_first_round(black_box(&input))
                        .unwrap()
                        .delay,
                )
            };
            let expected = if strategy == DelayStrategy::Fixed {
                100
            } else {
                72
            };
            assert_eq!(freeze(), expected);
            let (result, bytes) = measured(freeze);
            assert_eq!(result, expected);
            // 预热后分五批，校准迭代次数以保证快速路径的计时精度，报告每次调用中位数。
            let mut repetitions = 1;
            let batch = |n: u32| {
                let start = Instant::now();
                for _ in 0..n {
                    freeze();
                }
                start.elapsed().as_nanos()
            };
            while batch(repetitions) < 5_000_000 {
                repetitions *= 2;
            }
            let mut times = [0u128; 5];
            for time in &mut times {
                *time = batch(repetitions) / u128::from(repetitions);
            }
            times.sort_unstable();
            println!(
                "freeze {length} {strategy:?} n={repetitions} bytes={bytes} ns={} all={times:?}",
                times[2]
            );
        }
    }
}
