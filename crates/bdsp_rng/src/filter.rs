//! 多条件组筛选。六维顺序为 HP、攻击、防御、特攻、特防、速度。

use crate::generator::StaticRow;
use serde::{Deserialize, Serialize};

/// 闪光条件，默认不限制闪光状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShinyFilter {
    /// 普通或任意闪光。
    #[default]
    Any,
    /// 仅普通。
    None,
    /// 仅星闪。
    Star,
    /// 仅方闪。
    Square,
    /// 星闪或方闪。
    Either,
}

impl ShinyFilter {
    // SPEC-21：逐帧预筛和完整组匹配共用同一套闪光编码。
    pub(crate) fn matches(self, shiny: u8) -> bool {
        match self {
            Self::Any => true,
            Self::None => shiny == 0,
            Self::Star => shiny == 1,
            Self::Square => shiny == 2,
            Self::Either => (1..=2).contains(&shiny),
        }
    }
}

/// 单个条件组。组内所有已指定的条件必须成立，缺省或空的列表为不限。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TargetFilter {
    /// 闪光条件。
    pub shiny: ShinyFilter,
    /// 可接受的性格索引（0–24）。
    pub natures: Vec<u8>,
    /// 可接受的个性索引（0–29）。
    pub characteristics: Vec<u8>,
    /// 各项 IV 的下界（含），`None` 表示不限。
    pub iv_min: Option<[u8; 6]>,
    /// 各项 IV 的上界（含），`None` 表示不限。
    pub iv_max: Option<[u8; 6]>,
    /// 各项真实能力值的独立下界（含）。
    pub stat_min: [Option<u16>; 6],
    /// 各项真实能力值的独立上界（含）。
    pub stat_max: [Option<u16>; 6],
    /// 身高标量的闭区间，范围为 0–255。
    pub height: Option<[u8; 2]>,
    /// 体重标量的闭区间，范围为 0–255。
    pub weight: Option<[u8; 2]>,
}

impl TargetFilter {
    /// 检查候选的全部条件。若条件有上、下界，则边界值均可命中。
    pub fn matches(&self, row: &StaticRow) -> bool {
        self.shiny.matches(row.shiny)
            && (self.natures.is_empty() || self.natures.contains(&row.nature))
            && (self.characteristics.is_empty()
                || self.characteristics.contains(&row.characteristic))
            && self
                .height
                .is_none_or(|[lo, hi]| (lo..=hi).contains(&row.height))
            && self
                .weight
                .is_none_or(|[lo, hi]| (lo..=hi).contains(&row.weight))
            && (0..6).all(|i| {
                self.iv_min.is_none_or(|min| row.ivs[i] >= min[i])
                    && self.iv_max.is_none_or(|max| row.ivs[i] <= max[i])
                    && self.stat_min[i].is_none_or(|min| row.stats[i] >= min)
                    && self.stat_max[i].is_none_or(|max| row.stats[i] <= max)
            })
    }
}

/// 依输入顺序返回所有命中组的零基索引，重叠组全部保留。
/// 空条件组列表返回空索引列表。
pub fn matching_groups(row: &StaticRow, filters: &[TargetFilter]) -> Vec<usize> {
    filters
        .iter()
        .enumerate()
        .filter_map(|(i, filter)| filter.matches(row).then_some(i))
        .collect()
}
