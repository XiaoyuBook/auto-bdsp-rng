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
            /// 从任意行迭代器逐行收集。底层只保存列数组，不保留原始行对象。
            pub fn from_rows(rows: impl IntoIterator<Item = $row>) -> Self {
                let rows = rows.into_iter();
                let capacity = rows.size_hint().0;
                let mut columns = Self { $($field: Vec::with_capacity(capacity),)+ };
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
    CandidateColumns,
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

/// 保留原始候选顺序，并通过共享的 `u32` 索引二分定位 `Candidate.id`。
/// 查询偏移与分页顺序相同。重复标识时返回最早的物理行。
#[derive(Clone)]
pub struct CandidateTable {
    table: ColumnarTable<CandidateColumns>,
    by_id: ColumnarTable<CandidateColumns>,
}

impl CandidateTable {
    /// 构建列视图和 ID 索引。超过表格行数上限时返回错误。
    /// 应在提交到运行账本前构建，以免百万行索引排序影响进度写入。
    pub fn new(columns: CandidateColumns) -> Result<Self, TooManyRows> {
        let table = ColumnarTable::new(columns)?;
        let by_id = table.sorted(&[SortKey {
            direction: SortDirection::Ascending,
            compare: |cols, a, b| cols.id[a].cmp(&cols.id[b]),
        }]);
        Ok(Self { table, by_id })
    }

    /// 获取未改变顺序的表格快照，可用标准的分页、过滤与迭代接口。
    pub fn table(&self) -> &ColumnarTable<CandidateColumns> {
        &self.table
    }

    /// 精确二分定位候选标识，找不到时返回 `None`。偏移从 0 开始。
    pub fn find_id(&self, id: &str) -> Option<usize> {
        let sorted = self
            .by_id
            .find_prefix(|cols, i| cols.id[i].as_ref().cmp(id))?;
        self.by_id.physical_index(sorted)
    }

    /// 按可选快照和行标识定位。返回原始顺序下第一个匹配偏移。
    pub fn find_row(&self, snapshot_id: Option<&str>, row_id: &str) -> Option<usize> {
        let columns = self.table.columns();
        columns.row_id.iter().enumerate().find_map(|(i, value)| {
            (value.as_deref() == Some(row_id)
                && snapshot_id.is_none_or(|id| columns.snapshot_id[i].as_deref() == Some(id)))
            .then_some(i)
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
