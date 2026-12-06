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
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, Window, async_runtime};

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

#[derive(Default)]
struct InputStates {
    focused: Option<(String, isize)>,
    editors: BTreeMap<String, EditorInput>,
    react_blocks: BTreeMap<String, bool>,
}

impl InputStates {
    fn editor_blocks(&self) -> (bool, bool) {
        let Some((label, _)) = &self.focused else {
            return (false, false);
        };
        let editor = self.editors.get(label).copied().unwrap_or_default();
        (
            editor.typing_in_input || self.react_blocks.get(label) == Some(&true),
            editor.ime,
        )
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorInput {
    typing_in_input: bool,
    ime: bool,
}

/// 三个窗口共用的宿主状态。T26 通过 `attach_core` 对接现有控制器和网关。
#[derive(Default)]
pub struct HostState {
    windows: Windows,
    input: Mutex<InputStates>,
    keyboard: Mutex<Option<KeyboardHook>>,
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

    pub(crate) fn track_main_geometry(&self, window: &Window) {
        self.windows.track_main_geometry(window);
    }

    pub(crate) fn show_preview(&self, app: &AppHandle) -> tauri::Result<()> {
        self.windows.show_preview(app).map(|_| ())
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
                    match events.recv_timeout(Duration::from_millis(50)) {
                        Ok(envelope) => {
                            let _ = app.emit(BACKEND_EVENT, &envelope);
                            if matches!(
                                envelope.event["type"].as_str(),
                                Some("devices" | "device.status" | "controller.output")
                            ) && let Some(host) = app.try_state::<HostState>()
                            {
                                let state = host.keyboard_status();
                                if last_keyboard.replace(state) != Some(state) {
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
        self.core()
            .ok_or_else(|| GatewayError::new(format!("宿主服务未接入命令 {command}。")))?
            .request(command, payload)
    }

    fn check_admission(&self, command: &str) -> Result<(), GatewayError> {
        if command != "app.activity"
            && (self.closing.load(Ordering::Acquire)
                || self.drain_failed.load(Ordering::Acquire)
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

    /// 原生文件框及应用模态弹窗持有此守卫，最后一层关闭时恢复输入过滤。
    /// 获取时立即归中。失去守卫也会解除该层抑制。
    pub fn block_modal(&self) -> ModalGuard<'_> {
        self.modal_depth.fetch_add(1, Ordering::AcqRel);
        if let Some(keyboard) = self.keyboard.lock().unwrap().as_ref() {
            keyboard.set_block(InputBlock::Modal, true);
        }
        ModalGuard(self)
    }

    pub(crate) fn focus(&self, app: &AppHandle, label: &str, focused: bool) {
        // 在持锁前读取 HWND，避免等待可能正在处理焦点事件的窗口线程。
        let hwnd = focused
            .then(|| windows::native_window(app, label))
            .flatten();
        let mut input = self.input.lock().unwrap();
        if let Some(hwnd) = hwnd {
            input.focused = Some((label.to_owned(), hwnd));
        } else if input
            .focused
            .as_ref()
            .is_some_and(|(focused, _)| focused == label)
        {
            input.focused = None;
            self.windows.cancel_drag();
        } else {
            return;
        }
        self.refresh_input(&input);
    }

    pub(crate) fn reset_editor(&self, label: &str) {
        let mut input = self.input.lock().unwrap();
        input.editors.remove(label);
        input.react_blocks.remove(label);
        self.refresh_input(&input);
    }

    fn set_editor(&self, label: &str, editor: EditorInput) {
        let mut input = self.input.lock().unwrap();
        input.editors.insert(label.to_owned(), editor);
        if input
            .focused
            .as_ref()
            .is_some_and(|(focused, _)| focused == label)
        {
            self.refresh_input(&input);
        }
    }

    /// 更新 React 界面阻塞，与 `host_input` 上报的 DOM 编辑和输入法状态独立。
    pub fn request_typing_in_input(&self, label: &str, payload: Value) -> Result<(), GatewayError> {
        authorize(label, "controller.setTypingInInput")?;
        let TypingInInput { typing_in_input } = payload_as(payload).map_err(GatewayError::new)?;
        self.set_typing_in_input(label, typing_in_input);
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

    fn set_typing_in_input(&self, label: &str, typing_in_input: bool) {
        let mut input = self.input.lock().unwrap();
        input.react_blocks.insert(label.to_owned(), typing_in_input);
        if input
            .focused
            .as_ref()
            .is_some_and(|(focused, _)| focused == label)
        {
            self.refresh_input(&input);
        }
    }

    fn refresh_input(&self, input: &InputStates) {
        if let Some(keyboard) = self.keyboard.lock().unwrap().as_ref() {
            let (typing, ime) = input.editor_blocks();
            // 先抑制尚未放开的键，再更新顶层窗口。键盘线程还会核对实际前台 HWND。
            keyboard.set_editor_blocks(typing, ime);
            keyboard.set_focused_window(input.focused.as_ref().map(|(_, hwnd)| *hwnd));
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
                    (output.baud_rate.is_some(), output.lease_active)
                });
        KeyboardStatus {
            enabled: keyboard
                .as_ref()
                .is_some_and(|hook| hook.mode() == ManualChannelState::Enabled)
                && !leased
                && connected,
            available: keyboard.is_some() && connected && !leased,
        }
    }

    fn emit_keyboard(&self, app: &AppHandle) {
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

    pub(crate) fn open_pad(&self, app: &AppHandle) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("应用正在关闭。".into());
        }
        if self.keyboard.lock().unwrap().is_none() {
            let generation = self.pad_generation.fetch_add(1, Ordering::AcqRel) + 1;
            let stop_app = app.clone();
            let close_app = app.clone();
            let mode_app = app.clone();
            let keyboard = KeyboardHook::start(KeyboardActions {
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
        if let Err(err) = self.windows.show_pad(app) {
            self.close_pad(app);
            return Err(error(err));
        }
        if let Some(core) = self.core() {
            core.gamepad_opened(self.pad_generation.load(Ordering::Acquire));
        }
        self.refresh_input(&self.input.lock().unwrap());
        self.emit_keyboard(app);
        Ok(())
    }

    fn install_pad_hook(&self, keyboard: KeyboardHook) -> Result<(), String> {
        // 与 attach_core 使用同一锁次序。打开浮窗初始化为待机，显式启用由独立命令处理。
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
}

fn keyboard_event(state: KeyboardStatus) -> Value {
    json!({"type": "controller.keyboard", "state": state})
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
            windows::on_main(app.clone(), |app| {
                app.state::<HostState>()
                    .windows
                    .show_preview(app)
                    .map(|_| ())
                    .map_err(error)
            })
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
            windows::on_main(app.clone(), |app| app.state::<HostState>().open_pad(app))
                .await
                .map_err(GatewayError::new)?;
            return Ok(json!({"open": true, "keyboard": host.keyboard_status()}));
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
                    if zoom_changed
                        && let Err(zoom_err) = apply_zoom(app, planned.zoom_factor)
                    {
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
        "window.minimize" | "window.toggleMaximize" | "window.startDragging" | "window.close"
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

/// 原生键盘的每窗输入过滤状态。仅接收输入框、IME 和指针取消，不接收任意键码。
#[tauri::command]
pub fn host_input(window: WebviewWindow, command: String, payload: Value) -> Result<(), String> {
    ensure_local(&window)?;
    let app = window.app_handle();
    let host = app.state::<HostState>();
    match command.as_str() {
        "state" => host.set_editor(window.label(), payload_as(payload)?),
        "cancel" => host.neutralize(),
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
    fn react_and_dom_edit_blocks_do_not_overwrite_each_other() {
        for dom_first in [false, true] {
            let host = HostState::default();
            host.input.lock().unwrap().focused = Some((MAIN.into(), 42));
            let dom_clear = || host.set_editor(MAIN, EditorInput::default());
            let react_open = || {
                host.request_typing_in_input(MAIN, json!({"typing": true}))
                    .unwrap()
            };
            if dom_first {
                dom_clear();
                react_open();
            } else {
                react_open();
                dom_clear();
            }
            assert_eq!(host.input.lock().unwrap().editor_blocks(), (true, false));
            host.set_editor(
                MAIN,
                EditorInput {
                    typing_in_input: false,
                    ime: true,
                },
            );
            host.request_typing_in_input(MAIN, json!({"typing": false}))
                .unwrap();
            assert_eq!(host.input.lock().unwrap().editor_blocks(), (false, true));
            dom_clear();
            assert_eq!(host.input.lock().unwrap().editor_blocks(), (false, false));
        }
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
        assert_eq!(
            json!(host.keyboard_status()),
            json!({"enabled": false, "available": false})
        );
        drop(lease);
        host.teardown_keyboard();
        gateway
            .request("scripts.record", json!({"action":"start"}))
            .unwrap();
        host.install_pad_hook(KeyboardHook::start(KeyboardActions::default()).unwrap())
            .unwrap();
        assert_eq!(
            json!(host.keyboard_status()),
            json!({"enabled": false, "available": true})
        );
        assert_eq!(
            host.keyboard.lock().unwrap().as_ref().unwrap().mode(),
            ManualChannelState::Standby
        );
        host.teardown_keyboard();
        gateway.shutdown_drain().unwrap();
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
        let mapping = BTreeMap::from([("g".to_owned(), "A".to_owned())]);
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
