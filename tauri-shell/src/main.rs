#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> tauri::Result<()> {
    tauri_shell::run(tauri::generate_context!())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("此 Tauri 宿主需要 Windows 和 WebView2。");
}
