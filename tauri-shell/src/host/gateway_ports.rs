//! 核心网关使用的 Windows 系统端口。

use std::{path::PathBuf, sync::Arc};

use bdsp_core_gateway::{GatewayError, GatewayHostPorts};
use notifier::{SecretCipher, TerminalEvent, ToastSink};
use tauri::{AppHandle, Manager, async_runtime};

use super::{
    dpapi::DpapiCipher, host_commands::HostState, toast::WindowsToastSink, updater, windows::MAIN,
};

pub(crate) struct WindowsGatewayPorts {
    app: AppHandle,
    cipher: Arc<DpapiCipher>,
    toast: WindowsToastSink,
}

impl WindowsGatewayPorts {
    pub(crate) fn new(app: AppHandle) -> Self {
        Self {
            toast: WindowsToastSink::new(app.clone()),
            app,
            cipher: Arc::new(DpapiCipher),
        }
    }
}

impl GatewayHostPorts for WindowsGatewayPorts {
    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.cipher.clone()
    }

    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
        // 剪贴板插件在 Windows 使用 Unicode 文本，并负责关闭剪贴板锁。
        updater::write_clipboard(&self.app, text).map_err(GatewayError::new)
    }

    fn toast(&self, event: &TerminalEvent) -> Result<(), GatewayError> {
        self.toast.show(event).map_err(GatewayError::from_error)
    }

    fn save_path(&self, suggested_name: &str) -> Result<Option<PathBuf>, GatewayError> {
        let window = self
            .app
            .get_webview_window(MAIN)
            .ok_or_else(|| GatewayError::new("主窗口已经关闭，无法选择保存路径。"))?;
        let host = self.app.state::<HostState>();
        let _modal = host.block_modal();
        // 网关从工作线程调用，插件把对话框调度到窗口线程。取消时守卫同样解除抑制。
        async_runtime::block_on(updater::pick_save_path(
            &window,
            None,
            Some(suggested_name),
            None,
        ))
        .map_err(GatewayError::new)
    }

    fn takeover(&self) -> Result<(), GatewayError> {
        self.app.state::<HostState>().standby_keyboard(&self.app)
    }
}
