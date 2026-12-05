//! 像素处理、模板匹配与文字识别算子。

#![forbid(unsafe_code)]

pub mod image_label;
pub mod ocr;
pub mod pixel;
pub mod template;

/// 标签匹配得分，兼容范围 `0..=100`。单位是评分点，不是原始 NCC 系数。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct LabelScore(u8);

impl LabelScore {
    /// 超过 100 时返回 `None`，不静默截断。
    pub fn new(points: u8) -> Option<Self> {
        (points <= 100).then_some(Self(points))
    }

    /// 返回 `0..=100` 范围内的整数评分点。
    pub fn points(self) -> u8 {
        self.0
    }
}
