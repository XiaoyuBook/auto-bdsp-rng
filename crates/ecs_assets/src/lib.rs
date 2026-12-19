//! 脚本文档、标签与多编码文件的资产边界。

#![forbid(unsafe_code)]

mod label;
mod repository;
mod text;

pub use label::{ImageLabel, LabelRect};
pub use repository::{
    ScriptBundle, ScriptRepository, atomic_write_bytes, atomic_write_text, import_path, is_link,
    validate_asset_path,
};
pub use text::{LineEnding, ScriptParameter, TextDocument, TextEncoding, closes, strip_comment};

/// 脚本原始文档的位置。`file` 是脚本包内路径，`line` 从 1 开始。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ScriptLocation {
    pub file: String,
    pub line: u32,
}
