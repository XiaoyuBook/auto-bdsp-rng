//! Windows Tauri 宿主及其服务挂载点。

#[cfg(windows)]
pub mod host;

#[cfg(windows)]
use std::sync::{Arc, Mutex};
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
        // SPEC-09/9C：网关读取首份配置前取得目录独占权，关窗排空失败时也必须继续持有。
        let (mut options, data_lock) =
            startup.gateway_options(data_root.clone(), resources.as_deref())?;
        options.host = Arc::new(WindowsGatewayPorts::new(app.handle().clone()));
        let gateway = Arc::new(bdsp_core_gateway::CoreGateway::new(options)?);
        let host = app.state::<HostState>();
        host.configure(app.handle(), data_root)?;
        host.attach_gateway(gateway.clone());
        host.forward_events(app.handle().clone(), &gateway)?;
        app.manage(ProtocolState::from_gateway(gateway));
        app.manage(data_lock);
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
    use host::{host_commands, protocol, startup::DataRootError, windows};
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .manage(host_commands::HostState::default())
        .invoke_handler(tauri::generate_handler![
            host_commands::host_request,
            host_commands::host_input,
            host_commands::host_pad_capture_state,
            host_commands::host_snapshot,
        ])
        .setup(move |app| {
            app.wry_plugin(host::device_keyboard::DeviceKeyboard::new(
                app.handle().clone(),
            ));
            if let Err(error) = setup(app) {
                // SPEC-9C：只拦截数据目录错误，不进入演示分支，也不在事件循环线程阻塞等待提示框。
                let error = error.downcast::<DataRootError>()?;
                let handle = app.handle().clone();
                error.show(
                    |text, closed| {
                        app.dialog()
                            .message(text)
                            .title("Auto BDSP RNG 无法启动")
                            .kind(MessageDialogKind::Error)
                            .show(closed);
                    },
                    move |code| handle.exit(code),
                );
                return Ok(());
            }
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
            windows::Windows::create_main(app.handle())?;
            app.state::<host_commands::HostState>()
                .apply_saved_zoom(app.handle())?;
            Ok(())
        })
        .on_window_event(windows::handle_event);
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
