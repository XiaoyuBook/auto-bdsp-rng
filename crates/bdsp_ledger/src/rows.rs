use std::{
    collections::HashMap,
    fmt::Write as _,
    num::NonZeroU32,
    sync::{Arc, OnceLock},
};

use serde::{Deserialize, Serialize};
use table_and_logs::{ColumnStore, ColumnarTable, SortDirection, SortKey, TooManyRows};

macro_rules! column_rows {
    (
        $(#[$row_doc:meta])* $row:ident,
        $(#[$columns_doc:meta])* $columns:ident,
        $first:ident,
        { $($(#[$field_doc:meta])* $field:ident: $ty:ty),+ $(,)? }
    ) => {
        $(#[$row_doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $row {
            $($(#[$field_doc])* pub $field: $ty,)+
        }

        $(#[$columns_doc])*
        #[derive(Debug, Default)]
        pub struct $columns { $($field: Vec<$ty>,)+ }

        impl $columns {
            /// 按预期行数预分配各列容量。
            pub fn with_capacity(capacity: usize) -> Self {
                Self { $($field: Vec::with_capacity(capacity),)+ }
            }

            /// 从任意行迭代器逐行收集。底层只保存列数组，不保留原始行对象。
            pub fn from_rows(rows: impl IntoIterator<Item = $row>) -> Self {
                let rows = rows.into_iter();
                let mut columns = Self::with_capacity(rows.size_hint().0);
                for row in rows {
                    columns.push(row);
                }
                columns
            }

            /// 为每列追加同一物理行，保留输入顺序。
            pub fn push(&mut self, row: $row) {
                $(self.$field.push(row.$field);)+
            }
        }

        impl ColumnStore for $columns {
            type Row = $row;

            fn len(&self) -> usize {
                self.$first.len()
            }

            fn row(&self, index: usize) -> Self::Row {
                $row { $($field: self.$field[index].clone(),)+ }
            }
        }
    };
}

/// 候选来自哪类搜索。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CandidateSource {
    Normal,
    Sync,
    Reverse,
}

/// 候选的异色类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Shiny {
    None,
    Star,
    Square,
}

/// 候选的性别类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Gender {
    Male,
    Female,
    Genderless,
}

/// 相对现场用途的候选标记。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CandidateTag {
    Locked,
    Matched,
    Unique,
    Synced,
}

/// 候选是否同步性格。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncSource {
    Sync,
    NoSync,
}

/// 供分页、终态高亮与记录导出使用的候选。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// 会话内用于高亮定位的候选标识。
    pub id: Box<str>,
    /// 搜索快照内的可选行标识。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_id: Option<Box<str>>,
    /// 可选的搜索快照标识。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<Box<str>>,
    /// 搜索来源。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<CandidateSource>,
    /// 该候选相对触发时钟是否可达。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    /// RNG 推进数，单位为帧。
    pub adv: u64,
    /// 全国图鉴编号。
    pub species: u16,
    /// 异色类别。
    pub shiny: Shiny,
    /// 性格名称。
    pub nature: Box<str>,
    /// 个性描述。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characteristic: Option<Box<str>>,
    /// 个性索引。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characteristic_id: Option<u16>,
    /// HP、攻、防、特攻、特防、速六项个体值，取值 0–31。
    pub ivs: [u8; 6],
    /// 特性索引，取值 0、1 或 2。
    pub ability: u8,
    /// 性别类别。
    pub gender: Gender,
    /// 加密常数的十六进制显示值。
    pub ec: Box<str>,
    /// 个体标识的十六进制显示值。
    pub pid: Box<str>,
    /// 身高标量，取值 0–255。
    pub height: u8,
    /// 体重标量，取值 0–255。
    pub weight: u8,
    /// 可选标记，供展示锁定、匹配与同步来源。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Box<[CandidateTag]>>,
    /// 同步性格的来源。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_source: Option<SyncSource>,
    /// 匹配的冻结条件组下标，从 0 开始。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_groups: Option<Box<[u32]>>,
}

/// 搜索结果的紧凑单行输入，按值传入数值字段，避免建列时提前格式化字符串。
#[derive(Clone, Copy, Debug)]
pub struct SearchCandidateRow<'a> {
    /// 搜索所属轮次。
    pub round: u32,
    /// 是否由同步性格队首生成。
    pub synced: bool,
    /// 可选的搜索快照标识。
    pub snapshot_id: Option<&'a str>,
    /// 搜索来源。
    pub source: Option<CandidateSource>,
    /// 该候选相对触发时钟是否可达。
    pub reachable: Option<bool>,
    /// RNG 推进数，单位为帧。
    pub adv: u64,
    /// 全国图鉴编号。
    pub species: u16,
    /// 异色类别。
    pub shiny: Shiny,
    /// 性格名称。
    pub nature: &'a str,
    /// 个性描述。
    pub characteristic: Option<&'a str>,
    /// 个性索引。
    pub characteristic_id: Option<u16>,
    /// HP、攻、防、特攻、特防、速六项个体值，取值 0–31。
    pub ivs: [u8; 6],
    /// 特性索引，取值 0、1 或 2。
    pub ability: u8,
    /// 性别类别。
    pub gender: Gender,
    /// 加密常数原始值，物化时按 8 位大写十六进制格式化。
    pub ec: u32,
    /// 个体标识原始值，物化时按 8 位大写十六进制格式化。
    pub pid: u32,
    /// 身高标量，取值 0–255。
    pub height: u8,
    /// 体重标量，取值 0–255。
    pub weight: u8,
    /// 可选标记切片。
    pub tags: Option<&'a [CandidateTag]>,
    /// 同步性格的来源。
    pub sync_source: Option<SyncSource>,
}

impl SearchCandidateRow<'_> {
    /// 物化为完整 `Candidate`，与写入列后再调用 `row()` 得到的字段一致。
    pub fn into_candidate(
        self,
        matched_groups: Option<impl IntoIterator<Item = u32>>,
    ) -> Candidate {
        let id = format_search_id(self.round, self.adv, self.synced);
        let id_box: Box<str> = id.into_boxed_str();
        Candidate {
            row_id: Some(id_box.clone()),
            id: id_box,
            snapshot_id: self.snapshot_id.map(Into::into),
            source: self.source,
            reachable: self.reachable,
            adv: self.adv,
            species: self.species,
            shiny: self.shiny,
            nature: self.nature.into(),
            characteristic: self.characteristic.map(Into::into),
            characteristic_id: self.characteristic_id,
            ivs: self.ivs,
            ability: self.ability,
            gender: self.gender,
            ec: format_hex_u32(self.ec),
            pid: format_hex_u32(self.pid),
            height: self.height,
            weight: self.weight,
            tags: self.tags.map(Into::into),
            sync_source: self.sync_source,
            matched_groups: matched_groups.map(|iter| iter.into_iter().collect()),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum StoredId {
    /// 标准搜索行：`{round}:{adv}`（普通）或 `{round}:{adv}:sync`（同步），且 `row_id == Some(id)`。
    Search { round: u32, synced: bool },
    /// 非常规标识或 `row_id` 与 `id` 不同的行，指向 `raw_ids` 下标。
    Raw(u32),
}

/// 栈上格式化搜索行 ID（最大 36 字节：`u32` + `:` + `u64` + `:sync`），避免比较时堆分配。
struct StackId {
    buf: [u8; 40],
    len: usize,
}

impl StackId {
    fn search(round: u32, adv: u64, synced: bool) -> Self {
        let mut buf = [0u8; 40];
        let len = write_search_id(&mut buf, round, adv, synced);
        Self { buf, len }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).expect("ASCII 搜索 ID 必为合法 UTF-8")
    }
}

enum IdRef<'a> {
    Borrowed(&'a str),
    Stack(StackId),
    Owned(String),
}

impl IdRef<'_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Stack(stack) => stack.as_str(),
            Self::Owned(s) => s.as_str(),
        }
    }
}

fn write_search_id(buf: &mut [u8; 40], round: u32, adv: u64, synced: bool) -> usize {
    struct SliceWriter<'a> {
        buf: &'a mut [u8],
        pos: usize,
    }
    impl std::fmt::Write for SliceWriter<'_> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let bytes = s.as_bytes();
            let end = self.pos + bytes.len();
            self.buf[self.pos..end].copy_from_slice(bytes);
            self.pos = end;
            Ok(())
        }
    }
    let mut writer = SliceWriter { buf, pos: 0 };
    if synced {
        let _ = write!(writer, "{round}:{adv}:sync");
    } else {
        let _ = write!(writer, "{round}:{adv}");
    }
    writer.pos
}

fn format_search_id(round: u32, adv: u64, synced: bool) -> String {
    let stack = StackId::search(round, adv, synced);
    stack.as_str().to_owned()
}

fn format_hex_u32(value: u32) -> Box<str> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut buf = [0u8; 8];
    for (i, slot) in buf.iter_mut().enumerate() {
        let shift = (7 - i) * 4;
        *slot = HEX[((value >> shift) & 0xF) as usize];
    }
    std::str::from_utf8(&buf)
        .expect("十六进制 ASCII 必为合法 UTF-8")
        .into()
}

fn parse_canonical_u32(s: &str) -> Option<u32> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse().ok()
}

fn parse_canonical_u64(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse().ok()
}

/// 仅当文本可由 `format_search_id(round, adv, synced)` 逐字节往返时返回 `(round, adv, synced)`。
fn parse_search_id(id: &str) -> Option<(u32, u64, bool)> {
    let (body, synced) = match id.strip_suffix(":sync") {
        Some(rest) => (rest, true),
        None => (id, false),
    };
    let (round_str, adv_str) = body.split_once(':')?;
    let round = parse_canonical_u32(round_str)?;
    let adv = parse_canonical_u64(adv_str)?;
    Some((round, adv, synced))
}

/// 仅当文本可由 `format_search_id(round, adv, synced)` 逐字节往返且 Adv 匹配时返回 `(round, synced)`。
fn parse_search_id_for_adv(id: &str, adv: u64) -> Option<(u32, bool)> {
    let (round, parsed_adv, synced) = parse_search_id(id)?;
    (parsed_adv == adv).then_some((round, synced))
}

/// 仅当文本恰好为 8 位大写十六进制（可由 `format_hex_u32` 逐字节往返）时返回 `u32`。
fn parse_upper_hex8(s: &str) -> Option<u32> {
    if s.len() != 8 {
        return None;
    }
    let mut value = 0u32;
    for byte in s.bytes() {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        value = (value << 4) | u32::from(digit);
    }
    Some(value)
}

/// 性格、个性等低基数字段的小型去重池；小规模用 64 槽直映缓存加速命中，超出阈值切到哈希索引。
#[derive(Debug, Clone)]
struct StringPool {
    values: Vec<Arc<str>>,
    /// 直映缓存：按字符串哈希低 6 位记录 `values` 下标 + 1，0 表示空槽。
    cache: [u32; 64],
    index: Option<HashMap<Arc<str>, u32>>,
}

impl Default for StringPool {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            cache: [0; 64],
            index: None,
        }
    }
}

impl StringPool {
    const HASH_THRESHOLD: usize = 64;

    #[inline]
    fn slot(value: &str) -> usize {
        let mut h = 2166136261u32;
        for &b in value.as_bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(16777619);
        }
        (h as usize) & 63
    }

    fn intern(&mut self, value: &str) -> u32 {
        let slot = Self::slot(value);
        let cached = self.cache[slot];
        if cached != 0 {
            let id = cached - 1;
            let known = &self.values[id as usize];
            if known.len() == value.len() && known.as_ref() == value {
                return id;
            }
        }
        if let Some(index) = &self.index {
            if let Some(&id) = index.get(value) {
                self.cache[slot] = id + 1;
                return id;
            }
        } else if let Some(pos) = self
            .values
            .iter()
            .position(|known| known.len() == value.len() && known.as_ref() == value)
        {
            let id = pos as u32;
            self.cache[slot] = id + 1;
            return id;
        }
        if self.values.is_empty() {
            // 覆盖 25 种性格与 30 种个性，首插一次预留避免后续扩容搬移。
            self.values.reserve_exact(32);
        }
        let id = u32::try_from(self.values.len()).expect("字符串去重池超出 u32 容量");
        let shared: Arc<str> = Arc::from(value);
        self.values.push(Arc::clone(&shared));
        self.cache[slot] = id + 1;
        if let Some(index) = &mut self.index {
            index.insert(shared, id);
        } else if self.values.len() > Self::HASH_THRESHOLD {
            let mut map = HashMap::with_capacity(self.values.len() * 2);
            for (i, item) in self.values.iter().enumerate() {
                map.insert(Arc::clone(item), i as u32);
            }
            self.index = Some(map);
        }
        id
    }

    fn get(&self, id: u32) -> &str {
        self.values[id as usize].as_ref()
    }
}

/// 8 位大写十六进制 `u32` 紧凑列；非常规原文本回退至稀疏原文本表，按物理行号升序存放。
#[derive(Debug, Default, Clone)]
struct HexU32Column {
    values: Vec<u32>,
    raw: Vec<(u32, Box<str>)>,
}

impl HexU32Column {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            raw: Vec::new(),
        }
    }

    fn push_u32(&mut self, value: u32) {
        self.values.push(value);
    }

    fn push_str(&mut self, value: Box<str>) {
        if let Some(parsed) = parse_upper_hex8(&value) {
            self.values.push(parsed);
        } else {
            let row = u32::try_from(self.values.len()).expect("候选行数超出 u32 容量");
            self.values.push(0);
            if self.raw.is_empty() {
                self.raw.reserve(32);
            }
            self.raw.push((row, value));
        }
    }

    fn get(&self, index: usize) -> Box<str> {
        if !self.raw.is_empty()
            && let Ok(pos) = self.raw.binary_search_by_key(&(index as u32), |&(i, _)| i)
        {
            return self.raw[pos].1.clone();
        }
        format_hex_u32(self.values[index])
    }
}

/// 拉平的 `matched_groups` 列，区分 `None`、`Some([])` 与非空匹配组。
#[derive(Debug, Default, Clone)]
struct MatchedGroupsColumn {
    values: Vec<u32>,
    offsets: Vec<u32>,
    present: Vec<bool>,
}

impl MatchedGroupsColumn {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
            offsets: Vec::with_capacity(capacity),
            present: Vec::with_capacity(capacity),
        }
    }

    fn push_iter(&mut self, groups: Option<impl IntoIterator<Item = u32>>) {
        let start = u32::try_from(self.values.len()).expect("匹配组总数超出 u32 容量");
        self.offsets.push(start);
        match groups {
            Some(iter) => {
                self.present.push(true);
                self.values.extend(iter);
            }
            None => {
                self.present.push(false);
            }
        }
    }

    fn get(&self, index: usize) -> Option<Box<[u32]>> {
        if !self.present[index] {
            return None;
        }
        let start = self.offsets[index] as usize;
        let end = self
            .offsets
            .get(index + 1)
            .map_or(self.values.len(), |&next| next as usize);
        Some(self.values[start..end].into())
    }
}

/// 稀疏标记列；绝大多数搜索静态行无标记时不占堆内存。
#[derive(Debug, Default, Clone)]
struct SparseTagsColumn {
    raw: Vec<(u32, Box<[CandidateTag]>)>,
}

impl SparseTagsColumn {
    fn push(&mut self, row_index: usize, tags: Option<Box<[CandidateTag]>>) {
        if let Some(tags) = tags {
            if self.raw.is_empty() {
                self.raw.reserve(32);
            }
            self.raw.push((
                u32::try_from(row_index).expect("候选行数超出 u32 容量"),
                tags,
            ));
        }
    }

    fn get(&self, index: usize) -> Option<Box<[CandidateTag]>> {
        if self.raw.is_empty() {
            return None;
        }
        self.raw
            .binary_search_by_key(&(index as u32), |&(i, _)| i)
            .ok()
            .map(|pos| self.raw[pos].1.clone())
    }
}

/// 候选的同长紧凑类型化列。建列时不提前格式化字符串，只在分页及导出时组装 `Candidate`。
#[derive(Debug, Default, Clone)]
pub struct CandidateDataColumns {
    id: Vec<StoredId>,
    raw_ids: Vec<(Box<str>, Option<Box<str>>)>,
    /// 只要出现非标准搜索 ID 或 `adv` 降序即置真，用于判断是否可走 `find_id` 数值二分快路径。
    has_unsorted_or_raw_id: bool,
    snapshot_id: Vec<Option<NonZeroU32>>,
    /// 相邻相同的 `snapshot_id` 共享同一份 `Arc<str>`，避免每行原子引用计数与堆分配。
    snapshots: Vec<Arc<str>>,
    source: Vec<Option<CandidateSource>>,
    reachable: Vec<Option<bool>>,
    adv: Vec<u64>,
    species: Vec<u16>,
    shiny: Vec<Shiny>,
    nature: Vec<u32>,
    natures: StringPool,
    characteristic: Vec<Option<NonZeroU32>>,
    characteristics: StringPool,
    characteristic_id: Vec<Option<u16>>,
    ivs: Vec<[u8; 6]>,
    ability: Vec<u8>,
    gender: Vec<Gender>,
    ec: HexU32Column,
    pid: HexU32Column,
    height: Vec<u8>,
    weight: Vec<u8>,
    tags: SparseTagsColumn,
    sync_source: Vec<Option<SyncSource>>,
    matched_groups: MatchedGroupsColumn,
}

impl CandidateDataColumns {
    /// 按预期行数预分配各列容量。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            id: Vec::with_capacity(capacity),
            raw_ids: Vec::new(),
            has_unsorted_or_raw_id: false,
            snapshot_id: Vec::with_capacity(capacity),
            snapshots: Vec::new(),
            source: Vec::with_capacity(capacity),
            reachable: Vec::with_capacity(capacity),
            adv: Vec::with_capacity(capacity),
            species: Vec::with_capacity(capacity),
            shiny: Vec::with_capacity(capacity),
            nature: Vec::with_capacity(capacity),
            natures: StringPool::default(),
            characteristic: Vec::with_capacity(capacity),
            characteristics: StringPool::default(),
            characteristic_id: Vec::with_capacity(capacity),
            ivs: Vec::with_capacity(capacity),
            ability: Vec::with_capacity(capacity),
            gender: Vec::with_capacity(capacity),
            ec: HexU32Column::with_capacity(capacity),
            pid: HexU32Column::with_capacity(capacity),
            height: Vec::with_capacity(capacity),
            weight: Vec::with_capacity(capacity),
            tags: SparseTagsColumn::default(),
            sync_source: Vec::with_capacity(capacity),
            matched_groups: MatchedGroupsColumn::with_capacity(capacity),
        }
    }

    /// 从任意行迭代器逐行收集。底层只保存紧凑列，不保留原始行对象。
    pub fn from_rows(rows: impl IntoIterator<Item = Candidate>) -> Self {
        let rows = rows.into_iter();
        let mut columns = Self::with_capacity(rows.size_hint().0);
        for row in rows {
            columns.push(row);
        }
        columns
    }

    fn push_snapshot_id(&mut self, snapshot: Option<&str>) {
        let index = snapshot.map(|s| {
            if let Some(Some(prev_idx)) = self.snapshot_id.last()
                && self.snapshots[(prev_idx.get() - 1) as usize].as_ref() == s
            {
                return *prev_idx;
            }
            if self.snapshots.is_empty() {
                self.snapshots.reserve(4);
            }
            let idx = u32::try_from(self.snapshots.len()).expect("快照 ID 数量超出 u32 容量");
            self.snapshots.push(Arc::from(s));
            NonZeroU32::new(idx + 1).expect("非零下标")
        });
        self.snapshot_id.push(index);
    }

    /// 按数值字段追加标准搜索候选，不执行任何字符串格式化。
    pub fn push_search_row(
        &mut self,
        row: SearchCandidateRow<'_>,
        matched_groups: Option<impl IntoIterator<Item = u32>>,
    ) {
        let row_index = self.id.len();
        if self.adv.last().is_some_and(|&prev| row.adv < prev) {
            self.has_unsorted_or_raw_id = true;
        }
        self.id.push(StoredId::Search {
            round: row.round,
            synced: row.synced,
        });
        self.push_snapshot_id(row.snapshot_id);
        self.source.push(row.source);
        self.reachable.push(row.reachable);
        self.adv.push(row.adv);
        self.species.push(row.species);
        self.shiny.push(row.shiny);
        let nature_id = self.natures.intern(row.nature);
        self.nature.push(nature_id);
        let characteristic_id = row
            .characteristic
            .map(|text| NonZeroU32::new(self.characteristics.intern(text) + 1).expect("非零下标"));
        self.characteristic.push(characteristic_id);
        self.characteristic_id.push(row.characteristic_id);
        self.ivs.push(row.ivs);
        self.ability.push(row.ability);
        self.gender.push(row.gender);
        self.ec.push_u32(row.ec);
        self.pid.push_u32(row.pid);
        self.height.push(row.height);
        self.weight.push(row.weight);
        self.tags.push(row_index, row.tags.map(Into::into));
        self.sync_source.push(row.sync_source);
        self.matched_groups.push_iter(matched_groups);
    }

    /// 为每列追加同一物理行，保留输入顺序，并尽可能以紧凑数值形式存储。
    pub fn push(&mut self, row: Candidate) {
        let row_index = self.id.len();
        let stored_id = if row.row_id.as_deref() == Some(row.id.as_ref())
            && let Some((round, synced)) = parse_search_id_for_adv(&row.id, row.adv)
        {
            if self.adv.last().is_some_and(|&prev| row.adv < prev) {
                self.has_unsorted_or_raw_id = true;
            }
            StoredId::Search { round, synced }
        } else {
            self.has_unsorted_or_raw_id = true;
            if self.raw_ids.is_empty() {
                self.raw_ids.reserve(32);
            }
            let raw_index =
                u32::try_from(self.raw_ids.len()).expect("原始候选 ID 数量超出 u32 容量");
            self.raw_ids.push((row.id, row.row_id));
            StoredId::Raw(raw_index)
        };
        self.id.push(stored_id);
        self.push_snapshot_id(row.snapshot_id.as_deref());
        self.source.push(row.source);
        self.reachable.push(row.reachable);
        self.adv.push(row.adv);
        self.species.push(row.species);
        self.shiny.push(row.shiny);
        let nature_id = self.natures.intern(&row.nature);
        self.nature.push(nature_id);
        let characteristic_id = row.characteristic.as_deref().map(|text| {
            NonZeroU32::new(self.characteristics.intern(text) + 1).expect("非零下标")
        });
        self.characteristic.push(characteristic_id);
        self.characteristic_id.push(row.characteristic_id);
        self.ivs.push(row.ivs);
        self.ability.push(row.ability);
        self.gender.push(row.gender);
        self.ec.push_str(row.ec);
        self.pid.push_str(row.pid);
        self.height.push(row.height);
        self.weight.push(row.weight);
        self.tags.push(row_index, row.tags);
        self.sync_source.push(row.sync_source);
        self.matched_groups
            .push_iter(row.matched_groups.map(|groups| groups.into_vec()));
    }

    fn id_ref(&self, index: usize) -> IdRef<'_> {
        match self.id[index] {
            StoredId::Search { round, synced } => {
                IdRef::Stack(StackId::search(round, self.adv[index], synced))
            }
            StoredId::Raw(raw) => IdRef::Borrowed(self.raw_ids[raw as usize].0.as_ref()),
        }
    }

    fn row_id_eq(&self, index: usize, target: &str) -> bool {
        match self.id[index] {
            StoredId::Search { round, synced } => {
                StackId::search(round, self.adv[index], synced).as_str() == target
            }
            StoredId::Raw(raw) => self.raw_ids[raw as usize].1.as_deref() == Some(target),
        }
    }

    fn snapshot_id_at(&self, index: usize) -> Option<&str> {
        self.snapshot_id[index].map(|id| self.snapshots[(id.get() - 1) as usize].as_ref())
    }
}

impl ColumnStore for CandidateDataColumns {
    type Row = Candidate;

    fn len(&self) -> usize {
        self.id.len()
    }

    fn row(&self, index: usize) -> Self::Row {
        let (id, row_id) = match self.id[index] {
            StoredId::Search { round, synced } => {
                let text: Box<str> = format_search_id(round, self.adv[index], synced).into();
                (text.clone(), Some(text))
            }
            StoredId::Raw(raw) => {
                let (id, row_id) = &self.raw_ids[raw as usize];
                (id.clone(), row_id.clone())
            }
        };
        Candidate {
            id,
            row_id,
            snapshot_id: self.snapshot_id_at(index).map(Into::into),
            source: self.source[index],
            reachable: self.reachable[index],
            adv: self.adv[index],
            species: self.species[index],
            shiny: self.shiny[index],
            nature: self.natures.get(self.nature[index]).into(),
            characteristic: self.characteristic[index]
                .map(|id| self.characteristics.get(id.get() - 1).into()),
            characteristic_id: self.characteristic_id[index],
            ivs: self.ivs[index],
            ability: self.ability[index],
            gender: self.gender[index],
            ec: self.ec.get(index),
            pid: self.pid.get(index),
            height: self.height[index],
            weight: self.weight[index],
            tags: self.tags.get(index),
            sync_source: self.sync_source[index],
            matched_groups: self.matched_groups.get(index),
        }
    }
}

/// 候选的共享静态列与某次搜索快照的可达、锁定状态，以及可选的反查增量追加列。
#[derive(Debug, Default)]
pub struct CandidateColumns {
    data: Arc<CandidateDataColumns>,
    search: Option<Arc<SearchRowState>>,
    /// 反查等增量追加的尾部行；保留原有静态列与搜索视图的共享引用，避免重建整表。
    tail: Option<Arc<CandidateDataColumns>>,
}

#[derive(Debug)]
struct SearchRowState {
    reachable: Vec<bool>,
    locked: Option<usize>,
    replacement: Option<(usize, usize, Candidate)>,
    // SPEC-21: 同 Seed 的静态列可跨轮复用，页内 ID 和快照仍归属当前轮。
    origin_round: u32,
    round: u32,
    round_prefix: String,
    origin_prefix: String,
    snapshot_id: Box<str>,
}

impl CandidateColumns {
    /// 按预期行数预分配未共享的静态候选列。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            data: Arc::new(CandidateDataColumns::with_capacity(capacity)),
            search: None,
            tail: None,
        }
    }

    /// 按输入顺序生成静态候选列。
    pub fn from_rows(rows: impl IntoIterator<Item = Candidate>) -> Self {
        Self {
            data: Arc::new(CandidateDataColumns::from_rows(rows)),
            search: None,
            tail: None,
        }
    }

    /// 发布前追加候选，保留物理顺序。
    pub fn push(&mut self, row: Candidate) {
        debug_assert!(self.search.is_none() && self.tail.is_none());
        Arc::get_mut(&mut self.data)
            .expect("只能向未共享的候选列追加行")
            .push(row);
    }

    /// 发布前按数值字段追加标准搜索候选，不提前格式化字符串。
    pub fn push_search_row(
        &mut self,
        row: SearchCandidateRow<'_>,
        matched_groups: Option<impl IntoIterator<Item = u32>>,
    ) {
        debug_assert!(self.search.is_none() && self.tail.is_none());
        Arc::get_mut(&mut self.data)
            .expect("只能向未共享的候选列追加行")
            .push_search_row(row, matched_groups);
    }

    /// SPEC-19/21: 复用已有静态列与搜索视图状态，仅将新增行写入尾部紧凑列。
    /// 原有快照视图顺序、可达、锁定及替换状态完整保留，不触发前段大表物化或搬移。
    pub fn append_rows(&self, rows: impl IntoIterator<Item = Candidate>) -> Self {
        let mut iter = rows.into_iter();
        let tail = match &self.tail {
            None => {
                let appended = CandidateDataColumns::from_rows(iter);
                if appended.len() == 0 {
                    None
                } else {
                    Some(Arc::new(appended))
                }
            }
            Some(existing) => {
                let Some(first) = iter.next() else {
                    return Self {
                        data: Arc::clone(&self.data),
                        search: self.search.clone(),
                        tail: self.tail.clone(),
                    };
                };
                let mut merged = (**existing).clone();
                merged.push(first);
                for row in iter {
                    merged.push(row);
                }
                Some(Arc::new(merged))
            }
        };
        Self {
            data: Arc::clone(&self.data),
            search: self.search.clone(),
            tail,
        }
    }

    /// SPEC-07 / SPEC-21: 以每轮独立的状态发布共享静态列，既避免重建大表也保留历史快照。
    /// 可达值按静态列行序；可选替换为（删除静态下标、插入快照下标、锁定行）。
    /// `scope` 为（静态列所属轮次、当前轮次、当前快照 ID）；静态行和替换行的 ID 均以所属轮次开头。
    pub fn search_view(
        &self,
        reachable: Vec<bool>,
        locked: Option<usize>,
        replacement: Option<(usize, usize, Candidate)>,
        scope: (u32, u32, &str),
    ) -> Self {
        debug_assert_eq!(self.data.len(), reachable.len());
        debug_assert!(self.tail.is_none());
        Self {
            data: self.data.clone(),
            search: Some(Arc::new(SearchRowState {
                reachable,
                locked,
                replacement,
                origin_round: scope.0,
                round: scope.1,
                round_prefix: format!("{}:", scope.1),
                origin_prefix: format!("{}:", scope.0),
                snapshot_id: scope.2.into(),
            })),
            tail: None,
        }
    }

    /// 根据快照行号定位静态列，或直接取入表的溢出候选。
    fn source(&self, index: usize) -> (usize, Option<&Candidate>) {
        let Some((removed, inserted, row)) =
            self.search.as_deref().and_then(|s| s.replacement.as_ref())
        else {
            return (index, None);
        };
        if index == *inserted {
            return (index, Some(row));
        }
        let index = index - usize::from(index > *inserted);
        (index + usize::from(index >= *removed), None)
    }

    /// 返回与 `ColumnStore::row(index).id` 严格一致的可见候选标识。
    fn effective_id_ref(&self, index: usize) -> IdRef<'_> {
        let base_len = self.data.len();
        if index >= base_len {
            return self
                .tail
                .as_deref()
                .expect("有效尾部行")
                .id_ref(index - base_len);
        }
        let (base, replacement) = self.source(index);
        let Some(state) = self.search.as_deref() else {
            return self.data.id_ref(base);
        };
        if state.round == state.origin_round {
            return replacement.map_or_else(
                || self.data.id_ref(base),
                |row| IdRef::Borrowed(row.id.as_ref()),
            );
        }
        if replacement.is_none()
            && let StoredId::Search { round, synced } = self.data.id[base]
            && round == state.origin_round
        {
            return IdRef::Stack(StackId::search(state.round, self.data.adv[base], synced));
        }
        let raw = replacement.map_or_else(
            || self.data.id_ref(base),
            |row| IdRef::Borrowed(row.id.as_ref()),
        );
        if let Some(suffix) = raw.as_str().strip_prefix(&state.origin_prefix) {
            IdRef::Owned(format!("{}{suffix}", state.round_prefix))
        } else {
            raw
        }
    }

    /// 静态列全为 `StoredId::Search` 且 `adv` 非递减时的 O(log N) 数值定位快路径。
    /// 保留与原逻辑一致的最早物理行语义（综合静态列、替换行与反查尾部）。
    fn find_id_sorted_search(&self, id: &str) -> Option<usize> {
        let base_len = self.data.len();
        let state = self.search.as_deref();
        let replacement = state.and_then(|s| s.replacement.as_ref());

        let mut best: Option<usize> = None;

        // 1. 静态列仅包含规范搜索 ID；无法解析时不可能命中静态列，直接跳过二分。
        if let Some((target_round, target_adv, target_synced)) = parse_search_id(id) {
            let first = self.data.adv.partition_point(|&adv| adv < target_adv);
            let mut base = first;
            while base < base_len && self.data.adv[base] == target_adv {
                if replacement.is_some_and(|&(removed, _, _)| base == removed) {
                    base += 1;
                    continue;
                }
                if let StoredId::Search { round, synced } = self.data.id[base] {
                    let visible_round = match state {
                        Some(s) if round == s.origin_round => s.round,
                        _ => round,
                    };
                    if visible_round == target_round && synced == target_synced {
                        let view_index = match replacement {
                            Some(&(removed, inserted, _)) => {
                                let t = base - usize::from(base > removed);
                                t + usize::from(t >= inserted)
                            }
                            None => base,
                        };
                        best = Some(view_index);
                        // 静态列映射到视图下标严格保序，首个命中即静态段内最早物理行。
                        break;
                    }
                }
                base += 1;
            }
        }

        // 2. 替换行可能位于静态段命中之前或之后，取较小物理下标。
        if let Some(&(_, inserted, _)) = replacement
            && self.effective_id_ref(inserted).as_str() == id
        {
            best = Some(best.map_or(inserted, |prev| prev.min(inserted)));
        }

        if best.is_some() {
            return best;
        }

        // 3. 尾部反查行物理下标均 >= base_len，仅在前段无命中时按顺序检索。
        if let Some(tail) = self.tail.as_deref() {
            for j in 0..tail.len() {
                if tail.id_ref(j).as_str() == id {
                    return Some(base_len + j);
                }
            }
        }
        None
    }
}

impl ColumnStore for CandidateColumns {
    type Row = Candidate;

    fn len(&self) -> usize {
        self.data.len() + self.tail.as_deref().map_or(0, ColumnStore::len)
    }

    fn row(&self, index: usize) -> Candidate {
        let base_len = self.data.len();
        if index >= base_len {
            return self
                .tail
                .as_deref()
                .expect("有效尾部行")
                .row(index - base_len);
        }
        let (base, replacement) = self.source(index);
        let mut row = replacement.cloned().unwrap_or_else(|| self.data.row(base));
        if let Some(state) = self.search.as_deref() {
            if let Some(suffix) = row.id.strip_prefix(&state.origin_prefix) {
                if state.round_prefix != state.origin_prefix {
                    row.id = format!("{}{suffix}", state.round_prefix).into();
                }
                row.row_id = Some(row.id.clone());
                row.snapshot_id = Some(state.snapshot_id.clone());
            }
            row.reachable = Some(replacement.is_some() || state.reachable[base]);
            row.tags = (state.locked == Some(index))
                .then(|| Box::from([CandidateTag::Locked]) as Box<[_]>);
        }
        row
    }
}

/// 保留原始候选顺序，首次按 ID 查找时才建立共享索引。
/// 查询偏移与分页顺序相同。重复标识时返回最早的物理行。
#[derive(Clone)]
pub struct CandidateTable {
    table: ColumnarTable<CandidateColumns>,
    by_id: Arc<OnceLock<ColumnarTable<CandidateColumns>>>,
}

impl CandidateTable {
    /// 冻结候选列。超过表格行数上限时返回错误。
    pub fn new(columns: CandidateColumns) -> Result<Self, TooManyRows> {
        let table = ColumnarTable::new(columns)?;
        Ok(Self {
            table,
            by_id: Arc::new(OnceLock::new()),
        })
    }

    /// 获取未改变顺序的表格快照，可用标准的分页、过滤与迭代接口。
    pub fn table(&self) -> &ColumnarTable<CandidateColumns> {
        &self.table
    }

    /// 精确二分定位候选标识，找不到时返回 `None`。偏移从 0 开始。
    pub fn find_id(&self, id: &str) -> Option<usize> {
        // SPEC-07: 标准搜索列按 Adv 升序存放，优先解析数值 ID 直接在 Adv 列二分，
        // 避免首次查询就对整张 20 万行大表做字符串排序；非搜索列或超大尾部回退原排序索引。
        let columns = self.table.columns();
        const MAX_LINEAR_TAIL: usize = 256;
        if !columns.data.has_unsorted_or_raw_id
            && columns.tail.as_deref().is_none_or(|t| t.len() <= MAX_LINEAR_TAIL)
        {
            return columns.find_id_sorted_search(id);
        }
        let by_id = self.by_id.get_or_init(|| {
            self.table.sorted(&[SortKey {
                direction: SortDirection::Ascending,
                compare: |cols, a, b| {
                    cols.effective_id_ref(a)
                        .as_str()
                        .cmp(cols.effective_id_ref(b).as_str())
                },
            }])
        });
        let sorted = by_id.find_prefix(|cols, i| cols.effective_id_ref(i).as_str().cmp(id))?;
        by_id.physical_index(sorted)
    }

    /// 按可选快照和行标识定位。返回原始顺序下第一个匹配偏移。
    pub fn find_row(&self, snapshot_id: Option<&str>, row_id: &str) -> Option<usize> {
        let columns = self.table.columns();
        let base_len = columns.data.len();
        if let Some(state) = columns.search.as_deref() {
            // SPEC-21: 搜索段的行标识与当前轮候选 ID 相同，定位时核对当前快照；
            // 若存在反查增量尾部，再按物理顺序检索尾部。
            if snapshot_id.is_none_or(|id| id == state.snapshot_id.as_ref())
                && let Some(found) = self.find_id(row_id)
                && found < base_len
            {
                return Some(found);
            }
            if let Some(tail) = columns.tail.as_deref() {
                for j in 0..tail.len() {
                    if tail.row_id_eq(j, row_id)
                        && snapshot_id
                            .is_none_or(|expected| tail.snapshot_id_at(j) == Some(expected))
                    {
                        return Some(base_len + j);
                    }
                }
            }
            return None;
        }
        (0..columns.len()).find(|&i| {
            if i >= base_len {
                let tail = columns.tail.as_deref().expect("有效尾部行");
                let j = i - base_len;
                return tail.row_id_eq(j, row_id)
                    && snapshot_id
                        .is_none_or(|expected| tail.snapshot_id_at(j) == Some(expected));
            }
            columns.data.row_id_eq(i, row_id)
                && snapshot_id
                    .is_none_or(|expected| columns.data.snapshot_id_at(i) == Some(expected))
        })
    }
}

column_rows!(
    /// TID 分页及导出的行。时间无采样时 `elapsedMs` 序列化为 `null`。
    TidRow,
    /// 紧凑的 TID 列存储，供手动表及运行快照共用。
    TidColumns,
    adv,
    {
        /// RNG 推进数，单位为帧。
        adv: u64,
        /// 16 位训练家 ID。
        tid: u16,
        /// 16 位秘密 ID。
        sid: u16,
        /// 训练家的异色值。
        tsv: u16,
        /// 游戏显示的训练家 ID，范围 0–999999。
        display: u32,
        /// 距起点经过的有符号毫秒数。手动表可缺省。
        elapsed_ms: Option<i64>,
        /// 预计到达时间，Unix epoch 毫秒。无时钟模型时缺省。
        #[serde(skip_serializing_if = "Option::is_none")]
        arrival_at: Option<u64>,
    }
);

impl TidColumns {
    /// 返回指定零起物理行的 Adv，单位为帧。越界时返回 `None`。
    pub fn adv_at(&self, index: usize) -> Option<u64> {
        self.adv.get(index).copied()
    }
}

/// TID 表的不可变列式快照，支持按通用视图操作排序和筛选。
pub type TidTable = ColumnarTable<TidColumns>;

/// 可用于 TID 表格排序的字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TidSortKey {
    Adv,
    Tid,
    Sid,
    Tsv,
    Display,
    ElapsedMs,
    ArrivalAt,
}

impl TidSortKey {
    /// 生成指定方向的列比较器。时间缺失按 `None` 小于明确数值处理。
    pub fn key(self, direction: SortDirection) -> SortKey<TidColumns> {
        let compare: fn(&TidColumns, usize, usize) -> _ = match self {
            Self::Adv => |c, a, b| c.adv[a].cmp(&c.adv[b]),
            Self::Tid => |c, a, b| c.tid[a].cmp(&c.tid[b]),
            Self::Sid => |c, a, b| c.sid[a].cmp(&c.sid[b]),
            Self::Tsv => |c, a, b| c.tsv[a].cmp(&c.tsv[b]),
            Self::Display => |c, a, b| c.display[a].cmp(&c.display[b]),
            Self::ElapsedMs => |c, a, b| c.elapsed_ms[a].cmp(&c.elapsed_ms[b]),
            Self::ArrivalAt => |c, a, b| c.arrival_at[a].cmp(&c.arrival_at[b]),
        };
        SortKey { direction, compare }
    }
}
