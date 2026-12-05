//! 运行终态通知边界及宿主能力的窄接口。

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum TerminalStatus {
    Completed,
    Failed,
    Stopped,
}

/// 已提交到上游的运行终态。`code` 由调用方定义，适配器不解释业务原因。
/// 整次运行用唯一 `run_id` 去重。通知失败不得改变或重复发布运行终态。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct TerminalEvent {
    pub run_id: String,
    pub status: TerminalStatus,
    pub code: String,
    pub title: String,
    pub detail: String,
}

/// 宿主原生通知输出端。实现可以切换到专用线程。
pub trait ToastSink: Send + Sync {
    /// 提交通知。`Ok(())` 表示宿主接受投递。失败由旁路调用方记录，不阻塞停机。
    fn show(&self, event: &TerminalEvent) -> Result<(), NotificationError>;
}

/// 宿主的凭据加密边界。密文由调用方保存到持久化存储。
pub trait SecretCipher: Send + Sync {
    /// 编码明文字节。不同调用可以返回不同密文。错误消息不得包含凭据。
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError>;

    /// 恢复之前保存的凭据字节。篡改或作用域不匹配时失败，不返回部分明文。
    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationError {
    pub code: String,
    pub message: String,
}
