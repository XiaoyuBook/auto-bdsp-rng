//! 火红／叶绿自动流程：由方案生成 2.0 运行工程，并在通用脚本运行时中执行。
//!
//! 流程逻辑沿用原版 frlg-auto-rng 的 2.0 ECS 脚本包（由用户安装，不随仓库分发），
//! 本模块负责写入参数、组装工程和解析脚本输出；原版流程不变，只在野生闪光策略与目标出闪预校准处
//! 按已审计的锚点插入本应用自己的判断（见 [`shiny_policy`] 与 [`precalibration`]）。

#![forbid(unsafe_code)]

/// 摘要的小写十六进制（指纹、清单与预校准共用）。
pub(crate) fn hex(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 文字 UTF-8 字节的 SHA-256，小写十六进制。
pub(crate) fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(text.as_bytes()))
}

pub mod json;
pub mod package;
pub mod precalibration;
pub mod project;
pub mod shiny_policy;
pub mod supervisor;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
