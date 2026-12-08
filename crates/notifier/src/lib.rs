//! 跨应用运行终态通知。自动化提交终态后可向独立工作线程投递通知。

mod dispatcher;
mod qq;
mod qq_binding;
mod qq_settings;
mod qq_socket;
mod sinks;

pub use dispatcher::{
    DispatchOutcome, DispatchReceipt, DispatchSettings, NotificationDispatcher, NotificationReport,
};
pub use qq::{
    DeliveryState, ImageFormat, MAX_IMAGE_BYTES, NotificationImage, ProtectedAppSecret, QqClient,
    QqSettings, QqTarget, QqTargetReport,
};
pub use qq_binding::{QqBinding, QqBindingSnapshot, QqBindingStatus};
pub use qq_settings::QqStoredSettings;
pub use sinks::{MemorySecretCipher, MemoryToastSink, NoopToastSink};

/// 已由业务提交的运行结果。自定义状态的业务名称通过 [`TerminalEvent::code`] 传递。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum TerminalStatus {
    /// 运行正常完成。
    Completed,
    /// 运行因调用方的保护条件而结束。
    ProtectedStop,
    /// 运行因错误结束。
    Failed,
    /// 运行应操作请求结束。
    Stopped,
    /// 运行因调用方定义的终态结束。
    Custom,
}

/// 已提交到上游的运行终态。`code` 由调用方定义，适配器不解释业务原因。
/// 整次运行用唯一 `run_id` 去重。通知失败不得改变或重复发布运行终态。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct TerminalEvent {
    /// 本次运行的唯一标识，在这次运行的所有终态投递中保持一致。
    pub run_id: String,
    /// 业务已提交的终态。
    pub status: TerminalStatus,
    /// 调用方负责定义的结果码或自定义终态名称。
    pub code: String,
    /// 面向接收方的通知标题。
    pub title: String,
    /// 面向接收方的结果详情，请勿放入任何凭据。
    pub detail: String,
}

/// 宿主原生通知输出端。工作线程调用此接口，宿主有线程要求时应向其事件循环转发。
pub trait ToastSink: Send + Sync {
    /// 提交通知。`Ok(())` 表示宿主接受投递。失败由通知工作线程记录。
    fn show(&self, event: &TerminalEvent) -> Result<(), NotificationError>;
}

/// 宿主的凭据加密边界。宿主负责密文持久化、密钥管理和用户作用域。
pub trait SecretCipher: Send + Sync {
    /// 编码明文字节。不同调用可以返回不同密文。错误消息不得包含凭据。
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError>;

    /// 恢复之前保存的凭据字节。篡改或作用域不匹配时失败，不返回部分明文。
    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError>;

    /// 保护完整的明文字节，返回可由宿主持久化的密文。默认转发到原有 `encrypt` 实现。
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        self.encrypt(plaintext)
    }

    /// 恢复先前保护的凭据。默认转发到原有 `decrypt` 实现，失败不返回部分明文。
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        self.decrypt(ciphertext)
    }
}

/// 通知旁路错误，适合显示和记录。不得携带凭据、令牌或响应原文。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct NotificationError {
    /// 稳定的机器可读错误码。
    pub code: String,
    /// 脱敏的中文错误说明。
    pub message: String,
}

impl NotificationError {
    /// 以脱敏文本构造通知错误。
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for NotificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for NotificationError {}
