use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// 由调用方定义同长的类型化列，热路径可直接按物理行号访问列。
/// 实现应只在 `row` 中组装返回给客户端的少量行。
pub trait ColumnStore {
    /// 分页及遍历时组装出的行类型。
    type Row;

    /// 物理行数。建立快照后必须保持不变。
    fn len(&self) -> usize;

    /// 是否没有物理行。
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 组装一行，`index` 为 `[0, len())` 内的物理行号。
    fn row(&self, index: usize) -> Self::Row;
}

/// 列的排列方向。等值行仍保留原始物理顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    /// 值从小到大。
    Ascending,
    /// 值从大到小。
    Descending,
}

impl SortDirection {
    fn apply(self, ordering: Ordering) -> Ordering {
        match self {
            Self::Ascending => ordering,
            Self::Descending => ordering.reverse(),
        }
    }
}

/// 一个排序字段。比较两个物理行号，比较器应满足全序且直接读列。
pub struct SortKey<C> {
    /// 该字段的升降序。
    pub direction: SortDirection,
    /// 参数为列存储及两个待比较的物理行号。
    pub compare: fn(&C, usize, usize) -> Ordering,
}

/// 行数超出了紧凑排列索引的 32 位容量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooManyRows;

impl std::fmt::Display for TooManyRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("表格行数超出 32 位索引容量")
    }
}

impl std::error::Error for TooManyRows {}

/// 不可变列式快照及其可选行排列。克隆只增加共享引用计数。
/// 原始视图不分配排列数组；排序或过滤仅分配每行 4 字节的索引，不搬运行数据。
pub struct ColumnarTable<C> {
    columns: Arc<C>,
    order: Option<Arc<[u32]>>,
}

impl<C> Clone for ColumnarTable<C> {
    fn clone(&self) -> Self {
        Self {
            columns: Arc::clone(&self.columns),
            order: self.order.clone(),
        }
    }
}

impl<C: ColumnStore> ColumnarTable<C> {
    /// 建立物理顺序视图。超过 `u32::MAX` 行时返回错误。
    pub fn new(columns: C) -> Result<Self, TooManyRows> {
        u32::try_from(columns.len()).map_err(|_| TooManyRows)?;
        Ok(Self {
            columns: Arc::new(columns),
            order: None,
        })
    }

    /// 读取共享列，按物理行号访问。过滤或排序不影响列内容。
    pub fn columns(&self) -> &C {
        &self.columns
    }

    /// 当前视图的行数，过滤后可小于物理总数。
    pub fn len(&self) -> usize {
        self.order
            .as_ref()
            .map_or_else(|| self.columns.len(), |order| order.len())
    }

    /// 当前视图是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 返回一个可见行的物理行号。`offset` 从 0 开始，越界返回 `None`。
    pub fn physical_index(&self, offset: usize) -> Option<usize> {
        match &self.order {
            Some(order) => order.get(offset).map(|&index| index as usize),
            None => (offset < self.columns.len()).then_some(offset),
        }
    }

    /// 返回当前视图指定偏移的行；越界返回 `None`。
    pub fn row(&self, offset: usize) -> Option<C::Row> {
        self.physical_index(offset)
            .map(|index| self.columns.row(index))
    }

    /// 返回零起的分页切片。`limit` 是最大行数，越界或零上限得到空切片。
    /// 只物化本页数据，运行成本与实际返回行数成正比。
    pub fn page(&self, offset: usize, limit: usize) -> Vec<C::Row> {
        (offset..offset.saturating_add(limit).min(self.len()))
            .map(|index| self.row(index).expect("有效分页行"))
            .collect()
    }

    /// 顺序迭代当前视图的行，每次只物化一行，适合流式导出。
    pub fn rows(&self) -> impl ExactSizeIterator<Item = C::Row> + '_ {
        (0..self.len()).map(|index| self.row(index).expect("有效视图行"))
    }

    /// 用物理行号运行谓词，创建保留当前排列的过滤视图。
    pub fn filtered(&self, keep: impl FnMut(&C, usize) -> bool) -> Self {
        let mut keep = keep;
        let order: Vec<u32> = (0..self.len())
            .map(|i| self.physical_index(i).expect("有效视图行"))
            .filter(|&index| keep(&self.columns, index))
            .map(|index| index as u32)
            .collect();
        Self {
            columns: Arc::clone(&self.columns),
            order: Some(order.into()),
        }
    }

    /// 以配置顺序比较各字段，所有字段相同时按原始行号排序。
    /// `keys` 为空时直接克隆当前视图。构建好的排序视图可用于后续所有分页。
    pub fn sorted(&self, keys: &[SortKey<C>]) -> Self {
        if keys.is_empty() {
            return self.clone();
        }
        let mut order: Vec<u32> = match &self.order {
            Some(order) => order.to_vec(),
            None => (0..self.columns.len() as u32).collect(),
        };
        order.sort_unstable_by(|&a, &b| {
            for key in keys {
                let result =
                    key.direction
                        .apply((key.compare)(&self.columns, a as usize, b as usize));
                if result != Ordering::Equal {
                    return result;
                }
            }
            a.cmp(&b)
        });
        Self {
            columns: Arc::clone(&self.columns),
            order: Some(order.into()),
        }
    }

    /// 二分返回排序视图中的首个匹配偏移。比较器对当前视图必须单调，依次给出
    /// `Less`（匹配区之前）、`Equal`（命中键或前缀）、`Greater`（匹配区之后）。
    /// 降序时由比较器反向。无匹配返回 `None`。
    pub fn find_prefix(&self, mut compare: impl FnMut(&C, usize) -> Ordering) -> Option<usize> {
        let offset = self.lower_bound(&mut compare);
        self.physical_index(offset)
            .filter(|&physical| compare(&self.columns, physical).is_eq())
            .map(|_| offset)
    }

    fn lower_bound(&self, mut compare: impl FnMut(&C, usize) -> Ordering) -> usize {
        let mut low = 0;
        let mut high = self.len();
        while low < high {
            let mid = low + (high - low) / 2;
            let physical = self.physical_index(mid).expect("有效二分行");
            if compare(&self.columns, physical).is_lt() {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    }

    /// 二分定位按指定方向排序的首列 UTF-8 字符串前缀，返回可见偏移。
    /// 比较区分大小写。空前缀匹配所有行，空视图返回 `None`。
    pub fn find_text_prefix(
        &self,
        prefix: &str,
        direction: SortDirection,
        field: impl Fn(&C, usize) -> &str,
    ) -> Option<usize> {
        self.find_prefix(|columns, index| {
            let value = field(columns, index);
            if value.starts_with(prefix) {
                Ordering::Equal
            } else {
                direction.apply(value.cmp(prefix))
            }
        })
    }

    /// 在数值排序的首列中查找无符号十进制前缀，返回首个可见偏移。
    /// 每种数字长度对应一个有序区间，分别二分，最多 20 次。空前缀匹配首行。
    /// 数字以无前导零的形式显示。非数字、溢出或不匹配时返回 `None`。
    pub fn find_unsigned_prefix(
        &self,
        prefix: &str,
        direction: SortDirection,
        field: impl Fn(&C, usize) -> u64,
    ) -> Option<usize> {
        if prefix.is_empty() {
            return self.physical_index(0).map(|_| 0);
        }
        if !prefix.bytes().all(|byte| byte.is_ascii_digit())
            || (prefix.len() > 1 && prefix.starts_with('0'))
        {
            return None;
        }
        let number = prefix.parse::<u64>().ok()?;
        if number == 0 {
            return self
                .find_prefix(|columns, index| direction.apply(field(columns, index).cmp(&0)));
        }
        // 在更宽的整数中构造不同位数的区间，覆盖 u64::MAX 所在的不完整末端区间。
        let max = u128::from(u64::MAX);
        let mut low = u128::from(number);
        let mut high = low + 1;
        let mut found = None;
        while low <= max {
            let start = low as u64;
            let end = (high - 1).min(max) as u64;
            let boundary = match direction {
                SortDirection::Ascending => start,
                SortDirection::Descending => end,
            };
            let offset = self.lower_bound(|columns, index| {
                direction.apply(field(columns, index).cmp(&boundary))
            });
            if let Some(index) = self.physical_index(offset)
                && (start..=end).contains(&field(&self.columns, index))
            {
                found = Some(found.map_or(offset, |previous: usize| previous.min(offset)));
            }
            low *= 10;
            high *= 10;
        }
        found
    }
}

/// 精确的运行轮次键，同一个运行中的不同轮次互相独立。
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct RoundKey {
    /// 会话内运行标识。
    pub run_id: String,
    /// 由运行器分配的轮号。
    pub round: u32,
}

impl RoundKey {
    /// 用会话内运行标识和轮号创建精确键。
    pub fn new(run_id: impl Into<String>, round: u32) -> Self {
        Self {
            run_id: run_id.into(),
            round,
        }
    }
}

/// 表来源，手动标识和运行轮次属于不同命名空间。
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TableSource {
    /// 按 `table_id` 查找独立手动表。
    Manual(String),
    /// 按运行标识和轮号查找。
    Round(RoundKey),
}

/// 存储表快照的线程安全注册表。查询可在释放读锁后继续使用共享引用。
pub struct TableRegistry<T> {
    entries: RwLock<HashMap<TableSource, Arc<T>>>,
}

impl<T> Default for TableRegistry<T> {
    fn default() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }
}

impl<T> TableRegistry<T> {
    /// 登记或替换指定来源，返回旧快照。旧分页与导出不会改变内容。
    pub fn insert(&self, source: TableSource, table: Arc<T>) -> Option<Arc<T>> {
        self.entries
            .write()
            .expect("表注册锁中毒")
            .insert(source, table)
    }

    /// 获取当前快照；缺少来源时返回 `None`。
    pub fn get(&self, source: &TableSource) -> Option<Arc<T>> {
        self.entries
            .read()
            .expect("表注册锁中毒")
            .get(source)
            .cloned()
    }

    /// 移除精确来源并返回旧快照；其他来源与现有引用继续有效。
    pub fn remove(&self, source: &TableSource) -> Option<Arc<T>> {
        self.entries.write().expect("表注册锁中毒").remove(source)
    }
}
