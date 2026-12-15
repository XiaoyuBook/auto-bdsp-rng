use crate::{CoreGateway, GatewayError, wall_ms};
use bdsp_config_store::configs::ConfigStore;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    sync::Arc,
};
use table_and_logs::{LogEntry, LogLevel, LogQuery};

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

pub(super) struct SessionLog {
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

    fn flush_session(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
            file.get_ref().sync_all()?;
        }
        Ok(())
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

    #[test]
    fn log_settings_keep_compact_bytes_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs.json");
        let open = || CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        let mut core = open();
        assert_eq!(
            core.request("logs.settings", json!({})).unwrap()["autoSave"],
            false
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

    #[test]
    #[ignore = "Release 网关会话文件写入基准"]
    fn bench_session_log() {
        use std::time::{Duration, Instant};

        const BATCH: usize = 1_000;
        let dir = tempfile::tempdir().unwrap();
        let core = CoreGateway::new(crate::GatewayOptions::new(dir.path(), dir.path())).unwrap();
        core.request("logs.saveSettings", json!({"autoSave": true}))
            .unwrap();
        let message = table_and_logs::LogMessage::new(
            1_700_000_000_000,
            LogLevel::Info,
            "hunt",
            "校正成功，准备按触发帧锁定下一候选",
        )
        .with_round(&RoundKey::new("bench-hunt", 1));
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
