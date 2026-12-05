#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> tauri::Result<()> {
    // 后续由宿主工作包接入 React、预览协议和原生输入。
    tauri::Builder::default().run(tauri::generate_context!())
}
