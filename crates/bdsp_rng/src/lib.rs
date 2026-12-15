//! 纯数学 BDSP 随机数计算、时序求解、生成、筛选和整数 Delay 估计。

#![forbid(unsafe_code)]

pub mod blink;
pub mod delay;
pub mod filter;
pub mod generator;
pub mod iv_calc;
pub mod munchlax;
pub mod prng;
pub mod species;

pub use prng::{SeedPair64, SeedState32, Xoroshiro128Plus, Xorshift128};

// 配对基准交替运行顺序，比较完整结果及释放内存均在计时段外。
#[cfg(test)]
fn bench_pair<T: std::fmt::Debug + PartialEq>(
    name: &str,
    reference: impl Fn() -> T,
    current: impl Fn() -> T,
) {
    use std::{hint::black_box, time::Instant};

    let expected = reference();
    assert_eq!(current(), expected);
    let mut samples = [Vec::new(), Vec::new()];
    for i in 0..9 {
        for index in [i % 2, 1 - i % 2] {
            let start = Instant::now();
            let result = black_box(if index == 0 { reference() } else { current() });
            samples[index].push(start.elapsed());
            assert_eq!(result, expected);
        }
    }
    let [mut old, mut new] = samples;
    old.sort_unstable();
    new.sort_unstable();
    println!(
        "{name} n=9 old median={:?} max={:?} new median={:?} max={:?} speedup={:.2}x",
        old[4],
        old[8],
        new[4],
        new[8],
        old[4].as_secs_f64() / new[4].as_secs_f64()
    );
}
