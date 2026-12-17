use std::sync::{Arc, OnceLock};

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

column_rows!(
    /// 供分页、终态高亮与记录导出使用的候选。
    Candidate,
    /// 候选的同长类型化列。只在分页及导出时组装 Candidate。
    CandidateDataColumns,
    id,
    {
        /// 会话内用于高亮定位的候选标识。
        id: Box<str>,
        /// 搜索快照内的可选行标识。
        #[serde(skip_serializing_if = "Option::is_none")]
        row_id: Option<Box<str>>,
        /// 可选的搜索快照标识。
        #[serde(skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<Box<str>>,
        /// 搜索来源。
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<CandidateSource>,
        /// 该候选相对触发时钟是否可达。
        #[serde(skip_serializing_if = "Option::is_none")]
        reachable: Option<bool>,
        /// RNG 推进数，单位为帧。
        adv: u64,
        /// 全国图鉴编号。
        species: u16,
        /// 异色类别。
        shiny: Shiny,
        /// 性格名称。
        nature: Box<str>,
        /// 个性描述。
        #[serde(skip_serializing_if = "Option::is_none")]
        characteristic: Option<Box<str>>,
        /// 个性索引。
        #[serde(skip_serializing_if = "Option::is_none")]
        characteristic_id: Option<u16>,
        /// HP、攻、防、特攻、特防、速六项个体值，取值 0–31。
        ivs: [u8; 6],
        /// 特性索引，取值 0、1 或 2。
        ability: u8,
        /// 性别类别。
        gender: Gender,
        /// 加密常数的十六进制显示值。
        ec: Box<str>,
        /// 个体标识的十六进制显示值。
        pid: Box<str>,
        /// 身高标量，取值 0–255。
        height: u8,
        /// 体重标量，取值 0–255。
        weight: u8,
        /// 可选标记，供展示锁定、匹配与同步来源。
        #[serde(skip_serializing_if = "Option::is_none")]
        tags: Option<Box<[CandidateTag]>>,
        /// 同步性格的来源。
        #[serde(skip_serializing_if = "Option::is_none")]
        sync_source: Option<SyncSource>,
        /// 匹配的冻结条件组下标，从 0 开始。
        #[serde(skip_serializing_if = "Option::is_none")]
        matched_groups: Option<Box<[u32]>>,
    }
);

/// 候选的共享静态列与某次搜索快照的可达、锁定状态。
#[derive(Debug, Default)]
pub struct CandidateColumns {
    data: Arc<CandidateDataColumns>,
    search: Option<SearchRowState>,
}

#[derive(Debug)]
struct SearchRowState {
    reachable: Vec<bool>,
    locked: Option<usize>,
    replacement: Option<(usize, usize, Candidate)>,
    // SPEC-21: 同 Seed 的静态列可跨轮复用，页内 ID 和快照仍归属当前轮。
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
        }
    }

    /// 按输入顺序生成静态候选列。
    pub fn from_rows(rows: impl IntoIterator<Item = Candidate>) -> Self {
        Self {
            data: Arc::new(CandidateDataColumns::from_rows(rows)),
            search: None,
        }
    }

    /// 发布前追加候选，保留物理顺序。
    pub fn push(&mut self, row: Candidate) {
        Arc::get_mut(&mut self.data)
            .expect("只能向未共享的候选列追加行")
            .push(row);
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
        Self {
            data: self.data.clone(),
            search: Some(SearchRowState {
                reachable,
                locked,
                replacement,
                round_prefix: format!("{}:", scope.1),
                origin_prefix: format!("{}:", scope.0),
                snapshot_id: scope.2.into(),
            }),
        }
    }

    /// 根据快照行号定位静态列，或直接取入表的溢出候选。
    fn source(&self, index: usize) -> (usize, Option<&Candidate>) {
        let Some((removed, inserted, row)) =
            self.search.as_ref().and_then(|s| s.replacement.as_ref())
        else {
            return (index, None);
        };
        if index == *inserted {
            return (index, Some(row));
        }
        let index = index - usize::from(index > *inserted);
        (index + usize::from(index >= *removed), None)
    }

    fn id(&self, index: usize) -> &str {
        let (index, replacement) = self.source(index);
        replacement.map_or_else(|| self.data.id[index].as_ref(), |row| row.id.as_ref())
    }
}

impl ColumnStore for CandidateColumns {
    type Row = Candidate;

    fn len(&self) -> usize {
        self.data.len()
    }

    fn row(&self, index: usize) -> Candidate {
        let (base, replacement) = self.source(index);
        let mut row = replacement.cloned().unwrap_or_else(|| self.data.row(base));
        if let Some(state) = &self.search {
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
        // SPEC-07: ID 索引在按 ID 查询时才排序，避免发键前排序大表。
        let columns = self.table.columns();
        let stored_id;
        let id = if let Some(state) = &columns.search {
            let suffix = id.strip_prefix(&state.round_prefix)?;
            if state.round_prefix == state.origin_prefix {
                id
            } else {
                stored_id = format!("{}{suffix}", state.origin_prefix);
                &stored_id
            }
        } else {
            id
        };
        let by_id = self.by_id.get_or_init(|| {
            self.table.sorted(&[SortKey {
                direction: SortDirection::Ascending,
                compare: |cols, a, b| cols.id(a).cmp(cols.id(b)),
            }])
        });
        let sorted = by_id.find_prefix(|cols, i| cols.id(i).cmp(id))?;
        by_id.physical_index(sorted)
    }

    /// 按可选快照和行标识定位。返回原始顺序下第一个匹配偏移。
    pub fn find_row(&self, snapshot_id: Option<&str>, row_id: &str) -> Option<usize> {
        let columns = self.table.columns();
        if let Some(state) = &columns.search {
            // SPEC-21: 行标识与当前轮候选 ID 相同，定位时核对当前快照。
            return snapshot_id
                .is_none_or(|id| id == state.snapshot_id.as_ref())
                .then(|| self.find_id(row_id))
                .flatten();
        }
        (0..columns.len()).find(|&i| {
            let (index, replacement) = columns.source(i);
            let (row, snapshot) = replacement.map_or_else(
                || {
                    (
                        &columns.data.row_id[index],
                        &columns.data.snapshot_id[index],
                    )
                },
                |row| (&row.row_id, &row.snapshot_id),
            );
            row.as_deref() == Some(row_id)
                && snapshot_id.is_none_or(|id| snapshot.as_deref() == Some(id))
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
