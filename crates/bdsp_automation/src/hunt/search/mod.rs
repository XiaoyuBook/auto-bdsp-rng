mod reachability;

use super::{
    HuntRound, Position, Selection,
    candidate::{candidate_row, has_extra_filter, matches_extra, matches_extra_fields, rng_filter, search_candidate_row},
};
use crate::{
    ports::{SearchSnapshotKind, SearchSnapshotWire, WorkflowEvent, WorkflowFailure},
    preflight::has_body_filters,
};
use bdsp_ledger::{CandidateColumns, CandidateSource, CandidateTable, Phase, RoundObservation};
use bdsp_rng::{
    SeedPair64,
    blink::{TimelineClock, project_adv},
    filter::TargetFilter as RngFilter,
    generator::{Lead, ScanRange, StaticRequest, StaticRow, generate_static, generate_static_keys},
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

pub(super) const MAX_CANDIDATES: usize = 200_000;
// SPEC-21: 轻量索引预算至少覆盖 150 万帧双表扫描，限制缓存而非搜索范围。
const MAX_SEARCH_MATCH_KEYS: usize = MAX_CANDIDATES * 16;
pub(super) const SEARCH_CHUNK_FRAMES: u64 = 16_384;

// SPEC-21: 键只保存 Seed 的绝对推进、来源和同步去重信息；完整行由展示列共享。
type SearchKey = (u32, Lead, u32, u32);
type SearchRow = (usize, u64, Lead, Option<u64>);

pub(super) struct SearchBlock {
    // SPEC-21：原表中本块的首行号，复核跨入尾部时不能从第一块开始重新生成。
    pub(super) base: usize,
    pub(super) start: u64,
    pub(super) count: usize,
    pub(super) residues: [Vec<u16>; 2],
}

pub(super) struct SearchBatch {
    pub(super) seed: SeedPair64,
    pub(super) target: bdsp_ledger::HuntTarget,
    origin_round: u32,
    pub(super) last_adv: Option<u64>,
    end: u64,
    pub(super) leads: Vec<(Lead, Vec<RngFilter>)>,
    pub(super) keys: Vec<SearchKey>,
    pub(super) tail: Vec<SearchBlock>,
    columns: CandidateColumns,
    pub(super) display: Vec<SearchRow>,
}

impl SearchBatch {
    fn chunk_end(&self, from: u64) -> u64 {
        self.end.min(from.saturating_add(SEARCH_CHUNK_FRAMES - 1))
    }

    fn match_key(row: &StaticRow, lead: Lead) -> SearchKey {
        (row.advances as u32, lead, row.pid, row.ec)
    }
}

pub(super) struct SearchResult {
    retained: Vec<SearchRow>,
    pub(super) reachable: Vec<bool>,
    first: Option<SearchRow>,
    // 上次已纳入计算的最低候选 Adv（含）。顺延时只扣除新排除的区间。
    after: u64,
    pub(super) raw_count: usize,
    pub(super) reachable_count: usize,
    // SPEC-07/09：只保留本次时钟复核需要的状态。相同来源有冲突才保存重复行位置。
    at: f64,
    current: u64,
    timeline: Option<TimelineClock>,
    blocked_lead: Option<bool>,
    pub(super) blocked_count: usize,
    duplicates: HashMap<SearchIdentity, BTreeSet<usize>>,
    pub(super) preferred: Option<(SearchRow, SearchIdentity)>,
}

// SPEC-09：同来源、同 PID/EC 才互相遮挡。不同队首即使帧和精灵完全相同也分别参与选择。
type SearchIdentity = (bool, u32, u32);

impl HuntRound<'_, '_, '_> {
    pub(super) fn request(&self, seed: SeedPair64, range: ScanRange, lead: Lead) -> StaticRequest {
        let run = &self.runner.frozen;
        StaticRequest {
            seed,
            range,
            encounter: run.encounter,
            // SPEC-32: 普通与同步搜索及反查都读取同一份启动时冻结的玩家档案。
            profile: run.prepared.profile,
            lead,
        }
    }

    #[cfg(test)]
    pub(super) fn search(
        &mut self,
        position: &Position,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
    ) -> Result<(Option<Selection>, usize), WorkflowFailure> {
        let batch = self.prepare_search(position, after_adv)?;
        self.lock_search(position, &batch, after_adv, kind, None)
            .map(|(selection, view)| (selection, view.reachable_count))
    }

    /// 扫描单块 `[from, through]` 闭区间内的全部命中行；双队首时按 Adv 升序线性归并。
    pub(super) fn scan_search_chunk(
        &self,
        position: &Position,
        batch: &SearchBatch,
        from: u64,
        through: u64,
    ) -> Result<Vec<(StaticRow, Lead)>, WorkflowFailure> {
        // SPEC-21: 初扫、补展示和超预算块回放都要及时响应设备异常及取消。
        self.ctx.check()?;
        let range = ScanRange {
            initial_adv: from,
            extra_adv: through - from,
            offset: 0,
        };
        // SPEC-09: 各队首扫描结果各自按 Adv 升序；单队首直接返回，双队首线性归并，
        // 同 Adv 时保持主表（batch.leads[0]）在前。
        match batch.leads.as_slice() {
            [] => Ok(Vec::new()),
            [(lead, filters)] => self.scan_lead_chunk(position.seed, range, *lead, filters),
            [(first_lead, first_filters), rest @ ..] => {
                let mut chunk = self.scan_lead_chunk(
                    position.seed,
                    range,
                    *first_lead,
                    first_filters,
                )?;
                for (lead, filters) in rest {
                    let secondary = self.scan_lead_chunk(position.seed, range, *lead, filters)?;
                    chunk = merge_sorted_by_adv(chunk, secondary, |(row, _)| row.advances);
                }
                Ok(chunk)
            }
        }
    }

    pub(super) fn begin_search_snapshot(&mut self) {
        // SPEC-21: 每轮发布自己的快照，底层行可与上一轮共享。
        self.search_count += 1;
        self.parent_snapshot_id = self.snapshot_id.replace(format!(
            "{}:{}:{}",
            self.key.run_id, self.key.round, self.search_count
        ));
    }

    pub(super) fn prepare_search(
        &mut self,
        position: &Position,
        after_adv: Option<u64>,
    ) -> Result<SearchBatch, WorkflowFailure> {
        self.phase(Phase::Search, "搜索目标候选")?;
        self.begin_search_snapshot();
        let run = &self.runner.frozen;
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let filters = target
            .groups
            .iter()
            .map(rng_filter)
            .collect::<Result<Vec<_>, _>>()?;
        // SPEC-21: 配置为 Seed 的绝对上限，校正推进仅影响筛选视图。
        let end = u64::from(run.config.range);
        let leads = if let Some(Lead::Synchronize(nature)) = run.sync_lead {
            // SPEC-09: 单表只使用当前队首；体型筛选才查另一表，同步表覆盖性格筛选。
            let mut sync_filters = filters.clone();
            for filter in &mut sync_filters {
                filter.natures = vec![nature];
            }
            let normal = (Lead::None, filters);
            let sync = (Lead::Synchronize(nature), sync_filters);
            let (primary, secondary) = if self.sync_active {
                (sync, normal)
            } else {
                (normal, sync)
            };
            let mut leads = vec![primary];
            if has_body_filters(target) {
                leads.push(secondary);
            }
            leads
        } else {
            vec![(Lead::None, filters)]
        };
        let snapshot_id = self.snapshot_id.as_deref().expect("已准备搜索快照");
        let mut batch = SearchBatch {
            seed: position.seed,
            target: target.clone(),
            origin_round: self.key.round,
            last_adv: None,
            end,
            leads,
            keys: Vec::new(),
            tail: Vec::new(),
            columns: CandidateColumns::default(),
            display: Vec::new(),
        };
        // SPEC-21: 预记正常及过场线性步长，校正切时钟后仍可用原尾块摘要。
        let steps = if run.recipe.is_managed() || run.sync_lead.is_some() {
            [None, None]
        } else {
            [
                Some(usize::from(run.prepared.seed.npc) + 1),
                run.prepared
                    .transition
                    .as_ref()
                    .filter(|t| t.npc != run.prepared.seed.npc)
                    .map(|t| usize::from(t.npc) + 1),
            ]
        };
        let mut rows = Vec::new();
        let mut from = 0;
        loop {
            let to = batch.chunk_end(from);
            // SPEC-21: 展示名额满后改走轻量键扫描，跳过未用到的抽取、个性与能力值计算。
            if rows.len() < MAX_CANDIDATES {
                let chunk = self.scan_search_chunk(position, &batch, from, to)?;
                record_search_keys(
                    &mut batch,
                    steps,
                    from,
                    chunk
                        .iter()
                        .map(|(row, lead)| SearchBatch::match_key(row, *lead)),
                );
                if batch.tail.is_empty() {
                    rows.extend(
                        chunk
                            .into_iter()
                            .take(MAX_CANDIDATES - rows.len())
                            .map(|(row, _)| row),
                    );
                }
            } else {
                let keys = self.scan_search_keys_chunk(position, &batch, from, to)?;
                record_search_keys(&mut batch, steps, from, keys.into_iter());
            }
            if to == end {
                break;
            }
            from = to + 1;
        }
        // SPEC-07: 先整理候选展示行；字符串分配等工作结束后才重新采样并发布锁定。
        let now_sec = self.ctx.now_sec();
        let result = self.search_result(position, &batch, after_adv, now_sec, true)?;
        let mut extra_rows = Vec::new().into_iter();
        let mut extra_end = None;
        // SPEC-21：展示名额先由前缀填满，后续只替换。保留行按原行号严格递增，
        // 原行号不会小于目标槽，向前交换不会覆盖后面仍要读取的候选。
        for (slot, &(index, adv, lead, _)) in result.retained.iter().enumerate() {
            if index < rows.len() {
                if slot != index {
                    rows.swap(slot, index);
                }
            } else {
                // SPEC-21: 展示优先保留可达行，只补生成含这些行的小块。
                if extra_end.is_none_or(|end| adv > end) {
                    extra_rows = self
                        .scan_search_chunk(position, &batch, adv, batch.chunk_end(adv))?
                        .into_iter();
                    extra_end = Some(batch.chunk_end(adv));
                }
                (rows[slot], _) = extra_rows
                    .find(|(row, source)| row.advances == adv && *source == lead)
                    .ok_or_else(|| WorkflowFailure::script("定点搜索未能重建展示候选"))?;
            }
        }
        drop(extra_rows);
        batch.display = result.retained;
        // 已知准确行数，按展示顺序分块并行建列，并在每块转换后立即释放该帧的命中组数组。
        batch.columns =
            build_candidate_columns(&mut rows, &batch.display, self.key.round, snapshot_id);
        drop(rows);
        Ok(batch)
    }

    // SPEC-06/21：从绝对 Adv 二分定位，沿原表顺序访问闭区间。访客返回 false 即停止，
    // 过预算的候选只重建相交小块，行号始终为两表合并后的原始序号。
    fn visit_search_keys(
        &self,
        position: &Position,
        batch: &SearchBatch,
        from: u64,
        to: u64,
        mut visit: impl FnMut(usize, SearchKey) -> Result<bool, WorkflowFailure>,
    ) -> Result<(), WorkflowFailure> {
        if from > to || from > batch.end {
            return Ok(());
        }
        let first = batch.keys.partition_point(|k| u64::from(k.0) < from);
        for (i, &key) in batch.keys.iter().enumerate().skip(first) {
            if (i - first).is_multiple_of(SEARCH_CHUNK_FRAMES as usize) {
                self.ctx.check()?;
            }
            if u64::from(key.0) > to || !visit(i, key)? {
                return Ok(());
            }
        }
        let first = batch
            .tail
            .partition_point(|b| batch.chunk_end(b.start) < from);
        for block in &batch.tail[first..] {
            if block.start > to {
                break;
            }
            if block.count == 0 {
                self.ctx.check()?;
                continue;
            }
            for (i, key) in self
                .scan_search_keys_chunk(
                    position,
                    batch,
                    block.start,
                    to.min(batch.chunk_end(block.start)),
                )?
                .into_iter()
                .enumerate()
            {
                let adv = u64::from(key.0);
                if adv > to {
                    return Ok(());
                }
                if adv >= from && !visit(block.base + i, key)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    pub(super) fn lock_search(
        &mut self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        kind: SearchSnapshotKind,
        resume: Option<SearchResult>,
    ) -> Result<(Option<Selection>, SearchResult), WorkflowFailure> {
        let snapshot_id = self.snapshot_id.as_ref().expect("已准备搜索快照");
        self.ctx.check()?;
        let mut result = if let Some(mut view) = resume {
            // SPEC-07/31：末段错过后不能再优先旧锁。保持逐条锁定、报错过和原有熔断口径。
            view.preferred = None;
            let now = self.ctx.now_sec();
            let current = project_adv(&position.anchor, now)
                .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
            self.advance_search_clock(position, batch, after_adv, &mut view, now, current)?;
            view
        } else {
            self.search_result(position, batch, after_adv, self.ctx.now_sec(), false)?
        };
        // SPEC-07/21：展示外只补锁定的那一帧。时钟变化但仍锁同一行时复用静态内容，
        // 每次按新的可达标记重新选择展示位置，不能为同一行反复生成一整块而错过首键。
        let mut restored: Option<(usize, StaticRow)> = None;
        let (locked, table) = loop {
            let mut replacement = None;
            let locked = result
                .locked()
                .map(|(index, adv, lead, _)| -> Result<_, WorkflowFailure> {
                    match batch.display.binary_search_by_key(&index, |row| row.0) {
                        Ok(slot) => Ok(slot),
                        Err(slot) => {
                            let row = match &restored {
                                Some((saved, row)) if *saved == index => row,
                                _ => {
                                    let (row, _) = self
                                        .scan_search_chunk(position, batch, adv, adv)?
                                        .into_iter()
                                        .find(|(row, source)| {
                                            row.advances == adv && *source == lead
                                        })
                                        .ok_or_else(|| {
                                            WorkflowFailure::script("定点搜索未能重建锁定候选")
                                        })?;
                                    &restored.insert((index, row)).1
                                }
                            };
                            let removed = result
                                .reachable
                                .iter()
                                .rposition(|live| !*live)
                                .unwrap_or(batch.display.len() - 1);
                            let inserted = slot - usize::from(removed < slot);
                            replacement = Some((
                                removed,
                                inserted,
                                candidate_row(
                                    row,
                                    batch.origin_round,
                                    snapshot_id,
                                    lead,
                                    CandidateSource::Normal,
                                    Some(true),
                                    true,
                                ),
                            ));
                            Ok(inserted)
                        }
                    }
                })
                .transpose()?;
            let table = CandidateTable::new(batch.columns.search_view(
                result.reachable.clone(),
                locked,
                replacement,
                (batch.origin_round, self.key.round, snapshot_id),
            ))
            .map_err(WorkflowFailure::script)?;
            // SPEC-07: 整理完成后按同一个最新时钟样本确认锁帧，迟到只重选同批键。
            self.ctx.check()?;
            let latest = self.ctx.now_sec();
            let current = project_adv(&position.anchor, latest)
                .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
            // SPEC-03/07/08：临时首行即使仍准点，也可能有其他行刚被跳过、旧锁恢复或换队首
            // 提示过期。托管还要独立核对 19.190 秒准备余量，不能只比较整帧。
            let expired = self.runner.frozen.recipe.managed().is_some_and(|recipe| {
                result.first.is_some_and(|(_, adv, _, due)| {
                    recipe.trigger(&position.anchor, adv, latest) != due
                })
            });
            if (current != result.current || expired)
                && (result.reachable_count != 0 || result.blocked_count != 0)
            {
                self.advance_search_clock(
                    position,
                    batch,
                    after_adv,
                    &mut result,
                    latest,
                    current,
                )?;
                continue;
            }
            break (locked, table);
        };
        let first = locked
            .and_then(|index| table.table().row(index))
            .zip(result.locked().and_then(|(_, _, _, due)| due));
        self.locked_target = first
            .as_ref()
            .and_then(|(candidate, _)| candidate.sync_source.map(|source| (candidate.adv, source)));
        self.ctx
            .ledger
            .set_candidates(self.key, Some(snapshot_id.clone()), Arc::new(table))?;
        let SeedPair64(seed0, seed1) = position.seed;
        self.ctx.ledger.observe(
            self.key,
            RoundObservation {
                seed: Some([seed0, seed1]),
                locked_adv: first.as_ref().map(|(row, _)| row.adv),
                research_count: Some(self.search_count - 1),
                ..RoundObservation::default()
            },
        )?;
        self.ctx
            .sink
            .on_event(WorkflowEvent::SearchSnapshotPublished {
                snapshot: SearchSnapshotWire {
                    run_id: self.key.run_id.clone(),
                    round: self.key.round,
                    snapshot_id: snapshot_id.clone(),
                    seed_epoch: u64::from(self.key.round),
                    kind,
                    reason: None,
                    parent_snapshot_id: self.parent_snapshot_id.clone(),
                    seed0: Some(format!("{seed0:016x}")),
                    seed1: Some(format!("{seed1:016x}")),
                    created_at: (self.ctx.wall_now_ms)(),
                    status: if first.is_some() { "locked" } else { "empty" }.into(),
                    raw_count: result.raw_count,
                    reachable_count: result.reachable_count,
                    locked_row_id: first
                        .as_ref()
                        .and_then(|(row, _)| row.row_id.as_deref().map(str::to_owned)),
                    locked_adv: first.as_ref().map(|(row, _)| row.adv),
                },
            });
        self.ctx.round_updated(self.key);
        if let Some((candidate, trigger)) = first {
            self.ctx.sink.on_event(WorkflowEvent::TargetLocked {
                key: self.key.clone(),
                candidate: candidate.clone(),
                researched: self.search_count > 1,
                snapshot_id: snapshot_id.clone(),
            });
            return Ok((Some(Selection { candidate, trigger }), result));
        }
        self.ctx.sink.on_event(WorkflowEvent::TargetCleared {
            key: self.key.clone(),
        });
        Ok((None, result))
    }

    fn scan_lead_chunk(
        &self,
        seed: SeedPair64,
        range: ScanRange,
        lead: Lead,
        filters: &[RngFilter],
    ) -> Result<Vec<(StaticRow, Lead)>, WorkflowFailure> {
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let rows = generate_static(&self.request(seed, range, lead), filters, None)
            .map_err(|error| WorkflowFailure::script(format!("定点搜索失败：{error:?}")))?;
        let mut out = Vec::with_capacity(rows.len());
        for mut row in rows {
            let mut groups = std::mem::take(&mut row.matched_groups);
            groups.retain(|&i| matches_extra(&target.groups[i], &row));
            row.matched_groups = groups;
            if !row.matched_groups.is_empty() {
                out.push((row, lead));
            }
        }
        Ok(out)
    }

    /// 轻量扫描单块 `[from, through]` 闭区间内的全部命中键；取消检查频率与 `scan_search_chunk` 一致（SPEC-21）。
    pub(super) fn scan_search_keys_chunk(
        &self,
        position: &Position,
        batch: &SearchBatch,
        from: u64,
        through: u64,
    ) -> Result<Vec<SearchKey>, WorkflowFailure> {
        self.ctx.check()?;
        let range = ScanRange {
            initial_adv: from,
            extra_adv: through - from,
            offset: 0,
        };
        match batch.leads.as_slice() {
            [] => Ok(Vec::new()),
            [(lead, filters)] => self.scan_lead_keys_chunk(position.seed, range, *lead, filters),
            [(first_lead, first_filters), rest @ ..] => {
                let mut keys =
                    self.scan_lead_keys_chunk(position.seed, range, *first_lead, first_filters)?;
                for (lead, filters) in rest {
                    let secondary =
                        self.scan_lead_keys_chunk(position.seed, range, *lead, filters)?;
                    keys = merge_sorted_by_adv(keys, secondary, |&(adv, _, _, _)| u64::from(adv));
                }
                Ok(keys)
            }
        }
    }

    fn scan_lead_keys_chunk(
        &self,
        seed: SeedPair64,
        range: ScanRange,
        lead: Lead,
        filters: &[RngFilter],
    ) -> Result<Vec<SearchKey>, WorkflowFailure> {
        let target = self.frozen.target.as_ref().expect("目标已验证");
        let needs_extra = target.groups.iter().any(has_extra_filter);
        let keys = generate_static_keys(
            &self.request(seed, range, lead),
            filters,
            needs_extra,
            |i, ability, gender| matches_extra_fields(&target.groups[i], ability, gender),
            None,
        )
        .map_err(|error| WorkflowFailure::script(format!("定点搜索失败：{error:?}")))?;
        Ok(keys
            .into_iter()
            .map(|key| (key.advances as u32, lead, key.pid, key.ec))
            .collect())
    }
}

/// 将单块命中键写入 `batch.keys` 或溢出尾块 `batch.tail`，并更新 `last_adv` 与步长余数计数。
fn record_search_keys(
    batch: &mut SearchBatch,
    steps: [Option<usize>; 2],
    from: u64,
    keys: impl ExactSizeIterator<Item = SearchKey>,
) {
    let chunk_len = keys.len();
    // SPEC-21: 保留原轻量键预算；普通时钟的溢出块只需记录步长余数计数。
    let key_count = batch.keys.len() + chunk_len;
    if batch.tail.is_empty() && key_count <= MAX_SEARCH_MATCH_KEYS {
        // SPEC-21：只有实际命中需要扩容且翻倍会超预算时，才预留剩下的键空间。
        let capacity = batch.keys.capacity();
        if key_count > capacity && capacity > MAX_SEARCH_MATCH_KEYS / 2 {
            batch
                .keys
                .reserve_exact(MAX_SEARCH_MATCH_KEYS - batch.keys.len());
        }
        batch.keys.extend(keys);
        // SPEC-19 / SPEC-21: 晚候选的存在与实时触发帧无关，统计包括溢出块与同步表。
        if chunk_len > 0
            && let Some(&(adv, _, _, _)) = batch.keys.last()
        {
            batch.last_adv = Some(u64::from(adv));
        }
    } else {
        let mut residues = steps.map(|step| step.map_or_else(Vec::new, |s| vec![0; s]));
        let mut last_adv = None;
        for (adv, _, _, _) in keys {
            let adv_u64 = u64::from(adv);
            last_adv = Some(adv_u64);
            for (step, counts) in steps.iter().zip(&mut residues) {
                if let Some(step) = *step {
                    counts[(adv_u64 % step as u64) as usize] += 1;
                }
            }
        }
        if let Some(adv) = last_adv {
            batch.last_adv = Some(adv);
        }
        batch.tail.push(SearchBlock {
            base: batch
                .tail
                .last()
                .map_or(batch.keys.len(), |block| block.base + block.count),
            start: from,
            count: chunk_len,
            residues,
        });
    }
}

#[cfg(test)]
mod reference;

/// 将两段各自按 Adv 升序排列的序列线性归并；同 Adv 时主表行优先，
/// 与两表拼接后按 Adv 稳定排序的结果逐项一致。
pub(super) fn merge_sorted_by_adv<T>(
    primary: Vec<T>,
    secondary: Vec<T>,
    adv: impl Fn(&T) -> u64,
) -> Vec<T> {
    if secondary.is_empty() {
        return primary;
    }
    if primary.is_empty() {
        return secondary;
    }
    let mut merged = Vec::with_capacity(primary.len() + secondary.len());
    let mut left = primary.into_iter().peekable();
    let mut right = secondary.into_iter().peekable();
    while let (Some(l), Some(r)) = (left.peek(), right.peek()) {
        // SPEC-09：同 Adv 时主表（batch.leads[0]）必须排在副表之前，与稳定排序一致。
        if adv(l) <= adv(r) {
            merged.push(left.next().unwrap());
        } else {
            merged.push(right.next().unwrap());
        }
    }
    merged.extend(left);
    merged.extend(right);
    merged
}

/// 按展示顺序写入紧凑候选列，不提前格式化字符串，并在每行写入后释放其 `matched_groups`。
pub(super) fn build_candidate_columns(
    rows: &mut [StaticRow],
    display: &[SearchRow],
    round: u32,
    snapshot_id: &str,
) -> CandidateColumns {
    let count = rows.len().min(display.len());
    let mut columns = CandidateColumns::with_capacity(count);
    // SPEC-07/21: 延迟字符串格式化，直接按展示顺序写入数值列，逐行释放命中组数组以限制峰值内存。
    for (row, &(_, _, lead, _)) in rows[..count].iter_mut().zip(&display[..count]) {
        columns.push_search_row(
            search_candidate_row(
                row,
                round,
                snapshot_id,
                lead,
                CandidateSource::Normal,
                None,
                false,
            ),
            Some(row.matched_groups.iter().map(|group| group as u32)),
        );
        drop(std::mem::take(&mut row.matched_groups));
    }
    columns
}
