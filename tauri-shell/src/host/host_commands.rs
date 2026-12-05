//! Tauri 宿主命令、跨窗输入态及 T26 服务注入口。

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use bdsp_core_gateway::CoreSnapshot;
use controller_port::{ControllerPort, ManualChannelState};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, async_runtime};

use super::{
    keyboard_hook::{InputBlock, KeyboardActions, KeyboardHook, Keymap},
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

#[derive(Default)]
struct InputStates {
    focused: Option<(String, isize)>,
    editors: BTreeMap<String, EditorInput>,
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
    core: RwLock<Option<Arc<dyn CoreHost>>>,
    modal_depth: AtomicUsize,
    closing: AtomicBool,
}

impl HostState {
    /// 将当前控制器的手动通道与权威业务服务挂入宿主。应在 setup 或业务服务初始化时调用。
    /// 当前浮窗存在时切换到新控制器，需由玩家再次启用键盘控制。
    pub fn attach_core(&self, core: Arc<dyn CoreHost>, controller: ControllerPort) {
        *self.core.write().unwrap() = Some(core);
        let keyboard = self.keyboard.lock().unwrap();
        *self.controller.lock().unwrap() = Some(controller.clone());
        if let Some(keyboard) = keyboard.as_ref() {
            keyboard.attach(Some(controller));
            let _ = keyboard.set_mode(ManualChannelState::Standby);
        }
    }

    pub(crate) fn show_preview(&self, app: &AppHandle) -> tauri::Result<()> {
        self.windows.show_preview(app).map(|_| ())
    }

    pub(crate) fn teardown_keyboard(&self) {
        if let Some(hook) = self.keyboard.lock().unwrap().take() {
            let _ = hook.set_mode(ManualChannelState::Closed);
        }
    }

    fn core(&self) -> Option<Arc<dyn CoreHost>> {
        self.core.read().unwrap().clone()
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

    fn set_typing_in_input(&self, label: &str, typing_in_input: bool) {
        let mut input = self.input.lock().unwrap();
        input
            .editors
            .entry(label.to_owned())
            .or_default()
            .typing_in_input = typing_in_input;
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
            let label = input.focused.as_ref().map(|(label, _)| label);
            let editor = label
                .and_then(|label| input.editors.get(label))
                .copied()
                .unwrap_or_default();
            // 先抑制尚未放开的键，再更新顶层窗口。键盘线程还会核对实际前台 HWND。
            keyboard.set_editor_blocks(editor.typing_in_input, editor.ime);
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
        let _ = app.emit(
            BACKEND_EVENT,
            json!({"type": "controller.keyboard", "state": self.keyboard_status()}),
        );
    }

    pub(crate) fn open_pad(&self, app: &AppHandle) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("应用正在关闭。".into());
        }
        if self.keyboard.lock().unwrap().is_none() {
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
                    let _ = close_app
                        .run_on_main_thread(move || app.state::<HostState>().close_pad(&app));
                }),
                mode_changed: Arc::new(move |_| {
                    let app = mode_app.clone();
                    let _ = mode_app
                        .run_on_main_thread(move || app.state::<HostState>().emit_keyboard(&app));
                }),
            })
            .map_err(error)?;
            // 与 attach_core 使用同一锁次序，避免服务切换与浮窗打开交错。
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
        }
        if let Err(err) = self.windows.show_pad(app) {
            self.close_pad(app);
            return Err(error(err));
        }
        self.refresh_input(&self.input.lock().unwrap());
        self.emit_keyboard(app);
        Ok(())
    }

    pub(crate) fn close_pad(&self, app: &AppHandle) {
        self.windows.cancel_drag();
        let hook = self.keyboard.lock().unwrap().take();
        if let Some(hook) = hook {
            // 关闭只发一次归中。从锁外卸钩并回收两个线程。
            let _ = hook.set_mode(ManualChannelState::Closed);
            drop(hook);
            if let Some(core) = self.core() {
                async_runtime::spawn_blocking(move || core.gamepad_closed());
            }
            let _ = app.emit(BACKEND_EVENT, json!({"type": "controller.gamepadClosed"}));
            self.emit_keyboard(app);
        }
        self.focus(app, PAD, false);
        if let Some(window) = app.get_webview_window(PAD) {
            let _ = window.destroy();
        }
    }

    pub(crate) fn request_exit(&self, app: &AppHandle) {
        if self.closing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.close_pad(app);
        let core = self.core();
        let app = app.clone();
        async_runtime::spawn_blocking(move || {
            if let Err(text) = core.map_or(Ok(()), |core| core.shutdown()) {
                app.state::<HostState>()
                    .closing
                    .store(false, Ordering::Release);
                let _ = app.emit(
                    BACKEND_EVENT,
                    json!({"type": "notice", "tone": "error", "text": text}),
                );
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
        if let Some(hook) = keyboard.as_ref() {
            hook.set_keymap(keymap.clone());
        }
        *self.keymap.lock().unwrap() = keymap;
        Ok(json!({ "mapping": mapping }))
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

#[derive(Clone, Copy, Serialize)]
struct KeyboardStatus {
    enabled: bool,
    available: bool,
}

#[derive(Deserialize)]
struct EnableKeyboard {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypingInInput {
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

/// 前端 `Backend.request` 的 Tauri 路由。窗口原生命令在 UI 线程处理，业务调用在工作线程执行。
#[tauri::command]
pub async fn host_request(
    window: WebviewWindow,
    command: String,
    payload: Value,
) -> Result<Value, String> {
    ensure_local(&window)?;
    let app = window.app_handle().clone();
    let host = app.state::<HostState>();
    match command.as_str() {
        "preview.open" => {
            windows::on_main(app.clone(), |app| {
                app.state::<HostState>()
                    .windows
                    .show_preview(app)
                    .map(|_| ())
                    .map_err(error)
            })
            .await?;
        }
        "preview.prefs.get" => return Ok(json!(host.windows.preview_preferences())),
        "preview.prefs.set" => {
            let patch: PreviewPatch = payload_as(payload)?;
            return windows::on_main(app.clone(), move |app| {
                app.state::<HostState>()
                    .windows
                    .set_preview_preferences(app, patch)
                    .map(|prefs| json!(prefs))
                    .map_err(error)
            })
            .await;
        }
        "controller.getKeyboard" => return Ok(json!(host.keyboard_status())),
        "controller.setKeyboard" => {
            return Ok(json!(host.set_keyboard(
                &app,
                payload_as::<EnableKeyboard>(payload)?.enabled,
                false
            )?));
        }
        "controller.toggleKeyboard" => return Ok(json!(host.set_keyboard(&app, false, true)?)),
        "controller.standby" => {
            host.set_keyboard(&app, false, false)?;
        }
        "controller.release" => host.neutralize(),
        "controller.setTypingInInput" => {
            let TypingInInput { typing_in_input } = payload_as(payload)?;
            host.set_typing_in_input(window.label(), typing_in_input);
        }
        "controller.getKeymap" => {
            return Ok(json!({"mapping": host.keymap.lock().unwrap().bindings()}));
        }
        "controller.saveKeymap" => {
            return host.set_keymap(payload_as::<KeyboardMapping>(payload)?.mapping);
        }
        "controller.openGamepad" => {
            windows::on_main(app.clone(), |app| app.state::<HostState>().open_pad(app)).await?;
            return Ok(json!({"open": true}));
        }
        "controller.closeGamepad" => {
            windows::on_main(app.clone(), |app| {
                app.state::<HostState>().close_pad(app);
                Ok(())
            })
            .await?;
        }
        "pad.move" if window.label() == PAD => {
            let PadMove { dx, dy, drag_id } = payload_as(payload)?;
            windows::on_main(app.clone(), move |app| {
                app.state::<HostState>()
                    .windows
                    .move_pad(app, dx, dy, drag_id)
            })
            .await?;
        }
        "pad.resetPosition" if window.label() == PAD => {
            windows::on_main(app.clone(), |app| {
                let window = app.get_webview_window(PAD).ok_or("手柄窗口未打开。")?;
                app.state::<HostState>()
                    .windows
                    .reset_pad(&window)
                    .map_err(error)
            })
            .await?;
        }
        "pad.move" | "pad.resetPosition" => return Err("只允许从手柄浮窗操作此命令。".into()),
        "app.getInfo" => {
            return Ok(
                json!({"name": app.package_info().name, "version": app.package_info().version.to_string(), "isPackaged": app.config().bundle.active && !tauri::is_dev()}),
            );
        }
        "app.openGuide" => {
            updater::open_url(
                &app,
                "https://github.com/XiaoyuBook/auto-bdsp-rng/blob/main/docs/USAGE.md",
            )?;
            return Ok(json!({"ok": true}));
        }
        "app.openRelease" => {
            updater::open_url(
                &app,
                "https://github.com/XiaoyuBook/auto-bdsp-rng/releases/latest",
            )?;
            return Ok(json!({"ok": true}));
        }
        "app.openLogs" => {
            let path = app.path().app_log_dir().map_err(error)?;
            std::fs::create_dir_all(&path).map_err(error)?;
            updater::open_folder(&app, &path)?;
            return Ok(json!({"ok": true}));
        }
        "host.writeClipboard" => {
            updater::write_clipboard(&app, &payload_as::<Clipboard>(payload)?.text)?
        }
        "host.pickFile" => {
            let OpenDialog {
                filter_name,
                extensions,
            } = payload_as(payload)?;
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
            return Ok(json!(updater::pick_file(&window, None, filter).await?));
        }
        "demo.start" | "demo.generation" | "demo.freeze" | "demo.stop" => {
            return async_runtime::spawn_blocking(move || super::demo::request(&app, &command))
                .await
                .map_err(error)?;
        }
        "app.activity" if host.core().is_none() => {
            return Ok(json!({"busy": false, "mode": "normal", "blockers": []}));
        }
        "app.getUpdateStatus" if host.core().is_none() => return Ok(json!({"phase": "idle"})),
        "app.getUpdateSettings" if host.core().is_none() => return Ok(json!({"autoCheck": false})),
        "app.checkUpdate" if host.core().is_none() => {
            let current = app.package_info().version.to_string();
            return Ok(
                json!({"latest": current, "current": current, "hasUpdate": false, "notes": "", "error": "尚未配置更新源。", "canInstall": false}),
            );
        }
        "app.rendererReady" if host.core().is_none() => {}
        _ => {
            let core = host
                .core()
                .ok_or_else(|| format!("宿主服务未接入命令 {command}。"))?;
            return async_runtime::spawn_blocking(move || core.request(&command, payload))
                .await
                .map_err(error)?;
        }
    }
    Ok(Value::Null)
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

/// 取得当前权威快照的 Tauri 命令。网关尚未挂接时返回错误。
#[tauri::command]
pub async fn host_snapshot(window: WebviewWindow) -> Result<CoreSnapshot, String> {
    ensure_local(&window)?;
    let core = window
        .state::<HostState>()
        .core()
        .ok_or("业务网关尚未接入。")?;
    async_runtime::spawn_blocking(move || core.snapshot())
        .await
        .map_err(error)
}
