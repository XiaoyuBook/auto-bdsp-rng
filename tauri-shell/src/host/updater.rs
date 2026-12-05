//! 更新排空和原生系统桥接。下载与校验由发行包接入层负责。

use arbiter::{DrainContext, DrainGate, DrainOutcome, FlushHook, NeutralOperation, NeutralReceipt};
use bdsp_core_gateway::GatewayError;
use serde_json::{Value, json};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tauri::{AppHandle, Manager, Runtime, Url, WebviewWindow, async_runtime::channel};
use tauri_plugin_clipboard_manager::Clipboard;
use tauri_plugin_dialog::{Dialog, FileDialogBuilder};
use tauri_plugin_opener::Opener;

pub(crate) const UPDATE_UNAVAILABLE: &str = "此 Tauri 构建尚未配置经签名的更新源，请前往发行页。";

/// 更新 IPC 的展示状态。发行包接入前，安装请求返回明确错误，不触发排空。
#[derive(Default)]
pub(crate) struct UpdateState {
    error: Mutex<Option<&'static str>>,
    coordinator: OnceLock<UpdateCoordinator>,
}

impl UpdateState {
    pub(crate) fn attach(&self, coordinator: UpdateCoordinator) {
        let _ = self.coordinator.set(coordinator);
    }

    pub(crate) fn status(&self) -> Value {
        if self.is_installing() {
            json!({"phase": "installing"})
        } else if let Some(message) = *self.error.lock().unwrap() {
            json!({"phase": "error", "message": message})
        } else {
            json!({"phase": "idle"})
        }
    }

    pub(crate) fn is_installing(&self) -> bool {
        self.coordinator
            .get()
            .is_some_and(|coordinator| coordinator.active.load(Ordering::Acquire))
    }

    pub(crate) fn unavailable(&self) -> GatewayError {
        *self.error.lock().unwrap() = Some(UPDATE_UNAVAILABLE);
        GatewayError::coded("UPDATE_UNAVAILABLE", UPDATE_UNAVAILABLE)
    }
}

/// 当前连接的归中计划及其预期连接代数。
/// 调用方应在更新期间禁止重新连接及手动启用，并在操作内按截止时间释放当前租约或封住手动输出。
pub struct UpdateNeutral {
    generation: u64,
    operation: NeutralOperation,
}

impl UpdateNeutral {
    /// `connection_generation` 为当前连接代数。`run` 从工作线程发起有界归中并返回该次真实 I/O 回执。
    /// 若排空门已有同代会话归中操作，它会等待已有操作并直接复用结果。
    pub fn new(
        connection_generation: u64,
        run: impl FnOnce(DrainContext) -> NeutralReceipt + Send + 'static,
    ) -> Self {
        Self {
            generation: connection_generation,
            operation: NeutralOperation::new(connection_generation, run),
        }
    }
}

/// 安装或重启被拒绝的阶段及原因。
#[derive(Debug)]
pub enum UpdateError {
    /// 此协调器已经领取过一次更新权限，包含仍在进行的调用。
    AlreadyClaimed,
    /// 应用已有其它停机流程负责排空。
    AlreadyDraining,
    /// 排空的单调时钟截止时间已到。
    DeadlineElapsed,
    /// 至少一项任务退出、归中或落盘失败。保留结构化报告供调用方显示。
    DrainBlocked(Arc<DrainOutcome>),
    /// 未收到指定连接的成功归中回执。
    MissingNeutralReceipt {
        /// 安装前应完成归中的连接代数。
        connection_generation: u64,
    },
    /// 安装回调失败，未调用重启回调。
    Install(String),
    /// 安装成功后的重启回调失败。
    Restart(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyClaimed => formatter.write_str("此进程已经请求安装更新。"),
            Self::AlreadyDraining => formatter.write_str("应用正在执行其他停机流程。"),
            Self::DeadlineElapsed => formatter.write_str("安装更新前的排空已超时。"),
            Self::DrainBlocked(outcome) => {
                if outcome.report.timed_out {
                    formatter.write_str("安装更新前的排空已超时。")?;
                } else {
                    formatter.write_str("安装更新前的排空失败。")?;
                }
                for failure in &outcome.report.failures {
                    write!(formatter, " {}（{}）", failure.message, failure.resource)?;
                }
                Ok(())
            }
            Self::MissingNeutralReceipt {
                connection_generation,
            } => write!(
                formatter,
                "未取得连接代数 {connection_generation} 的归中回执。"
            ),
            Self::Install(error) => write!(formatter, "安装更新失败。{error}"),
            Self::Restart(error) => write!(formatter, "请求重启失败。{error}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// 同组任务和手柄归中完成后，在本进程内执行一次安装和重启。
/// `clone` 共享安装权。排空门一旦封闭便不可重新开放，安装失败后也需重新启动应用以恢复准入。
#[derive(Clone)]
pub struct UpdateCoordinator {
    gate: DrainGate,
    claimed: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}

impl UpdateCoordinator {
    /// 使用应用实际任务槽的排空门构造协调器。全应用应共用同一个实例或其克隆。
    pub fn new(gate: DrainGate) -> Self {
        Self {
            gate,
            claimed: Arc::new(AtomicBool::new(false)),
            active: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 从工作线程调用。`deadline` 是排空的绝对单调时钟截止时间。
    /// 有连接时须提供 `current_neutral`，无连接时可传 `None`。`flush` 用于提交待写数据。
    /// 排空成功后持有唯一执行权，调用经过校验的更新安装回调。仅在安装成功时请求重启。
    /// 回调的错误将返回调用方，排空截止时间只约束安装前的阶段。
    pub fn install_and_restart(
        &self,
        deadline: Instant,
        current_neutral: Option<UpdateNeutral>,
        mut flush: Vec<FlushHook>,
        install: impl FnOnce() -> Result<(), String>,
        restart: impl FnOnce() -> Result<(), String>,
    ) -> Result<Arc<DrainOutcome>, UpdateError> {
        if Instant::now() >= deadline {
            return Err(UpdateError::DeadlineElapsed);
        }
        if self.claimed.swap(true, Ordering::Relaxed) {
            return Err(UpdateError::AlreadyClaimed);
        }
        let _active = InstallActivity::start(&self.active);
        if self.gate.is_closed() {
            return Err(UpdateError::AlreadyDraining);
        }
        let (expected_generation, neutral) = current_neutral
            .map(|current| (Some(current.generation), Some(current.operation)))
            .unwrap_or_default();

        // 关窗可在检查后抢先封门。排空门会丢弃后续计划并返回缓存，故用本次钩子的执行标记确认归属。
        let accepted = Arc::new(AtomicBool::new(false));
        let marker = Arc::clone(&accepted);
        flush.push(FlushHook::new("update_admission", move |_| {
            marker.store(true, Ordering::Release);
            Ok(())
        }));
        let outcome = self.gate.drain(deadline, neutral, flush);
        if outcome.report.timed_out || !outcome.report.failures.is_empty() {
            return Err(UpdateError::DrainBlocked(outcome));
        }
        if !accepted.load(Ordering::Acquire) {
            return Err(UpdateError::AlreadyDraining);
        }
        if let Some(expected) = expected_generation
            && !matches!(
                &outcome.neutral,
                Some(NeutralReceipt::SerialWrite { connection_generation })
                    | Some(NeutralReceipt::DeviceAck { connection_generation })
                    if *connection_generation == expected
            )
        {
            return Err(UpdateError::MissingNeutralReceipt {
                connection_generation: expected,
            });
        }
        if Instant::now() >= deadline {
            return Err(UpdateError::DeadlineElapsed);
        }
        install().map_err(UpdateError::Install)?;
        restart().map_err(UpdateError::Restart)?;
        Ok(outcome)
    }

    /// 执行安装并安排 Tauri 进程重启。排空或安装失败时由调用方显示错误并保留宿主。
    /// 从工作线程调用。参数和截止时间同 [`Self::install_and_restart`]。
    pub fn install_and_relaunch<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        deadline: Instant,
        current_neutral: Option<UpdateNeutral>,
        flush: Vec<FlushHook>,
        install: impl FnOnce() -> Result<(), String>,
    ) -> Result<Arc<DrainOutcome>, UpdateError> {
        self.install_and_restart(deadline, current_neutral, flush, install, || {
            app.request_restart();
            Ok(())
        })
    }
}

struct InstallActivity<'a>(&'a AtomicBool);

impl<'a> InstallActivity<'a> {
    fn start(active: &'a AtomicBool) -> Self {
        active.store(true, Ordering::Release);
        Self(active)
    }
}

impl Drop for InstallActivity<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 在默认浏览器打开绝对 HTTP(S) URL。控制字符、凭据和非网页协议均被拒绝。
pub fn open_url<R: Runtime>(app: &AppHandle<R>, url: &str) -> Result<(), String> {
    let url = web_url(url)?;
    app.try_state::<Opener<R>>()
        .ok_or_else(|| "宿主未注册外部打开插件。".to_owned())?
        .open_url(url.as_str(), None::<&str>)
        .map_err(|error| error.to_string())
}

fn web_url(value: &str) -> Result<Url, String> {
    if !value.chars().any(char::is_control)
        && let Ok(url) = Url::parse(value)
        && matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
    {
        return Ok(url);
    }
    Err("仅可打开不含凭据的 HTTP 或 HTTPS 链接。".to_owned())
}

/// 在资源管理器打开宿主解析出的绝对目录。无效路径或系统拒绝打开时返回错误。
pub fn open_folder<R: Runtime>(app: &AppHandle<R>, path: &Path) -> Result<(), String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("待打开路径必须为存在的绝对目录。".to_owned());
    }
    let path = path
        .to_str()
        .ok_or_else(|| "待打开目录无法转换为 Unicode 文本。".to_owned())?;
    app.try_state::<Opener<R>>()
        .ok_or_else(|| "宿主未注册外部打开插件。".to_owned())?
        .open_path(path, None::<&str>)
        .map_err(|error| error.to_string())
}

/// 用 `text` 覆盖系统剪贴板文本。会话无可用剪贴板或写入失败时返回错误。
pub fn write_clipboard<R: Runtime>(app: &AppHandle<R>, text: &str) -> Result<(), String> {
    app.try_state::<Clipboard<R>>()
        .ok_or_else(|| "宿主未注册系统剪贴板插件。".to_owned())?
        .write_text(text)
        .map_err(|error| error.to_string())
}

/// 显示父窗所属的原生单文件选择框。可指定初始目录与 `(显示名, 扩展名列表)`。
/// 扩展名不含点。关闭或取消返回 `Ok(None)`，选中返回本地路径。
pub async fn pick_file<R: Runtime>(
    window: &WebviewWindow<R>,
    directory: Option<&Path>,
    filter: Option<(&str, &[&str])>,
) -> Result<Option<PathBuf>, String> {
    let dialog = file_dialog(window, directory, filter)?;
    let (sender, mut receiver) = channel(1);
    dialog.pick_file(move |path| {
        let _ = sender.try_send(path);
    });
    receiver
        .recv()
        .await
        .ok_or_else(|| "未收到原生打开文件框的结果。".to_owned())?
        .map(|path| path.into_path().map_err(|error| error.to_string()))
        .transpose()
}

/// 显示父窗所属的原生保存路径框。`file_name` 为建议文件名，可另指定初始目录与扩展名过滤。
/// 关闭或取消返回 `Ok(None)`，选中返回本地路径，文件写入由调用方负责。
pub async fn pick_save_path<R: Runtime>(
    window: &WebviewWindow<R>,
    directory: Option<&Path>,
    file_name: Option<&str>,
    filter: Option<(&str, &[&str])>,
) -> Result<Option<PathBuf>, String> {
    let mut dialog = file_dialog(window, directory, filter)?;
    if let Some(name) = file_name {
        dialog = dialog.set_file_name(name);
    }
    let (sender, mut receiver) = channel(1);
    dialog.save_file(move |path| {
        let _ = sender.try_send(path);
    });
    receiver
        .recv()
        .await
        .ok_or_else(|| "未收到原生保存文件框的结果。".to_owned())?
        .map(|path| path.into_path().map_err(|error| error.to_string()))
        .transpose()
}

fn file_dialog<R: Runtime>(
    window: &WebviewWindow<R>,
    directory: Option<&Path>,
    filter: Option<(&str, &[&str])>,
) -> Result<FileDialogBuilder<R>, String> {
    let mut dialog = window
        .try_state::<Dialog<R>>()
        .ok_or_else(|| "宿主未注册原生文件对话框插件。".to_owned())?
        .file()
        .set_parent(window);
    if let Some(directory) = directory {
        dialog = dialog.set_directory(directory);
    }
    if let Some((name, extensions)) = filter {
        dialog = dialog.add_filter(name, extensions);
    }
    Ok(dialog)
}

#[cfg(test)]
mod tests {
    use super::web_url;

    #[test]
    fn web_links_accept_only_http_urls_without_credentials() {
        assert!(web_url("https://example.org/中文 文档").is_ok());
        for input in [
            "file:///C:/Windows",
            "javascript:alert(1)",
            "ms-settings:about",
            "../index.html",
            "https://name:secret@example.org/",
            "https://example.org/\npath",
        ] {
            assert!(web_url(input).is_err(), "{input:?}");
        }
    }
}
