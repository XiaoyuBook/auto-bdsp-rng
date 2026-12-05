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
