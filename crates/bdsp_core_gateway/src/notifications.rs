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
    NotificationError, NotificationImage, ProtectedAppSecret, QqBinding, QqBindingSnapshot,
    QqBindingStatus, QqClient, QqSettings, QqStoredSettings, QqTarget, TerminalEvent,
    TerminalStatus, ToastSink,
};
use serde::Deserialize;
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
    persisted: QqStoredSettings,
    secret: Option<ProtectedAppSecret>,
    last_error: Option<String>,
    dispatcher: Option<NotificationDispatcher>,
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

#[derive(Default)]
enum Binding {
    #[default]
    Idle,
    Listening(QqBinding),
    Settled(QqBindingSnapshot),
}

fn public_binding(snapshot: Option<QqBindingSnapshot>) -> Value {
    let Some(snapshot) = snapshot else {
        return json!({"ok":true, "status":"idle", "remainingSeconds":0, "generation":0});
    };
    // SPEC-16: 仅投影界面需要的状态，已匹配的 OpenID 只允许用于本地持久化。
    let mut value = json!({
        "ok": snapshot.status != QqBindingStatus::Failed,
        "status": snapshot.status,
        "kind": snapshot.kind,
        "remainingSeconds": snapshot.remaining_seconds,
        "generation": snapshot.generation,
    });
    if let Some(code) = snapshot.code {
        value["code"] = json!(code);
        // SPEC-16: 兼容旧界面倒计时。Unix 毫秒是估算值，验证码仍由单调时钟判定有效期。
        value["expiresAt"] = json!(wall_ms() + snapshot.remaining_seconds * 1000);
    }
    if let Some(error) = snapshot.error {
        value["error"] = json!(error.message);
    }
    value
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
                        let Some(inner) = weak.upgrade() else { break };
                        let gateway = CoreGateway { inner };
                        {
                            let mut settings = gateway.notifications.inner.lock().unwrap();
                            // SPEC-16: 面板关闭后仍保存已回传的接收方，排空时取消仍活跃的监听。
                            if matches!(settings.binding, Binding::Listening(_)) {
                                gateway.binding_snapshot(&mut settings, gateway.closing());
                            }
                        }
                        if gateway.stopping() && !gateway.automation_active() {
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
                Ok(self.start_qq_binding(kind))
            }
            "notify.getQqBinding" | "notify.cancelQqBinding" => {
                let mut settings = self.notifications.inner.lock().unwrap();
                Ok(public_binding(self.binding_snapshot(
                    &mut settings,
                    command == "notify.cancelQqBinding",
                )))
            }
            _ => Err(GatewayError::coded("UNKNOWN_COMMAND", command)),
        }
    }

    fn start_qq_binding(&self, kind: QqTarget) -> Value {
        let mut settings = self.notifications.inner.lock().unwrap();
        // SPEC-16: 替换前丢弃（即取消）旧监听，晚到的回传不能替换新绑定的接收方。
        settings.binding = Binding::Idle;
        let loaded = self.qq_settings(&mut settings);
        let started = loaded.credentials().and_then(|()| {
            let client =
                Arc::new(loaded.client(self.host.secret_cipher(), self.host.qq_endpoints())?);
            client.start_binding(kind)
        });
        settings.binding = match started {
            Ok(binding) => Binding::Listening(binding),
            Err(error) => Binding::Settled(QqBindingSnapshot {
                status: QqBindingStatus::Failed,
                kind,
                code: None,
                remaining_seconds: 0,
                generation: 0,
                openid: None,
                error: Some(error),
            }),
        };
        public_binding(self.binding_snapshot(&mut settings, false))
    }

    /// 读取监听状态和剩余整秒，取消仅影响尚未匹配的监听。匹配成功须先原子落盘，写失败返回失败状态。
    fn binding_snapshot(&self, settings: &mut Settings, cancel: bool) -> Option<QqBindingSnapshot> {
        let mut snapshot = match &settings.binding {
            Binding::Idle => return None,
            Binding::Settled(snapshot) => return Some(snapshot.clone()),
            Binding::Listening(binding) if cancel => binding.cancel(),
            Binding::Listening(binding) => binding.status(),
        };
        if matches!(
            snapshot.status,
            QqBindingStatus::Connecting | QqBindingStatus::Waiting
        ) {
            return Some(snapshot);
        }
        if snapshot.status == QqBindingStatus::Bound {
            // SPEC-16: 配置锁串行化取消、改凭据与落盘。提交一次后缓存去标识的终态，轮询不重写文件。
            let result = snapshot
                .openid
                .take()
                .ok_or_else(|| GatewayError::new("QQ 绑定未返回接收方。"))
                .and_then(|openid| {
                    let loaded = self.qq_settings(settings);
                    let mut persisted = loaded.persisted.clone();
                    persisted.record_binding(snapshot.kind, openid);
                    self.persist_notification(true, encode(&persisted)?)?;
                    loaded.persisted = persisted;
                    // 使用下一个终态按需重建派发器，不影响旧派发器已入队的通知。
                    loaded.dispatcher = None;
                    Ok(())
                });
            if result.is_err() {
                snapshot.status = QqBindingStatus::Failed;
                snapshot.error = Some(NotificationError::new(
                    "qq_binding_save",
                    "无法保存 QQ 接收方，请检查配置目录后重新绑定。",
                ));
            }
        }
        settings.binding = Binding::Settled(snapshot.clone());
        Some(snapshot)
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
            persisted: QqStoredSettings::default(),
            secret: None,
            last_error: None,
            dispatcher: None,
        };
        let read = self
            .config
            .notifications(true)
            .map_err(GatewayError::from_error)
            .and_then(|value| {
                // SPEC-16: 统一使用兼容旧版下划线字段的持久化结构，避免读取时静默丢失已绑定对象。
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
                // SPEC-16: 主群与附加群的 OpenID 均属于旧 AppID，换机器人后必须重绑。
                persisted.group_openids.clear();
                secret = None;
            }
        }
        if let Some(text) = patch.secret {
            let text = checked_string(text)?;
            let cipher = self.host.secret_cipher();
            let same_secret = secret.as_ref().map_or(text.is_empty(), |previous| {
                cipher
                    .unprotect(previous.ciphertext())
                    .is_ok_and(|plain| plain == text.as_bytes())
            });
            if !same_secret {
                credentials_changed = true;
                secret = if text.is_empty() {
                    None
                } else {
                    Some(
                        ProtectedAppSecret::protect(cipher.as_ref(), &text)
                            .map_err(notification_error)?,
                    )
                };
            }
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
            // SPEC-16: 设置原子保存成功后取消旧监听。即使旧消息抢先匹配，也不能写入新凭据的配置。
            settings.binding = match &settings.binding {
                Binding::Listening(binding) => {
                    let mut cancelled = binding.cancel();
                    cancelled.status = QqBindingStatus::Cancelled;
                    cancelled.openid = None;
                    cancelled.error = None;
                    Binding::Settled(cancelled)
                }
                _ => Binding::Idle,
            };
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
        // SPEC-06: Toast 和 QQ 使用同一个已提交终态，视频断流原因在两处都保留。
        let terminal = terminal_for(event);
        let image = event
            .frame
            .as_ref()
            .map(|snapshot| NotificationImage::new(ImageFormat::Png, snapshot.png()));
        self.dispatch_notification(terminal, image);
    }

    /// 准备阶段尚未建轮，沿正常终态通知渠道派发设备故障；无可保留的轮次截图。
    pub(crate) fn dispatch_preparation_device_fault(&self, report: &StopReport) {
        self.dispatch_notification(project_terminal(report), None);
    }

    fn dispatch_notification(&self, terminal: TerminalEvent, image: Option<NotificationImage>) {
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
        if matches!(settings.binding, Binding::Listening(_)) {
            self.binding_snapshot(&mut settings, self.closing());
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
            "groupBound": self.group_bound(),
            // SPEC-16: 只暴露附加群的配置数量，原始接收方和密文不进入前端响应。
            "groupOpenidCount": value.group_openids.iter().filter(|id| !id.trim().is_empty()).count(),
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

    fn group_bound(&self) -> bool {
        !self.persisted.group_openid.trim().is_empty()
            || self
                .persisted
                .group_openids
                .iter()
                .any(|id| !id.trim().is_empty())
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
        if (settings.user_enabled && settings.user_openid.trim().is_empty())
            || (settings.group_enabled && !self.group_bound())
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
            group_openids: settings.group_openids.clone(),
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
        // SPEC-06: 设备故障进入两条渠道的失败通知，避免误落入默认关闭的手动停止通知。
        StopCode::DeviceLost => TerminalStatus::Failed,
        StopCode::ScriptError
        | StopCode::MissedTrigger
        | StopCode::CaptureExhausted
        | StopCode::SameSeedNoCandidate
        | StopCode::StarterUnknown => TerminalStatus::Failed,
    };
    // SPEC-06: 后端故障、失去设备、无帧超时和主动断开由上游区分。归中警告只追加，不能覆盖故障原因。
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
                    delay_revision: None,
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
    fn device_lost_preserves_precise_reason_for_both_notification_channels() {
        let ledger = RunLedger::default();
        let event = submit(&ledger, "device-lost", StopCode::DeviceLost);
        let mut report = (*event.report).clone();
        // SPEC-06: 无论具体故障类型和归中结果如何，原始原因必须位于正文开头。
        for reason in [
            "设备已拔出",
            "OBS 后端错误 E_FAIL",
            "连续 8.25 秒无新帧",
            "采集源被主动断开",
        ] {
            for neutral in [
                NeutralStatus::Confirmed,
                NeutralStatus::Unconfirmed,
                NeutralStatus::Failed,
            ] {
                report.title = "视频采集硬故障".into();
                report.detail = reason.into();
                report.controller_neutral.as_mut().unwrap().status = neutral;
                let terminal = project_terminal(&report);
                assert_eq!(terminal.title, "视频采集硬故障");
                assert_eq!(terminal.status, TerminalStatus::Failed);
                assert_eq!(terminal.code, "deviceLost");
                assert_eq!(terminal.detail.lines().next(), Some(reason));
            }
        }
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
