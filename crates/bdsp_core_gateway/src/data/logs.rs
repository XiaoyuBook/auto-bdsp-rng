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
            ConfigStore::new(&self.config_dir)
                .save_log_auto_save(preference.auto_save)
                .map_err(GatewayError::from_error)?;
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
}
