//! 系统 Toast 与无界面宿主的通知适配器。

use notifier::{NotificationError, TerminalEvent, ToastSink};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_notification::Notification;

/// 将已提交的运行终态投递给 Windows 系统通知。
/// 无界面宿主可选择 [`Self::headless`]，显式丢弃本地通知。
pub struct WindowsToastSink<R: Runtime = tauri::Wry> {
    app: Option<AppHandle<R>>,
}

impl<R: Runtime> WindowsToastSink<R> {
    /// 绑定安装了 Tauri 通知插件的应用。插件未注册时，投递会返回脱敏错误。
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app: Some(app) }
    }

    /// 构造无界面接收端。`show` 成功返回，且不会启动系统通知或事件循环。
    pub fn headless() -> Self {
        Self { app: None }
    }
}

impl<R: Runtime> ToastSink for WindowsToastSink<R> {
    fn show(&self, event: &TerminalEvent) -> Result<(), NotificationError> {
        let Some(app) = &self.app else {
            return Ok(());
        };
        let notification = app.try_state::<Notification<R>>().ok_or_else(|| {
            NotificationError::new("toast_unavailable", "宿主未注册系统通知插件。")
        })?;
        notification
            .builder()
            .title(&event.title)
            .body(&event.detail)
            .show()
            .map_err(|_| NotificationError::new("toast_show", "无法提交系统通知。"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notifier::TerminalStatus;

    #[test]
    fn headless_sink_accepts_terminal_event_without_a_runtime() {
        let sink = WindowsToastSink::<tauri::Wry>::headless();
        let event = TerminalEvent {
            run_id: "test-run".into(),
            status: TerminalStatus::Completed,
            code: "done".into(),
            title: "运行完成".into(),
            detail: "终态详情".into(),
        };
        sink.show(&event).unwrap();
    }
}
