//! Windows Tauri 宿主及其服务挂载点。

#[cfg(windows)]
pub mod host;

#[cfg(windows)]
use std::sync::{Arc, Mutex};
#[cfg(all(windows, debug_assertions))]
use tauri::menu::MenuBuilder;
#[cfg(windows)]
use tauri::{Manager, RunEvent, Wry};

/// 从 Tauri 配置启动 Windows 宿主。独立启动时提供预览与浮窗基础功能。
#[cfg(windows)]
pub fn run(context: tauri::Context<Wry>) -> tauri::Result<()> {
    run_with_setup(context, |app| {
        app.manage(host::demo::Enabled);
        Ok(())
    })
}

/// 在创建主窗口前调用 `setup`。该回调可取得宿主的 `HostState`、`ProtocolState`
/// 和 `Arc<Mutex<SeedStore>>`，并挂载实际业务服务。回调失败会中止启动。
#[cfg(windows)]
pub fn run_with_setup(
    context: tauri::Context<Wry>,
    setup: impl FnOnce(&mut tauri::App<Wry>) -> Result<(), Box<dyn std::error::Error>> + Send + 'static,
) -> tauri::Result<()> {
    use host::{host_commands, protocol, windows};
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .manage(host_commands::HostState::default())
        .invoke_handler(tauri::generate_handler![
            host_commands::host_request,
            host_commands::host_input,
            host_commands::host_snapshot,
        ])
        .setup(move |app| {
            let seed_store = Arc::new(Mutex::new(bdsp_config_store::seed_config::SeedStore::new(
                app.path().app_data_dir()?,
                None,
            )));
            app.manage(protocol::ProtocolState::empty(seed_store.clone())?);
            app.manage(seed_store);
            setup(app)?;
            #[cfg(debug_assertions)]
            app.handle().set_menu(
                MenuBuilder::new(app)
                    .text("host-preview", "打开预览")
                    .text("host-pad", "打开手柄")
                    .text("host-close-pad", "关闭手柄")
                    .build()?,
            )?;
            windows::Windows::create_main(app.handle())?;
            Ok(())
        })
        .on_window_event(windows::handle_event)
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started)
                && let Some(host) = webview.try_state::<host_commands::HostState>()
            {
                host.reset_editor(webview.label());
            }
        })
        .on_menu_event(|app, event| {
            let host = app.state::<host_commands::HostState>();
            match event.id().as_ref() {
                "host-preview" => {
                    let _ = host.show_preview(app);
                }
                "host-pad" => {
                    let _ = host.open_pad(app);
                }
                "host-close-pad" => host.close_pad(app),
                _ => {}
            }
        });
    let app = protocol::register_managed(builder).build(context)?;
    app.run(|app, event| match event {
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            api.prevent_exit();
            app.state::<host_commands::HostState>().request_exit(app);
        }
        RunEvent::Exit => app.state::<host_commands::HostState>().teardown_keyboard(),
        _ => {}
    });
    Ok(())
}
