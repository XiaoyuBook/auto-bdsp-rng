use crate::{LogLevel, RoundKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{File, OpenOptions},
    io::{self, BufWriter, Write},
    path::Path,
    sync::{Arc, Mutex},
};

/// 待发布的结构化诊断。简述适合列表，细节供展开查看。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogMessage {
    /// 事件发生的 Unix epoch 毫秒，由调用方采样。
    pub ts: u64,
    /// 严重级别。
    pub level: LogLevel,
    /// 来源标识，由各调用方约定。
    pub source: String,
    /// 可直接展示的一行摘要。
    pub summary: String,
    /// 结构化诊断上下文。没有上下文时传空映射。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, Value>,
    /// 原始诊断值。应由调用方先脱敏。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_details: Option<Value>,
    /// 可选运行标识；有标识但无轮号时属于运行级日志。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// 可选轮号；只有存在运行标识时才保留。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
}

impl LogMessage {
    /// 构造一条无关联、只有摘要的诊断。`ts` 为 Unix epoch 毫秒。
    pub fn new(
        ts: u64,
        level: LogLevel,
        source: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            ts,
            level,
            source: source.into(),
            summary: summary.into(),
            context: BTreeMap::new(),
            raw_details: None,
            run_id: None,
            round: None,
        }
    }

    /// 把本消息绑定到精确运行轮次，覆盖原关联标签。
    pub fn with_round(mut self, key: &RoundKey) -> Self {
        self.run_id = Some(key.run_id.clone());
        self.round = Some(key.round);
        self
    }
}

/// 一条已发布日志。`log_seq` 在同一个会话中从 1 严格递增。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// 会话游标，不依赖系统时钟是否回拨。
    pub log_seq: u64,
    /// 完整结构化诊断内容，序列化时与游标同层。
    #[serde(flatten)]
    pub message: LogMessage,
}

/// 查询采用 AND 语义。游标之外的过滤字段均为精确匹配或文本包含匹配。
#[derive(Clone, Copy, Debug, Default)]
pub struct LogQuery<'a> {
    /// 只返回大于此游标的内容。`None` 从当前保留窗口开头读取。
    pub since_seq: Option<u64>,
    /// 只匹配运行标识完全相同的行。
    pub run_id: Option<&'a str>,
    /// 只匹配轮号完全相同的行。与 `run_id` 一起使用可查精确轮次。
    pub round: Option<u32>,
    /// 匹配摘要、来源、上下文及原始细节，使用 Unicode 小写比较。
    pub keyword: Option<&'a str>,
    /// 只匹配指定级别。
    pub level: Option<LogLevel>,
    /// 只匹配不低于此级别的日志。
    pub min_level: Option<LogLevel>,
    /// 来源白名单。`None` 匹配所有来源，空切片不匹配任何来源。
    pub sources: Option<&'a [&'a str]>,
}

/// 游标已落在环形窗口之外。读取方可用当前窗口重新同步。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogGap {
    /// 已丢弃游标之后的一些记录。
    Evicted,
    /// 游标比当前会话的最高水位还大，可能来自上一个会话。
    Ahead,
}

/// 同一个日志水位下的结果。匹配项按序号升序返回。
#[derive(Debug)]
pub struct LogPage {
    /// 共享的日志条目。离开环形窗口后，已有引用仍有效。
    pub entries: Vec<Arc<LogEntry>>,
    /// 当前保留的最小序号；空窗口时没有该值。
    pub oldest_seq: Option<u64>,
    /// 本次读取的全局水位，作为同一过滤条件下一次请求的游标。
    pub latest_seq: u64,
    /// 若有缺口，本次返回当前窗口内匹配项，供读取方替换旧视图。
    pub gap: Option<LogGap>,
}

/// 发布后返回的内存条目及可选持久化错误。
#[derive(Debug)]
pub struct LogPublish {
    /// 已分配游标并写入环形窗口的条目。
    pub entry: Arc<LogEntry>,
    /// 本次磁盘写入的错误。出现错误后关闭当前文件写入端，内存发布继续。
    pub persistence_error: Option<io::Error>,
}

/// 线程安全的有界日志总线。只保留最近 `capacity` 条内存日志。
/// 可选的独立会话文件以 UTF-8 JSON Lines 保存，窗口淘汰不影响磁盘内容。
#[derive(Debug)]
pub struct LogHub {
    capacity: usize,
    state: Mutex<LogState>,
}

#[derive(Debug, Default)]
struct LogState {
    latest_seq: u64,
    window: VecDeque<Arc<LogEntry>>,
    file: Option<BufWriter<File>>,
}

impl LogHub {
    /// 创建纯内存总线。`capacity = 0` 只维护水位，不保留条目。
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(LogState::default()),
        }
    }

    /// 创建新的独立会话文件，避免截断既有日志。父目录需已存在。
    /// 打开失败时直接返回 I/O 错误，由调用方决定是否改用纯内存总线。
    pub fn open_session(capacity: usize, path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            capacity,
            state: Mutex::new(LogState {
                file: Some(BufWriter::new(file)),
                ..LogState::default()
            }),
        })
    }

    /// 按获取顺序分配会话序号并发布。磁盘缓冲追加与内存发布使用同一顺序。
    /// 文件写入有误时，当前条目仍会进入内存总线，同时回传 I/O 错误。
    pub fn publish(&self, mut message: LogMessage) -> LogPublish {
        if message.run_id.is_none() {
            message.round = None;
        }
        let mut state = self.state.lock().expect("日志锁中毒");
        state.latest_seq = state.latest_seq.checked_add(1).expect("日志序号耗尽");
        let entry = Arc::new(LogEntry {
            log_seq: state.latest_seq,
            message,
        });
        if self.capacity > 0 {
            if state.window.len() == self.capacity {
                state.window.pop_front();
            }
            state.window.push_back(entry.clone());
        }
        let persistence_error = state.file.as_mut().and_then(|file| {
            let result = serde_json::to_writer(&mut *file, entry.as_ref())
                .map_err(io::Error::from)
                .and_then(|()| file.write_all(b"\n"));
            result.err()
        });
        if persistence_error.is_some() {
            // 写入失败后不要重试可能已经部分写入的缓冲区。
            state.file.take().map(BufWriter::into_parts);
        }
        LogPublish {
            entry,
            persistence_error,
        }
    }

    /// 查询保留窗口。只在复制共享引用和水位时持锁，关键词筛选在锁外执行。
    /// 游标超过保留边界时返回相应缺口，并重新从当前窗口开头读取。
    pub fn query(&self, query: LogQuery<'_>) -> LogPage {
        let mut page = {
            let state = self.state.lock().expect("日志锁中毒");
            let oldest_seq = state.window.front().map(|entry| entry.log_seq);
            let gap = query.since_seq.and_then(|seq| {
                if seq > state.latest_seq {
                    Some(LogGap::Ahead)
                } else if oldest_seq.map_or(seq < state.latest_seq, |oldest| seq < oldest - 1) {
                    Some(LogGap::Evicted)
                } else {
                    None
                }
            });
            let skip = match (gap, query.since_seq, oldest_seq) {
                (None, Some(seq), Some(oldest)) if seq >= oldest => (seq - oldest + 1) as usize,
                _ => 0,
            };
            LogPage {
                entries: state.window.iter().skip(skip).cloned().collect(),
                oldest_seq,
                latest_seq: state.latest_seq,
                gap,
            }
        };
        let keyword = query
            .keyword
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase);
        page.entries.retain(|entry| {
            let message = &entry.message;
            query
                .run_id
                .is_none_or(|id| message.run_id.as_deref() == Some(id))
                && query.round.is_none_or(|round| message.round == Some(round))
                && query.level.is_none_or(|level| message.level == level)
                && query.min_level.is_none_or(|level| message.level >= level)
                && query
                    .sources
                    .is_none_or(|sources| sources.contains(&message.source.as_str()))
                && keyword.as_ref().is_none_or(|word| {
                    message.summary.to_lowercase().contains(word)
                        || message.source.to_lowercase().contains(word)
                        || message.context.iter().any(|(key, value)| {
                            key.to_lowercase().contains(word) || contains(value, word)
                        })
                        || message
                            .raw_details
                            .as_ref()
                            .is_some_and(|value| contains(value, word))
                })
        });
        page
    }

    /// 将截至调用时已发布的会话日志写出并执行 `sync_all`。
    /// 无磁盘输出或写入端已关闭时是空操作。失败返回 I/O 错误，可再次刷新。
    pub fn flush(&self) -> io::Result<()> {
        let mut state = self.state.lock().expect("日志锁中毒");
        if let Some(file) = state.file.as_mut() {
            file.flush()?;
            file.get_ref().sync_all()?;
        }
        Ok(())
    }
}

fn contains(value: &Value, keyword: &str) -> bool {
    match value {
        Value::String(text) => text.to_lowercase().contains(keyword),
        Value::Array(values) => values.iter().any(|value| contains(value, keyword)),
        Value::Object(entries) => entries
            .iter()
            .any(|(key, value)| key.to_lowercase().contains(keyword) || contains(value, keyword)),
        scalar => scalar.to_string().contains(keyword),
    }
}
