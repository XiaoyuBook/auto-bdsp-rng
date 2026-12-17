//! 多条件组筛选。六维顺序为 HP、攻击、防御、特攻、特防、速度。

use crate::generator::StaticRow;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;

/// 命中条件组索引的内联容量上限；不超过该数量且索引在 `u16` 范围内时不发生堆分配。
pub const INLINE_MATCHED_GROUPS: usize = 4;

/// 命中条件组的零基索引列表。
///
/// 不超过 `INLINE_MATCHED_GROUPS` 组且索引不超过 `u16::MAX` 时内联存放，超出后自动转为堆上 `Vec`。
#[derive(Clone, Eq)]
pub struct MatchedGroups {
    inner: MatchedGroupsInner,
}

#[derive(Clone, Eq, PartialEq)]
enum MatchedGroupsInner {
    Inline {
        len: u8,
        items: [u16; INLINE_MATCHED_GROUPS],
    },
    Heap(Vec<usize>),
}

impl Default for MatchedGroups {
    fn default() -> Self {
        Self::new()
    }
}

impl MatchedGroups {
    /// 创建空的命中组列表，不发生堆分配。
    pub const fn new() -> Self {
        Self {
            inner: MatchedGroupsInner::Inline {
                len: 0,
                items: [0; INLINE_MATCHED_GROUPS],
            },
        }
    }

    /// 返回命中组数量。
    pub fn len(&self) -> usize {
        match &self.inner {
            MatchedGroupsInner::Inline { len, .. } => usize::from(*len),
            MatchedGroupsInner::Heap(vec) => vec.len(),
        }
    }

    /// 命中组列表是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 按下标读取第 `index` 个命中组编号。
    pub fn get(&self, index: usize) -> Option<usize> {
        match &self.inner {
            MatchedGroupsInner::Inline { len, items } => {
                (index < usize::from(*len)).then(|| usize::from(items[index]))
            }
            MatchedGroupsInner::Heap(vec) => vec.get(index).copied(),
        }
    }

    /// 追加一个命中组编号，超出内联容量或 `u16` 范围时自动切换为堆存储。
    pub fn push(&mut self, group: usize) {
        match &mut self.inner {
            MatchedGroupsInner::Inline { len, items } => {
                let count = usize::from(*len);
                if count < INLINE_MATCHED_GROUPS
                    && let Ok(small) = u16::try_from(group)
                {
                    items[count] = small;
                    *len += 1;
                    return;
                }
                let mut vec = Vec::with_capacity(count + 1);
                vec.extend(items[..count].iter().copied().map(usize::from));
                vec.push(group);
                self.inner = MatchedGroupsInner::Heap(vec);
            }
            MatchedGroupsInner::Heap(vec) => vec.push(group),
        }
    }

    /// 原地保留满足谓词的命中组编号，顺序保持不变。
    pub fn retain(&mut self, mut predicate: impl FnMut(&usize) -> bool) {
        match &mut self.inner {
            MatchedGroupsInner::Inline { len, items } => {
                let count = usize::from(*len);
                let mut write = 0;
                for read in 0..count {
                    let value = usize::from(items[read]);
                    if predicate(&value) {
                        items[write] = items[read];
                        write += 1;
                    }
                }
                *len = write as u8;
            }
            MatchedGroupsInner::Heap(vec) => vec.retain(predicate),
        }
    }

    /// 返回按命中顺序产出 `usize` 的迭代器。
    pub fn iter(&self) -> MatchedGroupsIter<'_> {
        MatchedGroupsIter {
            groups: self,
            index: 0,
            end: self.len(),
        }
    }

    /// 复制为 `Vec<usize>`。
    pub fn to_vec(&self) -> Vec<usize> {
        self.iter().collect()
    }
}

/// `MatchedGroups` 的借用迭代器。
#[derive(Clone)]
pub struct MatchedGroupsIter<'a> {
    groups: &'a MatchedGroups,
    index: usize,
    end: usize,
}

impl Iterator for MatchedGroupsIter<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.end {
            return None;
        }
        let item = self.groups.get(self.index)?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.index;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for MatchedGroupsIter<'_> {}

impl DoubleEndedIterator for MatchedGroupsIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.index >= self.end {
            return None;
        }
        self.end -= 1;
        self.groups.get(self.end)
    }
}

impl<'a> IntoIterator for &'a MatchedGroups {
    type Item = usize;
    type IntoIter = MatchedGroupsIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl FromIterator<usize> for MatchedGroups {
    fn from_iter<T: IntoIterator<Item = usize>>(iter: T) -> Self {
        let mut groups = Self::new();
        for item in iter {
            groups.push(item);
        }
        groups
    }
}

impl From<Vec<usize>> for MatchedGroups {
    fn from(vec: Vec<usize>) -> Self {
        if vec.len() <= INLINE_MATCHED_GROUPS && vec.iter().all(|&v| u16::try_from(v).is_ok()) {
            vec.into_iter().collect()
        } else {
            Self {
                inner: MatchedGroupsInner::Heap(vec),
            }
        }
    }
}

impl fmt::Debug for MatchedGroups {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for MatchedGroups {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl PartialEq<[usize]> for MatchedGroups {
    fn eq(&self, other: &[usize]) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter().copied())
    }
}

impl PartialEq<&[usize]> for MatchedGroups {
    fn eq(&self, other: &&[usize]) -> bool {
        *self == **other
    }
}

impl<const N: usize> PartialEq<[usize; N]> for MatchedGroups {
    fn eq(&self, other: &[usize; N]) -> bool {
        *self == other[..]
    }
}

impl PartialEq<Vec<usize>> for MatchedGroups {
    fn eq(&self, other: &Vec<usize>) -> bool {
        *self == other.as_slice()
    }
}

impl Serialize for MatchedGroups {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for MatchedGroups {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = MatchedGroups;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence of group indices")
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut groups = MatchedGroups::new();
                while let Some(item) = seq.next_element()? {
                    groups.push(item);
                }
                Ok(groups)
            }
        }
        deserializer.deserialize_seq(Visitor)
    }
}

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
    /// 判断闪光编码（0 普通、1 星闪、2 方闪）是否满足本条件。
    // SPEC-21：逐帧预筛、独立表预筛与完整组匹配共用同一套闪光编码。
    pub fn matches(self, shiny: u8) -> bool {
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
    /// 仅包含闪光条件、其余字段均不限。
    pub(crate) fn is_shiny_only(&self) -> bool {
        self.natures.is_empty()
            && self.characteristics.is_empty()
            && self.iv_min.is_none()
            && self.iv_max.is_none()
            && self.stat_min == [None; 6]
            && self.stat_max == [None; 6]
            && self.height.is_none()
            && self.weight.is_none()
    }

    /// 供完整行与轻量键扫描共用的单一条件判定实现。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn matches_parts(
        &self,
        shiny: u8,
        nature: u8,
        characteristic: u8,
        ivs: [u8; 6],
        stats: [u16; 6],
        height: u8,
        weight: u8,
    ) -> bool {
        self.shiny.matches(shiny)
            && (self.natures.is_empty() || self.natures.contains(&nature))
            && (self.characteristics.is_empty() || self.characteristics.contains(&characteristic))
            && self
                .height
                .is_none_or(|[lo, hi]| (lo..=hi).contains(&height))
            && self
                .weight
                .is_none_or(|[lo, hi]| (lo..=hi).contains(&weight))
            && (0..6).all(|i| {
                self.iv_min.is_none_or(|min| ivs[i] >= min[i])
                    && self.iv_max.is_none_or(|max| ivs[i] <= max[i])
                    && self.stat_min[i].is_none_or(|min| stats[i] >= min)
                    && self.stat_max[i].is_none_or(|max| stats[i] <= max)
            })
    }

    /// 检查候选的全部条件。若条件有上、下界，则边界值均可命中。
    pub fn matches(&self, row: &StaticRow) -> bool {
        self.matches_parts(
            row.shiny,
            row.nature,
            row.characteristic,
            row.ivs,
            row.stats,
            row.height,
            row.weight,
        )
    }
}

/// 依输入顺序返回所有命中组的零基索引，重叠组全部保留。
/// 空条件组列表返回空索引列表。
pub fn matching_groups(row: &StaticRow, filters: &[TargetFilter]) -> MatchedGroups {
    let mut matched = MatchedGroups::new();
    for (i, filter) in filters.iter().enumerate() {
        if filter.matches(row) {
            matched.push(i);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prng::{SeedPair64, Xorshift128};

    #[test]
    fn matched_groups_matches_vec_across_inline_boundary_and_retain() {
        // 确认小容器本身不扩大 StaticRow 中的字段体积（与 Vec<usize> 等大）。
        assert_eq!(size_of::<MatchedGroups>(), size_of::<Vec<usize>>());

        let mut rng = Xorshift128::new(SeedPair64(0x5eed_cafe_1234_5678, 0x9876_5432_10fe_dcba));
        // 固定覆盖内联边界 0..=8、32 组与超出 u16::MAX 的大索引。
        let fixed_cases: Vec<Vec<usize>> = vec![
            vec![],
            vec![0],
            vec![0, 1, 2, 3],
            vec![0, 1, 2, 3, 4],
            (0..32).collect(),
            vec![usize::from(u16::MAX), usize::from(u16::MAX) + 1],
            vec![0, usize::from(u16::MAX) + 7],
        ];
        let mut cases = fixed_cases;
        for _ in 0..200 {
            let len = (rng.next_u32() % 12) as usize;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                let raw = rng.next_u32();
                let value = if raw % 17 == 0 {
                    usize::from(u16::MAX) + (raw as usize % 64)
                } else {
                    (raw % 32) as usize
                };
                items.push(value);
            }
            cases.push(items);
        }

        for expected in cases {
            let mut groups = MatchedGroups::new();
            for &item in &expected {
                groups.push(item);
            }
            assert_eq!(groups.len(), expected.len());
            assert_eq!(groups.is_empty(), expected.is_empty());
            assert_eq!(groups, expected);
            assert_eq!(groups.to_vec(), expected);
            assert_eq!(groups.iter().rev().collect::<Vec<_>>(), expected.iter().copied().rev().collect::<Vec<_>>());
            for (i, &val) in expected.iter().enumerate() {
                assert_eq!(groups.get(i), Some(val));
            }
            assert_eq!(groups.get(expected.len()), None);

            // 序列化与反序列化往返保持一致，且与 Vec<usize> JSON 完全等价。
            let json = serde_json::to_string(&groups).unwrap();
            assert_eq!(json, serde_json::to_string(&expected).unwrap());
            let decoded: MatchedGroups = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, groups);

            // 验证 retain 在内联与堆路径下与 Vec::retain 完全一致，包括堆路径删减至 <= 4 后与内联容器的相等性。
            for mask in [0u32, 1, 2, 3, 5, 0x5555_5555, 0xffff_ffff] {
                let mut g = groups.clone();
                let mut v = expected.clone();
                let keep = |&x: &usize| ((mask >> (x % 32)) & 1) != 0;
                g.retain(keep);
                v.retain(keep);
                assert_eq!(g, v);
                assert_eq!(g.len(), v.len());
                assert_eq!(g.is_empty(), v.is_empty());
                let fresh: MatchedGroups = v.iter().copied().collect();
                assert_eq!(g, fresh);
            }
        }
    }

    #[test]
    fn matching_groups_matches_vec_across_random_filters_and_rows() {
        use crate::generator::{Lead, ScanRange, StaticRequest, TrainerProfile, generate_static};
        use crate::species::{GameVersion, encounter};

        let mut rng = Xorshift128::new(SeedPair64(0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff01));
        let req = StaticRequest {
            seed: SeedPair64(0x1234_5678_9abc_def0, 0x1111_1111_2222_2222),
            range: ScanRange {
                initial_adv: 0,
                extra_adv: 127,
                offset: 0,
            },
            encounter: *encounter(493, GameVersion::Bdsp).unwrap(),
            profile: TrainerProfile::default(),
            lead: Lead::None,
        };
        let rows = generate_static(&req, &[], None).unwrap();
        for group_count in [0usize, 1, 3, 4, 5, 8, 12] {
            let filters: Vec<TargetFilter> = (0..group_count)
                .map(|_| TargetFilter {
                    shiny: if rng.next_u32() % 5 == 0 {
                        ShinyFilter::None
                    } else {
                        ShinyFilter::Any
                    },
                    natures: if rng.next_u32() % 3 == 0 {
                        vec![(rng.next_u32() % 25) as u8, (rng.next_u32() % 25) as u8]
                    } else {
                        vec![]
                    },
                    height: if rng.next_u32() % 2 == 0 {
                        Some([0, 200])
                    } else {
                        None
                    },
                    ..TargetFilter::default()
                })
                .collect();
            for row in &rows {
                let expected: Vec<usize> = filters
                    .iter()
                    .enumerate()
                    .filter_map(|(i, f)| f.matches(row).then_some(i))
                    .collect();
                let actual = matching_groups(row, &filters);
                assert_eq!(actual, expected);
            }
        }
    }
}
