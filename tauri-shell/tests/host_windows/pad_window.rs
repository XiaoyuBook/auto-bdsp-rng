//! 悬浮手柄窗的静态配置与真实 Win32 HWND 回归测试。

use tauri_shell::host::windows::{apply_pad_native_window_styles, pad_window_spec};
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_DONOTROUND, DwmGetWindowAttribute,
        },
        UI::WindowsAndMessaging::{
            AppendMenuW, CreateMenu, CreateWindowExW, DestroyMenu, DestroyWindow, GWL_EXSTYLE,
            GetMenu, GetWindowLongPtrW, HMENU, MF_STRING, WINDOW_EX_STYLE, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
    core::PCWSTR,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct OwnedPadTestWindow {
    hwnd: HWND,
    menu: HMENU,
}

impl Drop for OwnedPadTestWindow {
    fn drop(&mut self) {
        // SAFETY: `hwnd` 与 `menu` 均由当前测试线程创建并在退出时释放。
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.menu.is_invalid() {
                let _ = DestroyMenu(self.menu);
            }
        }
    }
}

#[test]
fn pad_window_spec_disables_frame_shadow_and_app_menu() {
    let spec = pad_window_spec();
    assert_eq!((spec.width, spec.height), (100.0, 100.0));
    assert!(!spec.decorations);
    assert!(!spec.shadow);
    assert!(spec.always_on_top);
    assert!(spec.skip_taskbar);
    assert!(!spec.resizable);
    assert!(!spec.focused);
    assert!(!spec.focusable);
    assert!(spec.transparent);
    assert_eq!(spec.background_color, tauri::window::Color(0, 0, 0, 0));
    assert!(!spec.visible);

    // 防止在宿主入口重新挂接应用级原生菜单栏（在 Windows 上会污染 100×100 无边框浮窗）。
    let lib_source = include_str!("../../src/lib.rs");
    assert!(
        !lib_source.contains("set_menu("),
        "tauri-shell/src/lib.rs 不得设置应用级原生菜单栏，以免渲染到悬浮手柄窗内"
    );
}

#[test]
fn real_win32_pad_styles_strip_menu_set_ex_style_and_disable_dwm_frame() {
    let class_name = wide("STATIC");
    let title = wide("Auto BDSP RNG Pad Style Test");
    let menu_label = wide("打开手柄");
    // SAFETY: 在当前测试线程创建一个不可见的顶层 Win32 窗口并附加临时菜单，
    // 不显示窗口、不抢占焦点，并在 OwnedPadTestWindow::drop 中释放。
    let guard = unsafe {
        let menu = CreateMenu().expect("创建临时 Win32 菜单");
        AppendMenuW(menu, MF_STRING, 1, PCWSTR::from_raw(menu_label.as_ptr()))
            .expect("追加临时菜单项");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            Some(menu),
            None,
            None,
        )
        .expect("创建隐藏测试窗口");
        OwnedPadTestWindow { hwnd, menu }
    };

    // 应用前确认菜单已挂接，避免测试沦为空跑。
    // SAFETY: `guard.hwnd` 为本测试线程拥有的有效窗口句柄。
    assert!(!unsafe { GetMenu(guard.hwnd) }.is_invalid());

    apply_pad_native_window_styles(guard.hwnd).expect("应用悬浮手柄原生样式");

    // SAFETY: 查询刚设置完属性的同一有效 HWND。
    unsafe {
        assert!(
            GetMenu(guard.hwnd).is_invalid(),
            "悬浮手柄 HWND 不得残留原生菜单栏"
        );
        let ex_style = GetWindowLongPtrW(guard.hwnd, GWL_EXSTYLE);
        assert_ne!(
            ex_style & WS_EX_NOACTIVATE.0 as isize,
            0,
            "缺少 WS_EX_NOACTIVATE"
        );
        assert_ne!(
            ex_style & WS_EX_TOOLWINDOW.0 as isize,
            0,
            "缺少 WS_EX_TOOLWINDOW"
        );

        // Windows 11 支持以下 DWM 属性查询；不支持这些属性的旧系统返回错误时跳过对应断言。
        let mut corner = 0u32;
        if DwmGetWindowAttribute(
            guard.hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw mut corner).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
        {
            assert_eq!(corner, DWMWCP_DONOTROUND.0 as u32);
        }

        let mut border = 0u32;
        if DwmGetWindowAttribute(
            guard.hwnd,
            DWMWA_BORDER_COLOR,
            (&raw mut border).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
        {
            assert_eq!(border, 0xFFFF_FFFE);
        }

        // DWMWA_NCRENDERING_POLICY 在部分系统上为只写属性（Get 返回 E_INVALIDARG），仅在可读时核对。
        let mut ncrp = 0u32;
        if DwmGetWindowAttribute(
            guard.hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&raw mut ncrp).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
        {
            assert_eq!(ncrp, 1);
        }
    }
}
