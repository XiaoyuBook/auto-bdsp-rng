//! SPEC-07/09/21：保留逐块生成临时键和按索引转列的参照，用相同虚拟时钟对照整表。

use super::*;

impl HuntRound<'_, '_, '_> {
    pub(in crate::hunt) fn prepare_search_reference(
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
            let chunk = self.scan_search_chunk(position, &batch, from, batch.chunk_end(from))?;
            // SPEC-19 / SPEC-21: 晚候选的存在与实时触发帧无关，统计包括溢出块与同步表。
            if let Some((row, _)) = chunk.last() {
                batch.last_adv = Some(row.advances);
            }
            // SPEC-21: 保留原轻量键预算；普通时钟的溢出块只需记录步长余数计数。
            if batch.tail.is_empty() && batch.keys.len() + chunk.len() <= MAX_SEARCH_MATCH_KEYS {
                let keys = chunk
                    .iter()
                    .map(|(row, lead)| SearchBatch::match_key(row, *lead))
                    .collect::<Vec<_>>();
                batch.keys.extend(keys);
                rows.extend(
                    chunk
                        .into_iter()
                        .take(MAX_CANDIDATES - rows.len())
                        .map(|(row, _)| row),
                );
            } else {
                let residues = steps.map(|step| {
                    let Some(step) = step else { return Vec::new() };
                    let mut residues = vec![0; step];
                    for (row, _) in &chunk {
                        residues[(row.advances % step as u64) as usize] += 1;
                    }
                    residues
                });
                batch.tail.push(SearchBlock {
                    base: batch
                        .tail
                        .last()
                        .map_or(batch.keys.len(), |block| block.base + block.count),
                    start: from,
                    count: chunk.len(),
                    residues,
                });
            }
            let to = batch.chunk_end(from);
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
        for &(index, adv, lead, _) in &result.retained {
            let extra_row;
            let row = if let Some(row) = rows.get(index) {
                row
            } else {
                // SPEC-21: 展示优先保留可达行，只补生成含这些行的小块。
                if extra_end.is_none_or(|end| adv > end) {
                    extra_rows = self
                        .scan_search_chunk(position, &batch, adv, batch.chunk_end(adv))?
                        .into_iter();
                    extra_end = Some(batch.chunk_end(adv));
                }
                (extra_row, _) = extra_rows
                    .find(|(row, source)| row.advances == adv && *source == lead)
                    .ok_or_else(|| WorkflowFailure::script("定点搜索未能重建展示候选"))?;
                &extra_row
            };
            batch.columns.push(candidate_row(
                row,
                self.key.round,
                snapshot_id,
                lead,
                CandidateSource::Normal,
                None,
                false,
            ));
        }
        batch.display = result.retained;
        Ok(batch)
    }
}
