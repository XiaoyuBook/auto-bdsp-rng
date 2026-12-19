//! 火红／叶绿（第三世代 GBA，Switch 移植版）的纯数学随机数计算。
//!
//! 本库移植 Ten Lines 的 FRLG 搜索与初始 Seed 定位规则，按冻结的
//! `frlg-auto-rng` 参考实现逐项对拍：LCRNG 步进与跳跃、按个体值反推 Seed、
//! 定点／野生／游走的目标搜索、初始 Seed 距离表、Switch 启动 Seed 表，
//! 以及启动设置与 2.0 脚本 Seed 模式的换算。
//! 不依赖工作区内的其他模块，也不含设备、脚本或界面概念。

#![forbid(unsafe_code)]

pub mod data;
pub mod initial_seed;
pub mod ivs;
pub mod lcrng;
pub mod planner;
pub mod pokemon;
pub mod reverse;
pub mod search;
pub mod seed_mode;
pub mod seed_table;
pub mod stats;
pub mod target;

pub use ivs::Ivs;
pub use reverse::Method;
pub use search::{EncounterSlot, SearchError, SearchState, SearcherFilter, WildInfo};
