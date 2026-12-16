//! Tauri 宿主命令、跨窗输入态及 T26 服务注入口。

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use bdsp_core_gateway::{CoreGateway, CoreSnapshot, GatewayError};
use controller_port::{ControllerPort, ManualChannelState};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, async_runtime};

use super::{
    keyboard_hook::{InputBlock, KeyboardActions, KeyboardHook, Keymap},
    preferences::PreferencesStore,
    updater,
    windows::{self, MAIN, PAD, PREVIEW, PreviewPatch, Windows, error},
};

/// 主窗、预览和浮窗的共享后端事件名。负载使用现有 `BackendEvent` 的 `type` 字段。
pub const BACKEND_EVENT: &str = "backend-event";

/// T26 生产服务适配器。在宿主工作线程上调用，可等待设备 I/O。
pub trait CoreHost: Send + Sync + 'static {
    /// 分发业务命令和更新服务命令。负载使用前端原字段名，失败直接交还调用窗口。
    fn request(&self, command: &str, payload: Value) -> Result<Value, String>;

    /// 返回权威状态切片与水位，前端应先订阅业务增量再读取此快照。
    fn snapshot(&self) -> CoreSnapshot;

    /// 请求停止当前自动化。不在 Windows 钩子线程上调用。
    fn emergency_stop(&self) {}

    /// 浮窗关闭时停止手动录制。每次成功打开后的关闭最多调用一次。
    fn gamepad_closed(&self) {}

    /// 主窗口关停。实现应排空活动任务并核对归中回执，返回错误时窗口仍保留。
    fn shutdown(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone)]
enum CoreService {
    Gateway(Arc<CoreGateway>),
    Legacy(Arc<dyn CoreHost>),
}

impl CoreService {
    fn request(&self, command: &str, payload: Value) -> Result<Value, GatewayError> {
        match self {
            Self::Gateway(gateway) => gateway.request(command, payload),
            Self::Legacy(core) => core.request(command, payload).map_err(GatewayError::new),
        }
    }

    fn emergency_stop(&self) {
        match self {
            Self::Gateway(gateway) => gateway.emergency_stop(),
            Self::Legacy(core) => core.emergency_stop(),
        }
    }

    fn gamepad_opening(&self, generation: u64) {
        if let Self::Gateway(gateway) = self {
            gateway.gamepad_opening(generation);
        }
    }

    fn gamepad_opened(&self, generation: u64) {
        if let Self::Gateway(gateway) = self {
            gateway.gamepad_opened(generation);
        }
    }

    fn gamepad_closed(&self, generation: u64) {
        match self {
            Self::Gateway(gateway) => gateway.gamepad_closed(generation),
            Self::Legacy(core) => core.gamepad_closed(),
        }
    }

    fn shutdown(&self, confirmed: bool) -> Result<(), GatewayError> {
        match self {
            // 网关持有实际的 DrainGate、归中回执和日志刷盘计划。
            Self::Gateway(gateway) if confirmed => gateway.confirm_shutdown_exit(),
            Self::Gateway(gateway) => gateway.shutdown_drain(),
            Self::Legacy(core) => core.shutdown().map_err(GatewayError::new),
        }
    }
}

struct EventForwarder {
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for EventForwarder {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 三个窗口共用的宿主状态。T26 通过 `attach_core` 对接现有控制器和网关。
#[derive(Default)]
pub struct HostState {
    windows: Windows,
    keyboard: Mutex<Option<KeyboardHook>>,
    keyboard_revision: AtomicU64,
    keymap: Mutex<Keymap>,
    controller: Mutex<Option<ControllerPort>>,
    core: RwLock<Option<CoreService>>,
    forwarder: Mutex<Option<EventForwarder>>,
    prefs: OnceLock<PreferencesStore>,
    prefs_requests: async_runtime::Mutex<()>,
    data_root: OnceLock<PathBuf>,
    updates: updater::UpdateState,
    drain_failed: AtomicBool,
    modal_depth: AtomicUsize,
    pad_generation: AtomicU64,
    closing: AtomicBool,
}

impl HostState {
    /// 将当前控制器的手动通道与权威业务服务挂入宿主。应在 setup 或业务服务初始化时调用。
    /// 当前浮窗存在时切换到新控制器，需由玩家再次启用键盘控制。
    pub fn attach_core(&self, core: Arc<dyn CoreHost>, controller: ControllerPort) {
        self.attach(CoreService::Legacy(core), controller);
    }

    /// 挂入正式网关及其手动通道。应先完成挂载和事件转发，再创建窗口。
    pub fn attach_gateway(&self, gateway: Arc<CoreGateway>) {
        let controller = gateway.controller_port();
        self.attach(CoreService::Gateway(gateway), controller);
    }

    fn attach(&self, core: CoreService, controller: ControllerPort) {
        *self.core.write().unwrap() = Some(core);
        let keyboard = self.keyboard.lock().unwrap();
        *self.controller.lock().unwrap() = Some(controller.clone());
        if let Some(keyboard) = keyboard.as_ref() {
            keyboard.attach(Some(controller));
            let _ = keyboard.set_mode(ManualChannelState::Standby);
        }
    }

    pub(super) fn windows(&self) -> &Windows {
        &self.windows
    }

    pub(crate) fn teardown_keyboard(&self) {
        if let Some(hook) = self.keyboard.lock().unwrap().take() {
            let _ = hook.set_mode(ManualChannelState::Closed);
        }
    }

    fn core(&self) -> Option<CoreService> {
        self.core.read().unwrap().clone()
    }

    pub(crate) fn configure(
        &self,
        app: &AppHandle,
        data_root: PathBuf,
    ) -> Result<(), GatewayError> {
        let prefs = PreferencesStore::load(&data_root).map_err(GatewayError::new)?;
        let keymap = prefs
            .load_keymap()
            .map_err(GatewayError::new)?
            .and_then(|mapping| Keymap::from_bindings(&mapping).ok())
            .unwrap_or_default();
        let preview = prefs.preview_preferences();
        self.windows
            .set_preview_preferences(
                app,
                PreviewPatch {
                    always_on_top: Some(preview.always_on_top),
                    show_overlay: Some(preview.show_overlay),
                },
            )
            .map_err(GatewayError::from_error)?;
        if self.prefs.set(prefs).is_err() || self.data_root.set(data_root).is_err() {
            return Err(GatewayError::new("宿主目录已经初始化。"));
        }
        *self.keymap.lock().unwrap() = keymap;
        Ok(())
    }

    pub(crate) fn attach_updater(&self, coordinator: updater::UpdateCoordinator) {
        self.updates.attach(coordinator);
    }

    pub(crate) fn prefs(&self) -> &PreferencesStore {
        self.prefs.get_or_init(PreferencesStore::default)
    }

    pub(crate) fn forward_events(
        &self,
        app: AppHandle,
        gateway: &CoreGateway,
    ) -> std::io::Result<()> {
        let events = gateway.subscribe_events();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let thread = thread::Builder::new()
            .name("tauri-core-events".into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                let mut last_keyboard = None;
                while !stop.load(Ordering::Acquire) {
                    #[cfg(test)]
                    idle::before_wait();
                    match events.recv_timeout(Duration::from_millis(50)) {
                        Ok(envelope) => {
                            let _ = app.emit(BACKEND_EVENT, &envelope);
                            if matches!(
                                envelope.event["type"].as_str(),
                                Some("devices" | "device.status" | "controller.output")
                            ) && let Some(host) = app.try_state::<HostState>()
                            {
                                let state = host.keyboard_status();
                                let flags = (state.enabled, state.available);
                                if last_keyboard.replace(flags) != Some(flags) {
                                    let _ = app.emit(BACKEND_EVENT, keyboard_event(state));
                                }
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        *self.forwarder.lock().unwrap() = Some(EventForwarder {
            stopping,
            thread: Some(thread),
        });
        Ok(())
    }

    pub(crate) fn teardown(&self) {
        self.windows.reset_preview_lifetime();
        self.forwarder.lock().unwrap().take();
        self.teardown_keyboard();
        self.core.write().unwrap().take();
    }

    /// 基于生产网关的事件快照补齐宿主状态。兼容早期宿主的五切片快照。
    pub fn snapshot_value(&self, version: &str) -> Result<Value, GatewayError> {
        let legacy = match self.core() {
            Some(CoreService::Gateway(gateway)) => {
                let mut bundle = gateway.snapshot_bundle();
                let events = &mut bundle.events;
                events.retain(|event| {
                    !matches!(
                        event["type"].as_str(),
                        Some(
                            "hello" | "prefs.changed" | "controller.keyboard" | "app.updateStatus"
                        )
                    )
                });
                if let Some(event) = events
                    .iter_mut()
                    .find(|event| event["type"] == "app.activity")
                {
                    self.merge_activity(&mut event["activity"]);
                }
                events.insert(
                    0,
                    json!({"type": "hello", "sample": false, "version": version}),
                );
                events.push(self.preferences_event());
                events.push(keyboard_event(self.keyboard_status()));
                events.push(json!({"type": "app.updateStatus", "status": self.updates.status()}));
                return serde_json::to_value(bundle).map_err(GatewayError::from_error);
            }
            Some(CoreService::Legacy(core)) => core.snapshot(),
            None => CoreSnapshot::default(),
        };
        serde_json::to_value(legacy).map_err(GatewayError::from_error)
    }

    fn preferences_event(&self) -> Value {
        json!({"type": "prefs.changed", "preferences": self.prefs().get()})
    }

    fn merge_activity(&self, activity: &mut Value) {
        if self.closing.load(Ordering::Acquire) || self.drain_failed.load(Ordering::Acquire) {
            activity["mode"] = json!("shuttingDown");
            activity["busy"] = json!(true);
        } else if self.updates.is_installing() {
            activity["mode"] = json!("installing");
            activity["busy"] = json!(true);
        }
    }

    fn activity(&self) -> Result<Value, GatewayError> {
        let mut activity = if let Some(core) = self.core() {
            core.request("app.activity", json!({}))?
        } else {
            json!({"busy": false, "mode": "normal", "blockers": []})
        };
        self.merge_activity(&mut activity);
        Ok(activity)
    }

    /// 在工作线程分发已授权的核心命令。保留网关错误的全部字段。
    pub fn request_core(
        &self,
        label: &str,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        authorize(label, command)?;
        if command == "app.activity" {
            return self.activity();
        }
        self.check_admission(command)?;
        let core = self
            .core()
            .ok_or_else(|| GatewayError::new(format!("宿主服务未接入命令 {command}。")))?;
        if let CoreService::Gateway(gateway) = &core {
            // IPC 和预览协议均由宿主提供窗口身份。业务负载只携带十进制来源或会话号。
            let id = |key: &str| {
                payload
                    .get(key)
                    .and_then(Value::as_str)
                    .and_then(super::protocol::decimal_id)
                    .ok_or_else(|| {
                        GatewayError::coded(
                            "INVALID_PAYLOAD",
                            format!("{key} 必须是十进制正整数串"),
                        )
                    })
            };
            match command {
                "devices.beginFrameEdit" => {
                    let session = gateway.begin_frame_edit(label, id("sourceId")?)?;
                    return Ok(json!({"sessionId":session.to_string()}));
                }
                "devices.endFrameEdit" => {
                    gateway.end_frame_edit(label, id("sessionId")?);
                    return Ok(Value::Null);
                }
                _ => {}
            }
        }
        core.request(command, payload)
    }

    pub(crate) fn window_destroyed(&self, label: &str) {
        if label == PREVIEW {
            self.windows.reset_preview_lifetime();
        }
        // 主窗独占原图编辑与定格；只读预览的销毁不能影响正在进行的框选。
        if label == MAIN
            && let Some(CoreService::Gateway(gateway)) = self.core()
        {
            gateway.close_frame_editor(label);
        }
    }

    fn check_admission(&self, command: &str) -> Result<(), GatewayError> {
        // SPEC-LOCK：排空失败后硬件入口仍须封闭。主窗自绘关闭要和系统关闭一样，
        // 允许玩家再次请求退出并确认失败或重试刷盘，正在关闭或安装时仍禁止重入。
        if command != "app.activity"
            && (self.closing.load(Ordering::Acquire)
                || (command != "window.close" && self.drain_failed.load(Ordering::Acquire))
                || self.updates.is_installing())
        {
            return Err(GatewayError::coded("SHUTTING_DOWN", "宿主正在排空。"));
        }
        Ok(())
    }

    /// 在工作线程排空实际核心服务。失败保留结构化原因。
    pub fn shutdown_drain(&self) -> Result<(), GatewayError> {
        let confirmed = self.drain_failed.load(Ordering::Acquire);
        let result = self.core().map_or(Ok(()), |core| core.shutdown(confirmed));
        if result.is_err() {
            self.drain_failed.store(true, Ordering::Release);
        }
        result
    }

    /// 原生文件框仅暂停待机时的本应用快捷键；显式启用的手柄继续响应映射键。
    pub fn block_modal(&self) -> ModalGuard<'_> {
        self.modal_depth.fetch_add(1, Ordering::AcqRel);
        if let Some(keyboard) = self.keyboard.lock().unwrap().as_ref() {
            keyboard.set_block(InputBlock::Modal, true);
        }
        ModalGuard(self)
    }

    pub(crate) fn focus(&self, _app: &AppHandle, _label: &str, focused: bool) {
        if !focused {
            self.windows.cancel_drag();
        }
    }

    /// 兼容旧 WebView 的 typing 通知。仍核对调用窗口与布尔载荷，游戏控制权由显式操作决定。
    pub fn request_typing_in_input(&self, label: &str, payload: Value) -> Result<(), GatewayError> {
        authorize(label, "controller.setTypingInInput")?;
        let TypingInInput {
            typing_in_input: _typed,
        } = payload_as(payload).map_err(GatewayError::new)?;
        Ok(())
    }

    fn save_preview(
        &self,
        app: &AppHandle,
        patch: PreviewPatch,
        payload: &Value,
    ) -> Result<Value, String> {
        let previous = self.windows.preview_preferences();
        self.windows
            .set_preview_preferences(app, patch)
            .map_err(error)?;
        match self.prefs().save_preview_preferences(payload) {
            Ok(prefs) => {
                let _ = app.emit(BACKEND_EVENT, self.preferences_event());
                Ok(json!(prefs))
            }
            Err(reason) => {
                let _ = self.windows.set_preview_preferences(
                    app,
                    PreviewPatch {
                        always_on_top: Some(previous.always_on_top),
                        show_overlay: Some(previous.show_overlay),
                    },
                );
                Err(reason)
            }
        }
    }

    pub(crate) fn apply_saved_zoom(&self, app: &AppHandle) -> tauri::Result<()> {
        apply_zoom(app, self.prefs().get().zoom_factor)
    }

    fn sync_pad_ui(&self, app: &AppHandle) {
        let main = windows::native_window(app, MAIN);
        if let Some(keyboard) = self.keyboard.lock().unwrap().as_ref() {
            keyboard.set_main_ui(main, false);
        }
    }

    fn neutralize(&self) {
        self.windows.cancel_drag();
        if let Some(keyboard) = self.keyboard.lock().unwrap().as_ref() {
            keyboard.neutralize();
        }
    }

    fn keyboard_status(&self) -> KeyboardStatus {
        let keyboard = self.keyboard.lock().unwrap();
        let (connected, leased) =
            self.controller
                .lock()
                .unwrap()
                .as_ref()
                .map_or((false, false), |port| {
                    let output = port.output();
                    (output.baud_rate.is_some(), output.input_locked())
                });
        KeyboardStatus {
            // 与本次状态采样共用 keyboard 锁，浮窗可按采样顺序合并异步送达的快照和广播。
            revision: self.keyboard_revision.fetch_add(1, Ordering::Relaxed) + 1,
            enabled: keyboard
                .as_ref()
                .is_some_and(|hook| hook.mode() == ManualChannelState::Enabled)
                && !leased
                && connected,
            available: keyboard.is_some() && connected && !leased,
        }
    }

    fn capture_state(&self) -> PadCaptureState {
        let keyboard = self.keyboard.lock().unwrap();
        let (epoch, keys) = keyboard
            .as_ref()
            .map(KeyboardHook::window_keys)
            .unwrap_or_default();
        PadCaptureState {
            revision: self.keyboard_revision.fetch_add(1, Ordering::Relaxed) + 1,
            generation: self.pad_generation.load(Ordering::Acquire),
            epoch,
            keys,
        }
    }

    fn publish_capture(&self, app: &AppHandle) {
        // 只推送已绑定的 VK，页面可在浏览器默认打字动作发生前同步判断。
        let state = serde_json::to_string(&self.capture_state()).expect("键位快照只含整数");
        let script = format!("window.__bdspPadCapture?.({state})");
        for label in [MAIN, PREVIEW, PAD] {
            if let Some(window) = app.get_webview_window(label) {
                let _ = window.eval(&script);
            }
        }
    }

    /// 接收本应用 Windows 设备事件。仅已打开手柄的宿主处理按键，不创建或启用会话。
    pub(super) fn device_key(&self, vk: u8, down: bool) {
        if let Some(hook) = self.keyboard.lock().unwrap().as_ref() {
            hook.device_key(vk, down);
        }
    }

    fn emit_keyboard(&self, app: &AppHandle) {
        self.publish_capture(app);
        let _ = app.emit(BACKEND_EVENT, keyboard_event(self.keyboard_status()));
    }

    /// 任务接管时同步封存按住的边沿。归中失败由网关中止接管。
    pub(crate) fn standby_keyboard(&self, app: &AppHandle) -> Result<(), GatewayError> {
        if let Some(hook) = self.keyboard.lock().unwrap().as_ref() {
            hook.set_mode(ManualChannelState::Standby)
                .map_err(GatewayError::from_error)?;
        }
        self.emit_keyboard(app);
        Ok(())
    }

    fn open_pad(&self, app: &AppHandle, enable_keyboard: bool) -> Result<KeyboardStatus, String> {
        self.open_pad_with(app, enable_keyboard, KeyboardHook::start)
    }

    fn open_pad_with(
        &self,
        app: &AppHandle,
        enable_keyboard: bool,
        start_hook: impl FnOnce(
            KeyboardActions,
        )
            -> Result<KeyboardHook, super::keyboard_hook::KeyboardHookError>,
    ) -> Result<KeyboardStatus, String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("应用正在关闭。".into());
        }
        let new_session = self.keyboard.lock().unwrap().is_none();
        let generation = if new_session {
            self.pad_generation.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.pad_generation.load(Ordering::Acquire)
        };
        if new_session {
            let core = self.core();
            let probe_core = core.clone();
            let stop_app = app.clone();
            let close_app = app.clone();
            let mode_app = app.clone();
            let keyboard = start_hook(KeyboardActions {
                pad_input: Arc::new(move |stage| {
                    if let Some(CoreService::Gateway(gateway)) = &core {
                        gateway.gamepad_input(generation, stage);
                    }
                }),
                hook_probe: Arc::new(move |foreground, category| {
                    if let Some(CoreService::Gateway(gateway)) = &probe_core {
                        gateway.gamepad_hook_probe(generation, foreground, category);
                    }
                }),
                emergency_stop: Arc::new(move || {
                    if let Some(core) = stop_app
                        .try_state::<HostState>()
                        .and_then(|state| state.core())
                    {
                        async_runtime::spawn_blocking(move || core.emergency_stop());
                    }
                }),
                close: Arc::new(move || {
                    let app = close_app.clone();
                    let _ = close_app.run_on_main_thread(move || {
                        let host = app.state::<HostState>();
                        if host.pad_generation.load(Ordering::Acquire) == generation {
                            host.close_pad(&app);
                        }
                    });
                }),
                mode_changed: Arc::new(move |_| {
                    let app = mode_app.clone();
                    let _ = mode_app
                        .run_on_main_thread(move || app.state::<HostState>().emit_keyboard(&app));
                }),
            })
            .map_err(error)?;
            self.install_pad_hook(keyboard)?;
        }
        self.sync_pad_ui(app);
        let result = self.present_pad(
            enable_keyboard,
            || {
                // 先通知已打开的主窗/预览，保证浮窗刚出现时的第一个按键已有处理器。
                self.publish_capture(app);
                self.windows.prepare_pad(app).map_err(error)
            },
            |pad| {
                if let Some(hook) = self.keyboard.lock().unwrap().as_ref() {
                    hook.set_pad_hwnd(windows::native_window(app, PAD));
                }
                pad.show();
            },
        );
        if let Err(reason) = result {
            // 本次新建的隐藏窗与钩子一起回收；重复开窗失败时保留先前的浮窗与录制。
            if new_session && self.pad_generation.load(Ordering::Acquire) == generation {
                self.close_pad(app);
            }
            return Err(reason);
        }
        self.emit_keyboard(app);
        Ok(self.keyboard_status())
    }

    /// 先接管游戏键，再创建、定位和显示 WebView2。自动显示保留当前模式。
    fn present_pad<T>(
        &self,
        enable_keyboard: bool,
        prepare: impl FnOnce() -> Result<T, String>,
        show: impl FnOnce(T),
    ) -> Result<(), String> {
        self.present_pad_with(enable_keyboard, prepare, show, || {})
    }

    fn present_pad_with<T>(
        &self,
        enable_keyboard: bool,
        prepare: impl FnOnce() -> Result<T, String>,
        show: impl FnOnce(T),
        at_activation: impl FnOnce(),
    ) -> Result<(), String> {
        let generation = self.pad_generation.load(Ordering::Acquire);
        let core = self.core();
        if let Some(core) = &core {
            // 键盘线程可在启用后立刻写出首帧，必须先登记所属窗口。
            core.gamepad_opening(generation);
        }
        let activated = {
            let keyboard = self.keyboard.lock().unwrap();
            let hook = keyboard.as_ref().ok_or("虚拟手柄键盘尚未准备好。")?;
            hook.start_probe();
            let activated = enable_keyboard && hook.mode() != ManualChannelState::Enabled;
            if enable_keyboard {
                hook.set_mode(ManualChannelState::Enabled).map_err(|err| {
                    format!("无法启用虚拟手柄，请确认伊机控已连接且没有任务占用。{err}")
                })?;
            }
            activated
        };
        at_activation();
        if let Some(core) = core {
            core.gamepad_opened(generation);
        }
        // 窗口线程可能在建窗期间派发消息，必须在锁外创建。失败时复原本次刚启用的控制态。
        let pad = prepare().inspect_err(|_| {
            if activated
                && self.pad_generation.load(Ordering::Acquire) == generation
                && let Some(hook) = self.keyboard.lock().unwrap().as_ref()
            {
                let _ = hook.set_mode(ManualChannelState::Standby);
            }
        })?;
        if self.pad_generation.load(Ordering::Acquire) != generation
            || self.keyboard.lock().unwrap().is_none()
        {
            return Err("创建期间手柄窗口已经关闭或重开。".into());
        }
        show(pad);
        Ok(())
    }

    fn install_pad_hook(&self, keyboard: KeyboardHook) -> Result<(), String> {
        // 初装只附加连接和映射。present_pad 会在创建 WebView2 之前应用本次开窗意图。
        let mut stored = self.keyboard.lock().unwrap();
        keyboard.attach(self.controller.lock().unwrap().clone());
        keyboard.set_keymap(self.keymap.lock().unwrap().clone());
        keyboard.set_block(
            InputBlock::Modal,
            self.modal_depth.load(Ordering::Acquire) > 0,
        );
        keyboard
            .set_mode(ManualChannelState::Standby)
            .map_err(error)?;
        *stored = Some(keyboard);
        Ok(())
    }

    pub(crate) fn close_pad(&self, app: &AppHandle) {
        self.windows.cancel_drag();
        let hook = self.keyboard.lock().unwrap().take();
        if let Some(hook) = hook {
            // 关闭只发一次归中。从锁外卸钩并回收两个线程。
            let _ = hook.set_mode(ManualChannelState::Closed);
            drop(hook);
            let generation = self.pad_generation.load(Ordering::Acquire);
            let core = self.core();
            let worker_app = app.clone();
            async_runtime::spawn_blocking(move || {
                if let Some(core) = core {
                    core.gamepad_closed(generation);
                }
                let event_app = worker_app.clone();
                let _ = worker_app.run_on_main_thread(move || {
                    let host = event_app.state::<HostState>();
                    // 新窗口已经可见时，旧关闭事件不能修改它的 UI。
                    if host.pad_generation.load(Ordering::Acquire) == generation {
                        let _ = event_app
                            .emit(BACKEND_EVENT, json!({"type": "controller.gamepadClosed"}));
                    }
                });
            });
            self.emit_keyboard(app);
        }
        self.focus(app, PAD, false);
        if let Some(window) = app.get_webview_window(PAD) {
            let _ = window.destroy();
        }
    }

    pub(crate) fn request_exit(&self, app: &AppHandle) {
        if self.updates.is_installing() || self.closing.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(window) = app.get_webview_window(MAIN) {
            self.windows.save_main_geometry(&window, self.prefs());
        }
        self.close_pad(app);
        let app = app.clone();
        async_runtime::spawn_blocking(move || {
            let host = app.state::<HostState>();
            if let Ok(activity) = host.activity() {
                let _ = app.emit(
                    BACKEND_EVENT,
                    json!({"type": "app.activity", "activity": activity}),
                );
            }
            if let Err(failure) = host.shutdown_drain() {
                // 网关一旦开始排空就不再接收硬件请求。保留窗口和失败原因供用户查看。
                host.closing.store(false, Ordering::Release);
                let _ = app.emit(BACKEND_EVENT, json!({
                    "type": "notice", "tone": "error", "text": failure.message, "code": failure.code,
                }));
            } else {
                app.exit(0);
            }
        });
    }

    fn set_keyboard(
        &self,
        app: &AppHandle,
        enabled: bool,
        toggle: bool,
    ) -> Result<KeyboardStatus, String> {
        {
            let keyboard = self.keyboard.lock().unwrap();
            let hook = keyboard.as_ref().ok_or("请先打开手柄窗口。")?;
            let enabled = if toggle {
                hook.mode() != ManualChannelState::Enabled
            } else {
                enabled
            };
            hook.set_mode(if enabled {
                ManualChannelState::Enabled
            } else {
                ManualChannelState::Standby
            })
            .map_err(error)?;
        }
        self.emit_keyboard(app);
        Ok(self.keyboard_status())
    }

    fn set_keymap(&self, mapping: BTreeMap<String, String>) -> Result<Value, String> {
        let keymap = Keymap::from_bindings(&mapping).map_err(error)?;
        let keyboard = self.keyboard.lock().unwrap();
        self.prefs().save_keymap(keymap.bindings())?;
        if let Some(hook) = keyboard.as_ref() {
            hook.set_keymap(keymap.clone());
        }
        let response = json!({"mapping": keymap.bindings()});
        *self.keymap.lock().unwrap() = keymap;
        Ok(response)
    }
}

/// 原生模态操作的计数守卫。作用域结束会更新当前键盘钩子，包含弹窗期间重建钩子的情形。
pub struct ModalGuard<'a>(&'a HostState);

impl Drop for ModalGuard<'_> {
    fn drop(&mut self) {
        self.0.modal_depth.fetch_sub(1, Ordering::AcqRel);
        if let Some(keyboard) = self.0.keyboard.lock().unwrap().as_ref() {
            keyboard.set_block(
                InputBlock::Modal,
                self.0.modal_depth.load(Ordering::Acquire) != 0,
            );
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct KeyboardStatus {
    enabled: bool,
    available: bool,
    revision: u64,
}

/// 窗口仅用 VK 阻止默认输入。代数确保迟到的 Esc 关闭请求不会作用到重开的手柄。
#[derive(Serialize)]
struct PadCaptureState {
    revision: u64,
    generation: u64,
    epoch: u64,
    keys: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EscapeClose {
    generation: u64,
    epoch: u64,
}

impl PadCaptureState {
    fn accepts_escape(&self, request: &EscapeClose) -> bool {
        self.generation == request.generation
            && self.epoch == request.epoch
            && self.keys.contains(&0x1b)
    }
}

fn keyboard_event(state: KeyboardStatus) -> Value {
    json!({"type": "controller.keyboard", "state": state})
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenGamepad {
    // 早期手动开窗入口传 {}。录制入口显式传 false。
    #[serde(default = "default_manual_open")]
    enable_keyboard: bool,
}

fn default_manual_open() -> bool {
    true
}

#[derive(Deserialize)]
struct EnableKeyboard {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypingInInput {
    #[serde(alias = "typing")]
    typing_in_input: bool,
}

#[derive(Deserialize)]
struct KeyboardMapping {
    mapping: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PadMove {
    dx: f64,
    dy: f64,
    drag_id: Option<String>,
}

#[derive(Deserialize)]
struct Clipboard {
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenDialog {
    filter_name: Option<String>,
    extensions: Option<Vec<String>>,
}

fn payload_as<T: DeserializeOwned>(payload: Value) -> Result<T, String> {
    serde_json::from_value(payload).map_err(error)
}

pub(crate) fn ensure_local(window: &WebviewWindow) -> Result<(), String> {
    if matches!(window.label(), MAIN | PREVIEW | PAD) {
        Ok(())
    } else {
        Err("当前窗口不支持宿主命令。".into())
    }
}

fn authorize(label: &str, command: &str) -> Result<(), GatewayError> {
    let allowed = match label {
        PREVIEW => matches!(
            command,
            "preview.prefs.get" | "preview.prefs.set" | "app.activity" | "capture.state"
        ),
        PAD => matches!(
            command,
            "controller.toggleKeyboard"
                | "controller.closeGamepad"
                | "controller.getKeyboard"
                | "pad.move"
                | "pad.resetPosition"
        ),
        // window.* 只在主窗标题栏使用，预览和浮窗仍由系统或各自命令管理。
        MAIN => !matches!(
            command,
            "preview.prefs.get" | "preview.prefs.set" | "pad.move" | "pad.resetPosition"
        ),
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(GatewayError::coded(
            "WINDOW_FORBIDDEN",
            "此窗口无权访问桌面服务。",
        ))
    }
}

/// 前端 `Backend.request` 的 Tauri 路由。窗口原生命令在 UI 线程处理，业务调用在工作线程执行。
#[tauri::command]
pub async fn host_request(
    window: WebviewWindow,
    command: String,
    payload: Value,
) -> Result<Value, GatewayError> {
    let label = window.label().to_owned();
    authorize(&label, &command)?;
    if !payload.is_object() {
        return Err(GatewayError::coded(
            "INVALID_PAYLOAD",
            "请求参数必须是对象。",
        ));
    }
    let app = window.app_handle().clone();
    let host = app.state::<HostState>();
    host.check_admission(&command)?;
    match command.as_str() {
        "preview.open" => {
            windows::open_preview(app.clone())
                .await
                .map_err(GatewayError::new)?;
        }
        "preview.prefs.get" => return Ok(json!(host.prefs().preview_preferences())),
        "preview.prefs.set" => {
            let patch: PreviewPatch = payload_as(payload.clone()).map_err(GatewayError::new)?;
            let _request = host.prefs_requests.lock().await;
            return windows::on_main(app.clone(), move |app| {
                app.state::<HostState>().save_preview(app, patch, &payload)
            })
            .await
            .map_err(GatewayError::new);
        }
        "controller.getKeyboard" => return Ok(json!(host.keyboard_status())),
        "controller.setKeyboard" => {
            return Ok(json!(
                host.set_keyboard(
                    &app,
                    payload_as::<EnableKeyboard>(payload)
                        .map_err(GatewayError::new)?
                        .enabled,
                    false
                )
                .map_err(GatewayError::new)?
            ));
        }
        "controller.toggleKeyboard" => {
            return Ok(json!(
                host.set_keyboard(&app, false, true)
                    .map_err(GatewayError::new)?
            ));
        }
        "controller.standby" => {
            host.standby_keyboard(&app)?;
        }
        "controller.release" => {
            host.neutralize();
            if host.core().is_some() {
                return forward_request(app, label, command, payload).await;
            }
        }
        "controller.setTypingInInput" => {
            host.request_typing_in_input(&label, payload)?;
        }
        "controller.getKeymap" => {
            return Ok(json!({"mapping": host.keymap.lock().unwrap().bindings()}));
        }
        "controller.saveKeymap" => {
            return host
                .set_keymap(
                    payload_as::<KeyboardMapping>(payload)
                        .map_err(GatewayError::new)?
                        .mapping,
                )
                .map_err(GatewayError::new);
        }
        "controller.openGamepad" => {
            let intent: OpenGamepad = payload_as(payload).map_err(GatewayError::new)?;
            let keyboard = windows::on_main(app.clone(), move |app| {
                app.state::<HostState>()
                    .open_pad(app, intent.enable_keyboard)
            })
            .await
            .map_err(GatewayError::new)?;
            return Ok(json!({"open": true, "keyboard": keyboard}));
        }
        "controller.closeGamepad" => {
            let generation = host.pad_generation.load(Ordering::Acquire);
            windows::on_main(app.clone(), move |app| {
                let host = app.state::<HostState>();
                if host.pad_generation.load(Ordering::Acquire) == generation {
                    host.close_pad(app);
                }
                Ok(())
            })
            .await
            .map_err(GatewayError::new)?;
        }
        "pad.move" => {
            let PadMove { dx, dy, drag_id } = payload_as(payload).map_err(GatewayError::new)?;
            windows::on_main(app.clone(), move |app| {
                app.state::<HostState>()
                    .windows
                    .move_pad(app, dx, dy, drag_id)
            })
            .await
            .map_err(GatewayError::new)?;
        }
        "pad.resetPosition" => {
            windows::on_main(app.clone(), |app| {
                let window = app.get_webview_window(PAD).ok_or("手柄窗口未打开。")?;
                app.state::<HostState>()
                    .windows
                    .reset_pad(&window)
                    .map_err(error)
            })
            .await
            .map_err(GatewayError::new)?;
        }
        "app.getInfo" => {
            return Ok(
                json!({"name": app.package_info().name, "version": app.package_info().version.to_string(), "isPackaged": app.config().bundle.active && !tauri::is_dev()}),
            );
        }
        "app.openGuide" => {
            updater::open_url(
                &app,
                "https://github.com/XiaoyuBook/auto-bdsp-rng/blob/main/docs/USAGE.md",
            )
            .map_err(GatewayError::new)?;
            return Ok(json!({"ok": true}));
        }
        "app.openRelease" => {
            updater::open_url(
                &app,
                "https://github.com/XiaoyuBook/auto-bdsp-rng/releases/latest",
            )
            .map_err(GatewayError::new)?;
            return Ok(json!({"ok": true}));
        }
        "notify.openQqGuide" => {
            let result = updater::open_url(
                &app,
                "https://github.com/XiaoyuBook/auto-bdsp-rng/blob/main/docs/QQ_BOT_SETUP.md",
            );
            return Ok(match result {
                Ok(()) => json!({"ok": true}),
                Err(error) => json!({"ok": false, "error": error}),
            });
        }
        "app.openLogs" | "logs.openFolder" => {
            let path = match host.data_root.get() {
                Some(root) => root.join("logs"),
                None => app.path().app_log_dir().map_err(GatewayError::from_error)?,
            };
            let path = async_runtime::spawn_blocking(move || {
                std::fs::create_dir_all(&path)?;
                path.canonicalize()
            })
            .await
            .map_err(GatewayError::from_error)?
            .map_err(GatewayError::from_error)?;
            updater::open_folder(&app, &path).map_err(GatewayError::new)?;
            return Ok(if command == "logs.openFolder" {
                json!({"path": path})
            } else {
                json!({"ok": true})
            });
        }
        "host.writeClipboard" => updater::write_clipboard(
            &app,
            &payload_as::<Clipboard>(payload)
                .map_err(GatewayError::new)?
                .text,
        )
        .map_err(GatewayError::new)?,
        "host.pickFile" => {
            let OpenDialog {
                filter_name,
                extensions,
            } = payload_as(payload).map_err(GatewayError::new)?;
            let extensions: Vec<_> = extensions
                .as_ref()
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            let filter = filter_name
                .as_deref()
                .map(|name| (name, extensions.as_slice()));
            let _guard = host.block_modal();
            return Ok(json!(
                updater::pick_file(&window, None, filter)
                    .await
                    .map_err(GatewayError::new)?
            ));
        }
        "demo.start" | "demo.generation" | "demo.freeze" | "demo.stop" => {
            return async_runtime::spawn_blocking(move || super::demo::request(&app, &command))
                .await
                .map_err(GatewayError::from_error)?
                .map_err(GatewayError::new);
        }
        "prefs.get" => return Ok(json!(host.prefs().get())),
        "prefs.save" => {
            // 主窗和独立预览的偏好提交共用顺序，避免较早请求的窗口状态覆盖新设置。
            let _request = host.prefs_requests.lock().await;
            let (previous, planned) = host
                .prefs()
                .preview_save(&payload)
                .map_err(GatewayError::new)?;
            if previous == planned {
                return Ok(json!(planned));
            }
            let preview_patch = PreviewPatch {
                always_on_top: (previous.preview_always_on_top != planned.preview_always_on_top)
                    .then_some(planned.preview_always_on_top),
                show_overlay: (previous.preview_show_regions != planned.preview_show_regions)
                    .then_some(planned.preview_show_regions),
            };
            let preview_changed =
                preview_patch.always_on_top.is_some() || preview_patch.show_overlay.is_some();
            let zoom_changed = previous.zoom_factor != planned.zoom_factor;
            // 先在窗口线程即时应用倍率或预览变化，再在工作线程原子写盘，避免磁盘 fsync 拖慢缩放响应。
            if preview_changed || zoom_changed {
                windows::on_main(app.clone(), move |app| {
                    let host = app.state::<HostState>();
                    if preview_changed {
                        host.windows
                            .set_preview_preferences(app, preview_patch)
                            .map_err(error)?;
                    }
                    if zoom_changed && let Err(zoom_err) = apply_zoom(app, planned.zoom_factor) {
                        if preview_changed {
                            let _ = host.windows.set_preview_preferences(
                                app,
                                PreviewPatch {
                                    always_on_top: Some(previous.preview_always_on_top),
                                    show_overlay: Some(previous.preview_show_regions),
                                },
                            );
                        }
                        return Err(error(zoom_err));
                    }
                    Ok(())
                })
                .await
                .map_err(GatewayError::new)?;
            }
            let save_app = app.clone();
            let saved = async_runtime::spawn_blocking(move || {
                save_app.state::<HostState>().prefs().save(&payload)
            })
            .await
            .map_err(GatewayError::from_error)?;
            match saved {
                Ok(prefs) => {
                    let _ = app.emit(BACKEND_EVENT, host.preferences_event());
                    return Ok(json!(prefs));
                }
                Err(reason) => {
                    if preview_changed || zoom_changed {
                        let _ = windows::on_main(app.clone(), move |app| {
                            let host = app.state::<HostState>();
                            if preview_changed {
                                let _ = host.windows.set_preview_preferences(
                                    app,
                                    PreviewPatch {
                                        always_on_top: Some(previous.preview_always_on_top),
                                        show_overlay: Some(previous.preview_show_regions),
                                    },
                                );
                            }
                            if zoom_changed {
                                let _ = apply_zoom(app, previous.zoom_factor);
                            }
                            Ok(())
                        })
                        .await;
                    }
                    return Err(GatewayError::new(reason));
                }
            }
        }
        "app.rendererReady" => {
            let version = app.package_info().version.to_string();
            if payload["version"].as_str() != Some(version.as_str()) {
                return Err(GatewayError::coded(
                    "RENDERER_VERSION",
                    "渲染器版本与宿主不一致。",
                ));
            }
        }
        "app.getUpdateStatus" => return Ok(host.updates.status()),
        "window.minimize"
        | "window.toggleMaximize"
        | "window.startDragging"
        | "window.close"
        | "window.state" => {
            // 自绘标题栏只作用于主窗，窗口操作必须在 UI 线程执行。
            return windows::on_main(app.clone(), move |app| {
                let window = app.get_webview_window(MAIN).ok_or("主窗口未打开。")?;
                windows::apply_main_chrome(&window, &command)
                    .map(|maximized| json!({"maximized": maximized}))
                    .map_err(error)
            })
            .await
            .map_err(GatewayError::new);
        }
        "app.getUpdateSettings" => return Ok(json!(host.prefs().update_settings())),
        "app.saveUpdateSettings" => {
            return async_runtime::spawn_blocking(move || {
                app.state::<HostState>()
                    .prefs()
                    .save_update_settings(&payload)
                    .map(|settings| json!(settings))
                    .map_err(GatewayError::new)
            })
            .await
            .map_err(GatewayError::from_error)?;
        }
        "app.checkUpdate" => {
            let current = app.package_info().version.to_string();
            return Ok(
                json!({"latest": current, "current": current, "hasUpdate": false, "notes": "", "error": updater::UPDATE_UNAVAILABLE, "canInstall": false}),
            );
        }
        "app.stageUpdate" | "app.installUpdate" => {
            let failure = host.updates.unavailable();
            let _ = app.emit(
                BACKEND_EVENT,
                json!({"type": "app.updateStatus", "status": host.updates.status()}),
            );
            return Err(failure);
        }
        _ => return forward_request(app, label, command, payload).await,
    }
    Ok(Value::Null)
}

async fn forward_request(
    app: AppHandle,
    label: String,
    command: String,
    payload: Value,
) -> Result<Value, GatewayError> {
    async_runtime::spawn_blocking(move || {
        app.state::<HostState>()
            .request_core(&label, &command, payload)
    })
    .await
    .map_err(GatewayError::from_error)?
}

fn apply_zoom(app: &AppHandle, zoom_factor: Option<f64>) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(MAIN) {
        window.set_zoom(zoom_factor.unwrap_or(1.0))?;
    }
    Ok(())
}

/// 初始化本地主窗、预览或浮窗时补取快照，包含已启用的 VK、会话和输入代数。
#[tauri::command]
pub(crate) fn host_pad_capture_state(window: WebviewWindow) -> Result<Value, String> {
    ensure_local(&window)?;
    Ok(json!(window.state::<HostState>().capture_state()))
}

/// 处理本地指针取消、活动手柄的 Esc 关闭请求及键盘诊断。
#[tauri::command]
pub fn host_input(window: WebviewWindow, command: String, payload: Value) -> Result<(), String> {
    ensure_local(&window)?;
    let app = window.app_handle();
    let host = app.state::<HostState>();
    match command.as_str() {
        // 保持旧 WebView 的输入法通知可调用，内容不参与键盘接管。
        "state" => drop(payload),
        "cancel" => host.neutralize(),
        "closePadOnEscape" => {
            authorize(window.label(), "controller.closeGamepad").map_err(error)?;
            let request: EscapeClose = payload_as(payload)?;
            let handle = app.clone();
            app.run_on_main_thread(move || {
                let host = handle.state::<HostState>();
                // 原生 Esc、手动关闭和重开均在窗口线程结算。仅处理仍属于当前活动会话的请求。
                if host.capture_state().accepts_escape(&request) {
                    host.close_pad(&handle);
                }
            })
            .map_err(error)?;
        }
        "padKeydown" if matches!(window.label(), MAIN | PAD) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PadKeydown {
                shortcut: bool,
            }
            let PadKeydown { shortcut } = payload_as(payload)?;
            let generation = host.pad_generation.load(Ordering::Acquire);
            if host.keyboard.lock().unwrap().is_some()
                && let Some(CoreService::Gateway(gateway)) = host.core()
            {
                gateway.gamepad_dom_probe(generation, window.label() == PAD, shortcut);
            }
        }
        _ => return Err("未知宿主输入状态。".into()),
    }
    Ok(())
}

/// 返回正式快照和事件水位。没有网关时安全回退到旧五切片契约。
#[tauri::command]
pub async fn host_snapshot(window: WebviewWindow) -> Result<Value, GatewayError> {
    ensure_local(&window).map_err(GatewayError::new)?;
    let app = window.app_handle().clone();
    async_runtime::spawn_blocking(move || {
        app.state::<HostState>()
            .snapshot_value(&app.package_info().version.to_string())
    })
    .await
    .map_err(GatewayError::from_error)?
}

#[cfg(test)]
mod regression_tests {
    use super::*;

    #[test]
    fn main_close_can_retry_failed_drain_only_outside_close_and_install() {
        // SPEC-LOCK：自绘关闭先经过 host_request 的准入检查，再发系统关窗请求。
        // 首次排空失败后仅主窗能再次关闭，设备和其他操作仍封闭，排空或安装中不得重入。
        let host = HostState::default();
        let verify = |installing: bool| {
            for failed in [false, true] {
                host.drain_failed.store(failed, Ordering::Release);
                for closing in [false, true] {
                    host.closing.store(closing, Ordering::Release);
                    for command in [
                        "window.close",
                        "window.minimize",
                        "devices.connectEasyCon",
                        "app.activity",
                    ] {
                        let allowed = match command {
                            "app.activity" => true,
                            _ if installing || closing => false,
                            "window.close" => true,
                            _ => !failed,
                        };
                        let actual =
                            authorize(MAIN, command).and_then(|()| host.check_admission(command));
                        assert_eq!(
                            actual.is_ok(),
                            allowed,
                            "{command} failed={failed} closing={closing} installing={installing}: {actual:?}"
                        );
                        if let Err(error) = actual {
                            assert_eq!(error.code.as_deref(), Some("SHUTTING_DOWN"));
                        }
                    }
                }
            }
        };
        verify(false);
        // 仅用空任务槽和本地断言回调观察安装期间的门禁，不下载、安装或重启程序。
        let updater =
            updater::UpdateCoordinator::new(arbiter::AutomationRunSlot::default().drain_gate());
        host.attach_updater(updater.clone());
        updater
            .install_and_restart(
                std::time::Instant::now() + Duration::from_secs(5),
                None,
                vec![],
                || {
                    verify(true);
                    Ok(())
                },
                || Ok(()),
            )
            .unwrap();
    }

    mod app_local_keys {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/app_local_keys.rs"
        ));
    }

    #[test]
    fn window_escape_only_closes_the_active_capture_generation() {
        for active in [false, true] {
            for generation in 0..3 {
                for epoch in 0..3 {
                    let snapshot = PadCaptureState {
                        revision: 1,
                        generation,
                        epoch,
                        keys: if active { vec![0x1b, b'C'] } else { Vec::new() },
                    };
                    for sent_generation in 0..3 {
                        for sent_epoch in 0..3 {
                            assert_eq!(
                                snapshot.accepts_escape(&EscapeClose {
                                    generation: sent_generation,
                                    epoch: sent_epoch
                                }),
                                active && generation == sent_generation && epoch == sent_epoch
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn label_commands_are_main_window_only() {
        for command in ["list", "captureTemplate", "test", "save", "delete"] {
            let command = format!("labels.{command}");
            assert!(authorize(MAIN, &command).is_ok());
            for window in [PREVIEW, PAD] {
                let error = authorize(window, &command).unwrap_err();
                assert_eq!(error.code.as_deref(), Some("WINDOW_FORBIDDEN"));
            }
        }
    }

    #[test]
    fn legacy_typing_signal_accepts_only_valid_main_window_payloads() {
        let host = HostState::default();
        for field in ["typing", "typingInInput"] {
            for value in [true, false] {
                assert!(
                    host.request_typing_in_input(MAIN, json!({(field): value}))
                        .is_ok()
                );
                for label in [PREVIEW, PAD] {
                    assert!(
                        host.request_typing_in_input(label, json!({(field):value}))
                            .is_err()
                    );
                }
            }
        }
        assert!(
            host.request_typing_in_input(MAIN, json!({"typing":"yes"}))
                .is_err()
        );
    }

    #[test]
    fn opening_pad_starts_in_standby_even_while_leased_or_recording() {
        let root = tempfile::tempdir().unwrap();
        let mut options = bdsp_core_gateway::GatewayOptions::new(root.path(), root.path());
        options.synthetic.enabled = true;
        let gateway = Arc::new(CoreGateway::new(options).unwrap());
        let host = HostState::default();
        host.attach_gateway(gateway.clone());
        gateway
            .request(
                "devices.connectEasyCon",
                json!({"port":bdsp_core_gateway::VIRTUAL_EASYCON_PORT}),
            )
            .unwrap();
        let port = gateway.controller_port();
        let lease = port.acquire().unwrap();
        host.install_pad_hook(KeyboardHook::start(KeyboardActions::default()).unwrap())
            .unwrap();
        let occupied = host.keyboard_status();
        assert_eq!(
            json!(occupied),
            json!({"enabled": false, "available": false, "revision": occupied.revision})
        );
        // 录制要求归中完成，等待串口回执后再模拟用户开始录制。
        lease.release_neutral().unwrap();
        host.teardown_keyboard();
        gateway
            .request("scripts.record", json!({"action":"start"}))
            .unwrap();
        host.install_pad_hook(KeyboardHook::start(KeyboardActions::default()).unwrap())
            .unwrap();
        let standby = host.keyboard_status();
        assert!(standby.revision > occupied.revision);
        assert_eq!(
            json!(standby),
            json!({"enabled": false, "available": true, "revision": standby.revision})
        );
        assert_eq!(
            host.keyboard.lock().unwrap().as_ref().unwrap().mode(),
            ManualChannelState::Standby
        );
        host.teardown_keyboard();
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn first_mapped_key_on_pad_presentation_obeys_open_intent() {
        use controller_port::{ManualInputChange, SwitchButton};
        // 每种开窗意图、已有模式、首键与前台窗口组合都在浮窗变为可见的那一刻驱动输入。
        for manual in [true, false] {
            for already_enabled in [false, true] {
                for (vk, button) in [(b'L', SwitchButton::A), (b'K', SwitchButton::B)] {
                    for foreground in [0, 42] {
                        let root = tempfile::tempdir().unwrap();
                        let mut options =
                            bdsp_core_gateway::GatewayOptions::new(root.path(), root.path());
                        options.synthetic.enabled = true;
                        let gateway = Arc::new(CoreGateway::new(options).unwrap());
                        let host = HostState::default();
                        host.attach_gateway(gateway.clone());
                        gateway
                            .request(
                                "devices.connectEasyCon",
                                json!({"port": bdsp_core_gateway::VIRTUAL_EASYCON_PORT}),
                            )
                            .unwrap();
                        let (hook, mut input) = KeyboardHook::test_fixture();
                        host.install_pad_hook(hook).unwrap();
                        if already_enabled {
                            host.keyboard
                                .lock()
                                .unwrap()
                                .as_ref()
                                .unwrap()
                                .set_mode(ManualChannelState::Enabled)
                                .unwrap();
                        }
                        let taps = gateway.controller_port().subscribe_manual_tap();
                        host.present_pad(manual, || Ok(()), |()| {
                            let expect_input = manual || already_enabled;
                            for pressed in [true, false] {
                                assert_eq!(input.edge(vk, pressed, foreground), expect_input,
                                    "manual={manual}, already_enabled={already_enabled}, vk={vk}, foreground={foreground}, pressed={pressed}");
                                if expect_input {
                                    let tap = taps.recv_timeout(Duration::from_secs(1)).unwrap();
                                    assert_eq!(tap.edge.change, ManualInputChange::Button {button, pressed});
                                }
                            }
                        }).unwrap();
                        assert_eq!(host.keyboard_status().enabled, manual || already_enabled);
                    }
                }
            }
        }
    }

    #[test]
    fn automation_reservation_blocks_open_and_resume_until_explicit_takeover() {
        use controller_port::{MockEasyConTransport, SwitchButton};
        for already_enabled in [false, true] {
            let host = HostState::default();
            let port = ControllerPort::new();
            let serial = MockEasyConTransport::new();
            let generation = port
                .connect_with("COM-test", Box::new(serial.clone()))
                .unwrap();
            *host.controller.lock().unwrap() = Some(port.clone());
            let (hook, mut input) = KeyboardHook::test_fixture();
            host.install_pad_hook(hook).unwrap();
            if already_enabled {
                host.present_pad(true, || Ok(()), |()| {}).unwrap();
            }
            let count_a = || {
                serial
                    .reports()
                    .iter()
                    .filter(|r| r.buttons == [SwitchButton::A])
                    .count()
            };
            let reservation = port.reserve_for_automation(generation).unwrap();
            assert!(!port.output().lease_active);
            let status = host.keyboard_status();
            assert!(!status.available && !status.enabled);
            // SPEC-LOCK: 主窗开窗意图与浮窗恢复按键请求共用宿主启用检验。
            assert!(host.present_pad(true, || Ok(()), |()| {}).is_err());
            assert!(
                host.keyboard
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .set_mode(ManualChannelState::Enabled)
                    .is_err()
            );
            for pressed in [true, false] {
                assert!(!input.edge(b'L', pressed, 0));
            }
            assert_eq!(count_a(), 0);
            drop(reservation);
            assert!(host.keyboard_status().available);
            assert!(!host.keyboard_status().enabled);
            host.present_pad(true, || Ok(()), |()| {}).unwrap();
            let written = port.subscribe_manual_tap();
            for pressed in [true, false] {
                assert!(input.edge(b'L', pressed, 0));
                written.recv_timeout(Duration::from_secs(1)).unwrap();
            }
            assert_eq!(count_a(), 1);
        }
    }

    #[test]
    fn first_key_during_pad_creation_reaches_serial_before_show() {
        use controller_port::{ManualInputChange, MockEasyConTransport, SwitchButton};
        // 可控的 prepare 代表 WebView2 创建和定位。在它返回前检验实体边沿的串口回执。
        for manual in [true, false] {
            for vk in *b"LK" {
                for release_in_prepare in [false, true] {
                    let host = HostState::default();
                    let port = ControllerPort::new();
                    port.connect_with("COM-test", Box::new(MockEasyConTransport::new()))
                        .unwrap();
                    *host.controller.lock().unwrap() = Some(port.clone());
                    let (hook, mut input) = KeyboardHook::test_fixture();
                    host.install_pad_hook(hook).unwrap();
                    let taps = port.subscribe_manual_tap();
                    let mut edge = |pressed| {
                        assert_eq!(
                            input.edge(vk, pressed, 0),
                            manual,
                            "manual={manual}, vk={vk}, release_in_prepare={release_in_prepare}, pressed={pressed}"
                        );
                    };
                    let expect_written = |pressed| {
                        if manual {
                            let tap = taps.recv_timeout(Duration::from_secs(1)).unwrap();
                            assert_eq!(
                                tap.edge.change,
                                ManualInputChange::Button {
                                    button: if vk == b'L' {
                                        SwitchButton::A
                                    } else {
                                        SwitchButton::B
                                    },
                                    pressed
                                }
                            );
                        }
                    };
                    let mut visible = false;
                    host.present_pad(
                        manual,
                        || {
                            edge(true);
                            if release_in_prepare {
                                edge(false);
                            }
                            expect_written(true);
                            if release_in_prepare {
                                expect_written(false);
                            }
                            Ok(())
                        },
                        |()| visible = true,
                    )
                    .unwrap();
                    assert!(visible);
                    if !release_in_prepare {
                        edge(false);
                        expect_written(false);
                    }
                    assert!(taps.try_recv().is_err());
                }
            }
        }
    }

    #[test]
    fn opening_boundary_keeps_first_tap_and_diagnostics_in_its_generation() {
        use controller_port::{ManualInputChange, SwitchButton, SwitchReport};

        let root = tempfile::tempdir().unwrap();
        let mut options = bdsp_core_gateway::GatewayOptions::new(root.path(), root.path());
        options.synthetic.enabled = true;
        let gateway = Arc::new(CoreGateway::new(options).unwrap());
        gateway
            .request(
                "devices.connectEasyCon",
                json!({"port": bdsp_core_gateway::VIRTUAL_EASYCON_PORT}),
            )
            .unwrap();
        let host = HostState::default();
        host.attach_gateway(gateway.clone());
        let taps = gateway.controller_port().subscribe_manual_tap();

        // 首轮是原反例，随后枚举不同前台和开窗阶段。每轮先完成写入，再继续开窗流程。
        for (index, (phase, foreground, vk, button)) in [
            (0, 0, b'L', SwitchButton::A),
            (0, 42, b'K', SwitchButton::B),
            (1, 0, b'K', SwitchButton::B),
            (2, 42, b'L', SwitchButton::A),
        ]
        .into_iter()
        .enumerate()
        {
            let generation = index as u64 + 1;
            host.pad_generation.store(generation, Ordering::Release);
            let (hook, input) = KeyboardHook::test_fixture();
            host.install_pad_hook(hook).unwrap();
            let input = std::cell::RefCell::new(input);
            let tap_at = |stage| {
                if phase == stage {
                    gateway.gamepad_input(generation - 1, "hookBlockedUi");
                    gateway.gamepad_input(generation, "hookAccepted");
                    gateway.gamepad_input(generation + 1, "hookBlockedUi");
                    for pressed in [true, false] {
                        assert!(input.borrow_mut().edge(vk, pressed, foreground));
                        let tap = taps.recv_timeout(Duration::from_secs(1)).unwrap();
                        assert_eq!(
                            tap.edge.change,
                            ManualInputChange::Button { button, pressed }
                        );
                        assert_eq!(
                            tap.report.buttons,
                            if pressed { vec![button] } else { vec![] }
                        );
                        if !pressed {
                            assert_eq!(tap.report, SwitchReport::NEUTRAL);
                        }
                    }
                }
            };
            host.present_pad_with(
                true,
                || {
                    tap_at(1);
                    Ok(())
                },
                |()| tap_at(2),
                || tap_at(0),
            )
            .unwrap();
            host.teardown_keyboard();
            gateway.gamepad_closed(generation);
        }
        let logs = gateway.request("logs.query", json!({"limit": 50})).unwrap();
        gateway.shutdown_drain().unwrap();
        let mut rows: Vec<_> = logs
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["context"])
            .filter(|ctx| ctx["event"].as_str().is_some_and(|e| e.starts_with("pad.")))
            .map(|ctx| {
                if ctx["event"] == "pad.open" {
                    assert_eq!(ctx["manualState"], "enabled");
                } else if ctx["event"] == "pad.input" {
                    assert_eq!(ctx["stage"], "hookAccepted");
                }
                (
                    ctx["padGeneration"].as_str().unwrap().to_owned(),
                    ctx["event"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        rows.sort();
        let expected: Vec<_> = (1..=4)
            .flat_map(|generation| {
                ["pad.firstWrite", "pad.input", "pad.open"]
                    .map(|event| (generation.to_string(), event.to_owned()))
            })
            .collect();
        assert_eq!(rows, expected);
    }

    #[test]
    fn failed_pad_creation_rolls_back_only_its_own_activation() {
        use controller_port::{MockEasyConTransport, SwitchReport};
        for already_enabled in [false, true] {
            for replaced in [false, true] {
                let host = HostState::default();
                let port = ControllerPort::new();
                let wire = MockEasyConTransport::new();
                port.connect_with("COM-test", Box::new(wire.clone()))
                    .unwrap();
                *host.controller.lock().unwrap() = Some(port.clone());
                let (hook, mut input) = KeyboardHook::test_fixture();
                host.install_pad_hook(hook).unwrap();
                if already_enabled {
                    host.keyboard
                        .lock()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .set_mode(ManualChannelState::Enabled)
                        .unwrap();
                }
                let taps = port.subscribe_manual_tap();
                let mut reports_at_press = 0;
                assert!(
                    host.present_pad(
                        true,
                        || {
                            assert!(input.edge(b'L', true, 0));
                            taps.recv_timeout(Duration::from_secs(1)).unwrap();
                            reports_at_press = wire.reports().len();
                            if replaced {
                                host.pad_generation.fetch_add(1, Ordering::AcqRel);
                            }
                            Err("建窗失败".into())
                        },
                        |()| panic!("失败不得显示")
                    )
                    .is_err()
                );
                assert_eq!(host.keyboard_status().enabled, already_enabled || replaced);
                if !already_enabled && !replaced {
                    assert!(wire.wait_for_reports(
                        reports_at_press + 1,
                        std::time::Instant::now() + Duration::from_secs(1)
                    ));
                    assert_eq!(wire.reports().last(), Some(&SwitchReport::NEUTRAL));
                }
            }
        }
    }

    #[test]
    #[ignore = "交互桌面上创建真实 WebView2 浮窗；显式运行，键盘边沿仅进入本测试线程"]
    fn real_pad_dispatches_to_wire_and_closes_hwnd_twice() {
        verify_pad_foreground(false);
    }

    #[test]
    #[ignore = "需要 Windows 交互桌面验证系统实际前台为主窗、预览窗"]
    fn actual_foreground_pad_dispatches_from_main_and_preview() {
        verify_pad_foreground(true);
    }

    fn verify_pad_foreground(use_desktop: bool) {
        use ::windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow},
        };
        use controller_port::{MockEasyConTransport, SwitchButton, SwitchReport};
        use std::sync::mpsc;

        let mut context = tauri::generate_context!();
        context.config_mut().identifier =
            format!("org.xiaoyubook.pad-dispatch-test-{}", std::process::id());
        let app = tauri::Builder::default()
            .any_thread()
            .manage(HostState::default())
            .on_window_event(windows::handle_event)
            .build(context)
            .unwrap();
        let wire = MockEasyConTransport::new();
        let port = ControllerPort::new();
        port.connect_with("COM-mock", Box::new(wire.clone()))
            .unwrap();
        *app.state::<HostState>().controller.lock().unwrap() = Some(port);
        let app_handle = app.handle().clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for round in 1..=2 {
                    let (open_tx, open_rx) = mpsc::channel();
                    let main = app_handle.clone();
                    app_handle
                        .run_on_main_thread(move || {
                            let host = main.state::<HostState>();
                            let foreground_window = if round == 1 {
                                Windows::create_main(&main)
                            } else {
                                host.windows.show_preview(&main)
                            }
                            .map_err(error)
                            .and_then(|window| {
                                if use_desktop {
                                    window.set_focus().map_err(error)?;
                                }
                                window.hwnd().map(|h| h.0 as isize).map_err(error)
                            });
                            let result = foreground_window.and_then(|expected| {
                                host.request_typing_in_input(MAIN, json!({"typing":true}))
                                    .map_err(error)?;
                                host.open_pad_with(&main, true, KeyboardHook::test_dispatcher)
                                    .and_then(|status| {
                                        let pad = main.get_webview_window(PAD).ok_or("缺少浮窗")?;
                                        let hwnd = pad.hwnd().map_err(error)?.0 as isize;
                                        let input = host
                                            .keyboard
                                            .lock()
                                            .unwrap()
                                            .as_ref()
                                            .unwrap()
                                            .test_input();
                                        Ok((status.enabled, hwnd, input, expected))
                                    })
                            });
                            let _ = open_tx.send(result);
                        })
                        .unwrap();
                    let (enabled, hwnd, mut input, expected) = open_rx
                        .recv_timeout(Duration::from_secs(15))
                        .unwrap()
                        .unwrap();
                    let exists = || unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() };
                    assert!(enabled && exists());
                    // 受控验收使用已构建的真实 HWND 覆盖主窗和浮窗条件，交互验收另读 USER32。
                    let expected = if round == 2 && !use_desktop {
                        hwnd
                    } else {
                        expected
                    };
                    let sample = || {
                        if use_desktop {
                            unsafe { GetForegroundWindow().0 as isize }
                        } else {
                            expected
                        }
                    };
                    let activation_deadline = std::time::Instant::now() + Duration::from_secs(3);
                    while sample() != expected && std::time::Instant::now() < activation_deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert_eq!(
                        sample(),
                        expected,
                        "第 {round} 轮需要交互桌面把测试窗口设为前台"
                    );
                    let offset = wire.reports().len();
                    assert!(!input.enqueue_in_foreground(b'P', true, sample));
                    assert!(!input.enqueue_in_foreground(b'P', false, sample));
                    assert!(input.enqueue_in_foreground(b'L', true, sample));
                    assert!(input.enqueue_in_foreground(b'L', true, sample));
                    assert!(input.enqueue_in_foreground(b'L', false, sample));
                    // 原版绑定也接管重复松开，但实际仅写出一次中立。
                    assert!(input.enqueue_in_foreground(b'L', false, sample));
                    assert!(wire.wait_for_reports(
                        offset + 2,
                        std::time::Instant::now() + Duration::from_secs(2)
                    ));
                    assert_eq!(
                        &wire.reports()[offset..],
                        &[
                            SwitchReport {
                                buttons: vec![SwitchButton::A],
                                ..SwitchReport::NEUTRAL
                            },
                            SwitchReport::NEUTRAL
                        ]
                    );
                    assert_eq!(sample(), expected, "第 {round} 轮 Esc 前的真实前台");
                    assert!(input.enqueue_in_foreground(0x1b, true, sample));
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    while exists() || app_handle.get_webview_window(PAD).is_some() {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "第 {round} 轮 Esc 未销毁浮窗"
                        );
                        thread::yield_now();
                    }
                    eprintln!(
                        "round={round} desktop_sample={use_desktop} foreground={expected:#x} hwnd={hwnd:#x} simulated_wire=A,neutral destroyed=true"
                    );
                }
            }));
            app_handle.exit(0);
            let _ = tx.send(result);
        });
        app.run_return(|_, event| {
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });
        worker.join().unwrap();
        if let Err(err) = rx.recv().unwrap() {
            std::panic::resume_unwind(err);
        }
    }

    #[test]
    fn unavailable_controller_never_presents_a_manual_window() {
        let host = HostState::default();
        let port = ControllerPort::new();
        *host.controller.lock().unwrap() = Some(port.clone());
        let (hook, _) = KeyboardHook::test_fixture();
        host.install_pad_hook(hook).unwrap();
        for leased in [false, true] {
            let _lease = leased.then(|| {
                let mock = controller_port::MockEasyConTransport::new();
                port.connect_with("COM-test", Box::new(mock)).unwrap();
                port.acquire().unwrap()
            });
            for payload in [
                json!({}),
                json!({"enableKeyboard":true}),
                json!({"enableKeyboard":false}),
            ] {
                let open: OpenGamepad = payload_as(payload).unwrap();
                let mut prepared = false;
                let mut visible = false;
                let result = host.present_pad(
                    open.enable_keyboard,
                    || {
                        prepared = true;
                        Ok(())
                    },
                    |()| visible = true,
                );
                assert_eq!(prepared, !open.enable_keyboard);
                assert_eq!(result.is_err(), open.enable_keyboard);
                assert_eq!(visible, !open.enable_keyboard);
                assert!(!host.keyboard_status().enabled);
            }
        }
    }

    #[test]
    fn keymap_persists_electron_format_and_keeps_old_mapping_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("中文目录");
        let host = HostState::default();
        assert!(
            host.prefs
                .set(PreferencesStore::load(&data).unwrap())
                .is_ok()
        );
        let mapping = BTreeMap::from([
            ("g".to_owned(), "A".to_owned()),
            ("2".to_owned(), "UP_RIGHT".to_owned()),
        ]);
        host.set_keymap(mapping.clone()).unwrap();
        let file = data.join("controller-keymap.json");
        let wire: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(wire, json!({"mapping": mapping}));
        assert_eq!(
            PreferencesStore::load(&data)
                .unwrap()
                .load_keymap()
                .unwrap(),
            Some(mapping.clone())
        );
        let invalid = BTreeMap::from([("INVALID".to_owned(), "A".to_owned())]);
        assert!(host.set_keymap(invalid).is_err());
        assert_eq!(host.keymap.lock().unwrap().bindings(), &mapping);
        std::fs::rename(&file, data.join("old-keymap.json")).unwrap();
        std::fs::create_dir(&file).unwrap();
        let next = BTreeMap::from([("h".to_owned(), "B".to_owned())]);
        assert!(host.set_keymap(next).is_err());
        assert_eq!(host.keymap.lock().unwrap().bindings(), &mapping);
    }
}

#[cfg(test)]
#[path = "../../../crates/bdsp_core_gateway/tests/support/idle.rs"]
mod idle;

#[test]
#[ignore = "Windows 空闲进程基准，串行运行"]
fn bench_core_events_idle() {
    use bdsp_core_gateway::GatewayOptions;

    // 使用正式转发线程与真实网关，创建宿主但不开窗口，排除 WebView 绘制及设备输入。
    let app = tauri::Builder::default()
        .any_thread()
        .manage(HostState::default())
        .build(tauri::generate_context!())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = Arc::new(CoreGateway::new(options).unwrap());
    let host = app.state::<HostState>();
    host.attach_gateway(gateway.clone());
    host.forward_events(app.handle().clone(), &gateway).unwrap();
    idle::measure("tauri-core-events");
    host.teardown();
    gateway.shutdown_drain().unwrap();
}
