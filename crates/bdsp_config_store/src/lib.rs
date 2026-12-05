//! BDSP 本地配置、原始像素模板和跨会话 Delay 校准样本。

mod atomic;
/// OCR、定点、训练家 ID 和桌面偏好配置。
pub mod configs;
/// 按图鉴号和工作模式隔离的 Delay 校准库。
pub mod delay_store;
/// 兼容 Project_Xs 的 Seed 配置与模板编辑。
pub mod seed_config;

use serde::{Deserialize, Serialize};
use std::{fmt, io};

/// 配置读取、验证或提交失败。读取失败和缺失配置由各入口区分。
#[derive(Debug)]
pub enum StoreError {
    /// 文件或注册表操作失败。可使用内部错误类型区分文件缺失和权限问题。
    Io(io::Error),
    /// JSON 语法、字段类型或序列化错误。
    Json(serde_json::Error),
    /// 参数、文件格式或操作状态违反对应配置契约。
    Invalid(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Json(error) => error.fmt(formatter),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

/// 原始视频帧坐标中的矩形，单位为像素。宽或高为零表示空区域。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    /// 距离源画面左边缘的像素数。
    pub x: u32,
    /// 距离源画面上边缘的像素数。
    pub y: u32,
    /// 水平方向的像素数。
    pub w: u32,
    /// 垂直方向的像素数。
    pub h: u32,
}

impl Rect {
    pub(crate) fn fits(self, width: u32, height: u32) -> bool {
        self.w > 0
            && self.h > 0
            && self.x <= width
            && self.y <= height
            && self.w <= width - self.x
            && self.h <= height - self.y
    }

    pub(crate) fn clip(self, width: u32, height: u32) -> Option<Self> {
        let w = self.w.min(width.saturating_sub(self.x));
        let h = self.h.min(height.saturating_sub(self.y));
        (w > 0 && h > 0).then_some(Self { w, h, ..self })
    }
}
