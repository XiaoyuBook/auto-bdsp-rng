use super::{PAGE_LIMIT, PageRequest, Scope, candidate_wire, round_summary_wire, with_index};
use crate::{CoreGateway, GatewayError, decode};
use bdsp_ledger::{CandidateTable, RoundKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ArchivedSearch {
    pub(super) key: RoundKey,
    pub(super) meta: Value,
    pub(super) table: Arc<CandidateTable>,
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

    pub(super) fn round_snapshots(
        &self,
        run_id: Option<&str>,
    ) -> Vec<Arc<bdsp_ledger::RoundSnapshot>> {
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

    pub(super) fn record_rounds(&self, run_id: Option<&str>) -> Value {
        // SPEC-11 / SPEC-LOOP: 手动核对与已确认未闪的轮次独立归档，停机报告的 code 不替换 outcome。
        json!(
            self.round_snapshots(run_id)
                .iter()
                .map(|round| round_summary_wire(&round.summary))
                .collect::<Vec<_>>()
        )
    }

    pub(super) fn record_snapshots(&self, scope: Scope) -> Value {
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

    pub(super) fn reverse_evidence(&self, request: ReverseRequest) -> Value {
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

    pub(super) fn candidate_table(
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

    pub(super) fn page_candidates(
        &self,
        request: PageRequest<String>,
    ) -> Result<Value, GatewayError> {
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

    pub(super) fn clear_records(&self, payload: Value) -> Result<Value, GatewayError> {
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
pub(super) struct ReverseRequest {
    snapshot_id: String,
    evidence_id: Option<String>,
}

pub(super) fn find_candidate(table: &CandidateTable, scope: &Scope) -> Option<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_ledger::{
        DelayStrategy, Phase, RoundFrozen, RoundOutcome, TaskKind, TidColumns, TidRow, TidTable,
    };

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
        // 日志默认落盘，排空后仍持有当前日志段以便退出确认时重试；Windows 不能删除打开的文件。
        // 本用例只验证归档水位，关闭自动保存以便最后清理临时目录。
        rpc("logs.saveSettings", json!({"autoSave": false}));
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
}
