//! 跨游戏任务准入、单调时钟、取消与停机排空。
//!
//! 使用 [`AutomationRunSlot`] 创建一组共享准入状态，由 [`ReadinessChecker`] 签发运行令牌。
//! 同一组的交互槽和后台表由主槽取得。关窗或更新时，从同组 [`DrainGate`] 发起不可逆的排空。

mod cancel;
mod clock;
mod readiness;
mod shutdown;
mod slot;

pub use cancel::{CancelSource, CancelToken};
pub use clock::{Clock, MonotonicClock, SystemClock, VirtualClock};
pub use readiness::{
    ReadinessCheckItem, ReadinessCheckStatus, ReadinessChecker, ReadinessDecision,
    ReadinessRejection,
};
pub use shutdown::{
    DrainContext, DrainGate, DrainOutcome, FlushHook, FlushOutcome, NeutralOperation,
    NeutralReceipt, StopOutcome, StopPlan,
};
pub use slot::{
    AdmissionError, AutomationRunSlot, BackgroundJobRegistry, InteractivePermit,
    InteractiveToolSlot, JobId, JobPermit, JobProgress, JobSnapshot, ReadOnlyTool, RunPermit,
    StopTicket,
};

/// 主槽的状态。取消或失败进入 `Stopping`，完成有界排空后回到 `Idle`。
/// `Stopping` 期间的重复停止共享排空结果，不能启动下一次运行。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum RunSlotState {
    /// 当前无自动化会话。
    #[default]
    Idle,
    /// 已签发令牌，正在初始化运行。
    Preparing,
    /// 初始化成功，任务正在运行。
    Running,
    /// 已请求停止，正在等待归中和待写数据收尾。
    Stopping,
}

/// 既有网关的二态预检契约。详细检查结果可投影到此类型。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ReadinessStatus {
    /// 此项不阻塞启动。
    Ok,
    /// 必需条件缺失，阻塞启动。
    Blocked,
}

/// 给既有网关使用的预检结果。完整状态、标签与修复建议见 [`ReadinessCheckItem`]。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ReadinessItem {
    /// 预检器定义的机器可读标识。
    pub code: String,
    /// 用于准入的二态结果。
    pub status: ReadinessStatus,
    /// 当前状态或失败原因的说明。
    pub message: String,
}

/// 某项资源排空失败的结构化原因，适用于归中、落盘和任务退出等阶段。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct DrainFailure {
    /// 出错的资源或钩子标识。
    pub resource: String,
    /// 稳定错误码。内置超时使用 `timed_out`。
    pub code: String,
    /// 调用者可展示或记录的失败原因。
    pub message: String,
}

impl DrainFailure {
    /// 记录指定资源、错误码和可读失败原因。
    pub fn new(
        resource: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            resource: resource.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

/// 最终排空报告。超时或部分失败仍产生报告，并记录尚未完成的资源。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct DrainReport {
    /// 排空涉及的运行编号。无自动化会话时为空字符串。
    pub run_id: String,
    /// 是否有操作在真实单调时钟截止时间前未完成。
    pub timed_out: bool,
    /// 每个出错或尚未完成的资源与对应原因。
    pub failures: Vec<DrainFailure>,
}

#[cfg(test)]
mod tests;
