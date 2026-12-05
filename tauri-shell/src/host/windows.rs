//! 三个本地 WebView 的生命周期。创建、聚焦和关闭均串行在窗口线程上。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent, async_runtime,
};

use super::host_commands::HostState;

/// 主窗口标签。
pub const MAIN: &str = "main";
/// 独立预览窗口标签。
pub const PREVIEW: &str = "preview";
/// 悬浮手柄窗口标签。
pub const PAD: &str = "pad";

const INPUT_SCRIPT: &str = include_str!("window_input.js");

/// 当前会话的独立预览偏好。保存在会话内，窗口关闭或隐藏时保留。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewPreferences {
    pub always_on_top: bool,
    pub show_overlay: bool,
}

impl Default for PreviewPreferences {
    fn default() -> Self {
        Self {
            always_on_top: true,
            show_overlay: true,
        }
    }
}

/// 偏好的部分更新。未知字段视为请求错误。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewPatch {
    pub always_on_top: Option<bool>,
    pub show_overlay: Option<bool>,
}

/// 窗口偏好及当前拖动基点。窗口对象仍由 Tauri 维护。
#[derive(Default)]
pub struct Windows {
    preferences: Mutex<PreviewPreferences>,
    drag_origin: Mutex<Option<(String, PhysicalPosition<i32>)>>,
}

impl Windows {
    /// 查询偏好，隐藏或重开预览窗口不改变该值。
    pub fn preview_preferences(&self) -> PreviewPreferences {
        *self.preferences.lock().unwrap()
    }

    /// 在窗口线程应用置顶，失败时保留原偏好。未创建窗口时为随后打开保存配置。
    pub fn set_preview_preferences(
        &self,
        app: &AppHandle,
        patch: PreviewPatch,
    ) -> tauri::Result<PreviewPreferences> {
        let mut prefs = self.preferences.lock().unwrap();
        if let Some(top) = patch.always_on_top {
            if let Some(preview) = app.get_webview_window(PREVIEW) {
                preview.set_always_on_top(top)?;
            }
            prefs.always_on_top = top;
        }
        if let Some(overlay) = patch.show_overlay {
            prefs.show_overlay = overlay;
        }
        Ok(*prefs)
    }

    /// 在窗口线程从静态配置创建主窗，并安装 WebView 输入态探针。
    pub(crate) fn create_main(app: &AppHandle) -> tauri::Result<WebviewWindow> {
        let config = app
            .config()
            .app
            .windows
            .iter()
            .find(|config| config.label == MAIN)
            .expect("Tauri 配置必须包含主窗口");
        WebviewWindowBuilder::from_config(app, config)?
            .initialization_script(INPUT_SCRIPT)
            .build()
    }

    /// 在窗口线程打开或恢复独立预览，沿用会话置顶偏好。
    pub fn show_preview(&self, app: &AppHandle) -> tauri::Result<WebviewWindow> {
        let window = match app.get_webview_window(PREVIEW) {
            Some(window) => window,
            None => WebviewWindowBuilder::new(
                app,
                PREVIEW,
                WebviewUrl::App("index.html#/preview".into()),
            )
            .title("Auto BDSP RNG · 预览")
            .inner_size(800.0, 480.0)
            .always_on_top(self.preview_preferences().always_on_top)
            .initialization_script(INPUT_SCRIPT)
            .build()?,
        };
        restore(&window)?;
        Ok(window)
    }

    /// 在窗口线程显示 100×100 逻辑像素的浮窗。焦点变化由全局窗口事件统一处理。
    pub(crate) fn show_pad(&self, app: &AppHandle) -> tauri::Result<WebviewWindow> {
        let window = match app.get_webview_window(PAD) {
            Some(window) => window,
            None => {
                let window =
                    WebviewWindowBuilder::new(app, PAD, WebviewUrl::App("index.html#/pad".into()))
                        .title("Auto BDSP RNG · 手柄")
                        .inner_size(100.0, 100.0)
                        .decorations(false)
                        .always_on_top(true)
                        .skip_taskbar(true)
                        .resizable(false)
                        .focused(false)
                        .visible(false)
                        .initialization_script(INPUT_SCRIPT)
                        .build()?;
                self.reset_pad(&window)?;
                window
            }
        };
        window.show()?;
        Ok(window)
    }

    /// 在窗口线程移动浮窗。带 `drag_id` 时 `(dx,dy)` 是相对此次拖动起点的屏幕逻辑像素，无 ID 为相对当前窗位置。
    /// 无效坐标、缺失窗口或系统拒绝移动时返回错误。
    pub fn move_pad(
        &self,
        app: &AppHandle,
        dx: f64,
        dy: f64,
        drag_id: Option<String>,
    ) -> Result<(), String> {
        if !dx.is_finite() || !dy.is_finite() || dx.abs() > 100_000.0 || dy.abs() > 100_000.0 {
            return Err("浮窗位移无效。".into());
        }
        let window = app.get_webview_window(PAD).ok_or("手柄窗口未打开。")?;
        let pos = window.outer_position().map_err(error)?;
        let scale = window.scale_factor().map_err(error)?;
        let mut drag = self.drag_origin.lock().unwrap();
        let origin = if let Some(id) = drag_id {
            if drag.as_ref().is_none_or(|(old, _)| *old != id) {
                *drag = Some((id, pos));
            }
            drag.as_ref().expect("本次拖动基点已登记").1
        } else {
            *drag = None;
            pos
        };
        window
            .set_position(PhysicalPosition::new(
                origin.x.saturating_add((dx * scale).round() as i32),
                origin.y.saturating_add((dy * scale).round() as i32),
            ))
            .map_err(error)
    }

    /// 清除拖动基点。失焦、关闭和拖动取消都会调用。
    pub(crate) fn cancel_drag(&self) {
        self.drag_origin.lock().unwrap().take();
    }

    /// 在窗口线程将浮窗放回所在显示器工作区右下角，边距为 16 逻辑像素。
    pub fn reset_pad(&self, window: &WebviewWindow) -> tauri::Result<()> {
        self.cancel_drag();
        if let Some(monitor) = window.current_monitor()?.or(window.primary_monitor()?) {
            let area = monitor.work_area();
            let size = window.outer_size()?;
            let margin = (16.0 * monitor.scale_factor()).round() as i32;
            window.set_position(PhysicalPosition::new(
                area.position.x + (area.size.width as i32 - size.width as i32 - margin).max(0),
                area.position.y + (area.size.height as i32 - size.height as i32 - margin).max(0),
            ))?;
        }
        Ok(())
    }
}

fn restore(window: &WebviewWindow) -> tauri::Result<()> {
    window.show()?;
    if window.is_minimized()? {
        window.unminimize()?;
    }
    window.set_focus()
}

pub(crate) fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// 将 async IPC 的窗口操作派发至主线程，返回原操作结果。已退出的窗口线程返回错误。
pub(crate) async fn on_main<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, mut rx) = async_runtime::channel(1);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.try_send(f(&handle));
    })
    .map_err(error)?;
    rx.recv()
        .await
        .ok_or_else(|| "宿主窗口线程已停止。".to_string())?
}

pub(crate) fn handle_event(window: &Window, event: &WindowEvent) {
    let app = window.app_handle();
    let Some(host) = app.try_state::<HostState>() else {
        return;
    };
    let label = window.label();
    match event {
        WindowEvent::Focused(focused) => host.focus(app, label, *focused),
        WindowEvent::CloseRequested { api, .. } if label == PREVIEW => {
            api.prevent_close();
            host.focus(app, PREVIEW, false);
            let _ = window.hide();
        }
        WindowEvent::CloseRequested { api, .. } if label == PAD => {
            api.prevent_close();
            host.close_pad(app);
        }
        WindowEvent::CloseRequested { api, .. } if label == MAIN => {
            api.prevent_close();
            host.request_exit(app);
        }
        WindowEvent::Destroyed => host.focus(app, label, false),
        _ => {}
    }
}

/// 查询用于输入校验的顶层 HWND。窗口未创建或无效时返回 `None`。
#[cfg(windows)]
pub(crate) fn native_window(app: &AppHandle, label: &str) -> Option<isize> {
    Some(app.get_webview_window(label)?.hwnd().ok()?.0 as isize)
}
