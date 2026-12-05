//! Windows Tauri 宿主及其服务挂载点。

#[cfg(windows)]
pub mod host;

#[cfg(windows)]
use std::sync::{Arc, Mutex};
#[cfg(all(windows, debug_assertions))]
use tauri::menu::MenuBuilder;
#[cfg(windows)]
use tauri::{Manager, RunEvent, Wry};

/// 启动 Windows 宿主、内置 React 页面及正式核心网关。
#[cfg(windows)]
pub fn run(context: tauri::Context<Wry>) -> tauri::Result<()> {
    run_with_setup(context, |app| {
        use host::{
            gateway_ports::WindowsGatewayPorts, host_commands::HostState, protocol::ProtocolState,
            startup::StartupOptions,
        };
        let startup = StartupOptions::from_process()?;
        let data_root = startup.data_root(&app.path().app_data_dir()?);
        let resources = app.path().resource_dir().ok();
        let mut options = startup.gateway_options(data_root.clone(), resources.as_deref())?;
        options.host = Arc::new(WindowsGatewayPorts::new(app.handle().clone()));
        let gateway = Arc::new(bdsp_core_gateway::CoreGateway::new(options)?);
        let host = app.state::<HostState>();
        host.configure(app.handle(), data_root)?;
        host.attach_gateway(gateway.clone());
        host.forward_events(app.handle().clone(), &gateway)?;
        app.manage(ProtocolState::from_gateway(gateway));
        Ok(())
    })
}

/// 在创建主窗口前调用 `setup`。回调可挂载 `HostState` 中的核心及 `ProtocolState`。
/// 回调失败会中止启动。未挂载协议时使用旧 `SeedStore` 和空采集会话。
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
            setup(app)?;
            if let Some(coordinator) = app.try_state::<host::updater::UpdateCoordinator>() {
                app.state::<host_commands::HostState>()
                    .attach_updater(coordinator.inner().clone());
            }
            if app.try_state::<protocol::ProtocolState>().is_none() {
                let seed_store =
                    Arc::new(Mutex::new(bdsp_config_store::seed_config::SeedStore::new(
                        app.path().app_data_dir()?,
                        None,
                    )));
                app.manage(protocol::ProtocolState::empty(seed_store.clone())?);
                app.manage(seed_store);
                app.manage(host::demo::Enabled);
            }
            #[cfg(debug_assertions)]
            app.handle().set_menu(
                MenuBuilder::new(app)
                    .text("host-preview", "打开预览")
                    .text("host-pad", "打开手柄")
                    .text("host-close-pad", "关闭手柄")
                    .build()?,
            )?;
            windows::Windows::create_main(app.handle())?;
            app.state::<host_commands::HostState>()
                .apply_saved_zoom(app.handle())?;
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
        RunEvent::Exit => app.state::<host_commands::HostState>().teardown(),
        _ => {}
    });
    Ok(())
}
