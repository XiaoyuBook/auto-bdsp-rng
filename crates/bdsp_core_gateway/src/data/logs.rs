use crate::{CoreGateway, GatewayError, wall_ms};
use bdsp_config_store::configs::ConfigStore;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fmt,
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use table_and_logs::{LogEntry, LogHub, LogLevel, LogMessage, LogQuery};

const SEGMENT_BYTES: usize = 32 * 1024 * 1024;
const KEPT_SEGMENTS: usize = 8;
const SEGMENT_PREFIX: &str = "bdsp-session-v1-";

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
pub(super) struct LogFilter {
    pub(super) run_id: Option<String>,
    round: Option<u32>,
    sources: Option<Vec<String>>,
    level: Option<LogLevel>,
    min_level: Option<LogLevel>,
    q: Option<String>,
    after_id: Option<u64>,
    limit: Option<usize>,
    pub(super) operation_id: Option<String>,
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

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct LogPreference {
    auto_save: bool,
}

// CFG.2：按失败步骤决定能否补写。旧段同步或创建新段失败时，下一行仍未交给写端。
#[derive(Debug)]
enum WriteFailure {
    Retryable(io::Error),
    PossiblyPartial(io::Error),
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Retryable(err) | Self::PossiblyPartial(err) => err.fmt(formatter),
        }
    }
}

pub(super) struct SessionLog {
    preference: LogPreference,
    error: Option<String>,
    write_error: Option<WriteFailure>,
    last: u64,
    file: Option<BufWriter<File>>,
    // 当前段已成功交给写端的字节数，含每行末尾的 LF。
    segment_bytes: usize,
    // 仅用于合并连续轮转中同一段的清理告警。每次扫描都按实际文件判断是否过期。
    warned_segments: BTreeSet<u64>,
}

fn segment_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(SEGMENT_PREFIX)?.strip_suffix(".jsonl")?;
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 目录联接点等重解析点也可能指向日志目录之外。
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn is_segment_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && !is_link(metadata)
}

fn remove_expired_segment(id: u64, path: &Path) -> io::Result<()> {
    // 目录或旧段可能在扫描后被替换。每次删除前都复查，避免沿联接点清理外部文件。
    let folder = fs::symlink_metadata(path.parent().expect("扫描到的日志目录"))?;
    if !folder.is_dir() || is_link(&folder) {
        return Err(io::Error::other("日志目录复查未通过"));
    }
    let number = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(segment_number);
    if number != Some(id) || !is_segment_file(&fs::symlink_metadata(path)?) {
        return Err(io::Error::other("日志段复查未通过"));
    }
    fs::remove_file(path)
}

impl SessionLog {
    fn load(config_dir: &Path) -> Self {
        let result = fs::read(config_dir.join("logs.json"));
        let (preference, error) = match result {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(prefs) => (prefs, None),
                Err(err) => (LogPreference::default(), Some(err.to_string())),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // 缺少玩家设置时默认保存完整会话日志，显式 false 仍由 logs.json 覆盖。
                (LogPreference { auto_save: true }, None)
            }
            Err(err) => (LogPreference::default(), Some(err.to_string())),
        };
        Self {
            preference,
            error,
            write_error: None,
            last: 0,
            file: None,
            segment_bytes: 0,
            warned_segments: BTreeSet::new(),
        }
    }

    fn settings(&self, config_dir: &Path) -> Value {
        let mut result =
            json!({"autoSave": self.preference.auto_save, "logDirectory": config_dir.join("logs")});
        if let Some(err) = &self.error {
            result["error"] = json!(err);
        }
        if let Some(err) = &self.write_error {
            result["writeError"] = json!(err.to_string());
        }
        result
    }

    fn flush_session(&mut self) -> Result<(), WriteFailure> {
        if let Some(file) = self.file.as_mut() {
            file.flush().map_err(WriteFailure::PossiblyPartial)?;
            file.get_ref().sync_all().map_err(WriteFailure::Retryable)?;
        }
        Ok(())
    }

    fn open_segment(&mut self, config_dir: &Path, logs: &LogHub) -> io::Result<()> {
        let folder = config_dir.join("logs");
        fs::create_dir_all(&folder)?;
        let allow_cleanup = !is_link(&fs::symlink_metadata(&folder)?);
        let mut previous = Vec::new();
        let mut occupied = BTreeSet::new();
        let mut number = 0;
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let Some(id) = entry.file_name().to_str().and_then(segment_number) else {
                continue;
            };
            let metadata = entry.metadata()?;
            if is_segment_file(&metadata) {
                number = number.max(id);
                if allow_cleanup {
                    previous.push((id, entry.path()));
                }
            } else {
                // 悬空链接也占用文件名，不能沿它的目标创建新文件。
                occupied.insert(id);
            }
        }
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            const FILE_SHARE_WRITE: u32 = 2;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // 不同数据根可能经联接点共用日志目录。持有写端时禁止共享删除，
            // 并阻止创建时跟随扫描后才出现的同名重解析点。
            options
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        // 按数字递增，跨会话顺序与系统时钟及同毫秒写入次数无关。
        let file = loop {
            number = number
                .checked_add(1)
                .ok_or_else(|| io::Error::other("会话日志段号耗尽"))?;
            if occupied.contains(&number) {
                continue;
            }
            let path = folder.join(format!("{SEGMENT_PREFIX}{number}.jsonl"));
            match options.open(&path) {
                Ok(file) => break file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                // Windows 对同名目录返回拒绝访问。只在确认路径被占用时换号。
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() || is_link(&m)) {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            }
        };
        // CFG.2：旧段保持打开直到新段独占创建成功，创建失败时允许退出重试。
        self.file = Some(BufWriter::new(file));
        self.segment_bytes = 0;

        // 只删除本次扫描确认的普通文件。新段创建成功才清理，当前写入段始终在名单之外。
        previous.sort_unstable_by_key(|&(id, _)| id);
        let expired = previous.len().saturating_sub(KEPT_SEGMENTS - 1);
        self.prune_expired(&previous[..expired], logs);
        Ok(())
    }

    fn prune_expired(&mut self, expired: &[(u64, PathBuf)], logs: &LogHub) {
        let mut failed = BTreeSet::new();
        for (id, path) in expired {
            if let Err(err) = remove_expired_segment(*id, path) {
                failed.insert(*id);
                if self.warned_segments.contains(id) {
                    continue;
                }
                // writeError 会暂停自动保存，旧段被占用只需在内存日志中提示。
                logs.publish(LogMessage::new(
                    wall_ms(),
                    LogLevel::Warn,
                    "app",
                    format!(
                        "清理旧会话日志失败，自动保存继续：{}，{err}",
                        path.display()
                    ),
                ));
            }
        }
        self.warned_segments = failed;
    }

    fn write_batch(
        &mut self,
        config_dir: &Path,
        logs: &LogHub,
        entries: &[Arc<LogEntry>],
        limit: usize,
    ) -> Result<(), WriteFailure> {
        let mut line = Vec::new();
        for entry in entries {
            line.clear();
            serde_json::to_writer(&mut line, &log_entry_wire(entry))
                .map_err(|err| WriteFailure::Retryable(err.into()))?;
            line.push(b'\n');
            // 恰好写满仍属本段。超大单行独占一段，禁止拆开 JSON 或丢弃记录。
            if self.file.is_none()
                || (self.segment_bytes != 0
                    && line.len() > limit.saturating_sub(self.segment_bytes))
            {
                self.flush_session()?;
                self.open_segment(config_dir, logs)
                    .map_err(WriteFailure::Retryable)?;
            }
            let file = self.file.as_mut().expect("会话日志已打开");
            file.write_all(&line)
                .map_err(WriteFailure::PossiblyPartial)?;
            self.segment_bytes += line.len();
            self.last = entry.log_seq;
        }
        if let Some(file) = self.file.as_mut() {
            file.flush().map_err(WriteFailure::PossiblyPartial)?;
        }
        Ok(())
    }
}

impl CoreGateway {
    pub(crate) fn log_settings_wire(&self) -> Value {
        let mut log = self.data.log.lock().unwrap();
        log.get_or_insert_with(|| SessionLog::load(&self.config_dir))
            .settings(&self.config_dir)
    }

    pub(super) fn save_log_settings(
        &self,
        preference: LogPreference,
    ) -> Result<Value, GatewayError> {
        let result = {
            let mut guard = self.data.log.lock().unwrap();
            let log = guard.get_or_insert_with(|| SessionLog::load(&self.config_dir));
            // CFG.2：关闭前先刷完旧会话，刷新或设置发布失败时保留句柄和游标供重试。
            let closing = log.preference.auto_save && !preference.auto_save;
            if closing {
                log.flush_session().map_err(GatewayError::from_error)?;
            }
            ConfigStore::new(&self.config_dir)
                .save_log_auto_save(preference.auto_save)
                .map_err(GatewayError::from_error)?;
            if preference.auto_save != log.preference.auto_save {
                log.last = self.logs.query(LogQuery::default()).latest_seq;
                if closing {
                    log.file = None;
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
        self.persist_log_batches(1);
    }

    fn persist_log_batches(&self, max_batches: usize) {
        let result = {
            let mut guard = self.data.log.lock().unwrap();
            let log = guard.get_or_insert_with(|| SessionLog::load(&self.config_dir));
            if !log.preference.auto_save || log.write_error.is_some() {
                return;
            }
            for _ in 0..max_batches {
                let page = self.logs.query(LogQuery {
                    since_seq: Some(log.last),
                    ..Default::default()
                });
                if page.entries.is_empty() {
                    return;
                }
                if let Err(err) =
                    log.write_batch(&self.config_dir, &self.logs, &page.entries, SEGMENT_BYTES)
                {
                    log.write_error = Some(err);
                    break;
                }
            }
            log.write_error
                .as_ref()
                .map(|_| log.settings(&self.config_dir))
        };
        if let Some(settings) = result {
            self.emit(json!({"type": "logs.settings", "settings": settings}));
        }
    }

    /// 重试打开日志或完成 `flush`/`sync_all`。曾经部分写入的文件不能盲目重放。
    pub(crate) fn retry_shutdown_flush(&self) -> Result<bool, GatewayError> {
        if let Some(log) = self.data.log.lock().unwrap().as_mut() {
            // CFG.2：仅写入或缓冲刷新错误可能留下半行，禁止重新写入该行。
            if matches!(log.write_error, Some(WriteFailure::PossiblyPartial(_))) {
                return Ok(false);
            }
            log.write_error = None;
        }
        self.flush_logs()?;
        Ok(true)
    }

    pub(crate) fn flush_logs(&self) -> Result<(), GatewayError> {
        // 退出时依次写出原批、换段产生的清理告警、告警恰好再换段时产生的告警。
        // 限定批数，避免持续有其他日志发布时阻塞关窗。
        self.persist_log_batches(3);
        self.logs.flush().map_err(GatewayError::from_error)?;
        let mut guard = self.data.log.lock().unwrap();
        if let Some(log) = guard.as_mut() {
            if let Some(err) = &log.write_error {
                return Err(GatewayError::from_error(err));
            }
            log.flush_session().map_err(GatewayError::from_error)?;
        }
        Ok(())
    }

    pub(super) fn query_logs(&self, filter: &LogFilter, fallback: usize) -> Vec<Arc<LogEntry>> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;
    use bdsp_ledger::RoundKey;

    fn segment(dir: &Path, number: u64) -> PathBuf {
        dir.join("logs")
            .join(format!("bdsp-session-v1-{number}.jsonl"))
    }

    // 参照原写端，直接向文件顺序写入 JSON 和 LF。
    fn write_reference(mut writer: impl Write, entries: &[Arc<LogEntry>]) {
        for entry in entries {
            serde_json::to_writer(&mut writer, &log_entry_wire(entry)).unwrap();
            writer.write_all(b"\n").unwrap();
        }
        writer.flush().unwrap();
    }

    fn saved_line(entry: &Arc<LogEntry>) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_reference(&mut bytes, std::slice::from_ref(entry));
        bytes
    }

    fn link_directory(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        // Windows 联接点无需符号链接权限，也属于必须跳过的重解析点。
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    fn link_file_or_junction(target: &Path, directory: &Path, link: &Path) {
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(target, link) {
            // 未启用开发者模式时，改用同名目录联接点覆盖重解析分支。
            assert_eq!(error.raw_os_error(), Some(1314));
            link_directory(directory, link);
        }
    }

    fn cleanup_warnings(logs: &LogHub) -> Vec<Arc<LogEntry>> {
        logs.query(LogQuery {
            level: Some(LogLevel::Warn),
            keyword: Some("清理旧会话日志失败"),
            ..Default::default()
        })
        .entries
    }

    #[test]
    fn log_rotation_retains_only_latest_numeric_segments_across_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("logs");
        fs::create_dir(&folder).unwrap();
        let other = [
            "session-1700000000000-1000-0.jsonl",
            "bdsp-session-v1-0.jsonl",
            "bdsp-session-v1-01.jsonl",
            "bdsp-session-v1-+3.jsonl",
            "bdsp-session-v1-18446744073709551616.jsonl",
            "bdsp-session-v1-1.jsonl.bak",
            "bdsp-session-v2-1.jsonl",
        ];
        for name in other {
            fs::write(folder.join(name), b"other").unwrap();
        }
        fs::create_dir(segment(root, 200)).unwrap();
        let link = segment(root, 42);
        let target = folder.join(other[0]);
        link_file_or_junction(&target, &segment(root, 200), &link);
        for number in 1..=107 {
            if number != 42 {
                fs::write(segment(root, number), number.to_string()).unwrap();
            }
        }

        for (number, ts) in [(108, 100), (109, 100), (110, 50)] {
            let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
            core.request("logs.saveSettings", json!({"autoSave": false}))
                .unwrap();
            core.request("logs.saveSettings", json!({"autoSave": true}))
                .unwrap();
            let entry = core
                .logs
                .publish(LogMessage::new(ts, LogLevel::Info, "app", "开始"))
                .entry;
            core.flush_logs().unwrap();
            core.request("logs.saveSettings", json!({"autoSave": false}))
                .unwrap();
            assert_eq!(fs::read(segment(root, number)).unwrap(), saved_line(&entry));
            for id in 1..=number {
                let keep = id == 42 || id > number - 8;
                assert_eq!(segment(root, id).exists(), keep, "{number}:{id}");
            }
        }
        for name in other {
            assert_eq!(fs::read(folder.join(name)).unwrap(), b"other");
        }
        assert!(segment(root, 200).is_dir());
        assert!(is_link(&fs::symlink_metadata(link).unwrap()));
        assert_eq!(fs::read(segment(root, 103)).unwrap(), b"103");
    }

    #[test]
    fn log_rotation_preserves_reference_bytes_for_every_batch_split() {
        let logs = LogHub::new(6);
        for (index, size) in [1, 4, 200, 2, 3, 1].into_iter().enumerate() {
            let mut message = LogMessage::new(20, LogLevel::Info, "hunt", "字\"\n".repeat(size));
            if index % 2 == 1 {
                message = message.with_round(&RoundKey::new("运行", 2));
                message.context.insert("值".into(), json!([1, null, "\t"]));
            }
            logs.publish(message);
        }
        let entries = logs.query(LogQuery::default()).entries;
        let lines: Vec<_> = entries.iter().map(saved_line).collect();
        let pair = lines[0].len() + lines[1].len();
        // 穷举切批位置，覆盖恰好一行、两行、差一字节、跨批换段和超大行。
        for limit in [1, lines[0].len(), pair - 1, pair, pair + 1, SEGMENT_BYTES] {
            for split in 1..=entries.len() {
                let dir = tempfile::tempdir().unwrap();
                let mut log = SessionLog::load(dir.path());
                for batch in [&entries[..split], &entries[split..]] {
                    log.write_batch(dir.path(), &logs, batch, limit).unwrap();
                }
                assert_eq!(log.last, 6);
                let mut next = 0;
                let mut id = 1;
                while next < lines.len() {
                    let bytes = fs::read(segment(dir.path(), id)).unwrap();
                    let count = bytes.iter().filter(|&&b| b == b'\n').count();
                    assert!(count > 0 && (count == 1 || bytes.len() <= limit));
                    assert_eq!(bytes, lines[next..next + count].concat(), "{limit}:{split}");
                    next += count;
                    if next < lines.len() {
                        assert!(bytes.len() + lines[next].len() > limit);
                    }
                    id += 1;
                }
                assert!(!segment(dir.path(), id).exists());
            }
        }
    }

    #[test]
    fn log_rotation_keeps_eight_segments_through_clock_rollback_and_name_collision() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // 同名目录占用首个序号，不能覆盖它或把它计入保留数。
        fs::create_dir_all(segment(root, 1)).unwrap();
        let logs = LogHub::new(120);
        for index in 0..120 {
            let ts = if index < 115 { 100 } else { 50 };
            logs.publish(LogMessage::new(ts, LogLevel::Info, "app", "同毫秒"));
        }
        let entries = logs.query(LogQuery::default()).entries;
        let limit = entries.iter().map(|e| saved_line(e).len()).max().unwrap();
        let mut log = SessionLog::load(root);
        log.write_batch(root, &logs, &entries, limit).unwrap();
        log.flush_session().unwrap();
        assert_eq!(log.last, 120);
        assert!(segment(root, 1).is_dir());
        assert_eq!(fs::read_dir(root.join("logs")).unwrap().count(), 9);
        for entry in &entries[112..] {
            let bytes = fs::read(segment(root, entry.log_seq + 1)).unwrap();
            assert_eq!(bytes, saved_line(entry));
            assert!(bytes.len() <= limit);
        }
        assert_eq!(logs.query(LogQuery::default()).entries, entries);
    }

    #[test]
    fn log_rotation_skips_only_occupied_numbers_in_a_run_of_directories() {
        for occupied in [1, 2, 10, 101] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            for number in 1..=occupied {
                fs::create_dir_all(segment(root, number)).unwrap();
            }
            let mut log = SessionLog::load(root);
            log.open_segment(root, &LogHub::new(1)).unwrap();
            assert!(segment(root, occupied + 1).is_file());
            for number in 1..=occupied {
                assert!(segment(root, number).is_dir());
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn log_rotation_skips_dangling_segment_links_with_or_without_target_parent() {
        for parent_exists in [true, false] {
            for junction in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                let outside = root.join("outside");
                let target = outside.join("target");
                let directory = outside.join("junction-target");
                let occupied = segment(root, 1);
                fs::create_dir(root.join("logs")).unwrap();
                fs::create_dir_all(&directory).unwrap();
                if junction {
                    link_directory(&directory, &occupied);
                } else {
                    link_file_or_junction(&target, &directory, &occupied);
                }
                fs::remove_dir(&directory).unwrap();
                if !parent_exists {
                    fs::remove_dir(&outside).unwrap();
                }
                let mut log = SessionLog::load(root);
                let logs = LogHub::new(1);
                let entry = logs
                    .publish(LogMessage::new(1, LogLevel::Info, "app", "写入下一段"))
                    .entry;
                log.write_batch(root, &logs, std::slice::from_ref(&entry), SEGMENT_BYTES)
                    .unwrap();
                assert!(!target.exists());
                assert!(!directory.exists());
                assert_eq!(outside.exists(), parent_exists);
                assert!(is_link(&fs::symlink_metadata(occupied).unwrap()));
                assert_eq!(fs::read(segment(root, 2)).unwrap(), saved_line(&entry));
            }
        }
    }

    #[test]
    fn log_rotation_does_not_prune_a_linked_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("outside");
        let folder = root.join("logs");
        fs::create_dir(&target).unwrap();
        link_directory(&target, &folder);
        for id in 1..=8 {
            fs::write(segment(root, id), b"other").unwrap();
        }
        let mut log = SessionLog::load(root);
        log.open_segment(root, &LogHub::new(1)).unwrap();
        assert!(segment(root, 9).is_file());
        assert_eq!(fs::read(segment(root, 1)).unwrap(), b"other");
    }

    #[cfg(windows)]
    #[test]
    fn log_rotation_protects_another_writer_through_a_junction_until_it_closes() {
        // 两个数据根各自持有宿主锁，A 经联接点写第 1 段，B 在真实目录写第 2 至 9 段。
        for extra in [0, 1, 3] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let alias = root.join("alias");
            fs::create_dir(&alias).unwrap();
            fs::create_dir(root.join("logs")).unwrap();
            link_directory(&root.join("logs"), &alias.join("logs"));
            let mut linked = SessionLog::load(&alias);
            let mut direct = SessionLog::load(root);
            let first_logs = LogHub::new(2);
            let logs = LogHub::new(32);
            let first = first_logs
                .publish(LogMessage::new(1, LogLevel::Info, "app", "首行"))
                .entry;
            linked
                .write_batch(
                    &alias,
                    &first_logs,
                    std::slice::from_ref(&first),
                    SEGMENT_BYTES,
                )
                .unwrap();
            for id in 2..=9 + extra {
                logs.publish(LogMessage::new(id, LogLevel::Info, "app", "换段"));
            }
            let entries = logs.query(LogQuery::default()).entries;
            direct.write_batch(root, &logs, &entries, 1).unwrap();
            assert_eq!(cleanup_warnings(&logs).len(), 1);
            assert_eq!(fs::read(segment(root, 1)).unwrap(), saved_line(&first));
            let last = first_logs
                .publish(LogMessage::new(2, LogLevel::Info, "app", "末行"))
                .entry;
            linked
                .write_batch(
                    &alias,
                    &first_logs,
                    std::slice::from_ref(&last),
                    SEGMENT_BYTES,
                )
                .unwrap();
            drop(linked);
            assert_eq!(
                fs::read(segment(root, 1)).unwrap(),
                [saved_line(&first), saved_line(&last)].concat()
            );
            let pending = logs.query(LogQuery {
                since_seq: Some(direct.last),
                ..Default::default()
            });
            direct
                .write_batch(root, &logs, &pending.entries, 1)
                .unwrap();
            assert!(!segment(root, 1).exists());
            assert_eq!(fs::read_dir(root.join("logs")).unwrap().count(), 8);
            assert_eq!(
                fs::read(segment(root, 10 + extra)).unwrap(),
                saved_line(&pending.entries[0])
            );
        }
    }

    #[test]
    fn log_rotation_rechecks_directory_and_file_after_scan() {
        for replace_folder in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let folder = root.join("logs");
            let outside = root.join("outside");
            fs::create_dir(&folder).unwrap();
            fs::create_dir(&outside).unwrap();
            let mut log = SessionLog::load(root);
            let logs = LogHub::new(4);
            let path = segment(root, 1);
            let target = outside.join(path.file_name().unwrap());
            fs::write(&target, b"external").unwrap();
            fs::write(&path, b"expired").unwrap();
            // 在收集旧段路径与实际删除之间确定性替换，不依赖线程调度。
            let entry = fs::read_dir(&folder).unwrap().next().unwrap().unwrap();
            assert!(entry.metadata().unwrap().is_file());
            let expired = [(1, entry.path())];
            drop(entry);
            if replace_folder {
                fs::rename(&folder, root.join("original")).unwrap();
                link_directory(&outside, &folder);
            } else {
                fs::rename(&path, root.join("original")).unwrap();
                link_file_or_junction(&target, &outside, &path);
            }
            log.prune_expired(&expired, &logs);
            assert_eq!(fs::read(&target).unwrap(), b"external");
            let link = if replace_folder { &folder } else { &path };
            assert!(is_link(&fs::symlink_metadata(link).unwrap()));
            let warnings = cleanup_warnings(&logs);
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].message.summary.contains("复查"));
            assert!(log.write_error.is_none());
        }
    }

    #[test]
    fn log_rotation_open_error_allows_shutdown_to_retry_only_unwritten_rows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": false}))
            .unwrap();
        core.request("logs.saveSettings", json!({"autoSave": true}))
            .unwrap();
        let first = core
            .logs
            .publish(LogMessage::new(10, LogLevel::Info, "app", "第一段"))
            .entry;
        core.flush_logs().unwrap();
        for id in 2..=8 {
            fs::write(segment(root, id), b"other").unwrap();
        }
        fs::write(segment(root, u64::MAX), b"max").unwrap();
        let second = {
            let mut guard = core.data.log.lock().unwrap();
            guard.as_mut().unwrap().segment_bytes = SEGMENT_BYTES;
            core.logs
                .publish(LogMessage::new(10, LogLevel::Info, "app", "下一段"))
                .entry
        };
        core.flush_logs().unwrap_err();
        assert!(core.log_settings_wire()["writeError"].is_string());
        assert_eq!(fs::read(segment(root, 1)).unwrap(), saved_line(&first));
        {
            let guard = core.data.log.lock().unwrap();
            let log = guard.as_ref().unwrap();
            assert!(log.file.is_some());
            assert_eq!(log.last, first.log_seq);
        }
        fs::remove_file(segment(root, u64::MAX)).unwrap();
        assert!(core.retry_shutdown_flush().unwrap());
        assert!(core.log_settings_wire().get("writeError").is_none());
        assert_eq!(fs::read(segment(root, 9)).unwrap(), saved_line(&second));
        assert!(!segment(root, 1).exists());
        // 完整日志和导出共享内存查询。第 1 段已删除，其行仍可按原顺序读回。
        let rows = core
            .request("logs.query", json!({"afterId":first.log_seq - 1}))
            .unwrap();
        assert_eq!(
            rows,
            json!([log_entry_wire(&first), log_entry_wire(&second)])
        );
    }

    #[cfg(windows)]
    #[test]
    fn log_rotation_sync_failure_retries_pending_rows_once_on_confirmed_exit() {
        for queued in [1, 2, 7] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
            core.request("logs.saveSettings", json!({"autoSave": false}))
                .unwrap();
            core.request("logs.saveSettings", json!({"autoSave": true}))
                .unwrap();
            let first = core
                .logs
                .publish(LogMessage::new(1, LogLevel::Info, "app", "已写入"))
                .entry;
            core.flush_logs().unwrap();
            let mut expected = Vec::new();
            let writable = {
                let mut guard = core.data.log.lock().unwrap();
                let log = guard.as_mut().unwrap();
                // 空缓冲 flush 成功，Windows 只读句柄的 sync_all 确定失败。
                let readonly = File::open(segment(root, 1)).unwrap();
                readonly.sync_all().unwrap_err();
                log.segment_bytes = SEGMENT_BYTES;
                let writer = log.file.replace(BufWriter::new(readonly)).unwrap();
                for id in 0..queued {
                    let entry = core
                        .logs
                        .publish(LogMessage::new(id + 2, LogLevel::Info, "app", "待写入"))
                        .entry;
                    expected.extend(saved_line(&entry));
                }
                writer
            };
            core.shutdown_drain().unwrap_err();
            // 磁盘尚未恢复时重试仍需报告失败，保留句柄和游标供恢复后再次确认。
            core.confirm_shutdown_exit().unwrap_err();
            assert!(core.log_settings_wire()["writeError"].is_string());
            assert!(!segment(root, 2).exists());
            {
                let mut guard = core.data.log.lock().unwrap();
                let log = guard.as_mut().unwrap();
                assert_eq!(log.last, first.log_seq);
                assert!(log.file.is_some());
                log.file = Some(writable);
            }
            // CFG.2：磁盘恢复后通过正式退出入口补写整批，重复确认也只能落盘一次。
            for _ in 0..2 {
                core.confirm_shutdown_exit().unwrap();
                assert!(core.log_settings_wire().get("writeError").is_none());
                assert_eq!(fs::read(segment(root, 1)).unwrap(), saved_line(&first));
                assert_eq!(fs::read(segment(root, 2)).unwrap(), expected);
                assert!(!segment(root, 3).exists());
            }
        }
    }

    #[test]
    fn log_rotation_flush_or_write_error_stops_before_cleanup_and_replay() {
        for rotating in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::create_dir(root.join("logs")).unwrap();
            for id in 1..=8 {
                fs::write(segment(root, id), b"other").unwrap();
            }
            let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
            core.request("logs.saveSettings", json!({"autoSave": false}))
                .unwrap();
            core.request("logs.saveSettings", json!({"autoSave": true}))
                .unwrap();
            let previous = {
                let mut guard = core.data.log.lock().unwrap();
                let log = guard.as_mut().unwrap();
                let mut writer = BufWriter::new(File::open(segment(root, 8)).unwrap());
                if rotating {
                    // 旧段刷新出错。直接写入用超过缓冲区的行触发同一只读句柄错误。
                    writer.write_all(b"{}\n").unwrap();
                    log.segment_bytes = SEGMENT_BYTES;
                }
                let message = "写入".repeat(writer.capacity());
                log.file = Some(writer);
                core.logs
                    .publish(LogMessage::new(1, LogLevel::Info, "app", message));
                log.last
            };
            core.flush_logs().unwrap_err();
            assert!(core.log_settings_wire()["writeError"].is_string());
            assert!(!core.retry_shutdown_flush().unwrap());
            assert_eq!(
                core.data.log.lock().unwrap().as_ref().unwrap().last,
                previous
            );
            assert_eq!(fs::read(segment(root, 1)).unwrap(), b"other");
            assert_eq!(fs::read(segment(root, 8)).unwrap(), b"other");
            assert!(!segment(root, 9).exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn log_rotation_flush_writes_its_cleanup_warning_in_one_call() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": false}))
            .unwrap();
        core.request("logs.saveSettings", json!({"autoSave": true}))
            .unwrap();
        // 排空后观察线程已经退出，只能靠本次 flush_logs 写出换段时新产生的告警。
        core.shutdown_drain().unwrap();
        fs::create_dir(root.join("logs")).unwrap();
        for id in 1..=8 {
            fs::write(segment(root, id), b"old").unwrap();
        }
        let _occupied = File::options()
            .read(true)
            .share_mode(1)
            .open(segment(root, 1))
            .unwrap();
        let entry = core
            .logs
            .publish(LogMessage::new(1, LogLevel::Info, "app", "退出记录"))
            .entry;
        core.flush_logs().unwrap();
        let warnings = cleanup_warnings(&core.logs);
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            fs::read(segment(root, 9)).unwrap(),
            [saved_line(&entry), saved_line(&warnings[0])].concat()
        );
    }

    #[cfg(windows)]
    #[test]
    fn log_rotation_warns_once_and_keeps_saving_when_delete_is_denied() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("logs")).unwrap();
        for id in 1..=8 {
            fs::write(segment(root, id), b"old").unwrap();
        }
        let lock = File::options()
            .read(true)
            .share_mode(1)
            .open(segment(root, 1))
            .unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(root, root)).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": false}))
            .unwrap();
        core.request("logs.saveSettings", json!({"autoSave": true}))
            .unwrap();
        let first = core
            .logs
            .publish(LogMessage::new(1, LogLevel::Info, "app", "继续写入"))
            .entry;
        core.flush_logs().unwrap();
        let warnings = cleanup_warnings(&core.logs);
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            fs::read(segment(root, 9)).unwrap(),
            [saved_line(&first), saved_line(&warnings[0])].concat()
        );
        // 占用解除后再次轮转时，第 1 段和第 2 段都已过期。
        drop(lock);
        for enabled in [false, true] {
            let settings = core
                .request("logs.saveSettings", json!({"autoSave": enabled}))
                .unwrap();
            assert!(settings.get("writeError").is_none());
        }
        let last = core
            .logs
            .publish(LogMessage::new(2, LogLevel::Info, "app", "再次保存"))
            .entry;
        core.flush_logs().unwrap();
        assert!(!segment(root, 1).exists());
        assert!(!segment(root, 2).exists());
        assert_eq!(fs::read(segment(root, 10)).unwrap(), saved_line(&last));
        assert_eq!(fs::read_dir(root.join("logs")).unwrap().count(), 8);
        assert_eq!(cleanup_warnings(&core.logs).len(), 1);
    }

    #[test]
    fn log_settings_keep_compact_bytes_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs.json");
        let open = || CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let mut core = open();
        assert_eq!(
            core.request("logs.settings", json!({})).unwrap()["autoSave"],
            true
        );
        assert!(!path.exists());

        // 首次开启和切换关闭都按紧凑格式落盘，重建网关后从磁盘读回。
        for (enabled, bytes) in [
            (true, r#"{"autoSave":true}"#),
            (false, r#"{"autoSave":false}"#),
        ] {
            let saved = core
                .request("logs.saveSettings", json!({"autoSave": enabled}))
                .unwrap();
            assert_eq!(saved["autoSave"], enabled);
            assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
            drop(core);
            core = open();
            assert_eq!(core.request("logs.settings", json!({})).unwrap(), saved);
        }
    }

    #[test]
    fn missing_log_settings_enable_default_jsonl_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let entry = core
            .logs
            .publish(LogMessage::new(1, LogLevel::Debug, "app", "默认落盘"))
            .entry;
        core.flush_logs().unwrap();
        let path = segment(dir.path(), 1);
        let bytes = fs::read(path).unwrap();
        assert!(
            bytes
                .windows(saved_line(&entry).len())
                .any(|window| window == saved_line(&entry))
        );
    }

    #[test]
    fn explicit_false_log_settings_disable_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": false}))
            .unwrap();
        core.logs
            .publish(LogMessage::new(1, LogLevel::Info, "app", "关闭落盘"));
        core.flush_logs().unwrap();
        assert!(!dir.path().join("logs").exists());
    }

    #[test]
    fn corrupt_log_settings_keep_bytes_and_disable_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs.json");
        let original = b"{\"autoSave\":";
        fs::write(&path, original).unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        assert_eq!(
            core.request("logs.settings", json!({})).unwrap()["autoSave"],
            false
        );
        core.logs
            .publish(LogMessage::new(1, LogLevel::Info, "app", "损坏设置"));
        core.flush_logs().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!dir.path().join("logs").exists());
    }

    #[test]
    fn log_settings_commit_only_after_session_flush() {
        for initial in [Some(true), Some(false), None] {
            for target in [false, true] {
                for fail_flush in [true, false] {
                    let dir = tempfile::tempdir().unwrap();
                    let path = dir.path().join("logs.json");
                    if let Some(enabled) = initial {
                        fs::write(&path, json!({"autoSave": enabled}).to_string()).unwrap();
                    }
                    let options = crate::GatewayOptions::new(dir.path(), dir.path());
                    let core = CoreGateway::new(options).unwrap();
                    let before = core.log_settings_wire();
                    let events = core.subscribe_events();
                    if initial == Some(true) {
                        // 缓冲区先接收一行，底层只读句柄在关闭时的 flush 确定失败。
                        let session = dir.path().join("session.jsonl");
                        let file = File::create(&session).unwrap();
                        let mut writer = BufWriter::new(if fail_flush {
                            File::open(session).unwrap()
                        } else {
                            file
                        });
                        writer.write_all(b"{}\n").unwrap();
                        // 标记启动日志已处理，避免后台追加先触发只读句柄错误。
                        let mut guard = core.data.log.lock().unwrap();
                        let log = guard.as_mut().unwrap();
                        log.last = core.logs.query(LogQuery::default()).latest_seq;
                        log.file = Some(writer);
                    }
                    let result = core.request("logs.saveSettings", json!({"autoSave": target}));
                    let settings: Vec<_> = events
                        .try_iter()
                        .filter(|item| item.event["type"] == "logs.settings")
                        .map(|item| item.event["settings"].clone())
                        .collect();
                    let snapshot = core.snapshot_bundle();
                    let current = snapshot
                        .events
                        .iter()
                        .find(|event| event["type"] == "logs.settings")
                        .unwrap();
                    assert_eq!(current["settings"], core.log_settings_wire());
                    // 原始反例：开启转关闭，旧会话刷新失败，开关和句柄都要保留。
                    if initial == Some(true) && !target && fail_flush {
                        result.unwrap_err();
                        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"autoSave":true}"#);
                        assert_eq!(core.log_settings_wire(), before);
                        assert!(settings.is_empty());
                        let guard = core.data.log.lock().unwrap();
                        assert!(guard.as_ref().unwrap().file.is_some());
                    } else {
                        let saved = result.unwrap();
                        assert_eq!(saved["autoSave"], target);
                        assert_eq!(core.log_settings_wire(), saved);
                        // 事件中心对相同设置去重，只有实际切换才产生一条增量。
                        if saved == before {
                            assert!(settings.is_empty());
                        } else {
                            assert_eq!(settings, [saved]);
                        }
                        assert_eq!(
                            fs::read(&path).unwrap(),
                            json!({"autoSave": target}).to_string().as_bytes()
                        );
                    }
                }
            }
        }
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

    fn bench_message() -> LogMessage {
        LogMessage::new(
            1_700_000_000_000,
            LogLevel::Info,
            "hunt",
            "校正成功，准备按触发帧锁定下一候选",
        )
        .with_round(&RoundKey::new("bench-hunt", 1))
    }

    #[test]
    #[ignore = "Release 会话行直接写入与序列化测长对照"]
    fn bench_session_lines() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let logs = LogHub::new(10_000);
        for _ in 0..10_000 {
            logs.publish(bench_message());
        }
        let entries = logs.query(LogQuery::default()).entries;
        let mut old = BufWriter::new(File::create(root.join("old.jsonl")).unwrap());
        let mut log = SessionLog::load(root);
        let mut times = [[Duration::ZERO; 9]; 2];
        for (sample, batch) in entries.chunks(1_000).enumerate() {
            // 预热后交替先后顺序，读同一批行，两端均测到 flush 完成。
            for side in [sample % 2, 1 - sample % 2] {
                let start = Instant::now();
                if side == 0 {
                    write_reference(&mut old, batch);
                } else {
                    log.write_batch(root, &logs, batch, SEGMENT_BYTES).unwrap();
                }
                if sample > 0 {
                    times[side][sample - 1] = start.elapsed();
                }
            }
        }
        let original = fs::read(root.join("old.jsonl")).unwrap();
        assert_eq!(original, fs::read(segment(root, 1)).unwrap());
        // 缩小分段阈值，实测同一批记录轮转后的磁盘用量。换段开销在吞吐计时区间外。
        let rotated = root.join("rotated");
        let mut limited = SessionLog::load(&rotated);
        limited
            .write_batch(&rotated, &logs, &entries, 16 * 1024)
            .unwrap();
        limited.flush_session().unwrap();
        let sizes: Vec<_> = fs::read_dir(rotated.join("logs"))
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .collect();
        assert_eq!(sizes.len(), 8);
        assert!(sizes.iter().all(|&size| size <= 16 * 1024));
        for group in &mut times {
            group.sort_unstable();
        }
        let [before, after] = times;
        println!(
            "session_lines batch=1000 old_median={:?} old_max={:?} new_median={:?} new_max={:?} ratio={:.3} n=9 retained_B(10000 rows,16KiB)={}→{}",
            before[4],
            before[8],
            after[4],
            after[8],
            before[4].as_secs_f64() / after[4].as_secs_f64(),
            original.len(),
            sizes.iter().sum::<u64>()
        );
    }

    #[test]
    #[ignore = "Release 网关会话文件写入基准"]
    fn bench_session_log() {
        use std::time::{Duration, Instant};

        const BATCH: usize = 1_000;
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": false}))
            .unwrap();
        core.request("logs.saveSettings", json!({"autoSave": true}))
            .unwrap();
        let message = bench_message();
        // 实际文件由网关按内存游标写入。每批含序列化和 flush，关闭时的 sync_all 单独验证。
        let batch = || {
            // 备齐本批再允许后台观察线程取走，计时覆盖整批抢锁和落盘。
            let guard = core.data.log.lock().unwrap();
            let mut last = 0;
            for _ in 0..BATCH {
                last = core.logs.publish(message.clone()).entry.log_seq;
            }
            let start = Instant::now();
            drop(guard);
            core.persist_logs();
            let elapsed = start.elapsed();
            let guard = core.data.log.lock().unwrap();
            let log = guard.as_ref().unwrap();
            assert!(log.write_error.is_none());
            assert!(log.last >= last);
            elapsed
        };
        batch();
        let mut times = [Duration::ZERO; 9];
        for time in &mut times {
            *time = batch();
        }
        core.flush_logs().unwrap();
        times.sort_unstable();
        let median = times[times.len() / 2];
        println!(
            "persist_logs batch={BATCH} median={median:?} max={:?} n={} rows/s={:.0}",
            times.last().unwrap(),
            times.len(),
            BATCH as f64 / median.as_secs_f64()
        );
    }
}
