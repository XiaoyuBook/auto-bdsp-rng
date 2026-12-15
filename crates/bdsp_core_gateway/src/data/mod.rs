//! 数据请求的前端投影、后台计算和宿主文件传输。

mod export;
mod iv;
mod logs;
mod search_archive;
mod static_search;
mod tid;

use crate::{CoreGateway, GatewayError, decode};
use bdsp_ledger::{Candidate, RoundKey, RoundSummary, StopReport, TableSource};
use bdsp_rng::{prng::SeedPair64, species};
use export::TransferHandle;
use iv::calculate_ivs;
pub(crate) use logs::log_entry_wire;
use logs::{LogFilter, SessionLog};
use search_archive::ArchivedSearch;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use static_search::{StaticJobs, StaticQuery, StaticTable, check_static_filters};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, atomic::AtomicU64},
};
use table_and_logs::{SortDirection, TableRegistry};
use tid::ManualTid;

const PAGE_LIMIT: usize = 1_000;
const CHUNK: u64 = 8_192;

#[derive(Default)]
pub(crate) struct DataState {
    tid: Mutex<ManualTid>,
    tid_targets: Mutex<HashMap<RoundKey, Arc<HashSet<u64>>>>,
    static_jobs: Mutex<StaticJobs>,
    static_tables: TableRegistry<StaticTable>,
    searches: Mutex<HashMap<String, ArchivedSearch>>,
    transfers: Mutex<HashMap<String, TransferHandle>>,
    next_transfer: AtomicU64,
    presets: Mutex<()>,
    log: Mutex<Option<SessionLog>>,
}

fn wire<T: Serialize>(item: &T) -> Value {
    serde_json::to_value(item).expect("数据投影仅包含固定 JSON 类型")
}

fn hex_seed(text: &str) -> Result<u64, GatewayError> {
    if text.is_empty() || text.len() > 16 || !text.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(GatewayError::new("Seed 需要 1 至 16 位十六进制字符"));
    }
    u64::from_str_radix(text, 16).map_err(GatewayError::from_error)
}

fn seed_pair(seed0: &str, seed1: &str) -> Result<SeedPair64, GatewayError> {
    let seed = SeedPair64(hex_seed(seed0)?, hex_seed(seed1)?);
    if seed == SeedPair64(0, 0) {
        return Err(GatewayError::new("两个 Seed 不能同时为 0"));
    }
    Ok(seed)
}

pub(crate) fn candidate_wire(candidate: &Candidate) -> Value {
    let mut value = wire(candidate);
    for (key, input) in [("ec", &candidate.ec), ("pid", &candidate.pid)] {
        if let Ok(number) = u32::from_str_radix(input, 16) {
            value[key] = json!(format!("{number:08X}"));
        }
    }
    value
}

pub(crate) fn round_summary_wire(summary: &RoundSummary) -> Value {
    let mut value = wire(summary);
    for (key, input) in [("seed0", &summary.seed0), ("seed1", &summary.seed1)] {
        if let Some(number) = input
            .as_deref()
            .and_then(|seed| u64::from_str_radix(seed, 16).ok())
        {
            value[key] = json!(format!("{number:016X}"));
        }
    }
    value
}

pub(crate) fn stop_report_wire(report: &StopReport) -> Value {
    wire(report)
}
pub(crate) fn timeline_wire(item: &bdsp_ledger::TimelineItem) -> Value {
    wire(item)
}
pub(crate) fn progress_wire(progress: &bdsp_ledger::Progress) -> Value {
    wire(progress)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Scope {
    run_id: Option<String>,
    round: Option<u32>,
    table_id: Option<String>,
    job_id: Option<String>,
    snapshot_id: Option<String>,
    row_id: Option<String>,
    candidate_id: Option<String>,
    scope: Option<String>,
    operation_id: Option<String>,
    adv: Option<u64>,
    format: Option<String>,
}

impl Scope {
    fn key(&self) -> Option<RoundKey> {
        Some(RoundKey::new(self.run_id.as_deref()?, self.round?))
    }
    fn table(&self) -> Option<TableSource> {
        self.table_id
            .clone()
            .map(TableSource::Manual)
            .or_else(|| self.key().map(TableSource::Round))
    }
}

#[derive(Deserialize)]
struct PageSort<K> {
    key: K,
    dir: i8,
}

fn job_admission(error: arbiter::AdmissionError) -> GatewayError {
    GatewayError::coded(
        "BACKGROUND_JOB_REJECTED",
        format!("无法登记后台作业：{error:?}"),
    )
}
fn direction(dir: i8) -> Result<SortDirection, GatewayError> {
    match dir {
        1 => Ok(SortDirection::Ascending),
        -1 => Ok(SortDirection::Descending),
        _ => Err(GatewayError::new("排序方向必须为 1 或 -1")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageRequest<K> {
    #[serde(flatten)]
    scope: Scope,
    offset: usize,
    limit: usize,
    sort: Option<PageSort<K>>,
    only_targets: Option<bool>,
    find_prefix: Option<String>,
    target_adv: Option<u64>,
    q: Option<String>,
}

fn with_index(mut value: Value, index: Option<usize>) -> Value {
    if let Some(index) = index {
        value["foundIndex"] = json!(index);
    }
    value
}

fn check_prefix(value: Option<String>) -> Result<Option<String>, GatewayError> {
    if value.as_ref().is_some_and(|text| text.chars().count() > 32) {
        return Err(GatewayError::new("查找前缀最多 32 字符"));
    }
    Ok(value.map(|text| text.trim().to_owned()))
}

fn label_index(text: &str, labels: &[&str]) -> Result<u8, GatewayError> {
    labels
        .iter()
        .position(|name| *name == text)
        .map(|i| i as u8)
        .ok_or_else(|| GatewayError::new(format!("无法识别选项：{text}")))
}

impl CoreGateway {
    pub(crate) fn request_data(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "tid.table.generate" => self.generate_tid(decode(payload)?),
            "tid.table.cancelGeneration" => {
                if let Some(id) = self.data.tid.lock().unwrap().generating {
                    self.arbiter.background_jobs().cancel(id);
                }
                Ok(Value::Null)
            }
            "tid.rows" => self.page_tid(decode(payload)?),
            "records.rounds" => Ok(self.record_rounds(decode::<Scope>(payload)?.run_id.as_deref())),
            "records.snapshots" => Ok(self.record_snapshots(decode(payload)?)),
            "records.reverseEvidence" => Ok(self.reverse_evidence(decode(payload)?)),
            "records.candidates" => self.page_candidates(decode(payload)?),
            "records.clear" => self.clear_records(payload),
            "records.stopReport" | "records.timeline" => {
                let scope: Scope = decode(payload)?;
                let snapshot = self.ledger.snapshot();
                let round = scope.key().and_then(|key| snapshot.round(&key));
                if command == "records.stopReport" {
                    Ok(round
                        .and_then(|round| round.stop_report.as_deref())
                        .map_or(Value::Null, stop_report_wire))
                } else {
                    Ok(json!(
                        round
                            .into_iter()
                            .flat_map(|round| round.timeline())
                            .map(|item| timeline_wire(item))
                            .collect::<Vec<_>>()
                    ))
                }
            }
            "logs.query" => {
                let filter: LogFilter = decode(payload)?;
                Ok(json!(
                    self.query_logs(&filter, 100)
                        .iter()
                        .map(|entry| log_entry_wire(entry))
                        .collect::<Vec<_>>()
                ))
            }
            "logs.settings" => Ok(self.log_settings_wire()),
            "logs.saveSettings" => self.save_log_settings(decode(payload)?),
            "static.presets" => self.presets(None, None),
            "static.savePreset" => {
                check_static_filters(&payload)?;
                self.presets(Some(decode(payload)?), None)
            }
            "static.deletePreset" => {
                #[derive(Deserialize)]
                struct Name {
                    name: String,
                }
                self.presets(None, Some(decode::<Name>(payload)?.name))
            }
            "static.generate" => {
                #[derive(Deserialize)]
                struct Request {
                    query: StaticQuery,
                }
                let query = &payload["query"];
                check_static_filters(query)?;
                if let Some(profile) = query.get("profile") {
                    crate::gateway::check_object(profile, &[], &["version"])?;
                }
                self.generate_static(decode::<Request>(payload)?.query)
            }
            "static.cancel" => {
                let scope: Scope = decode(payload)?;
                let jobs = self.data.static_jobs.lock().unwrap();
                if let Some((id, _)) = jobs
                    .active
                    .filter(|(id, _)| scope.job_id.as_deref() == Some(id.to_string().as_str()))
                {
                    self.arbiter.background_jobs().cancel(id);
                }
                Ok(Value::Null)
            }
            "static.page" => self.page_static(decode(payload)?),
            "transfer.cancel"
            | "records.cancelTransfer"
            | "logs.cancelTransfer"
            | "tid.table.cancelTransfer" => {
                let scope: Scope = decode(payload)?;
                let domain = match command {
                    "records.cancelTransfer" => Some("records"),
                    "logs.cancelTransfer" => Some("logs"),
                    "tid.table.cancelTransfer" => Some("tid"),
                    _ => None,
                };
                Ok(
                    json!({"cancelled": self.cancel_transfer(domain, scope.operation_id.as_deref())}),
                )
            }
            "tid.table.copy" | "tid.table.export" => {
                self.transfer_tid(decode(payload)?, command.ends_with(".export"))
            }
            "records.copy" | "records.export" => {
                self.transfer_records(decode(payload)?, command.ends_with(".export"))
            }
            "static.copy" | "static.export" => {
                self.transfer_static(decode(payload)?, command.ends_with(".export"))
            }
            "logs.export" => self.export_logs(decode(payload)?),
            "iv.species" => Ok(json!(
                (1..=493)
                    .filter_map(
                        |id| species::species_name(id).map(|name| json!({"id": id, "name": name}))
                    )
                    .collect::<Vec<_>>()
            )),
            "iv.calc" => calculate_ivs(decode(payload)?),
            _ => Err(GatewayError::coded(
                "UNKNOWN_COMMAND",
                format!("未知数据命令：{command}"),
            )),
        }
    }
}
