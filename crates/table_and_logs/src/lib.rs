//! 分页表格、结构化日志与导出基础设施。

#![forbid(unsafe_code)]

mod export;
mod logs;
mod table;

pub use export::*;
pub use logs::*;
pub use table::*;

/// 结构化日志的严重级别，供读取者筛选。顺序从调试到错误。
#[derive(
    Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}
