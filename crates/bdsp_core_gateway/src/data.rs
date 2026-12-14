//! 数据请求的前端投影、后台计算和宿主文件传输。

use crate::{CoreGateway, GatewayError, decode, encode, wall_ms};
use arbiter::{JobPermit, JobProgress};
use bdsp_config_store::configs::{ConfigStore, validate_stat_bounds};
use bdsp_ledger::{
    Candidate, CandidateTable, RoundKey, RoundSummary, StopReport, TableSource, TidColumns, TidRow,
    TidSortKey, TidTable,
};
use bdsp_rng::{
    filter::{self, TargetFilter},
    generator::{self, Lead, ScanRange, StaticRequest, StaticRow, TrainerProfile},
    iv_calc::{self, StatObservation},
    prng::SeedPair64,
    species::{self, CHARACTERISTICS, GameVersion, NATURES},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use table_and_logs::{
    ColumnStore, ColumnarTable, DelimitedFormat, ExportControl, ExportError, ExportJob,
    ExportStage, LogEntry, LogLevel, LogQuery, SortDirection, SortKey, TableRegistry,
    format_clipboard,
};

const PAGE_LIMIT: usize = 1_000;
const CLIPBOARD_LIMIT: usize = 32_000_000;
const STATIC_LIMIT: usize = 5_000_000;
const TID_SORT_LIMIT: usize = 2_000_000;
const TID_MATCH_LIMIT: usize = 10_000;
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

#[derive(Default)]
struct ManualTid {
    generating: Option<u64>,
    completed: Option<(String, ManualRows)>,
}

#[derive(Clone)]
struct ArchivedSearch {
    key: RoundKey,
    meta: Value,
    table: Arc<CandidateTable>,
}

#[derive(Default)]
struct StaticJobs {
    active: Option<(u64, u64)>,
    completed: Option<StaticCompleted>,
    sorted: Option<(String, StaticSort, SortDirection, StaticTable)>,
}

#[derive(Clone)]
struct StaticCompleted {
    id: String,
    scanned: u64,
    profile: Value,
}

#[derive(Clone)]
struct TransferHandle {
    domain: &'static str,
    control: ExportControl,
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

pub(crate) fn log_entry_wire(entry: &LogEntry) -> Value {
    let mut value = json!({"id": entry.log_seq, "ts": entry.message.ts, "level": entry.message.level,
        "source": entry.message.source, "text": entry.message.summary});
    if let Some(run_id) = &entry.message.run_id {
        value["runId"] = json!(run_id);
    }
    if let Some(round) = entry.message.round {
        value["round"] = json!(round);
    }
    if !entry.message.context.is_empty() {
        value["context"] = json!(entry.message.context);
    }
    value
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LogFilter {
    run_id: Option<String>,
    round: Option<u32>,
    sources: Option<Vec<String>>,
    level: Option<LogLevel>,
    min_level: Option<LogLevel>,
    q: Option<String>,
    after_id: Option<u64>,
    limit: Option<usize>,
    operation_id: Option<String>,
}

impl LogFilter {
    fn query<'a>(&'a self, sources: &'a Option<Vec<&'a str>>) -> LogQuery<'a> {
        LogQuery {
            run_id: self.run_id.as_deref(),
            round: self.round,
            sources: sources.as_deref(),
            level: self.level,
            min_level: self.min_level,
            keyword: self.q.as_deref().map(str::trim),
            since_seq: self.after_id,
        }
    }
}

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct LogPreference {
    auto_save: bool,
}

struct SessionLog {
    preference: LogPreference,
    error: Option<String>,
    write_error: Option<String>,
    last: u64,
    file: Option<BufWriter<File>>,
}

impl SessionLog {
    fn load(config_dir: &std::path::Path) -> Self {
        let result = fs::read(config_dir.join("logs.json"));
        let (preference, error) = match result {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(prefs) => (prefs, None),
                Err(err) => (LogPreference::default(), Some(err.to_string())),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (LogPreference::default(), None),
            Err(err) => (LogPreference::default(), Some(err.to_string())),
        };
        Self {
            preference,
            error,
            write_error: None,
            last: 0,
            file: None,
        }
    }

    fn settings(&self, config_dir: &std::path::Path) -> Value {
        let mut result =
            json!({"autoSave": self.preference.auto_save, "logDirectory": config_dir.join("logs")});
        if let Some(err) = &self.error {
            result["error"] = json!(err);
        }
        if let Some(err) = &self.write_error {
            result["writeError"] = json!(err);
        }
        result
    }

    fn open(&mut self, config_dir: &std::path::Path) -> io::Result<()> {
        let folder = config_dir.join("logs");
        fs::create_dir_all(&folder)?;
        for suffix in 0..100 {
            let path = folder.join(format!(
                "session-{}-{}-{suffix}.jsonl",
                wall_ms(),
                std::process::id()
            ));
            match OpenOptions::new().create_new(true).write(true).open(path) {
                Ok(file) => {
                    self.file = Some(BufWriter::new(file));
                    return Ok(());
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "无法分配会话日志文件",
        ))
    }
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

    pub(crate) fn log_settings_wire(&self) -> Value {
        let mut log = self.data.log.lock().unwrap();
        log.get_or_insert_with(|| SessionLog::load(&self.config_dir))
            .settings(&self.config_dir)
    }

    fn save_log_settings(&self, preference: LogPreference) -> Result<Value, GatewayError> {
        let result = {
            let mut guard = self.data.log.lock().unwrap();
            let log = guard.get_or_insert_with(|| SessionLog::load(&self.config_dir));
            fs::create_dir_all(&self.config_dir).map_err(GatewayError::from_error)?;
            let tmp = self
                .config_dir
                .join(format!("logs.json.{}.tmp", std::process::id()));
            let persist = (|| {
                let mut file = File::create(&tmp)?;
                serde_json::to_writer(&mut file, &preference)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&tmp, self.config_dir.join("logs.json"))
            })();
            if let Err(err) = persist {
                let _ = fs::remove_file(tmp);
                return Err(GatewayError::from_error(err));
            }
            if preference.auto_save != log.preference.auto_save {
                log.last = self.logs.query(LogQuery::default()).latest_seq;
                if !preference.auto_save
                    && let Some(mut file) = log.file.take()
                {
                    file.flush()
                        .and_then(|()| file.get_ref().sync_all())
                        .map_err(GatewayError::from_error)?;
                }
                log.write_error = None;
            }
            log.preference = preference;
            log.error = None;
            log.settings(&self.config_dir)
        };
        self.emit(json!({"type": "logs.settings", "settings": result}));
        Ok(result)
    }

    /// 保存启用之后发布的日志，按 LogHub 游标追加并避免并发重复写入。
    pub(crate) fn persist_logs(&self) {
        let result = {
            let mut guard = self.data.log.lock().unwrap();
            let log = guard.get_or_insert_with(|| SessionLog::load(&self.config_dir));
            if !log.preference.auto_save || log.write_error.is_some() {
                return;
            }
            let page = self.logs.query(LogQuery {
                since_seq: Some(log.last),
                ..Default::default()
            });
            if page.entries.is_empty() {
                return;
            }
            let written = (|| -> io::Result<()> {
                if log.file.is_none() {
                    log.open(&self.config_dir)?;
                }
                let file = log.file.as_mut().expect("会话日志已打开");
                for entry in page.entries {
                    serde_json::to_writer(&mut *file, &log_entry_wire(&entry))?;
                    file.write_all(b"\n")?;
                    log.last = entry.log_seq;
                }
                file.flush()
            })();
            written.err().map(|err| {
                log.write_error = Some(err.to_string());
                log.settings(&self.config_dir)
            })
        };
        if let Some(settings) = result {
            self.emit(json!({"type": "logs.settings", "settings": settings}));
        }
    }

    /// 重试打开日志或完成 `flush`/`sync_all`。曾经部分写入的文件不能盲目重放。
    pub(crate) fn retry_shutdown_flush(&self) -> Result<bool, GatewayError> {
        if let Some(log) = self.data.log.lock().unwrap().as_mut() {
            if log.write_error.is_some() && log.file.is_some() {
                return Ok(false);
            }
            log.write_error = None;
        }
        self.flush_logs()?;
        Ok(true)
    }

    pub(crate) fn flush_logs(&self) -> Result<(), GatewayError> {
        self.persist_logs();
        self.logs.flush().map_err(GatewayError::from_error)?;
        let mut guard = self.data.log.lock().unwrap();
        if let Some(log) = guard.as_mut() {
            if let Some(err) = &log.write_error {
                return Err(GatewayError::new(err));
            }
            if let Some(file) = log.file.as_mut() {
                file.flush()
                    .and_then(|()| file.get_ref().sync_all())
                    .map_err(GatewayError::from_error)?;
            }
        }
        Ok(())
    }

    fn query_logs(&self, filter: &LogFilter, fallback: usize) -> Vec<Arc<LogEntry>> {
        let sources = filter
            .sources
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());
        let mut entries = self.logs.query(filter.query(&sources)).entries;
        let limit = filter.limit.unwrap_or(fallback);
        let excess = entries.len().saturating_sub(limit);
        if excess > 0 {
            entries.drain(..excess);
        }
        entries
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TidQuery {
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
enum ManualRows {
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

struct VirtualTid {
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

fn tid_fields(row: &TidRow) -> [String; 7] {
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

const TID_HEADERS: [&str; 7] = [
    "Adv",
    "TID",
    "SID",
    "TSV",
    "Display TID",
    "elapsedMs",
    "arrivalAt",
];

impl CoreGateway {
    pub(crate) fn remember_tid_targets(&self, key: &RoundKey, matches: &[u64]) {
        self.data
            .tid_targets
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::new(matches.iter().copied().collect()));
    }

    fn generate_tid(&self, mut query: TidQuery) -> Result<Value, GatewayError> {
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

    fn prepare_tid_page(&self, scope: &Scope, only_targets: bool) -> Option<TidView> {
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

    fn page_tid(&self, request: PageRequest<TidSortKey>) -> Result<Value, GatewayError> {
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

enum TidView {
    Columnar(TidTable),
    Virtual(Arc<VirtualTid>, bool),
}

impl TidView {
    fn total(&self) -> usize {
        match self {
            Self::Columnar(table) => table.len(),
            Self::Virtual(table, only) => table.total(*only),
        }
    }
    fn iter(&self, offset: usize) -> Box<dyn Iterator<Item = TidRow> + '_> {
        match self {
            Self::Columnar(table) => {
                Box::new((offset..table.len()).filter_map(|index| table.row(index)))
            }
            Self::Virtual(table, only) => Box::new(table.rows_from(offset, *only)),
        }
    }
}

fn check_prefix(value: Option<String>) -> Result<Option<String>, GatewayError> {
    if value.as_ref().is_some_and(|text| text.chars().count() > 32) {
        return Err(GatewayError::new("查找前缀最多 32 字符"));
    }
    Ok(value.map(|text| text.trim().to_owned()))
}

impl CoreGateway {
    /// 冻结发布时的候选表。后续重搜不会改变历史分页及导出的数据源。
    pub(crate) fn remember_search(&self, snapshot_id: &str, run_id: &str, round: u32, meta: Value) {
        let key = RoundKey::new(run_id, round);
        let mut searches = self.data.searches.lock().unwrap();
        if let Some(table) = self
            .ledger
            .snapshot()
            .round(&key)
            .and_then(|round| round.candidates.clone())
        {
            searches.insert(snapshot_id.into(), ArchivedSearch { key, meta, table });
        }
    }

    fn round_snapshots(&self, run_id: Option<&str>) -> Vec<Arc<bdsp_ledger::RoundSnapshot>> {
        let snapshot = self.ledger.snapshot();
        let mut rounds: Vec<_> = snapshot.history(run_id).cloned().collect();
        rounds.extend(
            snapshot
                .active()
                .filter(|round| run_id.is_none_or(|id| round.summary.key.run_id == id))
                .cloned(),
        );
        rounds.sort_by_key(|round| {
            std::cmp::Reverse((round.summary.started_at, round.summary.key.round))
        });
        rounds
    }

    fn record_rounds(&self, run_id: Option<&str>) -> Value {
        // SPEC-11 / SPEC-LOOP: 手动核对与已确认未闪的轮次独立归档，停机报告的 code 不替换 outcome。
        json!(
            self.round_snapshots(run_id)
                .iter()
                .map(|round| round_summary_wire(&round.summary))
                .collect::<Vec<_>>()
        )
    }

    fn record_snapshots(&self, scope: Scope) -> Value {
        let Some(key) = scope.key() else {
            return json!([]);
        };
        let snapshot = self.ledger.snapshot();
        let Some(round) = snapshot.round(&key) else {
            return json!([]);
        };
        let mut entries: Vec<_> = self
            .data
            .searches
            .lock()
            .unwrap()
            .values()
            .filter(|item| item.key == key)
            .map(|item| item.meta.clone())
            .collect();
        if entries.is_empty()
            && let Some(id) = &round.summary.snapshot_id
        {
            let summary = &round.summary;
            let seed = round_summary_wire(summary);
            let mut meta = json!({"snapshotId": id, "runId": key.run_id, "round": key.round, "searchId": id, "seedEpoch": 0, "createdAt": summary.started_at,
                "kind": "legacy", "status": "done", "seed": {}, "rawCount": summary.candidate_count, "reachableCount": summary.candidate_count});
            for field in ["seed0", "seed1"] {
                if let Some(value) = seed.get(field) {
                    meta["seed"][field] = value.clone();
                }
            }
            if let Some(adv) = summary.locked_adv {
                meta["lockedAdv"] = json!(adv);
            }
            entries.push(meta);
        }
        entries.sort_by(|a, b| {
            a["createdAt"]
                .as_u64()
                .cmp(&b["createdAt"].as_u64())
                .then_with(|| a["searchId"].as_u64().cmp(&b["searchId"].as_u64()))
                .then_with(|| a["snapshotId"].as_str().cmp(&b["snapshotId"].as_str()))
        });
        json!(entries)
    }

    fn reverse_evidence(&self, request: ReverseRequest) -> Value {
        let rows: Vec<_> = self.round_snapshots(None).iter().filter_map(|round| {
            let reverse = round.reverse.as_ref()?;
            if reverse.snapshot_id != request.snapshot_id || request.evidence_id.as_ref().is_some_and(|id| reverse.evidence_id != *id) { return None; }
            let rows: Vec<_> = round.candidates.as_ref().into_iter().flat_map(|table| {
                reverse.candidates.iter().filter_map(|reference| {
                    table.find_row(Some(&reference.snapshot_id), &reference.row_id)
                        .and_then(|index| table.table().row(index))
                        .map(|row| candidate_wire(&row))
                })
            }).collect();
            Some(json!({"snapshotId": reverse.snapshot_id, "evidenceId": reverse.evidence_id, "matchKind": reverse.match_kind, "rows": rows}))
        }).collect();
        json!(rows)
    }

    fn candidate_table(
        &self,
        round: &bdsp_ledger::RoundSnapshot,
        snapshot_id: Option<&str>,
    ) -> Option<Arc<CandidateTable>> {
        if let Some(id) = snapshot_id {
            if round.summary.snapshot_id.as_deref() == Some(id) {
                return round.candidates.clone();
            }
            let searches = self.data.searches.lock().unwrap();
            return searches
                .get(id)
                .filter(|item| item.key == round.summary.key)
                .map(|item| Arc::clone(&item.table));
        }
        round.candidates.clone()
    }

    fn page_candidates(&self, request: PageRequest<String>) -> Result<Value, GatewayError> {
        let snapshot = self.ledger.snapshot();
        let Some(key) = request.scope.key() else {
            return Ok(json!({"total": 0, "rows": []}));
        };
        let Some(table) = snapshot
            .round(&key)
            .and_then(|round| self.candidate_table(round, request.scope.snapshot_id.as_deref()))
        else {
            return Ok(json!({"total": 0, "rows": []}));
        };
        let view = table.table();
        if request.scope.row_id.is_some() || request.scope.candidate_id.is_some() {
            let index = find_candidate(&table, &request.scope);
            let rows: Vec<_> = index
                .and_then(|i| view.row(i))
                .map(|row| candidate_wire(&row))
                .into_iter()
                .collect();
            return Ok(with_index(
                json!({"total": view.len(), "rows": rows}),
                index,
            ));
        }
        let query = request.q.unwrap_or_default().trim().to_lowercase();
        let limit = request.limit.min(PAGE_LIMIT);
        let (total, rows) = if query.is_empty() {
            (view.len(), view.page(request.offset, limit))
        } else {
            let mut total = 0;
            let mut rows = Vec::new();
            let hex = query.strip_prefix("0x").unwrap_or(&query);
            for row in view.rows() {
                if row.adv.to_string().contains(&query)
                    || row.nature.to_lowercase().contains(&query)
                    || (!hex.is_empty() && row.pid.to_lowercase().contains(hex))
                {
                    if total >= request.offset && rows.len() < limit {
                        rows.push(row);
                    }
                    total += 1;
                }
            }
            (total, rows)
        };
        Ok(json!({"total": total, "rows": rows.iter().map(candidate_wire).collect::<Vec<_>>()}))
    }

    fn clear_records(&self, payload: Value) -> Result<Value, GatewayError> {
        // SPEC-LOOP/24：只有空对象表示清空会话。不能让未知范围键或显式 null 在
        // 反序列化时变成缺省值，进而把一次局部清理扩大到整个运行或会话。
        if !payload.as_object().is_some_and(|fields| {
            fields
                .iter()
                .all(|(name, value)| matches!(name.as_str(), "runId" | "round") && !value.is_null())
        }) {
            return Err(GatewayError::coded(
                "INVALID_PAYLOAD",
                "轮次记录清理范围无效",
            ));
        }
        let scope: Scope = decode(payload)?;
        let run_id = scope.run_id.as_deref();
        let exact = scope.key();
        if scope.round.is_some() && exact.is_none() {
            return Err(GatewayError::coded(
                "INVALID_PAYLOAD",
                "按轮清理需要运行编号",
            ));
        }
        let mut searches = self.data.searches.lock().unwrap();
        // SPEC-LOOP：整会话清理后最后一份停机报告已从账本释放。用提交时的运行编号计算删除水位，
        // 不能从清理后的空账本猜测，也不能把另一运行更大的轮号套到当前任务。
        let (removed, current_run) = match exact.as_ref() {
            Some(key) if self.ledger.clear_round(key) => (vec![key.clone()], None),
            Some(_) => (Vec::new(), None),
            None => self.ledger.clear_history_with_run(run_id),
        };
        // SPEC-LOOP：先取得行表索引的锁再读账本，避免用旧快照删掉并发开始的新一轮目标。
        let mut targets = self.data.tid_targets.lock().unwrap();
        let snapshot = self.ledger.snapshot();
        searches.retain(|_, item| snapshot.round(&item.key).is_some());
        targets.retain(|key, _| snapshot.round(key).is_some());
        drop(targets);
        if let Some(key) = exact.filter(|_| !removed.is_empty()) {
            self.emit(json!({"type":"records.cleared", "runId":key.run_id, "round":key.round}));
        } else if !removed.is_empty() {
            let target_run = run_id.or(current_run.as_deref());
            let through = target_run.and_then(|id| {
                removed
                    .iter()
                    .filter(|key| key.run_id == id)
                    .map(|key| key.round)
                    .max()
            });
            let mut event = json!({"type":"records.cleared"});
            if let Some(id) = target_run {
                event["runId"] = json!(id);
            }
            if let Some(through) = through {
                event["throughRound"] = json!(through);
            }
            self.emit(event);
        }
        drop(searches);
        Ok(json!({"cleared": removed.len()}))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReverseRequest {
    snapshot_id: String,
    evidence_id: Option<String>,
}

fn find_candidate(table: &CandidateTable, scope: &Scope) -> Option<usize> {
    if let Some(row_id) = scope.row_id.as_deref() {
        return table
            .find_row(scope.snapshot_id.as_deref(), row_id)
            .or_else(|| table.find_id(row_id));
    }
    scope.candidate_id.as_deref().and_then(|id| {
        table
            .find_row(scope.snapshot_id.as_deref(), id)
            .or_else(|| table.find_id(id))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StaticQuery {
    seed0: String,
    seed1: String,
    initial_adv: u64,
    extra_adv: u64,
    offset: u64,
    species: u16,
    #[serde(default)]
    profile: StaticProfile,
    pid: Option<String>,
    lead: String,
    lead_gender: Option<String>,
    sync_nature: Option<String>,
    #[serde(default)]
    filter: bdsp_ledger::TargetFilter,
    #[serde(default)]
    groups: Vec<bdsp_ledger::TargetFilter>,
}

#[derive(Default, Deserialize)]
struct StaticProfile {
    version: Option<GameVersion>,
    tid: Option<u16>,
    sid: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize)]
struct StaticPreset {
    name: String,
    filter: bdsp_ledger::TargetFilter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<bdsp_ledger::TargetFilter>,
}

impl StaticPreset {
    // SPEC-21/9C：读写预设都按独立表的生成规则检查公共条件和全部附加组。
    // 只验证，不用解析后的编号替换旧译名，避免保存另一项时改变原筛选。
    fn validate(&self) -> Result<(), GatewayError> {
        if self.name.trim().is_empty() || self.name.chars().count() > 80 || self.groups.len() > 32 {
            return Err(GatewayError::new("预设名称或筛选组无效"));
        }
        StaticFilter::new(&self.filter)?;
        for group in &self.groups {
            StaticFilter::new(group)?;
        }
        Ok(())
    }
}

// SPEC-21/9C：生成、预设提交和磁盘回读必须逐组验证同一种结构。允许 IV、能力值和体型数组，
// 不允许将数组本身当作筛选条件，或将嵌套对象当作异色、性别、特性选项。
fn check_static_filters(value: &Value) -> Result<(), GatewayError> {
    crate::gateway::check_object(value, &[], &[])?;
    let groups = value.get("groups").and_then(Value::as_array);
    for filter in value
        .get("filter")
        .into_iter()
        .chain(groups.into_iter().flatten())
    {
        crate::gateway::check_object(filter, &[], &["shiny", "gender", "ability"])?;
    }
    Ok(())
}

struct StaticFilter(TargetFilter, Option<u8>, Option<u8>);

fn label_index(text: &str, labels: &[&str]) -> Result<u8, GatewayError> {
    labels
        .iter()
        .position(|name| *name == text)
        .map(|i| i as u8)
        .ok_or_else(|| GatewayError::new(format!("无法识别选项：{text}")))
}

impl StaticFilter {
    fn new(filter: &bdsp_ledger::TargetFilter) -> Result<Self, GatewayError> {
        use bdsp_ledger::{AbilityFilter, GenderFilter, ShinyFilter};
        let shiny = match filter.shiny.unwrap_or(ShinyFilter::Any) {
            ShinyFilter::Any => filter::ShinyFilter::Any,
            ShinyFilter::None => filter::ShinyFilter::None,
            ShinyFilter::Star => filter::ShinyFilter::Star,
            ShinyFilter::Square => filter::ShinyFilter::Square,
            ShinyFilter::Either => filter::ShinyFilter::Either,
        };
        let natures = filter
            .natures
            .iter()
            .map(|name| label_index(name, &NATURES))
            .collect::<Result<_, _>>()?;
        // SPEC-21：独立表、预设和自动定点使用同一套个性编号及旧名称。
        let characteristics =
            species::filter_characteristic_ids(&filter.characteristic_ids, &filter.characteristics)
                .map_err(GatewayError::new)?;
        let ability = match filter.ability {
            Some(AbilityFilter::Index(index @ 0..=2)) => Some(index),
            Some(AbilityFilter::Index(_)) => return Err(GatewayError::new("特性槽超出范围")),
            _ => None,
        };
        let gender = match filter.gender.unwrap_or(GenderFilter::Any) {
            GenderFilter::Any => None,
            GenderFilter::Male => Some(0),
            GenderFilter::Female => Some(1),
            GenderFilter::Genderless => Some(2),
        };
        let iv_min = filter.iv_min.unwrap_or([0; 6]);
        let iv_max = filter.iv_max.unwrap_or([31; 6]);
        let stat_min = filter.stat_min.unwrap_or_default();
        let stat_max = filter.stat_max.unwrap_or_default();
        // SPEC-21/9C：独立表和预设也要拒绝越界条件，不能将其视作不限或无命中。
        validate_stat_bounds(stat_min, stat_max).map_err(GatewayError::from_error)?;
        if (0..6).any(|i| iv_min[i] > iv_max[i] || iv_max[i] > 31)
            || [filter.height, filter.weight]
                .into_iter()
                .flatten()
                .any(|[min, max]| min > max)
        {
            return Err(GatewayError::new("筛选上下限无效"));
        }
        Ok(Self(
            TargetFilter {
                shiny,
                natures,
                characteristics,
                iv_min: filter.iv_min,
                iv_max: filter.iv_max,
                stat_min,
                stat_max,
                height: filter.height,
                weight: filter.weight,
            },
            ability,
            gender,
        ))
    }

    fn matches(&self, row: &StaticRow) -> bool {
        self.1.is_none_or(|ability| row.ability == ability)
            && self.2.is_none_or(|gender| row.gender == gender)
            && self.0.matches(row)
    }
}

struct StaticScan {
    request: StaticRequest,
    common: StaticFilter,
    groups: Vec<StaticFilter>,
    pid: Option<u32>,
    profile: Value,
}

impl StaticScan {
    fn new(query: StaticQuery) -> Result<Self, GatewayError> {
        if query.initial_adv > 10_000_000
            || query.extra_adv > 1_000_000_000
            || query.offset > 1_000_000
            || query.groups.len() > 32
        {
            return Err(GatewayError::new("定点范围、Offset 或筛选组数超出上限"));
        }
        let seed = seed_pair(&query.seed0, &query.seed1)?;
        let version = match query.profile.version {
            Some(GameVersion::Bdsp) => return Err(GatewayError::new("游戏版本必须为 BD 或 SP")),
            Some(version) => version,
            None if species::encounter(query.species, GameVersion::Bd).is_some() => GameVersion::Bd,
            None => GameVersion::Sp,
        };
        let encounter = *species::encounter(query.species, version)
            .ok_or_else(|| GatewayError::new("当前游戏版本不包含该定点目标"))?;
        let profile = TrainerProfile {
            version,
            tid: query.profile.tid.unwrap_or(12345),
            sid: query.profile.sid.unwrap_or(54321),
        };
        let mut profile_wire = wire(&profile);
        let pid = query
            .pid
            .map(|text| {
                let text = text.trim();
                if text.len() != 8 || !text.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                    return Err(GatewayError::new("精确 PID 必须为 8 位十六进制字符"));
                }
                let pid = u32::from_str_radix(text, 16).map_err(GatewayError::from_error)?;
                profile_wire["pid"] = json!(format!("{pid:08X}"));
                Ok(pid)
            })
            .transpose()?;
        let lead = match query.lead.as_str() {
            "none" => Lead::None,
            "synchronize" => Lead::Synchronize(label_index(
                query.sync_nature.as_deref().unwrap_or_default(),
                &NATURES,
            )?),
            "cuteCharm" => match query.lead_gender.as_deref().unwrap_or("female") {
                "male" => Lead::CuteCharmMale,
                "female" => Lead::CuteCharmFemale,
                _ => return Err(GatewayError::new("迷人之躯领队性别无效")),
            },
            _ => return Err(GatewayError::new("定点领队选项无效")),
        };
        let common = StaticFilter::new(&query.filter)?;
        let groups = query
            .groups
            .iter()
            .map(StaticFilter::new)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            request: StaticRequest {
                seed,
                range: ScanRange {
                    initial_adv: query.initial_adv,
                    extra_adv: query.extra_adv,
                    offset: query.offset,
                },
                encounter,
                profile,
                lead,
            },
            common,
            groups,
            pid,
            profile: profile_wire,
        })
    }

    fn group_mask(&self, row: &StaticRow) -> Option<u32> {
        if self.pid.is_some_and(|pid| row.pid != pid) || !self.common.matches(row) {
            return None;
        }
        let matched = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, filter)| filter.matches(row))
            .fold(0, |mask, (index, _)| mask | (1 << index));
        (self.groups.is_empty() || matched != 0).then_some(matched)
    }
}

#[derive(Default)]
struct StaticColumns {
    adv: Vec<u32>,
    ec: Vec<u32>,
    pid: Vec<u32>,
    ivs: Vec<[u8; 6]>,
    stats: Vec<[u16; 6]>,
    attributes: Vec<[u8; 6]>,
    groups: Vec<u32>,
    species: u16,
}

type StaticTable = ColumnarTable<StaticColumns>;

impl StaticColumns {
    fn push(&mut self, row: StaticRow, groups: u32) {
        // 前端允许的最大 Adv 小于 u32::MAX，组上限为 32。
        self.adv.push(row.advances as u32);
        self.ec.push(row.ec);
        self.pid.push(row.pid);
        self.ivs.push(row.ivs);
        self.stats.push(row.stats);
        self.attributes.push([
            row.ability,
            row.gender,
            row.nature,
            row.shiny,
            row.height,
            row.weight,
        ]);
        self.groups.push(groups);
    }

    fn matches_prefix(&self, index: usize, prefix: &str) -> bool {
        let decimal = prefix.len() <= 10
            && prefix.bytes().all(|ch| ch.is_ascii_digit())
            && (prefix == "0" || !prefix.starts_with('0'));
        let hex = prefix.len() <= 8 && prefix.bytes().all(|ch| ch.is_ascii_hexdigit());
        (decimal && self.adv[index].to_string().starts_with(prefix))
            || (hex
                && (format!("{:08X}", self.ec[index]).starts_with(prefix)
                    || format!("{:08X}", self.pid[index]).starts_with(prefix)))
    }
}

impl ColumnStore for StaticColumns {
    type Row = StaticRow;
    fn len(&self) -> usize {
        self.adv.len()
    }
    fn row(&self, index: usize) -> StaticRow {
        let [ability, gender, nature, shiny, height, weight] = self.attributes[index];
        let ec = self.ec[index];
        let ivs = self.ivs[index];
        StaticRow {
            advances: u64::from(self.adv[index]),
            ec,
            pid: self.pid[index],
            sidtid: 0,
            ivs,
            stats: self.stats[index],
            ability,
            gender,
            level: 0,
            nature,
            shiny,
            height,
            weight,
            species: self.species,
            characteristic: iv_calc::characteristic(ec, ivs),
            matched_groups: (0..32)
                .filter(|i| self.groups[index] & (1 << i) != 0)
                .collect(),
        }
    }
}

fn static_wire(row: &StaticRow) -> Value {
    json!({"adv": row.advances, "ec": format!("{:08X}", row.ec), "pid": format!("{:08X}", row.pid),
        "shiny": (["none", "star", "square"][row.shiny as usize]), "nature": NATURES[row.nature as usize],
        "characteristic": CHARACTERISTICS[row.characteristic as usize], "characteristicId": row.characteristic,
        "gender": (["male", "female", "genderless"][row.gender as usize]), "ability": row.ability, "species": row.species,
        "ivs": row.ivs, "stats": row.stats, "height": row.height, "weight": row.weight, "matchedGroups": row.matched_groups})
}

#[derive(Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StaticSort {
    Adv,
    Shiny,
    Nature,
    Ivsum,
    Iv0,
    Iv1,
    Iv2,
    Iv3,
    Iv4,
    Iv5,
    Height,
    Weight,
}

impl StaticSort {
    fn key(self, direction: SortDirection) -> SortKey<StaticColumns> {
        let compare: fn(&StaticColumns, usize, usize) -> std::cmp::Ordering = match self {
            Self::Adv => |c, a, b| c.adv[a].cmp(&c.adv[b]),
            Self::Shiny => |c, a, b| c.attributes[a][3].cmp(&c.attributes[b][3]),
            Self::Nature => |c, a, b| {
                NATURES[c.attributes[a][2] as usize].cmp(NATURES[c.attributes[b][2] as usize])
            },
            Self::Ivsum => |c, a, b| {
                c.ivs[a]
                    .iter()
                    .sum::<u8>()
                    .cmp(&c.ivs[b].iter().sum::<u8>())
            },
            Self::Iv0 => |c, a, b| c.ivs[a][0].cmp(&c.ivs[b][0]),
            Self::Iv1 => |c, a, b| c.ivs[a][1].cmp(&c.ivs[b][1]),
            Self::Iv2 => |c, a, b| c.ivs[a][2].cmp(&c.ivs[b][2]),
            Self::Iv3 => |c, a, b| c.ivs[a][3].cmp(&c.ivs[b][3]),
            Self::Iv4 => |c, a, b| c.ivs[a][4].cmp(&c.ivs[b][4]),
            Self::Iv5 => |c, a, b| c.ivs[a][5].cmp(&c.ivs[b][5]),
            Self::Height => |c, a, b| c.attributes[a][4].cmp(&c.attributes[b][4]),
            Self::Weight => |c, a, b| c.attributes[a][5].cmp(&c.attributes[b][5]),
        };
        SortKey { direction, compare }
    }
}

impl CoreGateway {
    // SPEC-21/9C：名称是覆盖和删除的唯一依据。重名时无法知道玩家选了哪项，必须保留整份原件。
    // 已验证的条目同时保留原始对象，供写回未操作的方案。对外仍只返回现行接口字段。
    fn read_presets(&self) -> Result<Vec<(StaticPreset, Value)>, GatewayError> {
        let Some(value) = self
            .config
            .static_presets()
            .map_err(GatewayError::from_error)?
        else {
            return Ok(Vec::new());
        };
        let damaged = || {
            GatewayError::coded(
                "CONFIG_INVALID",
                "定点预设格式无效或名称重复，请先备份原文件后重新配置。",
            )
        };
        let Value::Array(items) = value else {
            return Err(damaged());
        };
        let mut names = HashSet::new();
        let mut presets = Vec::with_capacity(items.len());
        for item in items {
            check_static_filters(&item).map_err(|_| damaged())?;
            let preset = StaticPreset::deserialize(&item).map_err(|_| damaged())?;
            preset.validate().map_err(|_| damaged())?;
            if !names.insert(preset.name.clone()) {
                return Err(damaged());
            }
            presets.push((preset, item));
        }
        Ok(presets)
    }

    fn presets(
        &self,
        upsert: Option<StaticPreset>,
        delete: Option<String>,
    ) -> Result<Value, GatewayError> {
        let _serial = self.data.presets.lock().unwrap();
        let mut entries = self.read_presets()?;
        let writing = upsert.is_some() || delete.is_some();
        if let Some(mut preset) = upsert {
            preset.name = preset.name.trim().to_owned();
            preset.validate()?;
            let raw = encode(&preset)?;
            if let Some(entry) = entries
                .iter_mut()
                .find(|(item, _)| item.name == preset.name)
            {
                *entry = (preset, raw);
            } else {
                entries.push((preset, raw));
            }
        }
        if let Some(name) = delete {
            entries.retain(|(item, _)| item.name != name);
        }
        let (presets, originals): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        let view = encode(presets)?;
        if writing {
            ConfigStore::new(&self.config_dir)
                .save_static_presets(&Value::Array(originals))
                .map_err(GatewayError::from_error)?;
        }
        Ok(view)
    }

    fn generate_static(&self, query: StaticQuery) -> Result<Value, GatewayError> {
        let scan = StaticScan::new(query)?;
        let registry = self.arbiter.background_jobs();
        let permit = {
            let mut state = self.data.static_jobs.lock().unwrap();
            let permit = registry
                .register("static.generate")
                .map_err(job_admission)?;
            if let Some((id, _)) = state.active.replace((permit.job_id(), 0)) {
                registry.cancel(id);
            }
            permit
        };
        let id = permit.job_id();
        let gateway = self.clone();
        if let Err(error) = self.spawn("static-generate", move || gateway.scan_static(scan, permit))
        {
            let mut state = self.data.static_jobs.lock().unwrap();
            if state.active.is_some_and(|(active, _)| active == id) {
                state.active = None;
            }
            return Err(error);
        }
        self.sync_activity();
        Ok(json!({"jobId": id.to_string()}))
    }

    fn scan_static(&self, scan: StaticScan, permit: JobPermit) {
        use std::time::{Duration, Instant};
        let cancel = permit.cancel_token();
        let id = permit.job_id();
        let job_id = id.to_string();
        let range = scan.request.range.extra_adv + 1;
        let mut columns = StaticColumns {
            species: scan.request.encounter.species,
            ..Default::default()
        };
        let mut scanned = 0;
        let mut last_progress = Instant::now();
        let mut failure = None;
        let mut overflow = false;
        self.emit(json!({"type": "static.progress", "jobId": job_id, "scanned": 0, "range": range, "matched": 0, "done": false}));
        while scanned < range && !cancel.is_cancelled() {
            let count = (range - scanned).min(CHUNK);
            let request = StaticRequest {
                range: ScanRange {
                    initial_adv: scan.request.range.initial_adv + scanned,
                    extra_adv: count - 1,
                    offset: scan.request.range.offset,
                },
                ..scan.request
            };
            let rows = match generator::generate_static(&request, &[], None) {
                Ok(rows) => rows,
                Err(error) => {
                    failure = Some(format!("定点查询失败：{error:?}"));
                    break;
                }
            };
            for row in rows {
                let steps = row.advances - scan.request.range.initial_adv + 1;
                if let Some(groups) = scan.group_mask(&row) {
                    if columns.len() == STATIC_LIMIT {
                        overflow = true;
                        scanned = steps;
                        break;
                    }
                    columns.push(row, groups);
                }
            }
            if overflow {
                break;
            }
            scanned += count;
            permit.set_progress(JobProgress {
                completed: scanned,
                total: Some(range),
            });
            if last_progress.elapsed() >= Duration::from_millis(75) {
                if let Some((_, progress)) = self
                    .data
                    .static_jobs
                    .lock()
                    .unwrap()
                    .active
                    .as_mut()
                    .filter(|(active, _)| *active == id)
                {
                    *progress = scanned;
                }
                self.emit(json!({"type": "static.progress", "jobId": job_id, "scanned": scanned, "range": range, "matched": columns.len(), "done": false}));
                last_progress = Instant::now();
            }
        }
        let matched = columns.len();
        let final_event = {
            let mut state = self.data.static_jobs.lock().unwrap();
            let current = state.active.is_some_and(|(active, _)| active == id);
            if current {
                state.active = None;
            }
            let mut event = json!({"type": "static.progress", "jobId": job_id, "scanned": scanned, "range": range, "matched": matched, "done": true});
            if cancel.is_cancelled() || !current {
                event["cancelled"] = json!(true);
            } else if overflow {
                let guidance = "请缩小范围或收紧筛选条件。";
                event["error"] = json!(format!(
                    "匹配结果超过 5,000,000 条，本次查询未保留结果。{guidance}"
                ));
                event["errorDetails"] = json!({"code": "STATIC_RESULT_CAP_EXCEEDED", "limit": STATIC_LIMIT, "guidance": guidance});
            } else if let Some(error) = failure {
                event["error"] = json!(error);
            } else {
                let table = StaticTable::new(columns).expect("定点表容量小于列式索引上限");
                self.data
                    .static_tables
                    .insert(TableSource::Manual(job_id.clone()), Arc::new(table));
                if let Some(old) = state.completed.replace(StaticCompleted {
                    id: job_id,
                    scanned,
                    profile: scan.profile.clone(),
                }) {
                    self.data.static_tables.remove(&TableSource::Manual(old.id));
                }
                state.sorted = None;
                event["appliedProfile"] = scan.profile;
            }
            event
        };
        drop(permit);
        self.emit(final_event);
        self.sync_activity();
    }

    fn page_static(&self, request: PageRequest<StaticSort>) -> Result<Value, GatewayError> {
        let id = request
            .scope
            .job_id
            .ok_or_else(|| GatewayError::new("缺少定点作业编号"))?;
        let sort = request
            .sort
            .map(|sort| direction(sort.dir).map(|dir| (sort.key, dir)))
            .transpose()?;
        let prefix = check_prefix(request.find_prefix)?
            .unwrap_or_default()
            .to_ascii_uppercase();
        let (job, table) = {
            let state = self.data.static_jobs.lock().unwrap();
            let job = state.completed.as_ref().filter(|job| job.id == id).cloned();
            let table = self
                .data
                .static_tables
                .get(&TableSource::Manual(id.clone()));
            if job.is_none() || table.is_none() {
                let scanned = state
                    .active
                    .filter(|(active, _)| active.to_string() == id)
                    .map_or(0, |(_, n)| n);
                return Ok(
                    json!({"jobId": id, "offset": request.offset, "scanned": scanned, "total": 0, "rows": []}),
                );
            }
            (job.unwrap(), table.unwrap())
        };
        let descending = matches!(sort, Some((StaticSort::Adv, SortDirection::Descending)));
        let view = if let Some((key, dir)) = sort.filter(|(key, _)| *key != StaticSort::Adv) {
            let cached = self
                .data
                .static_jobs
                .lock()
                .unwrap()
                .sorted
                .as_ref()
                .filter(|(job, cached_key, cached_dir, _)| {
                    job == &id && *cached_key == key && *cached_dir == dir
                })
                .map(|(_, _, _, table)| table.clone());
            if let Some(cached) = cached {
                cached
            } else {
                // 对百万行排序时释放作业锁，允许新结果正常发布。
                let sorted = table.sorted(&[key.key(dir)]);
                let mut state = self.data.static_jobs.lock().unwrap();
                if state.completed.as_ref().is_some_and(|job| job.id == id) {
                    state.sorted = Some((id.clone(), key, dir, sorted.clone()));
                }
                sorted
            }
        } else {
            (*table).clone()
        };
        let limit = request
            .limit
            .min(PAGE_LIMIT)
            .min(view.len().saturating_sub(request.offset));
        let physical = |offset| {
            if descending {
                view.len() - 1 - offset
            } else {
                offset
            }
        };
        let rows: Vec<_> = (request.offset..request.offset.saturating_add(limit))
            .filter_map(|index| view.row(physical(index)))
            .map(|row| static_wire(&row))
            .collect();
        let index = (!prefix.is_empty())
            .then(|| {
                (0..view.len()).find(|&index| {
                    view.physical_index(physical(index))
                        .is_some_and(|index| view.columns().matches_prefix(index, &prefix))
                })
            })
            .flatten();
        Ok(with_index(
            json!({"jobId": id, "offset": request.offset, "scanned": job.scanned, "total": view.len(), "rows": rows, "appliedProfile": job.profile}),
            index,
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IvRequest {
    species: u16,
    level: Option<u8>,
    nature: Option<String>,
    stats: Option<[u16; 6]>,
    evs: Option<[u8; 6]>,
    observations: Option<Vec<StatObservation>>,
    characteristic: Option<Label>,
    hidden_power: Option<Label>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Label {
    Index(u8),
    Text(String),
}

impl Label {
    fn index(self, labels: &[&str]) -> Result<u8, GatewayError> {
        match self {
            Self::Index(index) if (index as usize) < labels.len() => Ok(index),
            Self::Index(_) => Err(GatewayError::new("选项索引超出范围")),
            Self::Text(text) => label_index(&text, labels),
        }
    }
}

fn calculate_ivs(request: IvRequest) -> Result<Value, GatewayError> {
    const HIDDEN_POWER: [&str; 16] = [
        "格斗",
        "飞行",
        "毒",
        "地面",
        "岩石",
        "虫",
        "幽灵",
        "钢",
        "火",
        "水",
        "草",
        "电",
        "超能力",
        "冰",
        "龙",
        "恶",
    ];
    let observations = if let Some(observations) = request.observations {
        observations
    } else {
        vec![StatObservation {
            level: request
                .level
                .ok_or_else(|| GatewayError::new("缺少观测等级"))?,
            stats: request
                .stats
                .ok_or_else(|| GatewayError::new("缺少观测能力"))?,
            evs: request.evs.unwrap_or_default(),
        }]
    };
    let nature = request
        .nature
        .as_deref()
        .map(|name| label_index(name, &NATURES))
        .transpose()?;
    let characteristic = request
        .characteristic
        .map(|label| label.index(&CHARACTERISTICS))
        .transpose()?;
    let hidden_power = request
        .hidden_power
        .map(|label| label.index(&HIDDEN_POWER))
        .transpose()?;
    let results = iv_calc::calculate_ivs(
        request.species,
        0,
        &observations,
        nature,
        characteristic,
        hidden_power,
    )
    .ok_or_else(|| GatewayError::new("个体值计算参数无效"))?;
    Ok(json!(
        results
            .into_iter()
            .map(
                |result| json!({"nature": NATURES[result.nature as usize], "ranges": result.ranges,
        "values": result.values, "nextLevels": result.next_levels})
            )
            .collect::<Vec<_>>()
    ))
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

    fn cancel_transfer(&self, domain: Option<&str>, id: Option<&str>) -> bool {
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

    fn transfer_tid(&self, scope: Scope, export: bool) -> Result<Value, GatewayError> {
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

    fn transfer_static(&self, scope: Scope, export: bool) -> Result<Value, GatewayError> {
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

    fn transfer_records(&self, scope: Scope, export: bool) -> Result<Value, GatewayError> {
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

    fn export_logs(&self, filter: LogFilter) -> Result<Value, GatewayError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_ledger::{DelayStrategy, Phase, RoundFrozen, RoundOutcome, TaskKind};

    // SPEC-LOOP：按真实轮号启动账本并同步发布运行页事件。各轮都保留独立的 TID 命中记录。
    fn start_tid_round(core: &CoreGateway, run: &str, round: u32) -> RoundKey {
        let key = RoundKey::new(run, round);
        let frozen = RoundFrozen {
            delay: 0,
            delay_revision: None,
            strategy: DelayStrategy::Fixed,
            species: 0,
            target: None,
            script_wait_frames: 0,
            shiny_threshold_sec: None,
        };
        core.ledger
            .start_round(key.clone(), TaskKind::Tid, Phase::Capture, 1, frozen)
            .unwrap();
        let adv = u64::from(round);
        let rows = TidColumns::from_rows([TidRow {
            adv,
            tid: 1,
            sid: 2,
            tsv: 0,
            display: 131073,
            elapsed_ms: Some(0),
            arrival_at: Some(1),
        }]);
        core.ledger
            .set_tid_rows(&key, Arc::new(TidTable::new(rows).unwrap()))
            .unwrap();
        core.remember_tid_targets(&key, &[adv]);
        core.emit(json!({"type":"round.started","summary":{"runId":run,"round":round}}));
        core.emit(json!({"type":"timeline","item":{"runId":run,"round":round}}));
        core.emit(json!({"type":"tid.rows","runId":run,"round":round,"matches":[round]}));
        key
    }

    #[test]
    fn malformed_clear_scope_never_expands_to_a_whole_session_or_run() {
        // SPEC-LOOP/24：缺运行编号的单轮请求、参数拼错或显式 null 都不能当成清空会话。
        // 逐次重建独立的已结束轮，同时检查真实行表、清理事件和正常清理对照。
        let mut failures = vec![];
        for invalid in [
            json!(vec![Value::Null; 11]),
            json!({"runId":null}),
            json!({"runID":"other"}),
            json!({"round":1}),
            json!({"runId":"target","round":null}),
            json!({"runId":"target","rounds":2}),
            json!({"snapshotId":"other"}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let core =
                CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
            let key = start_tid_round(&core, "target", 1);
            core.ledger
                .finish_round(&key, 2, RoundOutcome::NoCandidate)
                .unwrap();
            let events = core.subscribe_events();
            let result = core.request("records.clear", invalid.clone());
            let page = core
                .request(
                    "tid.rows",
                    json!({"runId":"target","round":1,"offset":0,"limit":1}),
                )
                .unwrap();
            if !result.is_err_and(|e| e.code.as_deref() == Some("INVALID_PAYLOAD"))
                || page["total"] != 1
                || events
                    .try_iter()
                    .any(|e| e.event["type"] == "records.cleared")
            {
                failures.push(invalid);
                continue;
            }
            assert_eq!(
                core.request("records.clear", json!({"runId":"target","round":1}))
                    .unwrap()["cleared"],
                1
            );
        }
        assert!(failures.is_empty(), "范围校验未生效：{failures:?}");
    }

    #[test]
    fn cleared_tid_history_does_not_reappear_on_reconnect() {
        // SPEC-24/SPEC-LOOP：会话清空与指定运行、单轮清理都只影响已删除的历史，停机凭据仍供核对。
        for (scope, count) in [
            (json!({}), 3),
            (json!({"runId":"target"}), 2),
            (json!({"runId":"target","round":2}), 1),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let core =
                CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
            let prior = start_tid_round(&core, "other", 9);
            core.ledger
                .finish_round(&prior, 2, RoundOutcome::NoCandidate)
                .unwrap();
            core.emit(json!({"type":"run.preparing","runId":"target"}));
            core.emit(json!({"type":"run.started","runId":"target"}));
            let first = start_tid_round(&core, "target", 1);
            core.ledger
                .finish_round(&first, 2, RoundOutcome::NoCandidate)
                .unwrap();
            start_tid_round(&core, "target", 2);
            let report = json!({"runId":"target","round":2,"phase":"naming","code":"completed",
                "title":"取名完成","detail":"","evidence":[],"candidateIds":[],"suggestions":[]});
            core.ledger
                .finish_run(
                    3,
                    RoundOutcome::Named,
                    serde_json::from_value(report.clone()).unwrap(),
                )
                .unwrap();
            core.emit(json!({"type":"naming.result","result":{"runId":"target","round":2,"status":"done"}}));
            core.emit(json!({"type":"run.stopped","report":report}));
            let events = core.subscribe_events();
            let exact = scope.get("round").is_some();
            assert_eq!(
                core.request("records.clear", scope).unwrap()["cleared"],
                count
            );
            let cleared = events
                .try_iter()
                .find(|e| e.event["type"] == "records.cleared")
                .unwrap()
                .event;
            assert_eq!(cleared["runId"], "target");
            assert_eq!(cleared[if exact { "round" } else { "throughRound" }], 2);
            let lookup = |round| {
                core.request(
                    "tid.rows",
                    json!({"runId":"target","round":round,"offset":0,"limit":1}),
                )
                .unwrap()
            };
            assert_eq!(lookup(2)["total"], 0);
            assert_eq!(lookup(1)["total"], usize::from(exact));
            for _ in 0..2 {
                let replay = core.snapshot_bundle().events;
                assert!(
                    replay
                        .iter()
                        .all(|e| e["type"] != "timeline" && e["type"] != "tid.rows")
                );
                assert!(replay.iter().any(|e| e["type"] == "naming.result"));
                assert!(replay.iter().any(|e| e["type"] == "run.stopped"));
                assert!(
                    replay
                        .iter()
                        .any(|e| e["type"] == "round.started" && e["summary"]["round"] == 2)
                );
                assert_eq!(
                    replay
                        .iter()
                        .any(|e| e["type"] == "round.started" && e["summary"]["round"] == 1),
                    exact
                );
                // SPEC-LOOP：再清理另一运行，重连也不能带回已删除的行表。
                core.request("records.clear", json!({"runId":"other"}))
                    .unwrap();
            }
            core.shutdown_drain().unwrap();
        }
    }

    #[test]
    fn session_clear_at_round_change_preserves_the_next_tid_target() {
        // SPEC-LOOP：先归档再开新轮。间隙内和新轮开始后清空，都只应删掉第一轮。
        for during_gap in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let core =
                CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
            core.emit(json!({"type":"run.started","runId":"target"}));
            let first = start_tid_round(&core, "target", 1);
            core.ledger
                .finish_round(&first, 2, RoundOutcome::NoCandidate)
                .unwrap();
            let clear = || {
                assert_eq!(
                    core.request("records.clear", json!({})).unwrap()["cleared"],
                    1
                )
            };
            if during_gap {
                clear();
                // SPEC-LOOP：历史页清理其他运行不能覆盖本轮的清理水位，也不能放行迟到的归档广播。
                core.emit(json!({"type":"records.cleared","runId":"other","throughRound":9}));
                core.emit(json!({"type":"round.updated","summary":{"runId":"target","round":1}}));
            }
            start_tid_round(&core, "target", 2);
            if !during_gap {
                clear();
            }
            let replay = core.snapshot_bundle().events;
            assert!(replay.iter().any(|e| e["type"] == "records.cleared"
                && e["runId"] == "target"
                && e["throughRound"] == 1));
            assert!(
                replay
                    .iter()
                    .all(|e| e["type"] != "round.started" || e["summary"]["round"] == 2)
            );
            assert!(
                replay
                    .iter()
                    .any(|e| e["type"] == "tid.rows" && e["matches"] == json!([2]))
            );
            let page = core
                .request(
                    "tid.rows",
                    json!({"runId":"target","round":2,"onlyTargets":true,"offset":0,"limit":1}),
                )
                .unwrap();
            assert_eq!(page["rows"][0]["adv"], 2);
            core.shutdown_drain().unwrap();
        }
    }

    #[test]
    fn consecutive_exact_deletes_do_not_restore_a_late_archive() {
        // SPEC-LOOP：第二轮归档到发布之间，先删第二轮再删第一轮。不能只凭最后一次清理来判断能否回填。
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        core.emit(json!({"type":"run.started","runId":"target"}));
        for round in [1, 2] {
            let key = start_tid_round(&core, "target", round);
            core.ledger
                .finish_round(&key, 2, RoundOutcome::NoCandidate)
                .unwrap();
        }
        for round in [2, 1] {
            assert_eq!(
                core.request("records.clear", json!({"runId":"target","round":round}))
                    .unwrap()["cleared"],
                1
            );
        }
        core.emit(json!({"type":"round.updated","summary":{"runId":"target","round":2}}));
        start_tid_round(&core, "target", 3);
        let rounds: Vec<_> = core
            .snapshot_bundle()
            .events
            .into_iter()
            .filter(|event| event["type"] == "round.started")
            .map(|event| event["summary"]["round"].as_u64().unwrap())
            .collect();
        assert_eq!(rounds, [3]);
        core.shutdown_drain().unwrap();
    }

    #[test]
    fn exact_history_clear_and_concurrent_archive_share_the_committed_watermark() {
        let dir =
            std::env::temp_dir().join(format!("bdsp-history-regression-{}", std::process::id()));
        let core = CoreGateway::new(crate::GatewayOptions::new(&dir, &dir)).unwrap();
        let rpc = |command, payload| core.request(command, payload).unwrap();
        let events = core.subscribe_events();
        let start = |run, round| start_tid_round(&core, run, round);
        let finish = |key: &RoundKey| {
            core.ledger
                .finish_round(key, 2, RoundOutcome::Named)
                .unwrap()
        };
        finish(&start("other", 2));
        core.emit(json!({"type":"run.preparing","runId":"target"}));
        core.emit(json!({"type":"run.started","runId":"target"}));
        finish(&start("target", 1));
        finish(&start("target", 2));
        let active = start("target", 3);
        let manual = rpc(
            "tid.table.generate",
            json!({"seed0":"1","seed1":"2","range":6}),
        );
        let manual_page = || {
            rpc(
                "tid.rows",
                json!({"tableId":manual["tableId"], "offset":0, "limit":14}),
            )
        };
        let rounds = |run| rpc("records.rounds", json!({"runId":run}));
        let snapshot_rounds = || {
            core.snapshot_bundle()
                .events
                .iter()
                .filter(|e| e["type"] == "timeline")
                .map(|e| e["item"]["round"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rpc("records.clear", json!({"runId":"target","round":2}))["cleared"],
            1
        );
        assert_eq!(
            rpc("records.clear", json!({"runId":"target","round":3}))["cleared"],
            0
        );
        let before = rounds("target");
        let retained: Vec<_> = before
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["round"].as_u64().unwrap())
            .collect();
        assert_eq!(retained, [3, 1]);
        assert_eq!(rounds("other")[0]["round"], 2);
        assert_eq!(manual_page()["total"], 7);
        assert!(snapshot_rounds().iter().all(|round| *round != 2));
        let gate = std::sync::Barrier::new(2);
        let cleared = std::thread::scope(|scope| {
            scope.spawn(|| {
                gate.wait();
                finish(&active);
            });
            gate.wait();
            rpc("records.clear", json!({"runId":"target"}))["cleared"]
                .as_u64()
                .unwrap()
        });
        let emitted: Vec<_> = events
            .try_iter()
            .filter(|e| e.event["type"] == "records.cleared")
            .collect();
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].event["round"], 2);
        assert!(emitted[0].event["throughRound"].is_null());
        assert_eq!(
            emitted[1].event["throughRound"],
            if cleared == 2 { 3 } else { 1 }
        );
        assert_eq!(
            rounds("target").as_array().unwrap().len(),
            (2 - cleared) as usize
        );
        assert_eq!(snapshot_rounds().contains(&3), cleared == 1);
        assert_eq!(
            core.snapshot_bundle()
                .events
                .iter()
                .any(|e| e["type"] == "tid.rows" && e["round"] == 3),
            cleared == 1
        );
        assert_eq!(rounds("other")[0]["round"], 2);
        assert_eq!(manual_page()["total"], 7);
        core.shutdown_drain().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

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
    fn static_filters_use_common_predicate_and_report_all_groups() {
        let query = json!({"seed0":"1","seed1":"2","initialAdv":0,"extraAdv":0,"offset":0,"species":387,
            "lead":"none","filter":{},"groups":[{},{}]});
        let scan = StaticScan::new(decode(query.clone()).unwrap()).unwrap();
        let row = generator::generate_static(&scan.request, &[], None)
            .unwrap()
            .remove(0);
        assert_eq!(scan.group_mask(&row), Some(3));
        // SPEC-21：独立定点表使用 u32 位掩码，与自动定点的命中序号列表分别检查。
        let mut boundary = query.clone();
        boundary["groups"] = json!(vec![json!({}); 32]);
        let full = StaticScan::new(decode(boundary.clone()).unwrap()).unwrap();
        assert_eq!(full.group_mask(&row), Some(u32::MAX));
        boundary["groups"].as_array_mut().unwrap().push(json!({}));
        assert!(StaticScan::new(decode(boundary).unwrap()).is_err());
        let mut reject = query;
        reject["filter"]["ability"] = json!((row.ability + 1) % 3);
        assert_eq!(
            StaticScan::new(decode(reject).unwrap())
                .unwrap()
                .group_mask(&row),
            None
        );
        let mut columns = StaticColumns {
            species: row.species,
            ..Default::default()
        };
        columns.push(row.clone(), 3);
        let output = static_wire(&columns.row(0));
        assert_eq!(output["ec"], format!("{:08X}", row.ec));
        assert_eq!(output["nature"], NATURES[row.nature as usize]);
        assert_eq!(output["matchedGroups"], json!([0, 1]));
    }

    #[test]
    fn log_query_uses_frontend_names_and_exact_round() {
        let request: LogFilter = decode(json!({"runId":"run","round":3,"sources":["tid"],"minLevel":"info","afterId":1,"q":"命中", "limit":100})).unwrap();
        let sources = Some(vec!["tid"]);
        let hub = table_and_logs::LogHub::new(10);
        let log = |round| {
            table_and_logs::LogMessage::new(100, LogLevel::Info, "tid", "命中一行")
                .with_round(&RoundKey::new("run", round))
        };
        hub.publish(log(3));
        hub.publish(log(1));
        hub.publish(log(3));
        let page = hub.query(request.query(&sources));
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            log_entry_wire(&page.entries[0]),
            json!({"id":3,"ts":100,"source":"tid","level":"info","text":"命中一行","runId":"run","round":3})
        );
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

    #[test]
    fn iv_projection_returns_public_stat_order_and_nature_label() {
        let stats =
            iv_calc::calculate_stats(25, 0, 100, 0, [31, 30, 29, 28, 27, 26], [0; 6]).unwrap();
        let input =
            json!({"species":25,"nature":NATURES[0],"observations":[{"level":100,"stats":stats}]});
        let result = calculate_ivs(decode(input).unwrap()).unwrap();
        assert_eq!(result[0]["nature"], NATURES[0]);
        assert_eq!(
            result[0]["ranges"],
            json!([[31, 31], [30, 30], [29, 29], [28, 28], [27, 27], [26, 26]])
        );
    }
}
