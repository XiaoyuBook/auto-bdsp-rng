//! 三个本地 WebView 的生命周期。创建、聚焦和关闭均串行在窗口线程上。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent, async_runtime,
};

use windows::Win32::{
    Foundation::{GetLastError, HWND, SetLastError, WIN32_ERROR},
    Graphics::Dwm::{
        DWMNCRP_USEWINDOWSTYLE, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetMenu, GetWindowLongPtrW, SW_SHOWNOACTIVATE,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetMenu, SetWindowLongPtrW,
            SetWindowPos, ShowWindow, WINDOW_LONG_PTR_INDEX, WS_EX_CLIENTEDGE, WS_EX_NOACTIVATE,
            WS_EX_STATICEDGE, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    },
};

use super::{host_commands::HostState, preferences::PreferencesStore};

/// 已在窗口线程建好并设置无框样式的手柄窗。仅在输入准备完成后显示。
pub(crate) struct PreparedPad(HWND);

impl PreparedPad {
    pub(crate) fn show(self) {
        // SAFETY: 句柄来自本次 prepare_pad，窗口线程在同一调用中完成显示，无需取得前台焦点。
        unsafe {
            let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
        }
    }
}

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

/// 主窗正常状态的外框位置和客户区尺寸，均为物理像素。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct MainGeometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

impl MainGeometry {
    pub(crate) fn valid(&self) -> bool {
        self.width > 0 && self.height > 0 && (0.5..=10.0).contains(&self.scale)
    }

    fn fit(
        self,
        area: &tauri::PhysicalRect<i32, u32>,
        scale: f64,
        chrome: PhysicalSize<u32>,
        reset_position: bool,
    ) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
        let ratio = scale / self.scale;
        let fit_axis = |inner: u32, decoration: u32, span: u32, start: i32, saved: i32| {
            let inner = ((f64::from(inner) * ratio).round() as u32)
                .clamp(1, span.saturating_sub(decoration).max(1));
            let spare = span.saturating_sub(inner.saturating_add(decoration));
            let end = start.saturating_add_unsigned(spare);
            let position = if reset_position {
                start.saturating_add_unsigned(spare / 2)
            } else {
                saved.clamp(start, end)
            };
            (position, inner)
        };
        let (x, width) = fit_axis(
            self.width,
            chrome.width,
            area.size.width,
            area.position.x,
            self.x,
        );
        let (y, height) = fit_axis(
            self.height,
            chrome.height,
            area.size.height,
            area.position.y,
            self.y,
        );
        (
            PhysicalPosition::new(x, y),
            PhysicalSize::new(width, height),
        )
    }
}

/// 100×100 悬浮手柄窗的静态窗口参数，集中声明以便宿主创建与回归测试共享同一真源。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadWindowSpec {
    pub width: f64,
    pub height: f64,
    pub decorations: bool,
    pub shadow: bool,
    pub always_on_top: bool,
    pub skip_taskbar: bool,
    pub resizable: bool,
    pub focused: bool,
    pub focusable: bool,
    pub transparent: bool,
    pub background_color: tauri::window::Color,
    pub visible: bool,
}

/// 返回 100×100 无边框、无阴影、全透明、不抢焦点的悬浮手柄窗配置（对齐 PySide6 `controller_overlay.py`）。
pub const fn pad_window_spec() -> PadWindowSpec {
    PadWindowSpec {
        width: 100.0,
        height: 100.0,
        decorations: false,
        shadow: false,
        always_on_top: true,
        skip_taskbar: true,
        resizable: false,
        focused: false,
        focusable: false,
        transparent: true,
        background_color: tauri::window::Color(0, 0, 0, 0),
        visible: false,
    }
}

/// 读取并按需修改当前窗口线程拥有的 HWND 样式。旧值为 0 也可能成功，须同时检查最后错误。
fn update_pad_style(
    hwnd: HWND,
    index: WINDOW_LONG_PTR_INDEX,
    clear: u32,
    set: u32,
) -> std::io::Result<()> {
    // SAFETY: 调用方在窗口线程传入有效 HWND，index 仅取 GWL_STYLE 或 GWL_EXSTYLE。
    unsafe {
        SetLastError(WIN32_ERROR(0));
        let old = GetWindowLongPtrW(hwnd, index);
        if old == 0 && GetLastError().0 != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let new = (old & !(clear as isize)) | set as isize;
        if new != old {
            SetLastError(WIN32_ERROR(0));
            if SetWindowLongPtrW(hwnd, index, new) == 0 && GetLastError().0 != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// 保留系统对窗口样式的合成处理，只禁用 DWM 圆角与描边。
fn disable_pad_frame_effects(hwnd: HWND) {
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
    let attributes = [
        // 禁用整个非客户区渲染会让重绘回退到旧版系统标题栏。
        (DWMWA_NCRENDERING_POLICY, DWMNCRP_USEWINDOWSTYLE.0 as u32),
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32),
        (DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE),
    ];
    for (attribute, value) in attributes {
        // SAFETY: hwnd 由当前线程拥有，value 为该属性要求的 DWORD。旧系统不支持时允许忽略。
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4);
        }
    }
}

/// 将手柄 HWND 的整个外框作为绘图区，隐藏菜单、标题、边框和阴影，以非激活工具浮窗显示。
/// 必须在拥有 `hwnd` 的窗口线程调用。样式读写、菜单解除或外框刷新失败时返回系统错误。
pub fn apply_pad_native_window_styles(hwnd: HWND) -> std::io::Result<()> {
    // SAFETY: `hwnd` 由调用方保证为当前线程拥有的有效窗口句柄；
    // 若窗口意外挂有原生 HMENU，仅解除关联（不销毁，避免误释放外部共享菜单句柄）。
    unsafe {
        if !GetMenu(hwnd).is_invalid() {
            SetMenu(hwnd, None)?;
        }
    }
    // Tao 的无框顶层窗口仍带 WS_CAPTION / WS_SYSMENU，并通过 WM_NCCALCSIZE 扩展客户区。
    // 固定尺寸的透明手柄不需要这些窗口装饰；显式去掉可避免非客户区重绘出标题按钮。
    update_pad_style(hwnd, GWL_STYLE, WS_OVERLAPPEDWINDOW.0, WS_POPUP.0)?;
    update_pad_style(
        hwnd,
        GWL_EXSTYLE,
        (WS_EX_CLIENTEDGE | WS_EX_STATICEDGE | WS_EX_WINDOWEDGE).0,
        (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0,
    )?;
    disable_pad_frame_effects(hwnd);
    // SAFETY: 按当前 DPI 刷新同一 HWND 的客户区，保留位置、层级及原前台焦点。
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            return Err(std::io::Error::other("无法读取悬浮手柄窗口 DPI"));
        }
        let size = pad_physical_size_for_dpi(dpi);
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            size.width as i32,
            size.height as i32,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    Ok(())
}

/// 将悬浮手柄的逻辑尺寸换算为物理像素宽高。`dpi` 的单位为每英寸点数，96 对应 100% 缩放。
pub fn pad_physical_size_for_dpi(dpi: u32) -> PhysicalSize<u32> {
    pad_physical_size(f64::from(dpi) / 96.0)
}

fn pad_physical_size(scale: f64) -> PhysicalSize<u32> {
    let spec = pad_window_spec();
    PhysicalSize::new(
        (spec.width * scale).round() as u32,
        (spec.height * scale).round() as u32,
    )
}

fn pad_position(
    area: &tauri::PhysicalRect<i32, u32>,
    size: PhysicalSize<u32>,
    saved: Option<PhysicalPosition<i32>>,
) -> PhysicalPosition<i32> {
    let spare_x = area.size.width.saturating_sub(size.width);
    let spare_y = area.size.height.saturating_sub(size.height);
    let default = PhysicalPosition::new(
        area.position.x.saturating_add_unsigned(area.size.width / 2),
        area.position.y.saturating_add_unsigned(spare_y / 2),
    );
    let position = saved.unwrap_or(default);
    PhysicalPosition::new(
        position.x.clamp(
            area.position.x,
            area.position.x.saturating_add_unsigned(spare_x),
        ),
        position.y.clamp(
            area.position.y,
            area.position.y.saturating_add_unsigned(spare_y),
        ),
    )
}

/// 窗口偏好及当前拖动基点。窗口对象仍由 Tauri 维护。
#[derive(Default)]
pub struct Windows {
    preferences: Mutex<PreviewPreferences>,
    drag_origin: Mutex<Option<(String, PhysicalPosition<i32>)>>,
    pad_geometry: Mutex<Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>>,
    normal_geometry: Mutex<Option<MainGeometry>>,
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
        let window = WebviewWindowBuilder::from_config(app, config)?
            .visible(false)
            .initialization_script(INPUT_SCRIPT)
            .build()?;
        let host = app.state::<HostState>();
        match host.prefs().main_geometry() {
            Ok(Some(saved)) => restore_main_geometry(&window, saved)?,
            Ok(None) => {}
            Err(error) => eprintln!("恢复主窗位置失败：{error}"),
        }
        window.show()?;
        Ok(window)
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
            // 独立预览保留原生标题栏，深色主题与暗色背景避免亮色标题栏或缩放白边压在画面上方。
            .theme(Some(tauri::Theme::Dark))
            .background_color(tauri::window::Color(12, 15, 20, 255))
            .inner_size(800.0, 480.0)
            .always_on_top(self.preview_preferences().always_on_top)
            .initialization_script(INPUT_SCRIPT)
            .build()?,
        };
        restore(&window)?;
        Ok(window)
    }

    /// 在窗口线程准备 100×100 逻辑像素的手柄窗。新窗口保持隐藏，等待宿主完成输入交接。
    pub(crate) fn prepare_pad(&self, app: &AppHandle) -> tauri::Result<PreparedPad> {
        let (window, created) = match app.get_webview_window(PAD) {
            Some(window) => (window, false),
            None => {
                let spec = pad_window_spec();
                let window =
                    WebviewWindowBuilder::new(app, PAD, WebviewUrl::App("index.html#/pad".into()))
                        .title("Auto BDSP RNG · 手柄")
                        .inner_size(spec.width, spec.height)
                        .decorations(spec.decorations)
                        .shadow(spec.shadow)
                        .always_on_top(spec.always_on_top)
                        .skip_taskbar(spec.skip_taskbar)
                        .resizable(spec.resizable)
                        .focused(spec.focused)
                        .focusable(spec.focusable)
                        .transparent(spec.transparent)
                        .background_color(spec.background_color)
                        .visible(spec.visible)
                        .initialization_script(INPUT_SCRIPT)
                        .build()?;
                (window, true)
            }
        };
        let hwnd = window.hwnd()?;
        apply_pad_native_window_styles(hwnd).map_err(tauri::Error::Io)?;
        if created {
            let saved = *self.pad_geometry.lock().unwrap();
            self.place_pad(&window, saved)?;
        }
        Ok(PreparedPad(hwnd))
    }

    /// 移动/缩放只缓存正常位置，正常关窗再原子刷盘，避开窗口拖动期间的磁盘写入。
    pub(crate) fn track_main_geometry(&self, window: &Window) {
        if !matches!(window.is_maximized(), Ok(false))
            || !matches!(window.is_minimized(), Ok(false))
        {
            return;
        }
        if let (Ok(pos), Ok(size), Ok(scale)) = (
            window.outer_position(),
            window.inner_size(),
            window.scale_factor(),
        ) {
            let next = MainGeometry {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
                scale,
            };
            if next.valid() {
                let mut stored = self.normal_geometry.lock().unwrap();
                if *stored != Some(next) {
                    *stored = Some(next);
                }
            }
        }
    }

    pub(crate) fn save_main_geometry(&self, window: &WebviewWindow, prefs: &PreferencesStore) {
        self.track_main_geometry(&window.as_ref().window());
        if let Some(geometry) = *self.normal_geometry.lock().unwrap()
            && let Err(error) = prefs.save_main_geometry(&geometry)
        {
            eprintln!("保存主窗位置失败：{error}");
        }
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
            .map_err(error)?;
        self.remember_pad(&window).map_err(error)
    }

    /// 清除拖动基点。失焦、关闭和拖动取消都会调用。
    pub(crate) fn cancel_drag(&self) {
        self.drag_origin.lock().unwrap().take();
    }

    /// 在窗口线程把浮窗移回主屏工作区的中部，并保存新位置。系统拒绝定位时返回错误。
    pub fn reset_pad(&self, window: &WebviewWindow) -> tauri::Result<()> {
        self.cancel_drag();
        self.place_pad(window, None)
    }

    fn remember_pad(&self, window: &WebviewWindow) -> tauri::Result<()> {
        *self.pad_geometry.lock().unwrap() = Some((window.outer_position()?, window.outer_size()?));
        Ok(())
    }

    fn place_pad(
        &self,
        window: &WebviewWindow,
        saved: Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>,
    ) -> tauri::Result<()> {
        let saved_monitor = if let Some((position, size)) = saved {
            let x = position.x.saturating_add_unsigned(size.width / 2);
            let y = position.y.saturating_add_unsigned(size.height / 2);
            window.monitor_from_point(f64::from(x), f64::from(y))?
        } else {
            None
        };
        let saved_position = saved_monitor
            .as_ref()
            .and(saved.map(|(position, _)| position));
        if let Some(monitor) = saved_monitor.or(window.primary_monitor()?) {
            window.set_position(pad_position(
                monitor.work_area(),
                pad_physical_size(monitor.scale_factor()),
                saved_position,
            ))?;
        }
        self.remember_pad(window)
    }
}

/// 主窗自绘标题栏的窗口操作，返回操作后的最大化状态。
///
/// 主窗使用无边框窗口，拖动、最小化、最大化和关闭由宿主代办，不向 WebView 开放窗口插件权限。
/// `window.close` 只发出关闭请求，仍由 [`handle_event`] 拦截并走排空流程，与系统关闭按钮行为一致。
/// `window.state` 只查询状态。未知命令不会进入此函数。
pub(crate) fn apply_main_chrome(window: &WebviewWindow, command: &str) -> tauri::Result<bool> {
    match command {
        "window.minimize" => window.minimize()?,
        "window.toggleMaximize" => {
            if window.is_maximized()? {
                window.unmaximize()?;
            } else {
                window.maximize()?;
            }
        }
        "window.startDragging" => window.start_dragging()?,
        "window.close" => window.close()?,
        _ => {}
    }
    window.is_maximized()
}

fn restore_main_geometry(window: &WebviewWindow, saved: MainGeometry) -> tauri::Result<()> {
    let monitor = window.available_monitors()?.into_iter().find(|monitor| {
        let area = monitor.work_area();
        let x = i64::from(saved.x) - i64::from(area.position.x);
        let y = i64::from(saved.y) - i64::from(area.position.y);
        (0..i64::from(area.size.width)).contains(&x)
            && (0..i64::from(area.size.height)).contains(&y)
    });
    let reset = monitor.is_none();
    if let Some(monitor) = monitor.or(window.primary_monitor()?) {
        let outer = window.outer_size()?;
        let inner = window.inner_size()?;
        let ratio = monitor.scale_factor() / window.scale_factor()?;
        let chrome = PhysicalSize::new(
            (f64::from(outer.width.saturating_sub(inner.width)) * ratio).ceil() as u32,
            (f64::from(outer.height.saturating_sub(inner.height)) * ratio).ceil() as u32,
        );
        let (position, size) =
            saved.fit(monitor.work_area(), monitor.scale_factor(), chrome, reset);
        window.set_position(position)?;
        window.set_size(size)?;
    }
    Ok(())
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
        WindowEvent::Resized(size) if label == MAIN => {
            // 最小化时客户端尺寸归零，直接跳过几何查询。
            if size.width > 0 && size.height > 0 {
                host.track_main_geometry(window);
            }
        }
        WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } if label == MAIN => {
            host.track_main_geometry(window);
        }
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

#[cfg(test)]
mod bench;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_geometry_round_trips_and_clamps_to_primary_work_area_after_dpi_change() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = PreferencesStore::load(dir.path()).unwrap();
        let geometry = MainGeometry {
            x: -1600,
            y: 200,
            width: 1440,
            height: 1000,
            scale: 2.0,
        };
        prefs.save_main_geometry(&geometry).unwrap();
        let saved = PreferencesStore::load(dir.path())
            .unwrap()
            .main_geometry()
            .unwrap()
            .unwrap();
        assert_eq!(saved, geometry);
        let second = tauri::PhysicalRect {
            position: PhysicalPosition::new(-1920, 0),
            size: PhysicalSize::new(1920, 1200),
        };
        let chrome = PhysicalSize::new(20, 40);
        assert_eq!(
            saved.fit(&second, 2.0, chrome, false),
            (
                PhysicalPosition::new(-1600, 160),
                PhysicalSize::new(1440, 1000)
            )
        );
        let primary = tauri::PhysicalRect {
            position: PhysicalPosition::new(0, 32),
            size: PhysicalSize::new(800, 600),
        };
        assert_eq!(
            saved.fit(&primary, 1.25, chrome, true),
            (PhysicalPosition::new(0, 32), PhysicalSize::new(780, 560))
        );
    }

    #[test]
    fn pad_dpi_size_and_work_area_position_follow_legacy_overlay() {
        let size = pad_physical_size(1.25);
        assert_eq!(size, PhysicalSize::new(125, 125));
        let area = tauri::PhysicalRect {
            position: PhysicalPosition::new(-800, 32),
            size: PhysicalSize::new(800, 600),
        };
        assert_eq!(
            pad_position(&area, size, None),
            PhysicalPosition::new(-400, 269)
        );
        assert_eq!(
            pad_position(&area, size, Some(PhysicalPosition::new(-230, 100))),
            PhysicalPosition::new(-230, 100)
        );
        assert_eq!(
            pad_position(&area, size, Some(PhysicalPosition::new(0, 600))),
            PhysicalPosition::new(-125, 507)
        );
    }
}
