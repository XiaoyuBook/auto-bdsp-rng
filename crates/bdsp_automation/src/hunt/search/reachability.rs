use super::{
    MAX_CANDIDATES, SEARCH_CHUNK_FRAMES, SearchBatch, SearchIdentity, SearchResult, SearchRow,
};
use crate::{
    hunt::{HuntRound, HuntRunFrozen, Position},
    ports::WorkflowFailure,
};
use bdsp_ledger::SyncSource;
use bdsp_rng::{
    blink::{AdvanceMode, TimelineClock, project_adv},
    generator::Lead,
};
use std::collections::{HashMap, HashSet};

impl SearchResult {
    // SPEC-09/21：原锁可能暂时被更早的同源行挡住。复核后先尝试恢复它，才取最早行。
    pub(in crate::hunt) fn locked(&self) -> Option<SearchRow> {
        self.preferred
            .filter(|(row, id)| {
                self.duplicates
                    .get(id)
                    .is_none_or(|group| !group.contains(&row.0))
            })
            .map(|(row, _)| row)
            .or(self.first)
    }

    // SPEC-07/09/17：移除刚过期或进入等待窗口才确认会跳过的行。只有最后一个副本过期
    // 才减少可达总数。若被遮挡的下一行在展示内，还须同步点亮它，不能只改锁定帧。
    fn expire(&mut self, batch: &SearchBatch, index: usize, id: SearchIdentity) {
        if self.blocked_lead == Some(id.0) {
            self.blocked_count -= 1;
            return;
        }
        if self.first.is_some_and(|row| row.0 == index) {
            self.first = None;
        }
        if self.preferred.is_some_and(|(row, _)| row.0 == index) {
            self.preferred = None;
        }
        let mut mark = |i, live| {
            if let Ok(slot) = batch.display.binary_search_by_key(&i, |row| row.0) {
                self.reachable[slot] = live;
            }
        };
        mark(index, false);
        if let Some(group) = self.duplicates.get_mut(&id) {
            // SPEC-03/09：窗口末端跳帧可能先淘汰尚在遮挡中的行，此时首行仍在，计数不变。
            if group.remove(&index) {
                return;
            }
            if let Some(first) = group.pop_first() {
                mark(first, true);
                return;
            }
        }
        self.reachable_count -= 1;
    }
}

impl HuntRound<'_, '_, '_> {
    pub(in crate::hunt) fn search_result(
        &self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        now_sec: f64,
        building_display: bool,
    ) -> Result<SearchResult, WorkflowFailure> {
        let run = &self.runner.frozen;
        let current = project_adv(&position.anchor, now_sec)
            .ok_or_else(|| WorkflowFailure::script("无法计算当前 RNG 推进"))?;
        let step = tracking_search_step(position, run);
        // SPEC-03/21：批内按 Adv 排序，两表共用固定偏移。逐候选沿同一事件序向前，不从末眨重算。
        let mut timeline = TimelineClock::new(&position.anchor);
        // SPEC-09：体型可能在下轮变更。只按实际冻结的过帧副本判断能否切换，不改原始双表与晚候选统计。
        let can_switch = run.prepared.scripts.get("advance").is_some_and(|script| {
            script
                .missing_advance_input(run.prepared.transition.is_some(), true)
                .is_none()
        });
        let mut result = SearchResult {
            retained: Vec::new(),
            reachable: vec![false; batch.display.len()],
            first: None,
            after: after_adv.map_or(0, |adv| adv.saturating_add(1)),
            raw_count: 0,
            reachable_count: 0,
            at: now_sec,
            current,
            timeline: None,
            blocked_lead: (run.sync_lead.is_some() && !can_switch).then_some(!self.sync_active),
            blocked_count: 0,
            duplicates: HashMap::new(),
            preferred: None,
        };
        let mut unreachable = Vec::new();
        let mut seen = HashSet::new();
        let mut display = batch.display.iter().enumerate().peekable();
        let offset = (self.frozen.delay as u64).checked_add(self.frozen.script_wait_frames);
        let lower = offset
            .and_then(|offset| current.checked_add(offset))
            .map(|adv| adv.max(result.after));
        for block in std::iter::once(None).chain(batch.tail.iter().map(Some)) {
            self.ctx.check()?;
            let replayed;
            let keys = if let Some(block) = block {
                let end = batch.chunk_end(block.start);
                let display_here = display
                    .peek()
                    .is_some_and(|(_, row)| row.0 < result.raw_count + block.count);
                let preferred_here = self
                    .locked_target
                    .is_some_and(|(adv, _)| (block.start..=end).contains(&adv));
                let needs_rows = building_display
                    && (result.retained.len() < MAX_CANDIDATES || !unreachable.is_empty());
                let summary = step.and_then(|step| match lower {
                    None => Some(0),
                    Some(lower) if lower > end => Some(0),
                    Some(lower) if lower <= block.start => {
                        let step = step as u64;
                        let residue = ((current % step + offset.unwrap() % step) % step) as usize;
                        block
                            .residues
                            .iter()
                            .find(|residues| residues.len() == step as usize)
                            .map(|residues| usize::from(residues[residue]))
                    }
                    _ => None,
                });
                // SPEC-17 / SPEC-21: 整块计数覆盖超预算尾部；只回放跨越门槛或确需候选键的块。
                if let Some(count) = summary.filter(|&count| {
                    !display_here
                        && (count == 0
                            || (!needs_rows && !preferred_here && result.first.is_some()))
                }) {
                    result.raw_count += block.count;
                    result.reachable_count += count;
                    continue;
                }
                replayed = self.scan_search_chunk(position, batch, block.start, end)?;
                replayed
                    .iter()
                    .map(|(row, lead)| SearchBatch::match_key(row, *lead))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let keys = if block.is_some() {
                keys.as_slice()
            } else {
                &batch.keys
            };
            if step == Some(1) && !building_display {
                // SPEC-07: 无 NPC 的单表触发帧单调，二分越过过期键，发键前不逐行遍历百万候选。
                let first = lower.map_or(keys.len(), |lower| {
                    keys.partition_point(|key| u64::from(key.0) < lower)
                });
                let base = result.raw_count;
                result.raw_count += keys.len();
                result.reachable_count += keys.len() - first;
                while let Some((slot, row)) = display.next_if(|(_, row)| row.0 < result.raw_count) {
                    result.reachable[slot] = row.0 >= base + first;
                }
                let preferred = self.locked_target.and_then(|(adv, _)| {
                    keys[first..]
                        .binary_search_by_key(&adv, |key| u64::from(key.0))
                        .ok()
                        .map(|index| first + index)
                });
                let row = |index: usize| {
                    let (key, lead, ..) = keys[index];
                    let adv = u64::from(key);
                    (base + index, adv, lead, adv.checked_sub(offset.unwrap()))
                };
                if result.first.is_none() && first < keys.len() {
                    result.first = Some(row(first));
                }
                if let Some(index) = preferred {
                    let (_, _, pid, ec) = keys[index];
                    result.preferred = Some((row(index), (false, pid, ec)));
                }
                continue;
            }
            for (chunk_index, keys) in keys.chunks(SEARCH_CHUNK_FRAMES as usize).enumerate() {
                if chunk_index > 0 {
                    self.ctx.check()?;
                }
                for &(offset, lead, pid, ec) in keys {
                    let adv = u64::from(offset);
                    let index = result.raw_count;
                    result.raw_count += 1;
                    let synced = matches!(lead, Lead::Synchronize(_));
                    let source = if synced {
                        SyncSource::Sync
                    } else {
                        SyncSource::NoSync
                    };
                    let due = self
                        .search_trigger(position, adv, current, now_sec, &mut timeline)?
                        .filter(|_| adv >= result.after)
                        // SPEC-09/17：另一张表中无法切换的候选不能抢锁或抬高可达数，当前队首仍可原地等待。
                        .filter(|_| {
                            let blocked = result.blocked_lead == Some(synced);
                            result.blocked_count += usize::from(blocked);
                            !blocked
                        })
                        // SPEC-09：先判可达再去重。记录同来源的后续行，复核时首行过期要让下一行接替。
                        .filter(|&due| {
                            let id = (synced, pid, ec);
                            let unique = run.sync_lead.is_none() || seen.insert(id);
                            if self.locked_target == Some((adv, source))
                                && (unique || !building_display)
                            {
                                result.preferred = Some(((index, adv, lead, Some(due)), id));
                            }
                            if !unique && !building_display {
                                result.duplicates.entry(id).or_default().insert(index);
                            }
                            unique
                        });
                    let row = (index, adv, lead, due);
                    if display.peek().is_some_and(|(_, row)| row.0 == index) {
                        let (slot, _) = display.next().unwrap();
                        result.reachable[slot] = due.is_some();
                    }
                    if due.is_some() {
                        result.reachable_count += 1;
                        // SPEC-09: 同批顺延时队首可能刚切换，同帧优先用实际队首，但保留仍可达的原锁定。
                        if result
                            .first
                            .is_none_or(|first| first.1 == adv && synced == self.sync_active)
                        {
                            result.first = Some(row);
                        }
                    }
                    if building_display {
                        if result.retained.len() < MAX_CANDIDATES {
                            if due.is_none() {
                                unreachable.push(result.retained.len());
                            }
                            result.retained.push(row);
                        } else if due.is_some()
                            // SPEC-21：只有可达行才能占用展示名额，保留原锁定行优先于最后一行。
                            && let Some(slot) = unreachable
                                .pop()
                                .or_else(|| (result.locked() == Some(row)).then_some(MAX_CANDIDATES - 1))
                        {
                            result.retained[slot] = row;
                        }
                    }
                }
            }
        }
        result.timeline = timeline;
        result.retained.sort_unstable_by_key(|row| row.0);
        Ok(result)
    }

    fn search_trigger(
        &self,
        position: &Position,
        adv: u64,
        current: u64,
        now_sec: f64,
        timeline: &mut Option<TimelineClock>,
    ) -> Result<Option<u64>, WorkflowFailure> {
        let run = &self.runner.frozen;
        if let Some(recipe) = run.recipe.managed() {
            return Ok(recipe.trigger(&position.anchor, adv, now_sec));
        }
        // SPEC-09: 两表共用撞闪脚本，因此相同的固定等待适用于所有来源。
        let Some(due) = adv
            .checked_sub(self.frozen.delay as u64)
            .and_then(|adv| adv.checked_sub(self.frozen.script_wait_frames))
        else {
            return Ok(None);
        };
        let Some(remaining) = due.checked_sub(current) else {
            return Ok(None);
        };
        let reachable = match position.anchor.mode {
            AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => {
                remaining.is_multiple_of(u64::from(npc) + 1)
            }
            // SPEC-03/17：仅等待窗口内用本次时钟判定跳帧。窗口外先过帧再校正，不能用当前时钟预判。
            AdvanceMode::Timeline { .. } | AdvanceMode::TimelineWithDelay(_)
                if remaining > 0 && remaining <= u64::from(run.config.max_wait) =>
            {
                let clock = timeline
                    .as_mut()
                    .ok_or_else(|| WorkflowFailure::script("无法建立校正时间线"))?;
                clock
                    .seek(due, || self.ctx.check())?
                    .is_some_and(|(_, exact)| exact)
            }
            _ => true,
        };
        Ok(reachable.then_some(due))
    }

    // SPEC-03/07/09/21：一次锁定期间测量锚点、Delay、队首和筛选都不变。整表复筛若超过
    // 一拍，重做同样的工作会永远慢一拍。只有越过触发时刻的前缀和新进入 Timeline 等待
    // 窗口的区间会失效，其余行沿用这次筛选。校正、逃跑或换轮另起筛选，不能复用这里的状态。
    pub(in crate::hunt) fn advance_search_clock(
        &self,
        position: &Position,
        batch: &SearchBatch,
        after_adv: Option<u64>,
        result: &mut SearchResult,
        now_sec: f64,
        current: u64,
    ) -> Result<(), WorkflowFailure> {
        let run = &self.runner.frozen;
        let managed = run.recipe.is_managed();
        let offset = if managed {
            0
        } else {
            (self.frozen.delay as u64).saturating_add(self.frozen.script_wait_frames)
        };
        let after = after_adv.map_or(0, |adv| adv.saturating_add(1));
        let lower = result.after.max(result.current.saturating_add(offset));
        let start = current.saturating_add(offset);
        let wait = u64::from(run.config.max_wait);
        if let Some(mut horizon) = result.timeline.take() {
            // SPEC-03：远端原本允许先过帧，只有进入窗口才查是否被跳过。沿上一轮检查的
            // 最后一拍向前走，新当前帧本身仍可触发。已经过期的行由下面的前缀统一扣除。
            let from = after.max(
                start
                    .max(result.current.saturating_add(offset).saturating_add(wait))
                    .saturating_add(1),
            );
            self.visit_search_keys(
                position,
                batch,
                from,
                start.saturating_add(wait),
                |index, (key, lead, pid, ec)| {
                    let due = u64::from(key) - offset;
                    if !horizon
                        .seek(due, || self.ctx.check())?
                        .is_some_and(|(_, exact)| exact)
                    {
                        result.expire(
                            batch,
                            index,
                            (matches!(lead, Lead::Synchronize(_)), pid, ec),
                        );
                    }
                    Ok(true)
                },
            )?;
            result.timeline = Some(horizon);
        }
        // SPEC-07/31：顺延须一次移除到错过帧为止的两表行，包括仍准点、但准备余量不足的行。
        let mut previous = TimelineClock::new(&position.anchor);
        let floor = start.max(after);
        if lower < floor {
            self.visit_search_keys(
                position,
                batch,
                lower,
                floor - 1,
                |index, (key, lead, pid, ec)| {
                    if self
                        .search_trigger(
                            position,
                            u64::from(key),
                            result.current,
                            result.at,
                            &mut previous,
                        )?
                        .is_some()
                    {
                        result.expire(
                            batch,
                            index,
                            (matches!(lead, Lead::Synchronize(_)), pid, ec),
                        );
                    }
                    Ok(result.reachable_count != 0 || result.blocked_count != 0)
                },
            )?;
        }
        // SPEC-08：严格准备截止点可在 Adv 不变时越过。其余模式首行仍在时无须重复扫描稀疏间隔。
        if (result.first.is_none() || managed) && result.reachable_count != 0 {
            let mut fresh = TimelineClock::new(&position.anchor);
            let from = result.first.take().map_or(floor, |row| row.1);
            self.visit_search_keys(
                position,
                batch,
                from,
                batch.end,
                |index, (key, lead, pid, ec)| {
                    let adv = u64::from(key);
                    if result.first.is_some_and(|row| row.1 != adv) {
                        return Ok(false);
                    }
                    let synced = matches!(lead, Lead::Synchronize(_));
                    if let Some(due) =
                        self.search_trigger(position, adv, current, now_sec, &mut fresh)?
                    {
                        // SPEC-09：最早剩余行未被任何更早的行遮挡，同 Adv 优先实际队首。
                        if result.blocked_lead != Some(synced) {
                            result.first = Some((index, adv, lead, Some(due)));
                            return Ok(run.sync_lead.is_some() && synced != self.sync_active);
                        }
                    } else if managed
                        && self
                            .search_trigger(
                                position,
                                adv,
                                result.current,
                                result.at,
                                &mut previous,
                            )?
                            .is_some()
                    {
                        result.expire(batch, index, (synced, pid, ec));
                    }
                    Ok(result.reachable_count != 0)
                },
            )?;
        }
        result.after = after;
        result.current = current;
        result.at = now_sec;
        Ok(())
    }
}

// SPEC-21: 单表线性走表的触发步长固定，溢出块可通过余数计数直接复核。
fn tracking_search_step(position: &Position, run: &HuntRunFrozen) -> Option<usize> {
    if run.recipe.is_managed() || run.sync_lead.is_some() {
        return None;
    }
    match position.anchor.mode {
        AdvanceMode::Tracking { npc } | AdvanceMode::Player { npc } => Some(usize::from(npc) + 1),
        _ => None,
    }
}
