//! 通知配置、宿主原生提示与终态订阅。通知失败只写日志，不影响运行账本。

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bdsp_config_store::configs::ConfigStore;
use bdsp_ledger::{LedgerTerminalEvent, NeutralStatus, StopCode, StopReport, TidOutcome};
use notifier::{
    DeliveryState, DispatchOutcome, DispatchSettings, ImageFormat, NotificationDispatcher,
    NotificationError, NotificationImage, ProtectedAppSecret, QqClient, QqSettings, QqTarget,
    TerminalEvent, TerminalStatus, ToastSink,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use table_and_logs::{LogLevel, LogMessage};

use crate::{CoreGateway, GatewayError, GatewayHostPorts, decode, encode, wall_ms};

const TEST_MESSAGE: &str = "QQ 通知测试：请确认同时收到本条文字和测试图片，以验证通知是否正常。";
const TEST_PNG: &[u8] = include_bytes!("../../../docs/assets/app-icon.png");

#[derive(Default)]
pub(crate) struct NotificationState {
    inner: Mutex<Settings>,
}

#[derive(Default)]
struct Settings {
    toast: Option<NotificationDispatcher>,
    qq: Option<LoadedQq>,
    binding: Binding,
}

struct LoadedQq {
    persisted: PersistedQq,
    secret: Option<ProtectedAppSecret>,
    last_error: Option<String>,
    dispatcher: Option<NotificationDispatcher>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct PersistedQq {
    app_id: String,
    remember_secret: bool,
    user_enabled: bool,
    group_enabled: bool,
    enabled: bool,
    on_completed: bool,
    on_failed: bool,
    on_stopped: bool,
    attach_image: bool,
    user_openid: String,
    group_openid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    protected_secret: Option<String>,
}

impl Default for PersistedQq {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            remember_secret: false,
            user_enabled: true,
            group_enabled: false,
            enabled: false,
            on_completed: true,
            on_failed: true,
            on_stopped: false,
            attach_image: true,
            user_openid: String::new(),
            group_openid: String::new(),
            protected_secret: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QqPatch {
    app_id: Option<String>,
    secret: Option<String>,
    remember_secret: Option<bool>,
    user_enabled: Option<bool>,
    group_enabled: Option<bool>,
    enabled: Option<bool>,
    on_completed: Option<bool>,
    on_failed: Option<bool>,
    on_stopped: Option<bool>,
    attach_image: Option<bool>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Binding {
    ok: bool,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<QqTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Default for Binding {
    fn default() -> Self {
        Self {
            ok: true,
            status: "idle",
            kind: None,
            error: None,
        }
    }
}

struct HostToast(Arc<dyn GatewayHostPorts>);

impl ToastSink for HostToast {
    fn show(&self, event: &TerminalEvent) -> Result<(), NotificationError> {
        self.0
            .toast(event)
            .map_err(|error| NotificationError::new("notify_toast", error.message))
    }
}

impl CoreGateway {
    /// 在准入前先登记订阅，再读取最新终态以覆盖组装前已经提交的记录。
    pub(crate) fn start_terminal_bridge(&self) -> Result<(), GatewayError> {
        let incoming = self.ledger.subscribe_terminal();
        let initial = self.ledger.snapshot().last_terminal().cloned();
        let weak = Arc::downgrade(&self.inner);
        self.spawn("ledger-to-notifier-bridge", move || {
            let mut last = None;
            let mut forward = |event: &LedgerTerminalEvent| {
                if last.is_some_and(|seq| event.seq <= seq) {
                    return;
                }
                last = Some(event.seq);
                if let Some(inner) = weak.upgrade() {
                    CoreGateway { inner }.dispatch_terminal(event);
                }
            };
            // 订阅和快照之间可能收到多个终态。先按顺序消费其中不晚于快照的提交，
            // 再补快照，且去重后继续处理更新的事件，避免初始水位覆盖已排队的记录。
            if let Some(initial) = initial {
                let newer = drain_before_snapshot(&incoming, &initial, &mut forward);
                forward(&initial);
                if let Some(newer) = newer {
                    forward(&newer);
                }
            }
            loop {
                match incoming.recv_timeout(Duration::from_millis(100)) {
                    Ok(event) => forward(&event),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        if weak.upgrade().is_none_or(|inner| {
                            let gateway = CoreGateway { inner };
                            gateway.stopping() && !gateway.automation_active()
                        }) {
                            // 处理最后一个超时检查与停止之间已提交的终态。
                            while let Ok(event) = incoming.try_recv() {
                                forward(&event);
                            }
                            break;
                        }
                    }
                }
            }
        })
    }

    pub(crate) fn request_notifications(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "notify.getSettings" => Ok(json!({"enabled": self.toast_enabled()?})),
            "notify.saveSettings" => {
                let enabled = payload
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| GatewayError::new("通知开关必须是布尔值"))?;
                let _settings = self.notifications.inner.lock().unwrap();
                self.persist_notification(false, json!({"enabled": enabled}))?;
                Ok(json!({"enabled": enabled}))
            }
            "notify.test" => {
                let test = TerminalEvent {
                    run_id: "notify-test".into(),
                    status: TerminalStatus::Custom,
                    code: "test".into(),
                    title: "Auto BDSP RNG".into(),
                    detail: "这是一条测试通知。".into(),
                };
                Ok(match self.host.toast(&test) {
                    Ok(()) => json!({"ok": true}),
                    Err(error) => json!({"ok": false, "error": error.message}),
                })
            }
            "notify.getQqSettings" => {
                let mut settings = self.notifications.inner.lock().unwrap();
                Ok(self.qq_settings(&mut settings).public())
            }
            "notify.saveQqSettings" => self.save_qq(decode(payload)?),
            "notify.verifyQq" => self.test_qq(false),
            "notify.testQq" => self.test_qq(true),
            "notify.startQqBinding" => {
                let kind: QqTarget = decode(payload.get("kind").cloned().unwrap_or_default())?;
                let mut settings = self.notifications.inner.lock().unwrap();
                // 现有 QQ 客户端只支持发送与验凭据。绑定需要接收 QQ OAuth 网关事件。
                settings.binding = Binding {
                    ok: false,
                    status: "failed",
                    kind: Some(kind),
                    error: Some("此版本暂未接入 QQ 接收人绑定。可先点击「验证凭据」，并使用旧版客户端完成接收人绑定后打开本版本测试。".into()),
                };
                encode(&settings.binding)
            }
            "notify.getQqBinding" => encode(&self.notifications.inner.lock().unwrap().binding),
            "notify.cancelQqBinding" => {
                let mut settings = self.notifications.inner.lock().unwrap();
                if settings.binding.kind.is_some() {
                    settings.binding = Binding {
                        ok: true,
                        status: "cancelled",
                        kind: settings.binding.kind,
                        error: None,
                    };
                }
                encode(&settings.binding)
            }
            _ => Err(GatewayError::coded("UNKNOWN_COMMAND", command)),
        }
    }

    fn toast_enabled(&self) -> Result<bool, GatewayError> {
        let persisted = self
            .config
            .notifications(false)
            .map_err(GatewayError::from_error)?;
        Ok(persisted
            .as_ref()
            .and_then(|settings| settings.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    fn persist_notification(&self, qq: bool, value: Value) -> Result<(), GatewayError> {
        ConfigStore::new(&self.config_dir)
            .save_notifications(qq, value.as_object().expect("通知配置序列化为对象"))
            .map_err(GatewayError::from_error)
    }

    fn qq_settings<'a>(&self, settings: &'a mut Settings) -> &'a mut LoadedQq {
        settings.qq.get_or_insert_with(|| self.load_qq())
    }

    fn load_qq(&self) -> LoadedQq {
        let mut loaded = LoadedQq {
            persisted: PersistedQq::default(),
            secret: None,
            last_error: None,
            dispatcher: None,
        };
        let read = self
            .config
            .notifications(true)
            .map_err(GatewayError::from_error)
            .and_then(|value| {
                value
                    .map(Value::Object)
                    .map(decode)
                    .transpose()
                    .map(Option::unwrap_or_default)
            });
        match read {
            Ok(persisted) => loaded.persisted = persisted,
            Err(_) => {
                loaded.last_error = Some("无法读取 QQ 通知设置。".into());
                return loaded;
            }
        }
        if loaded.persisted.remember_secret
            && let Some(ciphertext) = &loaded.persisted.protected_secret
        {
            let cipher = self.host.secret_cipher();
            loaded.secret = STANDARD.decode(ciphertext).ok().and_then(|blob| {
                let plain = cipher.unprotect(&blob).ok()?;
                if plain.is_empty() || std::str::from_utf8(&plain).is_err() {
                    return None;
                }
                Some(ProtectedAppSecret::from_ciphertext(blob))
            });
            if loaded.secret.is_none() {
                loaded.last_error = Some("无法解密 AppSecret，请重新填写。".into());
            }
        }
        if loaded.persisted.enabled
            && let Err(error) = loaded.validate()
        {
            loaded.persisted.enabled = false;
            loaded.last_error.get_or_insert(error.message);
        }
        loaded
    }

    fn save_qq(&self, patch: QqPatch) -> Result<Value, GatewayError> {
        let mut settings = self.notifications.inner.lock().unwrap();
        let current = self.qq_settings(&mut settings);
        let mut persisted = current.persisted.clone();
        let mut secret = current.secret.clone();
        let mut credentials_changed = false;
        if let Some(app_id) = patch.app_id {
            let app_id = checked_string(app_id)?;
            if persisted.app_id != app_id {
                credentials_changed = true;
                persisted.app_id = app_id;
                persisted.user_openid.clear();
                persisted.group_openid.clear();
                secret = None;
            }
        }
        if let Some(text) = patch.secret {
            credentials_changed = true;
            let text = checked_string(text)?;
            secret = if text.is_empty() {
                None
            } else {
                Some(
                    ProtectedAppSecret::protect(self.host.secret_cipher().as_ref(), &text)
                        .map_err(notification_error)?,
                )
            };
        }
        persisted.remember_secret = patch.remember_secret.unwrap_or(persisted.remember_secret);
        persisted.user_enabled = patch.user_enabled.unwrap_or(persisted.user_enabled);
        persisted.group_enabled = patch.group_enabled.unwrap_or(persisted.group_enabled);
        persisted.enabled = patch.enabled.unwrap_or(persisted.enabled);
        persisted.on_completed = patch.on_completed.unwrap_or(persisted.on_completed);
        persisted.on_failed = patch.on_failed.unwrap_or(persisted.on_failed);
        persisted.on_stopped = patch.on_stopped.unwrap_or(persisted.on_stopped);
        persisted.attach_image = patch.attach_image.unwrap_or(persisted.attach_image);
        persisted.protected_secret = if persisted.remember_secret {
            secret
                .as_ref()
                .map(|secret| STANDARD.encode(secret.ciphertext()))
        } else {
            None
        };
        let next = LoadedQq {
            persisted,
            secret,
            last_error: None,
            dispatcher: None,
        };
        if next.persisted.enabled {
            next.validate().map_err(notification_error)?;
        }
        self.persist_notification(true, encode(&next.persisted)?)?;
        let public = next.public();
        *current = next;
        if credentials_changed {
            settings.binding = Binding::default();
        }
        Ok(public)
    }

    fn test_qq(&self, send: bool) -> Result<Value, GatewayError> {
        let client = {
            let mut settings = self.notifications.inner.lock().unwrap();
            let loaded = self.qq_settings(&mut settings);
            loaded.credentials().and_then(|()| {
                if send {
                    loaded.validate()?;
                }
                loaded.client(self.host.secret_cipher(), self.host.qq_endpoints())
            })
        };
        let result = client.and_then(|client| {
            if send {
                let image = NotificationImage::new(ImageFormat::Png, TEST_PNG);
                let reports = client.send_test_message(TEST_MESSAGE, &image)?;
                let deliveries: Vec<_> = reports.into_iter().map(|target| {
                    if let DeliveryState::Failed(error) = target.text {
                        return json!({"kind": target.target, "ok": false, "error": error.message});
                    }
                    if let DeliveryState::Failed(error) = target.image {
                        return json!({"kind": target.target, "ok": false, "error": error.message});
                    }
                    let ok = target.text == DeliveryState::Sent && target.image == DeliveryState::Sent;
                    json!({"kind": target.target, "ok": ok})
                }).collect();
                let ok = !deliveries.is_empty() && deliveries.iter().all(|delivery| delivery["ok"] == true);
                Ok(json!({"ok": ok, "deliveries": deliveries}))
            } else {
                client.test_connection()?;
                Ok(json!({"ok": true, "message": "凭据验证成功。"}))
            }
        });
        Ok(result.unwrap_or_else(|error| json!({"ok": false, "error": error.message})))
    }

    fn dispatch_terminal(&self, event: &LedgerTerminalEvent) {
        let terminal = terminal_for(event);
        let image = event
            .frame
            .as_ref()
            .map(|snapshot| NotificationImage::new(ImageFormat::Png, snapshot.png()));
        let mut settings = self.notifications.inner.lock().unwrap();
        match self.toast_enabled() {
            Ok(true) => {
                if settings.toast.is_none() {
                    match NotificationDispatcher::new(
                        DispatchSettings::default(),
                        Some(Arc::new(HostToast(self.host.clone()))),
                        None,
                    ) {
                        Ok(dispatcher) => settings.toast = Some(dispatcher),
                        Err(error) => self.warn_notification(&error.message),
                    }
                }
                if let Some(dispatcher) = &settings.toast {
                    self.enqueue_notification(dispatcher, terminal.clone(), None);
                }
            }
            Ok(false) => {}
            Err(error) => self.warn_notification(&error.message),
        }
        let qq = self.qq_settings(&mut settings);
        if !qq.persisted.enabled {
            return;
        }
        if qq.dispatcher.is_none() {
            let callbacks = DispatchSettings {
                on_completed: qq.persisted.on_completed,
                on_protected_stop: qq.persisted.on_completed,
                on_failed: qq.persisted.on_failed,
                on_stopped: qq.persisted.on_stopped,
                ..DispatchSettings::default()
            };
            match qq
                .client(self.host.secret_cipher(), self.host.qq_endpoints())
                .and_then(|client| {
                    NotificationDispatcher::new(callbacks, None, Some(Arc::new(client)))
                }) {
                Ok(dispatcher) => qq.dispatcher = Some(dispatcher),
                Err(error) => self.warn_notification(&error.message),
            }
        }
        if let Some(dispatcher) = &qq.dispatcher {
            self.enqueue_notification(dispatcher, terminal, image);
        }
    }

    fn enqueue_notification(
        &self,
        dispatcher: &NotificationDispatcher,
        event: TerminalEvent,
        image: Option<NotificationImage>,
    ) {
        if matches!(
            dispatcher.dispatch(event, image),
            DispatchOutcome::QueueFull | DispatchOutcome::Closed
        ) {
            self.warn_notification("终态通知队列不可用，已跳过本次推送");
        }
    }

    fn warn_notification(&self, message: &str) {
        self.logs
            .publish(LogMessage::new(wall_ms(), LogLevel::Warn, "app", message));
    }
}

impl LoadedQq {
    fn public(&self) -> Value {
        let value = &self.persisted;
        let mut wire = json!({
            "appId": value.app_id, "rememberSecret": value.remember_secret,
            "userEnabled": value.user_enabled, "groupEnabled": value.group_enabled,
            "enabled": value.enabled, "onCompleted": value.on_completed, "onFailed": value.on_failed,
            "onStopped": value.on_stopped, "attachImage": value.attach_image,
            "hasSecret": self.secret.is_some(), "userBound": !value.user_openid.is_empty(),
            "groupBound": !value.group_openid.is_empty(),
        });
        if let Some(error) = &self.last_error {
            wire["lastError"] = json!(error);
        }
        wire
    }

    fn credentials(&self) -> Result<(), NotificationError> {
        if self.persisted.app_id.is_empty() || self.secret.is_none() {
            return Err(NotificationError::new(
                "qq_credentials",
                "请填写 AppID 和 AppSecret。",
            ));
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), NotificationError> {
        self.credentials()?;
        let settings = &self.persisted;
        if !(settings.user_enabled || settings.group_enabled) {
            return Err(NotificationError::new(
                "qq_target",
                "请至少勾选一个 QQ 接收方。",
            ));
        }
        if (settings.user_enabled && settings.user_openid.is_empty())
            || (settings.group_enabled && settings.group_openid.is_empty())
        {
            return Err(NotificationError::new(
                "qq_target",
                "请先绑定勾选的接收方。",
            ));
        }
        Ok(())
    }

    fn client(
        &self,
        cipher: Arc<dyn notifier::SecretCipher>,
        endpoints: Option<(String, String)>,
    ) -> Result<QqClient, NotificationError> {
        let settings = &self.persisted;
        let mut qq = QqSettings {
            app_id: settings.app_id.clone(),
            app_secret: self.secret.clone(),
            attach_image: settings.attach_image,
            user_enabled: settings.user_enabled,
            group_enabled: settings.group_enabled,
            user_openid: settings.user_openid.clone(),
            group_openid: settings.group_openid.clone(),
            ..QqSettings::default()
        };
        if let Some((auth_base_url, api_base_url)) = endpoints {
            qq.auth_base_url = auth_base_url;
            qq.api_base_url = api_base_url;
        }
        QqClient::new(qq, cipher)
    }
}

fn checked_string(text: String) -> Result<String, GatewayError> {
    if text.len() > 512 {
        return Err(GatewayError::new("QQ 通知设置过长"));
    }
    Ok(text.trim().to_owned())
}

fn notification_error(error: NotificationError) -> GatewayError {
    GatewayError::coded(error.code, error.message)
}

fn drain_before_snapshot(
    incoming: &Receiver<LedgerTerminalEvent>,
    initial: &LedgerTerminalEvent,
    forward: &mut impl FnMut(&LedgerTerminalEvent),
) -> Option<LedgerTerminalEvent> {
    while let Ok(event) = incoming.try_recv() {
        if event.seq > initial.seq {
            return Some(event);
        }
        forward(&event);
    }
    None
}

pub(crate) fn terminal_for(event: &LedgerTerminalEvent) -> TerminalEvent {
    project_terminal(&event.report)
}

fn project_terminal(report: &StopReport) -> TerminalEvent {
    let status = match report.code {
        StopCode::ReverseGuard => TerminalStatus::ProtectedStop,
        StopCode::ShinyFound | StopCode::StarterShiny | StopCode::Named | StopCode::NoCandidate => {
            TerminalStatus::Completed
        }
        StopCode::Completed if report.outcome == Some(TidOutcome::CaptureExhausted) => {
            TerminalStatus::Failed
        }
        StopCode::Completed => TerminalStatus::Completed,
        StopCode::User | StopCode::UserStopped => TerminalStatus::Stopped,
        StopCode::DeviceLost
        | StopCode::ScriptError
        | StopCode::MissedTrigger
        | StopCode::CaptureExhausted
        | StopCode::SameSeedNoCandidate
        | StopCode::StarterUnknown => TerminalStatus::Failed,
    };
    let mut detail = report.detail.clone();
    if let Some(neutral) = &report.controller_neutral {
        let warning = match neutral.status {
            NeutralStatus::Failed => "伊机控归中失败，请检查手柄连接和按键状态。",
            NeutralStatus::Unconfirmed => "伊机控归中尚未确认，请检查按键状态。",
            _ => "",
        };
        if !warning.is_empty() {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(warning);
            if let Some(reason) = &neutral.reason {
                detail.push_str(reason);
            }
        }
    }
    let code = serde_json::to_value(report.code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    TerminalEvent {
        run_id: report.key.run_id.clone(),
        status,
        code,
        title: report.title.clone(),
        detail,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use bdsp_ledger::{
        ControllerNeutral, DelayStrategy, Phase, RoundFrozen, RoundKey, RoundOutcome, RunLedger,
        TaskKind,
    };

    use super::*;

    fn submit(ledger: &RunLedger, run_id: &str, code: StopCode) -> LedgerTerminalEvent {
        let key = RoundKey::new(run_id, 1);
        ledger
            .start_round(
                key.clone(),
                TaskKind::Hunt,
                Phase::Reverse,
                10,
                RoundFrozen {
                    delay: 100,
                    strategy: DelayStrategy::Fixed,
                    species: 491,
                    target: None,
                    script_wait_frames: 0,
                    shiny_threshold_sec: Some(4.0),
                },
            )
            .unwrap();
        ledger
            .finish_run(
                20,
                RoundOutcome::ReverseGuard,
                StopReport {
                    key,
                    phase: Phase::Reverse,
                    code,
                    title: "结束".into(),
                    detail: "运行详情".into(),
                    evidence: Vec::new(),
                    candidate_ids: Vec::new(),
                    suggestions: Vec::new(),
                    outcome: None,
                    inputs_stopped: Some(true),
                    candidate_refs: Vec::new(),
                    controller_neutral: Some(ControllerNeutral {
                        status: NeutralStatus::Unconfirmed,
                        evidence: None,
                        reason: Some("设备没有返回确认。".into()),
                        error_code: None,
                        cleanup_error: None,
                        guidance: None,
                    }),
                    frame_preserved: None,
                    frame_path: None,
                },
            )
            .unwrap()
    }

    #[test]
    fn protects_reverse_guard_and_preserves_neutral_warning() {
        let ledger = RunLedger::default();
        let terminal = terminal_for(&submit(&ledger, "protected", StopCode::ReverseGuard));
        assert_eq!(terminal.status, TerminalStatus::ProtectedStop);
        assert_eq!(terminal.code, "reverseGuard");
        assert!(terminal.detail.contains("伊机控归中尚未确认"));

        let terminal = terminal_for(&submit(&ledger, "cancelled", StopCode::UserStopped));
        assert_eq!(terminal.status, TerminalStatus::Stopped);
        assert!(terminal.detail.contains("设备没有返回确认"));
    }

    #[test]
    fn startup_preserves_events_on_both_sides_of_the_snapshot() {
        let ledger = RunLedger::default();
        let (send, incoming) = mpsc::channel();
        let first = submit(&ledger, "first", StopCode::Completed);
        let snapshot = submit(&ledger, "snapshot", StopCode::Completed);
        let newer = submit(&ledger, "newer", StopCode::Completed);
        send.send(first.clone()).unwrap();
        send.send(snapshot.clone()).unwrap();
        send.send(newer.clone()).unwrap();
        let mut received = Vec::new();
        let after =
            drain_before_snapshot(&incoming, &snapshot, &mut |event| received.push(event.seq));
        assert_eq!(received, [first.seq, snapshot.seq]);
        assert_eq!(after.unwrap().seq, newer.seq);
    }
}
