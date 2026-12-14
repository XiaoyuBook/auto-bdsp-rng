use crate::{
    Candidate, CandidateTable, FrameSnapshot, Phase, Progress, ReversePanel, RoundFrozen, RoundKey,
    RoundObservation, RoundOutcome, RoundSummary, StopReport, TableSource, TaskKind, TidTable,
    TimelineItem, TimelineKind, TimelineValue,
};
use arc_swap::ArcSwap;
use im::{OrdMap, Vector};
use std::{
    collections::BTreeMap,
    fmt,
    path::Path,
    sync::{Arc, Mutex, mpsc},
};
use table_and_logs::{
    ClipboardText, DelimitedFormat, ExportError, ExportJob, PendingExport, TableRegistry,
    format_clipboard,
};

/// 一个活跃或已结束轮次的不可变视图。索引、表格与图像通过共享引用保留。
#[derive(Clone)]
pub struct RoundSnapshot {
    /// 轮次摘要及冻结参数。
    pub summary: Arc<RoundSummary>,
    /// 最近更新的工作流阶段。
    pub phase: Phase,
    /// 最近进度采样。尚未采样时没有该值。
    pub progress: Option<Progress>,
    /// 最近的反查面板。
    pub reverse: Option<Arc<ReversePanel>>,
    /// 本轮最新候选快照。尚未搜索时没有该值。
    pub candidates: Option<Arc<CandidateTable>>,
    /// 本轮 TID 结果。手动表与本字段完全独立。
    pub tid_rows: Option<Arc<TidTable>>,
    /// 本轮保留的现场锁帧。
    pub frame: Option<Arc<FrameSnapshot>>,
    /// 最终停机报告。未终止整次运行的中间轮没有该值。
    pub stop_report: Option<Arc<StopReport>>,
    timeline: Vector<Arc<TimelineItem>>,
}

impl RoundSnapshot {
    /// 按发布先后迭代本轮时间轴。条目不依赖当前账本是否仍保留该轮。
    pub fn timeline(&self) -> impl ExactSizeIterator<Item = &Arc<TimelineItem>> + '_ {
        self.timeline.iter()
    }
}

/// 运行终态提交事件。摘要、报告和 PNG 与该次提交的轮次记录共享同一份数据。
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerTerminalEvent {
    /// 该次提交的账本水位。可用于窗口重订阅后的事件去重。
    pub seq: u64,
    /// 最终轮次摘要，含结果和冻结参数。
    pub summary: Arc<RoundSummary>,
    /// 完整停机报告。`report.code` 表示规范化停机原因。
    pub report: Arc<StopReport>,
    /// 可选现场 PNG，由上游通知桥接层共享使用。
    pub frame: Option<Arc<FrameSnapshot>>,
}

#[derive(Clone, Copy)]
struct RunMark {
    round: u32,
    kind: TaskKind,
    terminated: bool,
}

type History = OrdMap<RoundKey, Arc<RoundSnapshot>>;

#[derive(Clone, Default)]
struct Version {
    epoch: u64,
    active: Option<Arc<RoundSnapshot>>,
    // SPEC-LOOP：轮间没有活跃轮，清历史还会释放终态。只保留最近启动的运行编号用于界面清理。
    latest_run_id: Option<Arc<str>>,
    history: Arc<History>,
    marks: OrdMap<String, RunMark>,
    timeline_id: u64,
    last_terminal: Option<Arc<LedgerTerminalEvent>>,
}

impl Version {
    fn active_mut(&mut self, key: &RoundKey) -> Result<&mut RoundSnapshot, LedgerError> {
        self.active
            .as_mut()
            .filter(|round| &round.summary.key == key)
            .map(Arc::make_mut)
            .ok_or(LedgerError::InactiveRound)
    }

    fn next_epoch(&mut self) {
        self.epoch = self.epoch.checked_add(1).expect("账本水位耗尽");
    }
}

/// 一次原子读取的会话视图。可以在账本更新期间继续分页、枚举及读取本版本。
#[derive(Clone)]
pub struct LedgerSnapshot(Arc<Version>);

impl LedgerSnapshot {
    /// 当前版本的会话水位，初始为 0，每次成功提交后严格递增。
    pub fn epoch(&self) -> u64 {
        self.0.epoch
    }

    /// 获取此水位的活跃轮。空闲或运行终止后返回 `None`。
    pub fn active(&self) -> Option<&Arc<RoundSnapshot>> {
        self.0.active.as_ref()
    }

    /// 按运行标识和轮号取活跃轮或已结束轮。已清理轮次返回 `None`。
    pub fn round(&self, key: &RoundKey) -> Option<&Arc<RoundSnapshot>> {
        self.active()
            .filter(|round| &round.summary.key == key)
            .or_else(|| self.0.history.get(key))
    }

    /// 按运行标识和轮号排列的已结束轮次。`run_id` 缺省时列出整个会话的历史。
    /// 枚举不持有写锁，结果不会混入更高水位的轮次。
    pub fn history<'a>(
        &'a self,
        run_id: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Arc<RoundSnapshot>> + 'a {
        self.0.history.iter().filter_map(move |(key, round)| {
            run_id.is_none_or(|id| key.run_id == id).then_some(round)
        })
    }

    /// 最近发布的终态。若对应轮次已被清理，返回 `None`。
    /// 可在订阅后读取该值来补齐初始状态。
    pub fn last_terminal(&self) -> Option<&Arc<LedgerTerminalEvent>> {
        self.0.last_terminal.as_ref()
    }
}

/// 账本拒绝的写操作。失败时保留原状态和水位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerError {
    /// 当前仍有活跃轮，需先结束该轮才能启动下一轮。
    AlreadyActive,
    /// 轮号已使用、运行已终止，或后续轮使用了不同任务类别。
    InvalidRoundSequence,
    /// 迟到的消息或错误的键。只允许更新当前活跃轮。
    InactiveRound,
    /// 使用了 `Running` 作为已结束轮次的结果。
    RunningOutcome,
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AlreadyActive => "当前已有活跃轮次",
            Self::InvalidRoundSequence => "运行轮次顺序或类别无效",
            Self::InactiveRound => "该轮次已不再活跃",
            Self::RunningOutcome => "轮次结束时须提供终态结果",
        })
    }
}

impl std::error::Error for LedgerError {}

/// 一个候选分页结果，偏移与原始候选顺序一致。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidatePage {
    /// 本轮候选总数。
    pub total: usize,
    /// 当前页。
    pub rows: Vec<Candidate>,
    /// 要高亮的候选的零起绝对偏移，允许落在本页之外。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_index: Option<usize>,
}

/// 会话级运行账本。读操作原子加载不可变版本，更新在短临界区提交新水位。
/// 历史、候选、报告和现场画面使用同一轮键；完整会话在进程结束后释放。
pub struct RunLedger {
    version: ArcSwap<Version>,
    writers: Mutex<Vec<mpsc::Sender<LedgerTerminalEvent>>>,
    manual_tid: TableRegistry<TidTable>,
}

impl Default for RunLedger {
    fn default() -> Self {
        Self {
            version: ArcSwap::from_pointee(Version::default()),
            writers: Mutex::new(Vec::new()),
            manual_tid: TableRegistry::default(),
        }
    }
}

impl RunLedger {
    /// 建立空会话，水位从 0 开始。
    pub fn new() -> Self {
        Self::default()
    }

    /// 获取当前水位、活跃状态和历史索引的原子快照。读取无需等待运行写锁。
    pub fn snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot(self.version.load_full())
    }

    /// 订阅之后提交的运行终态，每次终止最多发布一条。应持续读取接收端。
    /// 订阅后可读取快照中的最新终态，用 `seq` 丢弃重复事件。
    pub fn subscribe_terminal(&self) -> mpsc::Receiver<LedgerTerminalEvent> {
        let (sender, receiver) = mpsc::channel();
        self.writers.lock().expect("账本写锁中毒").push(sender);
        receiver
    }

    /// 启动一个轮次并冻结参数。时刻使用 Unix epoch 毫秒。
    /// 结束并清理过的轮号不会被复用。同一运行的后续轮号必须递增且类别不变。
    pub fn start_round(
        &self,
        key: RoundKey,
        kind: TaskKind,
        phase: Phase,
        started_at: u64,
        frozen: RoundFrozen,
    ) -> Result<(), LedgerError> {
        self.write(|next| {
            if next.active.is_some() {
                return Err(LedgerError::AlreadyActive);
            }
            if next
                .marks
                .get(&key.run_id)
                .is_some_and(|mark| mark.terminated || key.round <= mark.round || kind != mark.kind)
            {
                return Err(LedgerError::InvalidRoundSequence);
            }
            next.latest_run_id = Some(Arc::from(key.run_id.as_str()));
            next.marks.insert(
                key.run_id.clone(),
                RunMark {
                    round: key.round,
                    kind,
                    terminated: false,
                },
            );
            next.active = Some(Arc::new(RoundSnapshot {
                summary: Arc::new(RoundSummary {
                    key,
                    started_at,
                    ended_at: None,
                    kind,
                    outcome: RoundOutcome::Running,
                    seed0: None,
                    seed1: None,
                    locked_adv: None,
                    frozen,
                    candidate_count: 0,
                    snapshot_id: None,
                    warnings: Vec::new(),
                    actual_delay: None,
                    research_count: 0,
                }),
                phase,
                progress: None,
                reverse: None,
                candidates: None,
                tid_rows: None,
                frame: None,
                stop_report: None,
                timeline: Vector::new(),
            }));
            Ok(())
        })
    }

    /// 更新精确活跃轮的工作流阶段，旧轮消息返回 `InactiveRound`。
    pub fn set_phase(&self, key: &RoundKey, phase: Phase) -> Result<(), LedgerError> {
        self.edit_active(key, |active| active.phase = phase)
    }

    /// 更新精确活跃轮的最新进度；时间及帧数单位见 `Progress`。
    pub fn set_progress(&self, progress: Progress) -> Result<(), LedgerError> {
        let key = progress.key.clone();
        self.edit_active(&key, |active| active.progress = Some(progress))
    }

    /// 更新本轮测量值。所有观测均绑定到 `key`，只修改已提供字段。
    pub fn observe(
        &self,
        key: &RoundKey,
        observation: RoundObservation,
    ) -> Result<(), LedgerError> {
        self.edit_active(key, |active| {
            let summary = Arc::make_mut(&mut active.summary);
            if let Some([first, second]) = observation.seed {
                summary.seed0 = Some(format!("{first:016x}"));
                summary.seed1 = Some(format!("{second:016x}"));
            }
            summary.locked_adv = observation.locked_adv.or(summary.locked_adv);
            summary.actual_delay = observation.actual_delay.or(summary.actual_delay);
            if let Some(count) = observation.research_count {
                summary.research_count = count;
            }
            summary.warnings.extend(observation.warnings);
        })
    }

    /// 向精确活跃轮追加带当前阶段的时间轴条目。`ts` 为 Unix epoch 毫秒。
    /// 返回账本生成的会话内条目标识；迟到条目返回 `InactiveRound`。
    pub fn append_timeline(
        &self,
        key: &RoundKey,
        ts: u64,
        kind: TimelineKind,
        text: String,
        data: BTreeMap<String, TimelineValue>,
    ) -> Result<u64, LedgerError> {
        self.write(|next| {
            let id = next.timeline_id.checked_add(1).expect("时间轴序号耗尽");
            let active = next.active_mut(key)?;
            active.timeline.push_back(Arc::new(TimelineItem {
                id,
                ts,
                key: key.clone(),
                phase: active.phase,
                kind,
                text,
                data,
            }));
            next.timeline_id = id;
            Ok(id)
        })
    }

    /// 提交预先构建的候选表快照，同时更新摘要中的 `snapshotId` 和 `candidateCount`。
    /// 对已结束轮或其他运行返回 `InactiveRound`。
    pub fn set_candidates(
        &self,
        key: &RoundKey,
        snapshot_id: Option<String>,
        table: Arc<CandidateTable>,
    ) -> Result<(), LedgerError> {
        self.edit_active(key, |active| {
            let summary = Arc::make_mut(&mut active.summary);
            summary.candidate_count = table.table().len() as u32;
            summary.snapshot_id = snapshot_id;
            active.candidates = Some(table);
        })
    }

    /// 设置精确活跃轮的最新反查结果。传入 `None` 清除此轮面板。
    pub fn set_reverse(
        &self,
        key: &RoundKey,
        reverse: Option<Arc<ReversePanel>>,
    ) -> Result<(), LedgerError> {
        self.edit_active(key, |active| active.reverse = reverse)
    }

    /// 把现场 PNG 引用放到精确活跃轮。读者和终态事件复用这批字节。
    pub fn preserve_frame(
        &self,
        key: &RoundKey,
        frame: Arc<FrameSnapshot>,
    ) -> Result<(), LedgerError> {
        self.edit_active(key, |active| active.frame = Some(frame))
    }

    /// 登记当前运行轮的 TID 表。表应在锁外生成，登记只转移共享引用。
    pub fn set_tid_rows(&self, key: &RoundKey, table: Arc<TidTable>) -> Result<(), LedgerError> {
        self.edit_active(key, |active| active.tid_rows = Some(table))
    }

    /// 按手动表 ID 登记或替换快照，返回原快照。同名 `run_id` 不受影响。
    pub fn register_manual_tid(
        &self,
        table_id: impl Into<String>,
        table: Arc<TidTable>,
    ) -> Option<Arc<TidTable>> {
        self.manual_tid
            .insert(TableSource::Manual(table_id.into()), table)
    }

    /// 移除指定手动表。历史清理无需调用此接口。
    pub fn remove_manual_tid(&self, table_id: impl Into<String>) -> Option<Arc<TidTable>> {
        self.manual_tid
            .remove(&TableSource::Manual(table_id.into()))
    }

    /// 读取手动或运行 TID 表的共享快照。来源缺失或轮次已删除时返回 `None`。
    pub fn tid_table(&self, source: &TableSource) -> Option<Arc<TidTable>> {
        match source {
            TableSource::Manual(_) => self.manual_tid.get(source),
            TableSource::Round(key) => self.snapshot().round(key)?.tid_rows.clone(),
        }
    }

    /// 结束当前轮并将其移到历史。`ended_at` 为 Unix epoch 毫秒。
    /// 工作流重试或继续循环时调用本接口，只归档本轮，不发布运行终态。
    pub fn finish_round(
        &self,
        key: &RoundKey,
        ended_at: u64,
        outcome: RoundOutcome,
    ) -> Result<Arc<RoundSummary>, LedgerError> {
        self.write(|next| {
            Ok(Self::archive(next, key, ended_at, outcome, None)?
                .summary
                .clone())
        })
    }

    /// 原子提交最终轮、停机报告和已保存的 PNG，随后按序发布一条运行终态。
    /// `ended_at` 为 Unix epoch 毫秒。报告必须属于当前轮，重复或迟到提交返回 `InactiveRound`。
    pub fn finish_run(
        &self,
        ended_at: u64,
        outcome: RoundOutcome,
        report: StopReport,
    ) -> Result<LedgerTerminalEvent, LedgerError> {
        self.write(|next| {
            let report = Arc::new(report);
            let finished =
                Self::archive(next, &report.key, ended_at, outcome, Some(report.clone()))?;
            let mut mark = *next.marks.get(&report.key.run_id).expect("活跃运行已登记");
            mark.terminated = true;
            next.marks.insert(report.key.run_id.clone(), mark);
            let event = LedgerTerminalEvent {
                seq: next.epoch,
                summary: finished.summary.clone(),
                report,
                frame: finished.frame.clone(),
            };
            next.last_terminal = Some(Arc::new(event.clone()));
            Ok(event)
        })
    }

    /// 删除指定的已结束轮次及其候选、TID、时间轴、报告和锁帧。
    /// 活跃轮、其他轮和手动表保持可用。匹配不到历史时返回 `false`，水位不变。
    pub fn clear_round(&self, key: &RoundKey) -> bool {
        let writer = self.writers.lock().expect("账本写锁中毒");
        let current = self.version.load_full();
        if !current.history.contains_key(key) {
            return false;
        }
        let mut next = (*current).clone();
        Arc::make_mut(&mut next.history).remove(key);
        self.publish_clear(next);
        // 大表和锁帧可能是最后一个引用。释放在临界区之外进行。
        drop(writer);
        drop(current);
        true
    }

    /// 清理指定运行的历史，或在缺省时清理整个会话历史，返回实际删除键。
    /// 返回键和删除是同次提交，包含提交前归档且匹配的轮；活跃轮和手动表保持可用。
    pub fn clear_history_keys(&self, run_id: Option<&str>) -> Vec<RoundKey> {
        self.clear_history_with_run(run_id).0
    }

    /// 清理指定运行的已结束轮次，缺省时清理全会话。返回实际删除的轮键和提交时最近启动的运行编号。
    /// 无匹配时不更新水位。并发开轮或归档时，删除范围和编号仍来自同一次写锁内的版本。
    pub fn clear_history_with_run(
        &self,
        run_id: Option<&str>,
    ) -> (Vec<RoundKey>, Option<Arc<str>>) {
        loop {
            let snapshot = self.version.load_full();
            let before = &snapshot.history;
            let removed: Vec<_> = before
                .keys()
                .filter(|key| run_id.is_none_or(|id| key.run_id == id))
                .cloned()
                .collect();
            let mut retained = History::new();
            if run_id.is_some() {
                retained = (**before).clone();
                for key in &removed {
                    retained.remove(key);
                }
            }
            let writer = self.writers.lock().expect("账本写锁中毒");
            let current = self.version.load_full();
            if !Arc::ptr_eq(before, &current.history) {
                drop(writer);
                continue;
            }
            if !removed.is_empty() {
                let mut next = (*current).clone();
                next.history = Arc::new(retained);
                self.publish_clear(next);
            }
            let latest_run_id = current.latest_run_id.clone();
            drop(writer);
            drop(current);
            return (removed, latest_run_id);
        }
    }

    /// 清理历史并返回删除轮次数。需提交水位的调用方使用 `clear_history_keys`。
    pub fn clear_history(&self, run_id: Option<&str>) -> usize {
        self.clear_history_keys(run_id).len()
    }

    /// 按精确轮次返回候选分页。`offset` 从 0 开始，`limit` 为最大行数。
    /// 可同时定位一个候选 `id` 的绝对偏移。已清理或尚无候选时给出空页。
    pub fn candidates(
        &self,
        key: &RoundKey,
        offset: usize,
        limit: usize,
        candidate_id: Option<&str>,
    ) -> CandidatePage {
        let snapshot = self.snapshot();
        let Some(table) = snapshot
            .round(key)
            .and_then(|round| round.candidates.as_ref())
        else {
            return CandidatePage::default();
        };
        CandidatePage {
            total: table.table().len(),
            rows: table.table().page(offset, limit),
            found_index: candidate_id.and_then(|id| table.find_id(id)),
        }
    }

    /// 用本轮候选生成剪贴板 TSV 文本。若指定标识，只复制该行。
    /// 已清理、无表或找不到行时返回 `Ok(None)`。超出 UTF-8 字节上限时返回错误。
    pub fn copy_candidates(
        &self,
        key: &RoundKey,
        candidate_id: Option<&str>,
        max_bytes: usize,
    ) -> Result<Option<ClipboardText>, ExportError> {
        let snapshot = self.snapshot();
        let Some(table) = snapshot
            .round(key)
            .and_then(|round| round.candidates.as_ref())
        else {
            return Ok(None);
        };
        let Some(rows) = candidate_selection(table, candidate_id) else {
            return Ok(None);
        };
        format_clipboard(DelimitedFormat::Tsv, &CANDIDATE_HEADERS, rows, max_bytes).map(Some)
    }

    /// 从同轮候选快照准备 CSV/TSV 导出。来源不存在或候选标识无匹配时返回 `Ok(None)`。
    /// 返回的 `PendingExport` 已进入 `Saving`，之后清理记录不会影响 `commit`。
    pub fn prepare_candidate_export(
        &self,
        key: &RoundKey,
        candidate_id: Option<&str>,
        job: ExportJob,
        path: impl AsRef<Path>,
        format: DelimitedFormat,
    ) -> Result<Option<PendingExport>, ExportError> {
        let snapshot = self.snapshot();
        let Some(table) = snapshot
            .round(key)
            .and_then(|round| round.candidates.as_ref())
        else {
            return Ok(None);
        };
        let Some(rows) = candidate_selection(table, candidate_id) else {
            return Ok(None);
        };
        job.prepare_guarded(path, format, &CANDIDATE_HEADERS, rows, |permit| {
            let _writer = self.writers.lock().expect("账本写锁中毒");
            let current = self.snapshot();
            if current
                .round(key)
                .and_then(|round| round.candidates.as_ref())
                .is_some_and(|registered| Arc::ptr_eq(table, registered))
            {
                permit.begin();
            }
        })
        .map(Some)
    }

    /// 从手动表或精确运行轮生成剪贴板 TSV，可限定单个 Adv（单位为帧）。
    /// 已清理、无表或找不到行时返回 `Ok(None)`。超出 UTF-8 字节上限时返回错误。
    pub fn copy_tid(
        &self,
        source: &TableSource,
        adv: Option<u64>,
        max_bytes: usize,
    ) -> Result<Option<ClipboardText>, ExportError> {
        let Some(table) = self.tid_table(source) else {
            return Ok(None);
        };
        let Some(rows) = tid_selection(&table, adv) else {
            return Ok(None);
        };
        format_clipboard(DelimitedFormat::Tsv, &TID_HEADERS, rows, max_bytes).map(Some)
    }

    /// 从手动表或精确运行轮准备 CSV/TSV 导出，可限定单个 Adv（单位为帧）。
    /// 来源已删除或不可用时返回 `Ok(None)`，不会打开或替换目标文件。
    /// 成功结果可以在清理历史之后提交，使用准备阶段已经写出的临时文件。
    pub fn prepare_tid_export(
        &self,
        source: &TableSource,
        adv: Option<u64>,
        job: ExportJob,
        path: impl AsRef<Path>,
        format: DelimitedFormat,
    ) -> Result<Option<PendingExport>, ExportError> {
        let Some(table) = self.tid_table(source) else {
            return Ok(None);
        };
        let Some(rows) = tid_selection(&table, adv) else {
            return Ok(None);
        };
        match source {
            TableSource::Manual(_) => job.prepare(path, format, &TID_HEADERS, rows),
            TableSource::Round(key) => {
                job.prepare_guarded(path, format, &TID_HEADERS, rows, |permit| {
                    let _writer = self.writers.lock().expect("账本写锁中毒");
                    let current = self.snapshot();
                    if current
                        .round(key)
                        .and_then(|round| round.tid_rows.as_ref())
                        .is_some_and(|registered| Arc::ptr_eq(&table, registered))
                    {
                        permit.begin();
                    }
                })
            }
        }
        .map(Some)
    }

    fn edit_active(
        &self,
        key: &RoundKey,
        edit: impl FnOnce(&mut RoundSnapshot),
    ) -> Result<(), LedgerError> {
        self.write(|next| {
            edit(next.active_mut(key)?);
            Ok(())
        })
    }

    fn write<R>(
        &self,
        edit: impl FnOnce(&mut Version) -> Result<R, LedgerError>,
    ) -> Result<R, LedgerError> {
        let mut writers = self.writers.lock().expect("账本写锁中毒");
        let current = self.version.load_full();
        let mut next = (*current).clone();
        next.next_epoch();
        let result = edit(&mut next)?;
        let terminal = next
            .last_terminal
            .clone()
            .filter(|event| event.seq == next.epoch);
        self.version.store(Arc::new(next));
        if let Some(event) = terminal {
            // channel::send 不等待接收者，持锁发送使事件顺序与水位一致。
            writers.retain(|sender| sender.send((*event).clone()).is_ok());
        }
        drop(writers);
        drop(current);
        Ok(result)
    }

    fn archive(
        next: &mut Version,
        key: &RoundKey,
        ended_at: u64,
        outcome: RoundOutcome,
        report: Option<Arc<StopReport>>,
    ) -> Result<Arc<RoundSnapshot>, LedgerError> {
        if outcome == RoundOutcome::Running {
            return Err(LedgerError::RunningOutcome);
        }
        let active = next.active_mut(key)?;
        let summary = Arc::make_mut(&mut active.summary);
        summary.ended_at = Some(ended_at);
        summary.outcome = outcome;
        active.stop_report = report;
        let finished = next.active.take().expect("活跃轮已校验");
        Arc::make_mut(&mut next.history).insert(key.clone(), finished.clone());
        Ok(finished)
    }

    fn publish_clear(&self, mut next: Version) {
        if next
            .last_terminal
            .as_ref()
            .is_some_and(|event| !next.history.contains_key(&event.report.key))
        {
            next.last_terminal = None;
        }
        next.next_epoch();
        self.version.store(Arc::new(next));
    }
}

const CANDIDATE_HEADERS: [&str; 12] = [
    "ID", "Adv", "Species", "Shiny", "Nature", "IVs", "Ability", "Gender", "EC", "PID", "Height",
    "Weight",
];
const TID_HEADERS: [&str; 7] = [
    "Adv",
    "TID",
    "SID",
    "TSV",
    "Display",
    "ElapsedMs",
    "ArrivalAt",
];

fn candidate_selection<'a>(
    table: &'a CandidateTable,
    id: Option<&str>,
) -> Option<impl Iterator<Item = [String; 12]> + 'a> {
    let (start, end) = if let Some(id) = id {
        let index = table.find_id(id)?;
        (index, index + 1)
    } else {
        (0, table.table().len())
    };
    Some((start..end).map(|i| {
        let row = table.table().row(i).expect("有效候选行");
        let ivs = row.ivs.map(|value| value.to_string()).join("/");
        [
            row.id.into(),
            row.adv.to_string(),
            row.species.to_string(),
            format!("{:?}", row.shiny),
            row.nature.into(),
            ivs,
            row.ability.to_string(),
            format!("{:?}", row.gender),
            row.ec.into(),
            row.pid.into(),
            row.height.to_string(),
            row.weight.to_string(),
        ]
    }))
}

fn tid_selection(
    table: &TidTable,
    adv: Option<u64>,
) -> Option<impl Iterator<Item = [String; 7]> + '_> {
    let (start, end) = if let Some(adv) = adv {
        let index = (0..table.len()).find(|&i| {
            table
                .physical_index(i)
                .is_some_and(|physical| table.columns().adv_at(physical) == Some(adv))
        })?;
        (index, index + 1)
    } else {
        (0, table.len())
    };
    Some((start..end).map(|i| {
        let row = table.row(i).expect("有效 TID 行");
        [
            row.adv.to_string(),
            row.tid.to_string(),
            row.sid.to_string(),
            row.tsv.to_string(),
            format!("{:06}", row.display),
            row.elapsed_ms.map_or_else(String::new, |ms| ms.to_string()),
            row.arrival_at.map_or_else(String::new, |ms| ms.to_string()),
        ]
    }))
}
