use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    sync::{Mutex, mpsc},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use table_and_logs::{LogHub, LogPage, LogQuery};

use crate::{GatewayError, data::log_entry_wire};

/// 前端覆盖式状态切片。同一个切片内的水位才可比较。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewaySlice {
    Devices,
    Controller,
    Activity,
    Capture,
    Script,
    Run,
    Prefs,
}

/// 追加式事件的独立游标。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewayStream {
    Log,
    Timeline,
    Recorded,
}

/// 每个状态切片的水位。JSON 统一用十进制字符串保留 `u64` 精度。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct GatewayWatermarks {
    #[serde(with = "crate::decimal_u64")]
    pub devices: u64,
    #[serde(with = "crate::decimal_u64")]
    pub controller: u64,
    #[serde(with = "crate::decimal_u64")]
    pub activity: u64,
    #[serde(with = "crate::decimal_u64")]
    pub capture: u64,
    #[serde(with = "crate::decimal_u64")]
    pub script: u64,
    #[serde(with = "crate::decimal_u64")]
    pub run: u64,
    #[serde(with = "crate::decimal_u64")]
    pub prefs: u64,
}

impl GatewayWatermarks {
    fn get_mut(&mut self, slice: GatewaySlice) -> &mut u64 {
        match slice {
            GatewaySlice::Devices => &mut self.devices,
            GatewaySlice::Controller => &mut self.controller,
            GatewaySlice::Activity => &mut self.activity,
            GatewaySlice::Capture => &mut self.capture,
            GatewaySlice::Script => &mut self.script,
            GatewaySlice::Run => &mut self.run,
            GatewaySlice::Prefs => &mut self.prefs,
        }
    }
}

/// 当前会话里三个追加流的末尾位置。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct GatewayCursors {
    #[serde(with = "crate::decimal_u64")]
    pub log: u64,
    #[serde(with = "crate::decimal_u64")]
    pub timeline: u64,
    #[serde(with = "crate::decimal_u64")]
    pub recorded: u64,
}

/// 前端先订阅，再读取快照并按顺序回放 `events`，最后处理订阅期间缓冲的更新。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySnapshotBundle {
    pub session_epoch: String,
    pub watermarks: GatewayWatermarks,
    pub cursors: GatewayCursors,
    pub events: Vec<Value>,
}

/// 单条增量。`gap` 为真时以 `log.reset` 替换窗口，游标允许回退。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayEventEnvelope {
    pub session_epoch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<GatewaySlice>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_decimal"
    )]
    pub slice_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<GatewayStream>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_decimal"
    )]
    pub cursor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<bool>,
    pub event: Value,
}

mod optional_decimal {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(n) => crate::decimal_u64::serialize(n, serializer),
            None => serializer.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|s| {
                if s.is_empty() || !s.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(D::Error::custom("expected unsigned decimal u64"));
                }
                s.parse().map_err(D::Error::custom)
            })
            .transpose()
    }
}

const LOG_WINDOW: usize = 100;
const ROUND_WINDOW: usize = 50;
const TIMELINE_WINDOW: usize = 1_000;
const RECORDED_WINDOW: usize = 2_000;

pub(crate) struct EventHub {
    epoch: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    watermarks: GatewayWatermarks,
    cursors: GatewayCursors,
    listeners: Vec<mpsc::Sender<GatewayEventEnvelope>>,
    current: BTreeMap<String, Value>,
    rounds: BTreeMap<u64, Value>,
    timeline: VecDeque<Value>,
    recorded: VecDeque<Value>,
}

impl EventHub {
    pub(crate) fn new() -> Result<Self, GatewayError> {
        let mut uuid = [0u8; 16];
        getrandom::fill(&mut uuid).map_err(GatewayError::from_error)?;
        uuid[6] = (uuid[6] & 15) | 64;
        uuid[8] = (uuid[8] & 63) | 128;
        let hex: String = uuid.iter().map(|byte| format!("{byte:02x}")).collect();
        let epoch = format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        );
        Ok(Self {
            epoch,
            state: Mutex::default(),
        })
    }

    pub(crate) fn subscribe(&self) -> mpsc::Receiver<GatewayEventEnvelope> {
        let (tx, rx) = mpsc::channel();
        self.state.lock().unwrap().listeners.push(tx);
        rx
    }

    pub(crate) fn emit(&self, event: Value, ledger_epoch: u64) {
        self.emit_event(Cow::Owned(event), ledger_epoch);
    }

    // 稳定状态借用现有 JSON，仍在同一把锁内去重、推进水位和发布。重新进入该状态时也要发送。
    pub(crate) fn emit_event(&self, event: Cow<'_, Value>, ledger_epoch: u64) {
        let Some(kind) = event["type"].as_str() else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        let mut envelope = GatewayEventEnvelope {
            session_epoch: String::new(),
            slice: None,
            slice_seq: None,
            stream: None,
            cursor: None,
            gap: None,
            event: Value::Null,
        };
        match kind {
            "timeline" => {
                state.cursors.timeline += 1;
                envelope.stream = Some(GatewayStream::Timeline);
                envelope.cursor = Some(state.cursors.timeline);
                push_bounded(&mut state.timeline, event.as_ref().clone(), TIMELINE_WINDOW);
            }
            "script.recorded" => {
                state.cursors.recorded += 1;
                envelope.stream = Some(GatewayStream::Recorded);
                envelope.cursor = Some(state.cursors.recorded);
                push_bounded(&mut state.recorded, event.as_ref().clone(), RECORDED_WINDOW);
            }
            "notice" => {}
            _ => {
                let slice = slice_of(kind, &event);
                if !state.remember(kind, &event) {
                    return;
                }
                let watermark = state.watermarks.get_mut(slice);
                // 账本更新与发布存在短暂间隔。快照只声明已进入读模型的账本水位；
                // 同一账本更新可触发数条不同事件，每条仍必须严格大于前一条。
                let base = if slice == GatewaySlice::Run {
                    ledger_epoch.saturating_mul(16)
                } else {
                    0
                };
                *watermark = watermark.saturating_add(1).max(base);
                envelope.slice = Some(slice);
                envelope.slice_seq = Some(*watermark);
            }
        }
        envelope.session_epoch = self.epoch.clone();
        envelope.event = event.into_owned();
        Self::publish(&mut state, envelope);
    }

    fn publish(state: &mut State, event: GatewayEventEnvelope) {
        state
            .listeners
            .retain(|sender| sender.send(event.clone()).is_ok());
    }

    pub(crate) fn sync_logs(&self, logs: &LogHub) {
        let mut state = self.state.lock().unwrap();
        let page = logs.query(LogQuery {
            since_seq: Some(state.cursors.log),
            ..Default::default()
        });
        self.publish_logs(&mut state, page);
    }

    fn publish_logs(&self, state: &mut State, page: LogPage) {
        if page.gap.is_some() {
            let entries: Vec<_> = recent_logs(&page).map(log_entry_wire).collect();
            self.log_event(
                state,
                page.latest_seq,
                true,
                json!({"type":"log.reset", "entries": entries}),
            );
        } else {
            for entry in &page.entries {
                self.log_event(
                    state,
                    entry.log_seq,
                    false,
                    json!({"type":"log", "entry": log_entry_wire(entry)}),
                );
            }
        }
        state.cursors.log = page.latest_seq;
    }

    fn log_event(&self, state: &mut State, cursor: u64, gap: bool, event: Value) {
        Self::publish(
            state,
            GatewayEventEnvelope {
                session_epoch: self.epoch.clone(),
                slice: None,
                slice_seq: None,
                stream: Some(GatewayStream::Log),
                cursor: Some(cursor),
                gap: gap.then_some(true),
                event,
            },
        );
    }

    pub(crate) fn snapshot(&self, logs: &LogHub) -> GatewaySnapshotBundle {
        let state = self.state.lock().unwrap();
        let page = logs.query(LogQuery::default());
        let mut events = Vec::new();
        state.replay(&mut events);
        events.extend(
            recent_logs(&page).map(|entry| json!({"type":"log", "entry":log_entry_wire(entry)})),
        );
        let mut cursors = state.cursors.clone();
        cursors.log = page.latest_seq;
        GatewaySnapshotBundle {
            session_epoch: self.epoch.clone(),
            watermarks: state.watermarks.clone(),
            cursors,
            events,
        }
    }

    pub(crate) fn watermarks(&self) -> GatewayWatermarks {
        self.state.lock().unwrap().watermarks.clone()
    }
}

fn recent_logs(page: &LogPage) -> impl Iterator<Item = &table_and_logs::LogEntry> {
    page.entries
        .iter()
        .skip(page.entries.len().saturating_sub(LOG_WINDOW))
        .map(AsRef::as_ref)
}

fn push_bounded(queue: &mut VecDeque<Value>, event: Value, limit: usize) {
    if queue.len() == limit {
        queue.pop_front();
    }
    queue.push_back(event);
}

fn slice_of(kind: &str, event: &Value) -> GatewaySlice {
    use GatewaySlice::*;
    match kind {
        "devices" | "device.status" | "frame" | "frame.clear" | "overlay" => Devices,
        "controller.output" | "controller.keyboard" | "controller.gamepadClosed" => Controller,
        "app.activity" => Activity,
        "capture.progress" if event.get("runId").is_some() => Run,
        "capture.progress" | "capture.result" | "capture.live" | "capture.lastSuccessfulSeed" => {
            Capture
        }
        "script.state" => Script,
        "phase" | "progress" | "progress.clear" | "naming.result" | "tid.rows"
        | "target.locked" | "target.cleared" | "search.snapshot" | "records.cleared" => Run,
        k if k.starts_with("run.") || k.starts_with("round.") => Run,
        _ => Prefs,
    }
}

impl State {
    fn current_run_id(&self) -> Option<&str> {
        self.current
            .get("run.started")
            .or_else(|| self.current.get("run.preparing"))
            .and_then(|event| event["runId"].as_str())
    }

    fn stopping_or_stopped(&self) -> bool {
        ["run.stopping", "run.releasing", "run.stopped"]
            .iter()
            .any(|key| self.current.contains_key(*key))
    }

    // SPEC-LOOP：单轮清理只删指定轮，批量清理才按已提交的最大轮号裁剪。
    fn deleted_round(clear: &Value, round: u64) -> bool {
        clear["round"].as_u64() == Some(round)
            || clear["throughRound"]
                .as_u64()
                .is_some_and(|end| round <= end)
    }

    fn remember(&mut self, kind: &str, event: &Value) -> bool {
        const ROUND_EVENTS: &[&str] = &[
            "phase",
            "search.snapshot",
            "target.locked",
            "target.cleared",
            "progress",
            "progress.clear",
            "tid.rows",
            "naming.result",
            "run.capture",
        ];
        match kind {
            "frame.clear" => {
                self.current.remove("frame");
                self.current.remove("overlay");
            }
            "frame" => {
                self.current.remove("frame.clear");
            }
            "run.preparing" => {
                // SPEC-LOCK/LOOP：准入和运行器都会发布准备事件，同次准备不能清空已发布的轮次和进度。
                if self.current_run_id().is_some_and(|id| event["runId"] == id) {
                    return false;
                }
                self.rounds.clear();
                self.timeline.clear();
                // SPEC-09：新启动可能同时改写策略，旧运行的估算不能在重连后覆盖本次冻结值。
                self.current
                    .retain(|key, _| !key.starts_with("delay.estimate."));
                for key in ROUND_EVENTS.iter().copied().chain([
                    "run.started",
                    "run.stopping",
                    "run.releasing",
                    "run.stopped",
                    "records.cleared",
                ]) {
                    self.current.remove(key);
                }
            }
            "run.started" => {
                self.current.remove("run.preparing");
            }
            "run.stopping" => {
                // SPEC-LOCK：取到许可后才发布的停止事件可能跨过任务交接。只保留当前运行的
                // 首次停止来源，释放或结束后也不能让重连快照退回停止中。
                if self.current_run_id().is_none_or(|id| event["runId"] != id)
                    || self.stopping_or_stopped()
                {
                    return false;
                }
            }
            "round.started" | "round.updated" => {
                if let Some(round) = event["summary"]["round"].as_u64() {
                    // SPEC-LOOP：归档先写账本再广播，期间可能先后清理多轮。新轮必须由 started 建立，
                    // 清理后的 updated 只更新仍在快照中的轮次，不能凭最近一次删除范围复活之前删掉的轮。
                    if kind == "round.updated"
                        && !self.rounds.contains_key(&round)
                        && self.current.contains_key("records.cleared")
                    {
                        return false;
                    }
                    if kind == "round.started" {
                        self.timeline.clear();
                        for key in ROUND_EVENTS {
                            self.current.remove(*key);
                        }
                        // SPEC-09：只作废冻结时已纳入的估算。冻结后、发布前提交的
                        // 新估算必须留下，并在重连时回放。无修订号的旧事件维持原语义。
                        if self.rounds.last_key_value().map(|(last, _)| *last) != Some(round) {
                            let frozen = event["summary"]["frozen"]["delayRevision"].as_u64();
                            self.current.retain(|key, estimate| {
                                !key.starts_with("delay.estimate.")
                                    || frozen
                                        .zip(estimate["delayRevision"].as_u64())
                                        .is_some_and(|(frozen, estimate)| estimate > frozen)
                            });
                        }
                    }
                    self.rounds.insert(
                        round,
                        json!({"type":"round.started", "summary":event["summary"]}),
                    );
                    if self.rounds.len() > ROUND_WINDOW {
                        self.rounds.pop_first();
                    }
                }
                return true;
            }
            "records.cleared" => {
                if event["runId"]
                    .as_str()
                    .is_none_or(|id| Some(id) == self.current_run_id())
                {
                    let deleted = |round| Self::deleted_round(event, round);
                    // SPEC-24/SPEC-LOOP：停机前后保留最后一轮摘要供报告关联。轮间已归档的末轮仍属历史。
                    let last = self
                        .rounds
                        .last_key_value()
                        .filter(|_| self.stopping_or_stopped())
                        .map(|(round, _)| *round);
                    self.rounds
                        .retain(|round, _| !deleted(*round) || last == Some(*round));
                    self.timeline.retain(|item| {
                        item["item"]["round"]
                            .as_u64()
                            .is_none_or(|round| !deleted(round))
                    });
                    // SPEC-24：运行页的目标命中来自 tid.rows。只有对应轮被删时才移除，保留取名结果供人工核对。
                    if self
                        .current
                        .get("tid.rows")
                        .is_some_and(|rows| rows["round"].as_u64().is_some_and(deleted))
                    {
                        self.current.remove("tid.rows");
                    }
                } else {
                    // SPEC-LOOP：其他运行的清理只通知历史页刷新，不能覆盖本次运行的清理水位。
                    return true;
                }
            }
            "target.locked" => {
                self.current.remove("target.cleared");
            }
            "target.cleared" => {
                self.current.remove("target.locked");
            }
            "progress" => {
                self.current.remove("progress.clear");
            }
            "progress.clear" => {
                self.current.remove("progress");
            }
            "run.stopped" => {
                self.current.remove("run.stopping");
                self.current.remove("run.releasing");
            }
            "script.state"
                if event["state"]["recording"] == "on"
                    && self.current.get("script.state").is_none_or(|old| {
                        old["state"]["recording"] != "paused" && old["state"]["recording"] != "on"
                    }) =>
            {
                self.recorded.clear()
            }
            // SPEC-18：每次保活失败都要独立告警，连续两次占锁失败也不能按相同文案去重。
            "capture.warning" | "controller.gamepadClosed" => return true,
            _ => {}
        }
        let key = match kind {
            "preflight" if event["task"] == "tid" => "preflight.tid".into(),
            "preflight" => "preflight.hunt".into(),
            // SPEC-09：同物种的普通和托管估算分别保存，重连时不能只回放最后编辑的模式。
            "delay.estimate" => format!("delay.estimate.{}.{}", event["species"], event["starter"]),
            "static.progress" => format!("static.progress.{}", event["jobId"]),
            "capture.progress" if event.get("runId").is_some() => "run.capture".into(),
            // SPEC-15/25：手动采集、校正和试测共用一个交互槽。进度和结果轮替覆盖，
            // 否则连续在 0 眨停止会吞掉下一次开始和停止，重连也会把旧进度恢复成忙碌。
            "capture.progress" | "capture.result" => "capture.attempt".into(),
            _ => kind.to_owned(),
        };
        // SPEC-09：闸住冻结前已纳入、或被同桶更高修订覆盖的迟到广播。接收顺序
        // 不等于提交顺序（反查样本与策略保存分别发布），不能让旧值重新进入重连缓存。
        if kind == "delay.estimate"
            && let Some(revision) = event["delayRevision"].as_u64()
        {
            let frozen = self
                .rounds
                .last_key_value()
                .and_then(|(_, round)| round["summary"]["frozen"]["delayRevision"].as_u64());
            let previous = self
                .current
                .get(&key)
                .and_then(|estimate| estimate["delayRevision"].as_u64());
            if frozen.is_some_and(|frozen| revision <= frozen)
                || previous.is_some_and(|previous| revision < previous)
            {
                return false;
            }
        }
        // SPEC-15: 同一个 Seed 连续两轮被实测解出仍是两次成功，每次都通知工具页。
        if kind != "capture.lastSuccessfulSeed" && self.current.get(&key) == Some(event) {
            return false;
        }
        if kind == "static.progress"
            && self
                .current
                .keys()
                .filter(|old| old.starts_with("static.progress."))
                .count()
                >= 32
            && let Some(old) = self
                .current
                .keys()
                .find(|old| old.starts_with("static.progress."))
                .cloned()
        {
            self.current.remove(&old);
        }
        self.current.insert(key, event.clone());
        true
    }

    fn replay(&self, events: &mut Vec<Value>) {
        const INTRO: &[&str] = &[
            "hello",
            "devices",
            "device.status",
            "prefs.changed",
            "controller.keyboard",
            "controller.output",
            "app.activity",
            "logs.settings",
            "frame.clear",
            "frame",
            "overlay",
            "script.state",
            "capture.attempt",
            "capture.lastSuccessfulSeed",
            "capture.live",
            "preflight.hunt",
            "preflight.tid",
            "app.updateStatus",
        ];
        const RUN: &[&str] = &[
            "phase",
            "run.capture",
            "search.snapshot",
            "target.locked",
            "target.cleared",
            "progress",
            "progress.clear",
            "tid.rows",
            "naming.result",
        ];
        let extend = |events: &mut Vec<Value>, keys: &[&str]| {
            events.extend(
                keys.iter()
                    .filter_map(|key| self.current.get(*key))
                    .cloned(),
            )
        };
        extend(events, INTRO);
        events.extend(
            self.current
                .iter()
                .filter(|(key, _)| key.starts_with("static.progress."))
                .map(|(_, value)| value.clone()),
        );
        extend(events, &["run.preparing", "run.started"]);
        events.extend(self.rounds.values().cloned());
        // 前端要先看到运行物种、模式和冻结值，才可接收对应的下轮估算。
        events.extend(
            self.current
                .iter()
                .filter(|(key, _)| key.starts_with("delay.estimate."))
                .map(|(_, value)| value.clone()),
        );
        extend(events, RUN);
        events.extend(self.timeline.iter().cloned());
        extend(
            events,
            &[
                "run.stopping",
                "run.releasing",
                "run.stopped",
                "records.cleared",
            ],
        );
        if self.current.get("script.state").is_some_and(|event| {
            matches!(event["state"]["recording"].as_str(), Some("on" | "paused"))
        }) {
            events.extend(self.recorded.iter().cloned());
        }
    }
}

#[cfg(test)]
mod equivalence;

#[cfg(test)]
mod tests {
    use super::*;
    use table_and_logs::{LogLevel, LogMessage};

    #[test]
    fn repeated_capture_starts_and_stops_each_advance_the_watermark() {
        // SPEC-15：首次停在 1/40 时下次停止会与上次同文，停在 0/40 时连下次开始也同文。
        // 连续三次均应发出开始与停止，同次重复进度仍可合并。
        let hub = EventHub::new().unwrap();
        let rx = hub.subscribe();
        let start = json!({"type":"capture.progress","mode":"seed","done":0,"total":40});
        let one = json!({"type":"capture.progress","mode":"seed","done":1,"total":40});
        let stop = json!({"type":"capture.result","mode":"seed","ok":false,"message":"已停止捕获，保留上次成功的 Seed。"});
        let expected = [&start, &one, &stop, &start, &stop, &start, &stop];
        for event in expected {
            hub.emit(event.clone(), 0);
            hub.emit(event.clone(), 0);
        }
        let received: Vec<_> = rx.try_iter().collect();
        assert_eq!(received.len(), expected.len(), "{received:?}");
        for (index, (actual, expected)) in received.iter().zip(expected).enumerate() {
            assert_eq!(&actual.event, expected);
            assert_eq!(actual.slice_seq, Some(index as u64 + 1));
        }
        assert_eq!(hub.watermarks().capture, expected.len() as u64);
    }

    #[test]
    fn each_capture_reports_the_same_keepalive_failure() {
        // SPEC-18：两次测种都拿不到手柄时，每次都要显示保活告警，即使原因和眨次完全相同。
        let hub = EventHub::new().unwrap();
        let rx = hub.subscribe();
        let warning = json!({"type":"capture.warning","mode":"seed","test":false,"blink":null,"message":"保活无法占用控制器"});
        for _ in 0..2 {
            hub.emit(
                json!({"type":"capture.progress","mode":"seed","done":0,"total":40}),
                0,
            );
            hub.emit(warning.clone(), 0);
            hub.emit(json!({"type":"capture.result","mode":"seed","ok":false}), 0);
        }
        assert_eq!(rx.try_iter().filter(|e| e.event == warning).count(), 2);
    }

    #[test]
    fn reconnect_replays_only_the_latest_manual_capture_state() {
        // SPEC-15/25：手动采集和试测共用交互槽。重连只恢复当前进度或终态，
        // 不能把已完成的任务重放为采集中，也不能清除独立的自动任务、最近成功值和实时走表。
        let logs = LogHub::new(2);
        for (mode, total) in [
            ("seed", 40),
            ("tid", 64),
            ("correction", 7),
            ("correction", 20),
        ] {
            for test in [false, true] {
                let hub = EventHub::new().unwrap();
                let auto = json!({"type":"capture.progress","runId":"a","round":1,"done":2,"total":40,"mode":"seed"});
                let recent = json!({"type":"capture.lastSuccessfulSeed","lastSuccessfulSeed":{"seed0":"1","seed1":"2","source":"manual"}});
                let live = json!({"type":"capture.live","active":false,"adv":17});
                for independent in [&auto, &recent, &live] {
                    hub.emit(independent.clone(), 0);
                }
                for ok in [true, false] {
                    for mut event in [
                        json!({"type":"capture.progress","mode":mode,"done":0,"total":total}),
                        json!({"type":"capture.progress","mode":mode,"done":total,"total":total}),
                        json!({"type":"capture.result","mode":mode,"ok":ok}),
                    ] {
                        if test {
                            event["test"] = json!(true);
                        }
                        hub.emit(event.clone(), 0);
                        let snapshot = hub.snapshot(&logs);
                        assert_eq!(snapshot.events.len(), 4, "{:?}", snapshot.events);
                        for expected in [&event, &recent, &live, &auto] {
                            assert!(snapshot.events.contains(expected), "缺少 {expected}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reconnect_only_replays_estimates_from_this_run_after_the_frozen_round() {
        // SPEC-09：启动可一次性提交新策略，重连不能再用旧任务的 71 覆盖首轮冻结的 73。
        let hub = EventHub::new().unwrap();
        let logs = LogHub::new(2);
        for species in [387, 390, 393] {
            for starter in [true, false] {
                let event = |n| json!({"type":"delay.estimate","species":species,"starter":starter,"nextEstimate":n});
                hub.emit(event(71), 0);
                hub.emit(
                    json!({"type":"run.preparing","runId":format!("{species}-{starter}")}),
                    0,
                );
                hub.emit(json!({"type":"round.started","summary":{"round":1,"frozen":{"species":species,"delay":73}}}), 0);
                assert!(
                    !hub.snapshot(&logs)
                        .events
                        .iter()
                        .any(|e| e["type"] == "delay.estimate")
                );
                hub.emit(event(74), 0);
                let events = hub.snapshot(&logs).events;
                assert_eq!(events.last(), Some(&event(74)));
                assert_eq!(events[events.len() - 2]["type"], "round.started");
            }
        }
    }

    #[test]
    fn reconnect_drops_estimates_superseded_by_a_new_round() {
        // SPEC-09：已确认反例为首轮冻结 73、收到预计 76 后进入第二轮（冻结仍为 73），
        // 重连快照却在第二轮摘要之后回放 76。新一轮开始即作废旧估算，同一轮重复快照不作废。
        let hub = EventHub::new().unwrap();
        let logs = LogHub::new(2);
        let estimates = |hub: &EventHub| {
            hub.snapshot(&logs)
                .events
                .into_iter()
                .filter(|e| e["type"] == "delay.estimate")
                .map(|e| e["nextEstimate"].clone())
                .collect::<Vec<_>>()
        };
        for (species, starter) in [
            (387, true),
            (390, true),
            (393, true),
            (483, false),
            (387, false),
        ] {
            let event = |n| json!({"type":"delay.estimate","species":species,"starter":starter,"nextEstimate":n});
            let round = |n| json!({"type":"round.started","summary":{"round":n,"frozen":{"species":species,"delay":73}}});
            hub.emit(
                json!({"type":"run.preparing","runId":format!("{species}-{starter}")}),
                0,
            );
            hub.emit(round(1), 0);
            hub.emit(event(76), 0);
            assert_eq!(estimates(&hub), [json!(76)]);
            hub.emit(round(2), 0);
            assert!(estimates(&hub).is_empty(), "{species} {starter}");
            hub.emit(event(77), 0);
            // 同一轮的重复快照与更新不能清掉本轮收到的有效估算。
            hub.emit(round(2), 0);
            hub.emit(json!({"type":"round.updated","summary":{"round":2,"frozen":{"species":species,"delay":73},"candidateCount":1}}), 0);
            let events = hub.snapshot(&logs).events;
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["type"] == "delay.estimate")
                    .count(),
                1
            );
            let at = events.iter().position(|e| e == &event(77)).unwrap();
            assert!(
                events[..at]
                    .iter()
                    .any(|e| e["type"] == "round.started" && e["summary"]["round"] == 2)
            );
            hub.emit(round(3), 0);
            assert!(estimates(&hub).is_empty());
        }
    }

    #[test]
    fn reconnect_keeps_newer_delay_revision_across_round_publication() {
        // SPEC-09：穷举广播顺序。同轮冻结修订 10 后提交 11；11 到得再早也要保留，
        // 10 到得再晚也不能覆盖。下一轮真正冻结 11 后，重连应回到冻结值。
        let old = json!({"type":"delay.estimate","species":387,"starter":true,"nextEstimate":73,"delayRevision":10});
        let new = json!({"type":"delay.estimate","species":387,"starter":true,"nextEstimate":76,"delayRevision":11});
        let round = |n, rev| json!({"type":"round.started","summary":{"round":n,"frozen":{"species":387,"delayRevision":rev}}});
        let starts = round(2, 10);
        let cases = [
            [&old, &new, &starts],
            [&old, &starts, &new],
            [&new, &old, &starts],
            [&new, &starts, &old],
            [&starts, &old, &new],
            [&starts, &new, &old],
        ];
        for sequence in cases {
            let hub = EventHub::new().unwrap();
            let logs = LogHub::new(2);
            let estimates = || {
                hub.snapshot(&logs)
                    .events
                    .into_iter()
                    .filter(|e| e["type"] == "delay.estimate")
                    .collect::<Vec<_>>()
            };
            hub.emit(round(1, 9), 0);
            for event in sequence {
                hub.emit(event.clone(), 0);
            }
            assert_eq!(estimates().as_slice(), std::slice::from_ref(&new));
            hub.emit(round(2, 10), 0);
            assert_eq!(estimates().as_slice(), std::slice::from_ref(&new));
            hub.emit(round(3, 11), 0);
            hub.emit(new.clone(), 0);
            assert!(estimates().is_empty());
        }
    }

    #[test]
    fn watermark_linearizes_snapshot_and_subscription() {
        let hub = EventHub::new().unwrap();
        let logs = LogHub::new(2);
        let rx = hub.subscribe();
        hub.emit(json!({"type":"frame", "frame":{"frameId":1}}), 0);
        let snapshot = hub.snapshot(&logs);
        hub.emit(json!({"type":"frame.clear"}), 0);
        assert_eq!(snapshot.events[0]["frame"]["frameId"], 1);
        assert_eq!(
            rx.recv().unwrap().slice_seq,
            Some(snapshot.watermarks.devices)
        );
        let later = rx.recv().unwrap();
        assert_eq!(later.session_epoch, snapshot.session_epoch);
        assert_eq!(later.slice_seq, Some(snapshot.watermarks.devices + 1));
        assert_eq!(serde_json::to_value(later).unwrap()["sliceSeq"], "2");
        assert_eq!(hub.snapshot(&logs).events, [json!({"type":"frame.clear"})]);
    }

    #[test]
    fn eviction_and_ahead_reset_the_log_cursor() {
        let hub = EventHub::new().unwrap();
        let logs = LogHub::new(2);
        let rx = hub.subscribe();
        hub.sync_logs(&logs);
        for i in 1..=3 {
            logs.publish(LogMessage::new(i, LogLevel::Info, "app", i.to_string()));
        }
        hub.sync_logs(&logs);
        let reset = rx.recv().unwrap();
        assert_eq!(reset.stream, Some(GatewayStream::Log));
        assert_eq!(reset.gap, Some(true));
        assert_eq!(reset.event["type"], "log.reset");
        assert_eq!(reset.event["entries"][0]["id"], 2);
        assert_eq!(hub.snapshot(&logs).cursors.log, 3);
        hub.sync_logs(&LogHub::new(2));
        let reset = rx.recv().unwrap();
        assert_eq!(reset.cursor, Some(0));
        assert_eq!(reset.gap, Some(true));
    }

    #[test]
    fn late_stop_cannot_replace_the_current_run_stop() {
        // SPEC-LOCK：A 的停止请求取走许可副本后可能迟到。B 已由系统请求停止时，
        // 重连仍要看到 B 的首次停止来源，订阅和运行水位也不能被 A 推进。
        let hub = EventHub::new().unwrap();
        let logs = LogHub::new(2);
        let stop_a = json!({"type":"run.stopping","runId":"A","by":"user"});
        let stop_b = json!({"type":"run.stopping","runId":"B","by":"system"});
        for event in [
            json!({"type":"run.preparing","runId":"A"}),
            json!({"type":"run.started","runId":"A"}),
            stop_a.clone(),
            json!({"type":"run.stopped","report":{"runId":"A","round":1}}),
            json!({"type":"run.preparing","runId":"B"}),
            json!({"type":"run.started","runId":"B"}),
            stop_b.clone(),
        ] {
            hub.emit(event, 0);
        }
        let before = hub.snapshot(&logs);
        assert_eq!(before.events.last(), Some(&stop_b));
        let rx = hub.subscribe();
        hub.emit(stop_a, 0);
        let after = hub.snapshot(&logs);
        assert_eq!(
            (
                after.events.last(),
                after.watermarks.run,
                rx.try_iter().count()
            ),
            (Some(&stop_b), before.watermarks.run, 0)
        );
    }

    #[test]
    fn late_stops_and_repeated_preparations_preserve_every_run_snapshot() {
        // SPEC-LOCK/LOOP：在 B 的每个发布间隙插入迟到事件，与删去这些事件的同会话回放逐步比较。
        let logs = LogHub::new(2);
        let stop_a = json!({"type":"run.stopping","runId":"A","by":"user"});
        let prepare_b = json!({"type":"run.preparing","runId":"B","startedAt":2});
        let run_b = [
            json!({"type":"run.preparing","runId":"B","startedAt":1}),
            json!({"type":"run.started","runId":"B"}),
            json!({"type":"round.started","summary":{"runId":"B","round":1,"frozen":{"delayRevision":10}}}),
            json!({"type":"phase","runId":"B","round":1,"phase":"search"}),
            json!({"type":"search.snapshot","snapshot":{"runId":"B","round":1,"snapshotId":"B:1:s1"}}),
            json!({"type":"progress","progress":{"runId":"B","round":1,"currentAdv":17}}),
            json!({"type":"timeline","item":{"runId":"B","round":1}}),
            json!({"type":"delay.estimate","species":387,"starter":true,"nextEstimate":76,"delayRevision":11}),
            json!({"type":"run.stopping","runId":"B","by":"system"}),
            json!({"type":"run.releasing","runId":"B"}),
            json!({"type":"run.stopped","report":{"runId":"B","round":1}}),
        ];
        let replay = |after: usize, extra: &Value, repeats: usize| {
            let hub = EventHub {
                epoch: "同一会话".into(),
                state: Mutex::default(),
            };
            for event in [
                json!({"type":"run.preparing","runId":"A"}),
                json!({"type":"run.started","runId":"A"}),
                stop_a.clone(),
                json!({"type":"run.stopped","report":{"runId":"A","round":1}}),
            ] {
                hub.emit(event, 0);
            }
            let rx = hub.subscribe();
            let mut snapshots = Vec::new();
            for (index, event) in run_b.iter().enumerate() {
                hub.emit(event.clone(), 0);
                if index == after {
                    for _ in 0..repeats {
                        hub.emit(extra.clone(), 0);
                    }
                }
                snapshots.push(hub.snapshot(&logs));
            }
            (snapshots, rx.try_iter().collect::<Vec<_>>())
        };
        let expected = replay(0, &stop_a, 0);
        assert!(expected.1.iter().map(|e| &e.event).eq(&run_b));
        for extra in [&stop_a, &prepare_b] {
            for after in 0..run_b.len() {
                for repeats in 1..=3 {
                    assert_eq!(
                        replay(after, extra, repeats),
                        expected,
                        "在 {} 后插入 {extra} × {repeats}",
                        run_b[after]
                    );
                }
            }
        }
    }

    #[test]
    fn only_the_first_stop_before_release_is_published() {
        // SPEC-LOCK：准备阶段也允许停止。用户和系统争用时以首次请求为准，释放和终态拒收补发。
        let logs = LogHub::new(2);
        let stop = |by: &str| json!({"type":"run.stopping","runId":"B","by":by});
        for (first, second) in [("user", "system"), ("system", "user")] {
            for started in [false, true] {
                let hub = EventHub::new().unwrap();
                hub.emit(json!({"type":"run.preparing","runId":"B"}), 0);
                if started {
                    hub.emit(json!({"type":"run.started","runId":"B"}), 0);
                }
                let rx = hub.subscribe();
                hub.emit(stop(first), 0);
                let before = hub.snapshot(&logs);
                assert_eq!(before.events.last(), Some(&stop(first)));
                hub.emit(stop(second), 0);
                assert_eq!(hub.snapshot(&logs), before);
                assert_eq!(
                    rx.try_iter().map(|e| e.event).collect::<Vec<_>>(),
                    [stop(first)]
                );
            }
        }
        let hub = EventHub::new().unwrap();
        hub.emit(stop("user"), 0);
        assert!(hub.snapshot(&logs).events.is_empty());
        hub.emit(json!({"type":"run.preparing","runId":"B"}), 0);
        for event in [
            json!({"type":"run.releasing","runId":"B"}),
            json!({"type":"run.stopped","report":{"runId":"B","round":0}}),
        ] {
            hub.emit(event, 0);
            let before = hub.snapshot(&logs);
            let rx = hub.subscribe();
            hub.emit(stop("user"), 0);
            assert_eq!(hub.snapshot(&logs), before);
            assert_eq!(rx.try_iter().count(), 0);
        }
    }
}
