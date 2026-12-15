use super::{
    CHUNK, PAGE_LIMIT, PageRequest, Scope, check_prefix, direction, job_admission, seed_pair,
    with_index,
};
use crate::{CoreGateway, GatewayError, wall_ms};
use arbiter::{JobPermit, JobProgress};
use bdsp_ledger::{RoundKey, TableSource, TidColumns, TidRow, TidSortKey, TidTable};
use bdsp_rng::prng::SeedPair64;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};
use table_and_logs::{ColumnStore, SortDirection};

const TID_SORT_LIMIT: usize = 2_000_000;
const TID_MATCH_LIMIT: usize = 10_000;

#[derive(Default)]
pub(super) struct ManualTid {
    pub(super) generating: Option<u64>,
    pub(super) completed: Option<(String, ManualRows)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TidQuery {
    seed0: String,
    seed1: String,
    range: u64,
    #[serde(default)]
    targets: HashSet<u32>,
    #[serde(default)]
    adv: u64,
    measured_at: Option<f64>,
}

// 小表使用账本列存储。大表保留有限的 RNG 检查点，避免按十亿行预分配。
#[derive(Clone)]
pub(super) enum ManualRows {
    Ledger(Arc<HashSet<u32>>),
    Virtual(Arc<VirtualTid>),
}

#[derive(Clone, Copy)]
struct TidCheckpoint {
    ids: bdsp_rng::prng::Xorshift128,
    timing: bdsp_rng::prng::Xorshift128,
    elapsed_ms: f64,
    matches: usize,
}

pub(super) struct VirtualTid {
    span: usize,
    checkpoint: Vec<TidCheckpoint>,
    total: usize,
    matches: usize,
    targets: HashSet<u32>,
    anchor_adv: u64,
    measured_at: Option<f64>,
}

impl TidCheckpoint {
    fn next(&mut self, adv: u64, anchor_adv: u64, measured_at: Option<f64>) -> TidRow {
        fn draw(rng: &mut bdsp_rng::prng::Xorshift128) -> u32 {
            (rng.next_u32() % u32::MAX).wrapping_add(0x8000_0000)
        }
        let mut sidtid = draw(&mut self.ids);
        if sidtid == 0 {
            // 本帧生成可重抽零值。下一帧的起点始终只前进一次。
            let mut reroll = self.ids;
            while sidtid == 0 {
                sidtid = draw(&mut reroll);
            }
        }
        let elapsed_ms = (adv >= anchor_adv).then(|| self.elapsed_ms.round() as i64);
        // SPEC-14/SPEC-28：手填 Seed 只能推算相对用时。实测交接时从锚点 Adv 起才有绝对到达时间。
        let arrival_at = elapsed_ms
            .and(measured_at)
            .map(|at| (at + self.elapsed_ms).round() as u64);
        if elapsed_ms.is_some() {
            let fraction = f64::from(self.timing.next_u32() & 0x7f_ffff) / 8_388_607.0;
            self.elapsed_ms += (fraction * 3.0 + (1.0 - fraction) * 12.0 + 0.285) * 1_000.0;
        }
        let tid = sidtid as u16;
        let sid = (sidtid >> 16) as u16;
        TidRow {
            adv,
            tid,
            sid,
            tsv: (tid ^ sid) >> 4,
            display: sidtid % 1_000_000,
            elapsed_ms,
            arrival_at,
        }
    }
}

impl VirtualTid {
    fn total(&self, only: bool) -> usize {
        if only { self.matches } else { self.total }
    }

    fn rows_from(&self, offset: usize, only: bool) -> impl Iterator<Item = TidRow> + '_ {
        let index = if only {
            self.checkpoint
                .partition_point(|value| value.matches <= offset)
                .saturating_sub(1)
        } else {
            (offset / self.span).min(self.checkpoint.len() - 1)
        };
        let first_adv = index * self.span;
        let mut cursor = self.checkpoint[index];
        let skipped = if only { cursor.matches } else { first_adv };
        (first_adv..self.total)
            .map(move |adv| cursor.next(adv as u64, self.anchor_adv, self.measured_at))
            .filter(move |row| !only || self.targets.contains(&row.display))
            .skip(offset.saturating_sub(skipped))
    }
}

fn prefix_match(row: &TidRow, prefix: &str) -> bool {
    tid_fields(row)
        .iter()
        .any(|field| field.to_ascii_lowercase().starts_with(prefix))
}

pub(super) fn tid_fields(row: &TidRow) -> [String; 7] {
    [
        row.adv.to_string(),
        row.tid.to_string(),
        row.sid.to_string(),
        row.tsv.to_string(),
        format!("{:06}", row.display),
        row.elapsed_ms.map_or_else(String::new, |v| v.to_string()),
        row.arrival_at.map_or_else(String::new, |v| v.to_string()),
    ]
}

impl CoreGateway {
    pub(crate) fn remember_tid_targets(&self, key: &RoundKey, matches: &[u64]) {
        self.data
            .tid_targets
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::new(matches.iter().copied().collect()));
    }

    pub(super) fn generate_tid(&self, mut query: TidQuery) -> Result<Value, GatewayError> {
        let seed = seed_pair(&query.seed0, &query.seed1)?;
        let now = wall_ms() as f64;
        if query.range > 1_000_000_000
            || query.adv > 1_000_000_000
            || query
                .measured_at
                .is_some_and(|at| !(0.0..=now + 2.0).contains(&at))
            || query.targets.iter().any(|id| *id >= 1_000_000)
        {
            return Err(GatewayError::new("TID 范围、目标或计时起点无效"));
        }
        let permit = {
            let mut state = self.data.tid.lock().unwrap();
            let registry = self.arbiter.background_jobs();
            let permit = registry.register("tid.generate").map_err(job_admission)?;
            if let Some(id) = state.generating.replace(permit.job_id()) {
                registry.cancel(id);
            }
            permit
        };
        self.sync_activity();
        let id = permit.job_id();
        // SPEC-28：保留实测时间的 2 ms 误差容限，不把生成表格的时间当成手填 Seed 的测量点。
        query.measured_at = query.measured_at.map(|at| at.min(now));
        let result = self.build_tid(query, seed, &permit);
        {
            let mut state = self.data.tid.lock().unwrap();
            if state.generating == Some(id) {
                state.generating = None;
            }
        }
        drop(permit);
        self.sync_activity();
        result
    }

    fn build_tid(
        &self,
        query: TidQuery,
        seed: SeedPair64,
        permit: &JobPermit,
    ) -> Result<Value, GatewayError> {
        let id = permit.job_id();
        let table_id = format!("tid-{id}");
        let cancel = permit.cancel_token();
        let total = query.range as usize + 1;
        let mut cursor = TidCheckpoint {
            ids: bdsp_rng::prng::Xorshift128::new(seed),
            timing: bdsp_rng::prng::Xorshift128::new(seed),
            elapsed_ms: 0.0,
            matches: 0,
        };
        let span = 1_024 * total.div_ceil(1_024 * 65_536);
        let mut checkpoints = Vec::new();
        let mut matches = Vec::new();
        let mut columns = (total <= TID_SORT_LIMIT).then(TidColumns::default);
        for adv in 0..total {
            if adv % CHUNK as usize == 0 {
                if cancel.is_cancelled() {
                    return Err(GatewayError::coded("CANCELLED", "TID 表生成已取消"));
                }
                permit.set_progress(JobProgress {
                    completed: adv as u64,
                    total: Some(total as u64),
                });
            }
            if columns.is_none() && adv % span == 0 {
                checkpoints.push(cursor);
            }
            let row = cursor.next(adv as u64, query.adv, query.measured_at);
            if query.targets.contains(&row.display) {
                if matches.len() < TID_MATCH_LIMIT {
                    matches.push(adv);
                }
                cursor.matches += 1;
            }
            if let Some(columns) = columns.as_mut() {
                columns.push(row);
            }
        }
        let mut state = self.data.tid.lock().unwrap();
        // 替换或取消与发布共用锁，旧作业在最后一个块结束后可能刚好收到取消。
        if cancel.is_cancelled() || state.generating != Some(id) {
            return Err(GatewayError::coded("CANCELLED", "TID 表生成已取消"));
        }
        let rows = if let Some(columns) = columns {
            let table = TidTable::new(columns).map_err(GatewayError::from_error)?;
            self.ledger.register_manual_tid(&table_id, Arc::new(table));
            ManualRows::Ledger(Arc::new(query.targets))
        } else {
            ManualRows::Virtual(Arc::new(VirtualTid {
                span,
                checkpoint: checkpoints,
                total,
                matches: cursor.matches,
                targets: query.targets,
                anchor_adv: query.adv,
                measured_at: query.measured_at,
            }))
        };
        if let Some((old, ManualRows::Ledger(_))) =
            state.completed.replace((table_id.clone(), rows))
        {
            self.ledger.remove_manual_tid(old);
        }
        let mut result = json!({"tableId": table_id, "total": total, "matches": matches, "matchCount": cursor.matches,
            "nonAdvSortLimit": TID_SORT_LIMIT, "viewTotal": total, "canSortNonAdv": total <= TID_SORT_LIMIT});
        if let Some(first) = matches.first() {
            result["targetAdv"] = json!(first);
        }
        Ok(result)
    }

    pub(super) fn prepare_tid_page(&self, scope: &Scope, only_targets: bool) -> Option<TidView> {
        let source = scope.table()?;
        let page = match &source {
            TableSource::Manual(id) => {
                let state = self.data.tid.lock().unwrap();
                let (_, rows) = state
                    .completed
                    .as_ref()
                    .filter(|(current, _)| current == id)?;
                match rows {
                    ManualRows::Ledger(targets) => {
                        let table = self.ledger.tid_table(&source)?;
                        let view = if only_targets {
                            table.filtered(|columns, i| targets.contains(&columns.row(i).display))
                        } else {
                            (*table).clone()
                        };
                        TidView::Columnar(view)
                    }
                    ManualRows::Virtual(rows) => TidView::Virtual(Arc::clone(rows), only_targets),
                }
            }
            TableSource::Round(key) => {
                let table = self.ledger.tid_table(&source)?;
                let view = if only_targets {
                    let matches = self.data.tid_targets.lock().unwrap().get(key).cloned();
                    table.filtered(|columns, i| {
                        matches.as_ref().is_some_and(|ids| {
                            columns.adv_at(i).is_some_and(|adv| ids.contains(&adv))
                        })
                    })
                } else {
                    (*table).clone()
                };
                TidView::Columnar(view)
            }
        };
        Some(page)
    }

    pub(super) fn page_tid(&self, request: PageRequest<TidSortKey>) -> Result<Value, GatewayError> {
        let sort = request
            .sort
            .map(|sort| direction(sort.dir).map(|dir| (sort.key, dir)))
            .transpose()?;
        let Some(mut view) =
            self.prepare_tid_page(&request.scope, request.only_targets.unwrap_or(false))
        else {
            return Ok(json!({"total": 0, "rows": []}));
        };
        let total = view.total();
        let non_adv = sort.filter(|(key, _)| *key != TidSortKey::Adv);
        if non_adv.is_some() && total > TID_SORT_LIMIT {
            let guidance = "请按 Adv 排序、切换到仅目标，或直接导出 CSV。";
            let mut error = GatewayError::coded(
                "TID_NON_ADV_SORT_CAP_EXCEEDED",
                format!("非 Adv 排序最多支持 2,000,000 条。{guidance}"),
            );
            error.limit = Some(TID_SORT_LIMIT);
            error.view_total = Some(total);
            error.guidance = Some(guidance.into());
            return Err(error);
        }
        if let Some((key, dir)) = non_adv {
            let table = match view {
                TidView::Columnar(table) => table,
                TidView::Virtual(rows, only) => {
                    TidTable::new(TidColumns::from_rows(rows.rows_from(0, only)))
                        .map_err(GatewayError::from_error)?
                }
            };
            view = TidView::Columnar(table.sorted(&[key.key(dir)]));
        }
        let descending = matches!(sort, Some((TidSortKey::Adv, SortDirection::Descending)));
        let limit = request
            .limit
            .min(PAGE_LIMIT)
            .min(total.saturating_sub(request.offset));
        let offset = if descending {
            total.saturating_sub(request.offset.saturating_add(limit))
        } else {
            request.offset
        };
        let mut rows: Vec<_> = view.iter(offset).take(limit).collect();
        if descending {
            rows.reverse();
        }
        let prefix = check_prefix(request.find_prefix)?
            .unwrap_or_default()
            .to_ascii_lowercase();
        let index = if let Some(adv) = request.target_adv {
            match &view {
                TidView::Virtual(_, false) => {
                    usize::try_from(adv).ok().filter(|index| *index < total)
                }
                _ => view.iter(0).position(|row| row.adv == adv),
            }
        } else if prefix.is_empty() {
            None
        } else if descending {
            view.iter(0)
                .enumerate()
                .filter_map(|(index, row)| prefix_match(&row, &prefix).then_some(index))
                .last()
        } else {
            view.iter(0).position(|row| prefix_match(&row, &prefix))
        };
        let index = index.map(|index| if descending { total - 1 - index } else { index });
        Ok(with_index(
            json!({"total": total, "rows": rows, "nonAdvSortLimit": TID_SORT_LIMIT, "viewTotal": total, "canSortNonAdv": total <= TID_SORT_LIMIT}),
            index,
        ))
    }
}

pub(super) enum TidView {
    Columnar(TidTable),
    Virtual(Arc<VirtualTid>, bool),
}

impl TidView {
    pub(super) fn total(&self) -> usize {
        match self {
            Self::Columnar(table) => table.len(),
            Self::Virtual(table, only) => table.total(*only),
        }
    }
    pub(super) fn iter(&self, offset: usize) -> Box<dyn Iterator<Item = TidRow> + '_> {
        match self {
            Self::Columnar(table) => {
                Box::new((offset..table.len()).filter_map(|index| table.row(index)))
            }
            Self::Virtual(table, only) => Box::new(table.rows_from(offset, *only)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_rng::generator::{self, ScanRange};
    use std::fs;

    #[test]
    fn tid_checkpoint_preserves_id_sequence_and_anchor_timing() {
        use bdsp_rng::prng::Xorshift128;
        let seed = SeedPair64(0x0000_0001_0000_0002, 0x0000_0003_0000_0004);
        let checkpoint = TidCheckpoint {
            ids: Xorshift128::new(seed),
            timing: Xorshift128::new(seed),
            elapsed_ms: 0.0,
            matches: 0,
        };
        let mut cursor = checkpoint;
        let expected = generator::generate_ids(
            seed,
            ScanRange {
                initial_adv: 0,
                extra_adv: 7,
                offset: 0,
            },
            generator::IdFilter::default(),
            None,
        )
        .unwrap();
        let mut check = vec![checkpoint];
        let mut targets = HashSet::new();
        for (index, expected) in expected.iter().enumerate() {
            if index == 4 {
                check.push(cursor);
            }
            let row = cursor.next(index as u64, 2, Some(1_000.0));
            assert_eq!(
                (row.tid, row.sid, row.tsv, row.display),
                (
                    expected.tid,
                    expected.sid,
                    expected.tsv,
                    expected.display_tid
                )
            );
            if index == 1 {
                assert_eq!(row.arrival_at, None);
            }
            if index == 2 {
                assert_eq!(row.arrival_at, Some(1_000));
            }
            if index == 5 {
                targets.insert(row.display);
            }
        }
        let table = VirtualTid {
            span: 4,
            checkpoint: check,
            total: 8,
            matches: 1,
            targets,
            anchor_adv: 2,
            measured_at: Some(1_000.0),
        };
        assert_eq!(
            table.rows_from(5, false).next().unwrap().display,
            expected[5].display_tid
        );
        assert_eq!(table.rows_from(0, true).next().unwrap().adv, 5);
    }

    #[test]
    fn manual_tid_only_reports_arrival_with_a_measurement() {
        // SPEC-28：无头宿主只向测试目录导出，核对小表账本和大表检查点的两条实际 CSV 路径。
        struct CsvHost(std::path::PathBuf);
        impl crate::GatewayHostPorts for CsvHost {
            fn save_path(&self, _: &str) -> Result<Option<std::path::PathBuf>, GatewayError> {
                Ok(Some(self.0.clone()))
            }
            fn write_clipboard(&self, _: &str) -> Result<(), GatewayError> {
                unreachable!()
            }
            fn toast(&self, _: &notifier::TerminalEvent) -> Result<(), GatewayError> {
                unreachable!()
            }
            fn secret_cipher(&self) -> Arc<dyn notifier::SecretCipher> {
                Arc::new(notifier::MemorySecretCipher::default())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id.csv");
        let mut options = crate::GatewayOptions::new(dir.path(), dir.path());
        options.host = Arc::new(CsvHost(path.clone()));
        let core = CoreGateway::new(options).unwrap();
        let rpc = |cmd, args| core.request(cmd, args).unwrap();
        for range in [4, TID_SORT_LIMIT] {
            for measured in [None, Some(0), Some(1_000)] {
                let mut query = json!({"seed0":"1","seed1":"2","range":range,"targets":[485707]});
                if let Some(at) = measured {
                    query["measuredAt"] = json!(at);
                }
                let table = rpc("tid.table.generate", query);
                let id = &table["tableId"];
                let full = rpc("tid.rows", json!({"tableId":id,"offset":0,"limit":2}));
                assert_eq!(full["total"], range + 1);
                assert_eq!(full["rows"][0]["elapsedMs"], 0);
                assert_eq!(
                    full["rows"][0].get("arrivalAt").cloned(),
                    measured.map(Value::from)
                );
                let filtered = rpc(
                    "tid.rows",
                    json!({"tableId":id,"offset":0,"limit":1,
                    "onlyTargets":true,"sort":{"key":"arrivalAt","dir":1}}),
                );
                assert_eq!(filtered["rows"][0], full["rows"][1]);
                let row = &filtered["rows"][0];
                assert_eq!(row["adv"], 1);
                assert_eq!(row["elapsedMs"], 12_285);
                let expected = measured.map(|at| at + 12_285);
                assert_eq!(row.get("arrivalAt").cloned(), expected.map(Value::from));
                assert_eq!(
                    rpc("tid.table.export", json!({"tableId":id,"adv":1}))["rows"],
                    1
                );
                let csv = fs::read_to_string(&path).unwrap();
                let arrival = expected.map_or_else(String::new, |time| time.to_string());
                assert!(
                    csv.lines()
                        .nth(1)
                        .unwrap()
                        .ends_with(&format!(",12285,{arrival}")),
                    "{csv}"
                );
            }
        }
        core.shutdown_drain().unwrap();
    }
}
