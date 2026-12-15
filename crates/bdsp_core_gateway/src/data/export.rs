use super::{
    Scope, candidate_wire, job_admission, log_entry_wire,
    logs::LogFilter,
    round_summary_wire,
    search_archive::find_candidate,
    static_search::static_wire,
    stop_report_wire,
    tid::{TidView, tid_fields},
    timeline_wire,
};
use crate::{CoreGateway, GatewayError};
use arbiter::JobPermit;
use bdsp_ledger::{Candidate, TableSource};
use bdsp_rng::generator::StaticRow;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
use table_and_logs::{
    DelimitedFormat, ExportControl, ExportError, ExportJob, ExportStage, format_clipboard,
};

const CLIPBOARD_LIMIT: usize = 32_000_000;

#[derive(Clone)]
pub(super) struct TransferHandle {
    domain: &'static str,
    control: ExportControl,
}

struct Transfer<'a> {
    gateway: &'a CoreGateway,
    id: String,
    control: ExportControl,
    permit: Option<JobPermit>,
}

impl Transfer<'_> {
    fn cancelled(&self) -> bool {
        if self
            .permit
            .as_ref()
            .is_some_and(|permit| permit.cancel_token().is_cancelled())
        {
            self.control.cancel();
        }
        self.control.stage() == ExportStage::Cancelled
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        self.gateway.data.transfers.lock().unwrap().remove(&self.id);
        self.permit.take();
        self.gateway.sync_activity();
    }
}

const TID_HEADERS: [&str; 7] = [
    "Adv",
    "TID",
    "SID",
    "TSV",
    "Display TID",
    "elapsedMs",
    "arrivalAt",
];

const STATIC_HEADERS: [&str; 23] = [
    "Adv",
    "EC",
    "PID",
    "Shiny",
    "Nature",
    "Characteristic",
    "Species",
    "Ability",
    "Gender",
    "HP IV",
    "Atk IV",
    "Def IV",
    "SpA IV",
    "SpD IV",
    "Spe IV",
    "Height",
    "Weight",
    "Groups",
    "Stats",
    "Version",
    "TID",
    "SID",
    "Query PID",
];
const RECORD_HEADERS: [&str; 55] = [
    "runId",
    "round",
    "kind",
    "startedAt",
    "endedAt",
    "outcome",
    "seed0",
    "seed1",
    "target",
    "lockedAdv",
    "delay",
    "strategy",
    "candidateCount",
    "actualDelay",
    "researchCount",
    "warnings",
    "candidateId",
    "adv",
    "species",
    "shiny",
    "nature",
    "characteristic",
    "characteristicId",
    "ivs",
    "ability",
    "gender",
    "ec",
    "pid",
    "height",
    "weight",
    "matchedGroups",
    "syncSource",
    "reverseStatus",
    "tags",
    "stopCode",
    "stopDetail",
    "inputsStopped",
    "framePreserved",
    "framePath",
    "stopReport",
    "timeline",
    "snapshotId",
    "seedEpoch",
    "snapshotKind",
    "snapshotStatus",
    "parentSnapshotId",
    "reachableCount",
    "rowId",
    "source",
    "reachable",
    "evidenceId",
    "matchKind",
    "shinyGuardTriggered",
    "controllerNeutral",
    "candidateRefs",
];

impl CoreGateway {
    fn begin_transfer(
        &self,
        domain: &'static str,
        id: Option<String>,
    ) -> Result<(Transfer<'_>, ExportJob), GatewayError> {
        let id = id.unwrap_or_else(|| {
            format!(
                "gateway-transfer-{}",
                self.data.next_transfer.fetch_add(1, Ordering::Relaxed)
            )
        });
        if id.is_empty() || id.len() > 256 {
            return Err(GatewayError::new("导出操作编号无效"));
        }
        let job = ExportJob::default();
        let control = job.control();
        let permit = {
            let mut transfers = self.data.transfers.lock().unwrap();
            if transfers.contains_key(&id) {
                return Err(GatewayError::new("导出操作已在进行中"));
            }
            let permit = self
                .arbiter
                .background_jobs()
                .register(format!("{domain}.transfer"))
                .map_err(job_admission)?;
            transfers.insert(
                id.clone(),
                TransferHandle {
                    domain,
                    control: control.clone(),
                },
            );
            permit
        };
        self.sync_activity();
        Ok((
            Transfer {
                gateway: self,
                id,
                control,
                permit: Some(permit),
            },
            job,
        ))
    }

    pub(super) fn cancel_transfer(&self, domain: Option<&str>, id: Option<&str>) -> bool {
        if id.is_none() && domain != Some("tid") {
            return false;
        }
        self.data
            .transfers
            .lock()
            .unwrap()
            .iter()
            .fold(false, |cancelled, (key, operation)| {
                (domain.is_none_or(|domain| domain == operation.domain)
                    && id.is_none_or(|id| id == key)
                    && operation.control.cancel())
                    || cancelled
            })
    }

    fn send_rows<R, S>(
        &self,
        transfer: &Transfer<'_>,
        job: ExportJob,
        destination: Option<(&str, DelimitedFormat)>,
        headers: &[&str],
        rows: impl IntoIterator<Item = R>,
        current: impl Fn() -> bool,
    ) -> Result<Value, GatewayError>
    where
        R: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let cancelled = || {
            if transfer.control.stage() == ExportStage::Cancelled || transfer.cancelled() {
                true
            } else if !current() {
                transfer.control.cancel();
                true
            } else {
                false
            }
        };
        let cancelled_result = || {
            if destination.is_some()
                && matches!(
                    transfer_id_domain(self, &transfer.id),
                    Some("logs" | "static")
                )
            {
                json!({"cancelled": true})
            } else {
                json!({"rows": 0, "cancelled": true})
            }
        };
        if cancelled() {
            return Ok(cancelled_result());
        }
        // ExportJob 自行在各行间检查显式取消。这里同时转接排空令牌。
        let rows = rows.into_iter().take_while(|_| !transfer.cancelled());
        if let Some((name, format)) = destination {
            let path = self.host.save_path(name)?;
            if cancelled() {
                return Ok(cancelled_result());
            }
            let Some(path) = path else {
                return Ok(cancelled_result());
            };
            let pending = job.prepare_guarded(path, format, headers, rows, |permit| {
                if !cancelled() {
                    permit.begin();
                }
            });
            let result = match pending.and_then(|pending| pending.commit()) {
                Ok(result) => result,
                Err(ExportError::Cancelled) => return Ok(cancelled_result()),
                Err(error) => return Err(GatewayError::from_error(error)),
            };
            return Ok(json!({"path": result.path, "rows": result.rows}));
        }
        let data = format_clipboard(DelimitedFormat::Tsv, headers, rows, CLIPBOARD_LIMIT);
        if cancelled() {
            return Ok(cancelled_result());
        }
        let data = data.map_err(GatewayError::from_error)?;
        if data.rows == 0 {
            return Ok(json!({"rows": 0}));
        }
        // 提交到剪贴板的时刻与取消命令在同一注册锁内决出先后。
        let transfers = self.data.transfers.lock().unwrap();
        if cancelled() {
            return Ok(json!({"rows": 0, "cancelled": true}));
        }
        self.host.write_clipboard(&data.text)?;
        transfer.control.cancel();
        drop(transfers);
        Ok(json!({"rows": data.rows}))
    }

    pub(super) fn transfer_tid(&self, scope: Scope, export: bool) -> Result<Value, GatewayError> {
        let Some(source) = scope.table() else {
            return Ok(json!({"rows": 0}));
        };
        let Some(view) = self.prepare_tid_page(&scope, false) else {
            return Ok(json!({"rows": 0}));
        };
        let (transfer, job) = self.begin_transfer("tid", scope.operation_id)?;
        let existing = self.ledger.tid_table(&source);
        let current = || match (&source, &view) {
            (TableSource::Manual(id), _) => self
                .data
                .tid
                .lock()
                .unwrap()
                .completed
                .as_ref()
                .is_some_and(|(current, _)| current == id),
            (TableSource::Round(_), _) => existing.as_ref().is_some_and(|current| {
                self.ledger
                    .tid_table(&source)
                    .is_some_and(|table| Arc::ptr_eq(current, &table))
            }),
        };
        let adv = scope.adv;
        if export && existing.is_some() {
            let name = "训练家 ID.csv";
            let path = self.host.save_path(name)?;
            if transfer.cancelled() || !current() || path.is_none() {
                return Ok(json!({"rows": 0, "cancelled": true}));
            }
            // 账本在发布 Saving 时再次核对数据源，清空或换表可阻止尚未提交的导出。
            let pending = self.ledger.prepare_tid_export(
                &source,
                adv,
                job,
                path.unwrap(),
                DelimitedFormat::Csv,
            );
            return match pending {
                Ok(Some(pending)) => {
                    let result = pending.commit().map_err(GatewayError::from_error)?;
                    Ok(json!({"path": result.path, "rows": result.rows}))
                }
                Ok(None) => Ok(json!({"rows": 0})),
                Err(ExportError::Cancelled) => Ok(json!({"rows": 0, "cancelled": true})),
                Err(error) => Err(GatewayError::from_error(error)),
            };
        }
        let offset = match (&view, adv) {
            (TidView::Virtual(_, false), Some(adv)) => adv.min(view.total() as u64) as usize,
            _ => 0,
        };
        let rows = view
            .iter(offset)
            .filter(|row| adv.is_none_or(|adv| adv == row.adv))
            .take(if adv.is_some() { 1 } else { usize::MAX });
        self.send_rows(
            &transfer,
            job,
            export.then_some(("训练家 ID.csv", DelimitedFormat::Csv)),
            &TID_HEADERS,
            rows.map(|row| tid_fields(&row)),
            current,
        )
    }

    pub(super) fn transfer_static(
        &self,
        scope: Scope,
        export: bool,
    ) -> Result<Value, GatewayError> {
        let id = scope
            .job_id
            .ok_or_else(|| GatewayError::new("缺少定点作业编号"))?;
        let source = TableSource::Manual(id.clone());
        let (table, profile) = {
            let state = self.data.static_jobs.lock().unwrap();
            let Some(job) = state.completed.as_ref().filter(|job| job.id == id) else {
                return Ok(json!({"rows": 0}));
            };
            let Some(table) = self.data.static_tables.get(&source) else {
                return Ok(json!({"rows": 0}));
            };
            (table, job.profile.clone())
        };
        let destination = if export {
            Some(match scope.format.as_deref() {
                Some("csv") => ("定点结果.csv", DelimitedFormat::Csv),
                Some("txt") => ("定点结果.txt", DelimitedFormat::Tsv),
                _ => return Err(GatewayError::new("定点结果导出格式必须为 csv 或 txt")),
            })
        } else {
            None
        };
        let (transfer, job) = self.begin_transfer("static", scope.operation_id)?;
        let index = scope
            .adv
            .and_then(|adv| u32::try_from(adv).ok())
            .and_then(|adv| table.columns().adv.binary_search(&adv).ok());
        let (offset, limit) = if scope.adv.is_some() {
            (index.unwrap_or(table.len()), usize::from(index.is_some()))
        } else {
            (0, table.len())
        };
        let rows = (offset..offset + limit)
            .filter_map(|index| table.row(index))
            .map(|row| static_fields(&row, &profile));
        self.send_rows(&transfer, job, destination, &STATIC_HEADERS, rows, || {
            self.data
                .static_tables
                .get(&source)
                .is_some_and(|current| Arc::ptr_eq(&current, &table))
        })
    }

    pub(super) fn transfer_records(
        &self,
        scope: Scope,
        export: bool,
    ) -> Result<Value, GatewayError> {
        if scope
            .scope
            .as_deref()
            .is_some_and(|scope| !matches!(scope, "snapshot" | "round" | "session"))
        {
            return Err(GatewayError::new("记录范围无效"));
        }
        if scope.round.is_some() && scope.run_id.is_none()
            || scope.scope.as_deref() == Some("snapshot") && scope.snapshot_id.is_none()
            || scope.scope.as_deref() == Some("round") && scope.round.is_none()
        {
            return Err(GatewayError::new("记录范围缺少标识"));
        }
        let snapshot_key = scope.snapshot_id.as_ref().and_then(|id| {
            self.data
                .searches
                .lock()
                .unwrap()
                .get(id)
                .map(|entry| entry.key.clone())
        });
        let run_id = scope
            .run_id
            .as_deref()
            .or_else(|| snapshot_key.as_ref().map(|key| key.run_id.as_str()));
        let rounds = self.round_snapshots(run_id);
        let mut keys = Vec::new();
        let mut entries = Vec::new();
        for round in rounds {
            if scope
                .round
                .or_else(|| snapshot_key.as_ref().map(|key| key.round))
                .is_some_and(|selected| round.summary.key.round != selected)
            {
                continue;
            }
            let key = round.summary.key.clone();
            let selected = scope.candidate_id.is_some() || scope.row_id.is_some();
            let mut views: Vec<_> = {
                let searches = self.data.searches.lock().unwrap();
                searches
                    .values()
                    .filter(|item| {
                        item.key == key
                            && scope
                                .snapshot_id
                                .as_ref()
                                .is_none_or(|id| item.meta["snapshotId"].as_str() == Some(id))
                            && (!selected
                                || scope.snapshot_id.is_some()
                                || item.meta["snapshotId"].as_str()
                                    == round.summary.snapshot_id.as_deref())
                    })
                    .map(|item| {
                        // SPEC-19：反查发生在锁帧归档之后。当前快照须与分页共用账本中
                        // 已追加证据的表，重搜前的历史快照仍取各自的冻结表。
                        let table = if item.meta["snapshotId"].as_str()
                            == round.summary.snapshot_id.as_deref()
                        {
                            round.candidates.clone()
                        } else {
                            Some(item.table.clone())
                        };
                        (Some(item.meta.clone()), table)
                    })
                    .collect()
            };
            views
                .sort_by_key(|(meta, _)| meta.as_ref().and_then(|meta| meta["createdAt"].as_u64()));
            if views.is_empty() {
                let table = self.candidate_table(&round, scope.snapshot_id.as_deref());
                if table.is_none() && (scope.snapshot_id.is_some() || selected) {
                    continue;
                }
                views.push((None, table));
            }
            for (meta, table) in views {
                let picked = table
                    .as_ref()
                    .and_then(|table| find_candidate(table, &scope));
                if selected && picked.is_none() {
                    continue;
                }
                keys.push(key.clone());
                entries.push((round.clone(), meta, table, picked));
            }
        }
        if entries.is_empty() {
            return Ok(json!({"rows": 0}));
        }
        let (transfer, job) = self.begin_transfer("records", scope.operation_id)?;
        let rows = entries.iter().flat_map(|(round, meta, table, picked)| {
            let len = table.as_ref().map_or(0, |table| table.table().len());
            let indices = picked.map_or(0..len.max(1), |i| i..i + 1);
            indices.enumerate().map(move |(offset, index)| {
                record_fields(
                    round,
                    meta.as_ref(),
                    table.as_ref().and_then(|table| table.table().row(index)),
                    offset == 0,
                )
            })
        });
        self.send_rows(
            &transfer,
            job,
            export.then_some(("轮次记录.csv", DelimitedFormat::Csv)),
            &RECORD_HEADERS,
            rows,
            || {
                let snapshot = self.ledger.snapshot();
                keys.iter().all(|key| snapshot.round(key).is_some())
            },
        )
    }

    pub(super) fn export_logs(&self, filter: LogFilter) -> Result<Value, GatewayError> {
        let rows = self.query_logs(&filter, usize::MAX);
        let (transfer, job) = self.begin_transfer("logs", filter.operation_id)?;
        let name = filter
            .run_id
            .as_deref()
            .filter(|id| {
                id.len() <= 64
                    && !id.is_empty()
                    && id
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
            })
            .unwrap_or("session");
        let name = format!("日志_{name}.txt");
        // 保留前七列的既有位置，末列 JSON 可用于回放采齐后求解失败的眨眼数据。
        const COLUMNS: [&str; 8] = [
            "id", "ts", "level", "source", "runId", "round", "text", "context",
        ];
        self.send_rows(
            &transfer,
            job,
            Some((&name, DelimitedFormat::Tsv)),
            &COLUMNS,
            rows.iter().map(|entry| {
                let value = log_entry_wire(entry);
                COLUMNS.map(|key| cell(&value[key]))
            }),
            || true,
        )
    }
}

fn transfer_id_domain(gateway: &CoreGateway, id: &str) -> Option<&'static str> {
    gateway
        .data
        .transfers
        .lock()
        .unwrap()
        .get(id)
        .map(|handle| handle.domain)
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn static_fields(row: &StaticRow, profile: &Value) -> Vec<String> {
    let value = static_wire(row);
    let mut fields: Vec<_> = [
        "adv",
        "ec",
        "pid",
        "shiny",
        "nature",
        "characteristic",
        "species",
        "ability",
        "gender",
    ]
    .into_iter()
    .map(|key| cell(&value[key]))
    .collect();
    fields.extend(row.ivs.into_iter().map(|value| value.to_string()));
    fields.extend(
        ["height", "weight", "matchedGroups", "stats"]
            .into_iter()
            .map(|key| cell(&value[key])),
    );
    fields.extend(
        ["version", "tid", "sid", "pid"]
            .into_iter()
            .map(|key| cell(&profile[key])),
    );
    fields
}

fn record_fields(
    round: &bdsp_ledger::RoundSnapshot,
    meta: Option<&Value>,
    candidate: Option<Candidate>,
    first: bool,
) -> Vec<String> {
    let mut summary = round_summary_wire(&round.summary);
    for field in ["target", "delay", "strategy"] {
        summary[field] = summary["frozen"][field].clone();
    }
    if let Some(meta) = meta {
        for (target, field) in [
            ("snapshotId", "snapshotId"),
            ("seedEpoch", "seedEpoch"),
            ("snapshotKind", "kind"),
            ("snapshotStatus", "status"),
            ("parentSnapshotId", "parentSnapshotId"),
            ("reachableCount", "reachableCount"),
            ("candidateCount", "rawCount"),
            ("lockedAdv", "lockedAdv"),
        ] {
            summary[target] = meta[field].clone();
        }
        for field in ["seed0", "seed1"] {
            summary[field] = meta["seed"][field].clone();
        }
    }
    if let Some(candidate) = candidate {
        let row = candidate_wire(&candidate);
        for (field, value) in row.as_object().expect("候选字段对象") {
            summary[field] = value.clone();
        }
        summary["candidateId"] = json!(candidate.id);
        if let Some(reverse) = &round.reverse
            && reverse
                .candidates
                .iter()
                .any(|reference| candidate.row_id.as_deref() == Some(reference.row_id.as_str()))
        {
            summary["evidenceId"] = json!(reverse.evidence_id);
            summary["matchKind"] = json!(reverse.match_kind);
        }
    }
    if let Some(report) = &round.stop_report {
        let report = stop_report_wire(report);
        for (target, field) in [
            ("stopCode", "code"),
            ("stopDetail", "detail"),
            ("inputsStopped", "inputsStopped"),
            ("framePreserved", "framePreserved"),
            ("framePath", "framePath"),
            ("controllerNeutral", "controllerNeutral"),
            ("candidateRefs", "candidateRefs"),
        ] {
            summary[target] = report[field].clone();
        }
        if first {
            summary["stopReport"] = report;
        }
    }
    if first {
        summary["timeline"] = json!(
            round
                .timeline()
                .map(|item| timeline_wire(item))
                .collect::<Vec<_>>()
        );
    }
    RECORD_HEADERS
        .into_iter()
        .map(|key| cell(&summary[key]))
        .collect()
}
