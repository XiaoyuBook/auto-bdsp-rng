//! 任务准入、单调时钟、取消与停机排空契约。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

/// 进程共享的单调时钟。返回自同一个原点起算的整数毫秒。
/// 同毫秒允许重复返回同一值。不同原点的结果不能直接比较。
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// 调用方建立一次并在各线程共享，确保帧、输入与定拍相对同一原点。
#[derive(Clone, Debug)]
pub struct MonotonicClock {
    origin: Instant,
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.origin
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }
}

/// 由离线回放显式推进的时钟。初始值为 `0 ms`，读取不会推进时间。
#[derive(Debug, Default)]
pub struct VirtualClock(AtomicU64);

impl VirtualClock {
    /// 将时钟推进到 `target_ms` 毫秒。相同值返回 `true`，尝试回拨返回 `false`。
    pub fn advance_to(&self, target_ms: u64) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (target_ms >= current).then_some(target_ms)
            })
            .is_ok()
    }
}

impl Clock for VirtualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// 一个运行或后台任务的协作取消信号。克隆共享取消状态，新运行创建新令牌。
/// 此信号不会中断阻塞 I/O。调用方在等待及不可逆输出前检查并有界收尾。
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// 首次取消返回 `true`。重复取消返回 `false`，状态不可复位。
    pub fn cancel(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// 独占槽先预检再运行。取消或失败进入 `Stopping`，完成有界排空后回到 `Idle`。
/// `Stopping` 期间的重复停止共享排空结果，不能启动下一次运行。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum RunSlotState {
    #[default]
    Idle,
    Preparing,
    Running,
    Stopping,
}

/// 一次只读预检的结果。仅当所有适用项为 `Ok` 时才允许尝试原子签发运行资格。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ReadinessStatus {
    Ok,
    Blocked,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ReadinessItem {
    /// 预检器定义的机器可读标识。
    pub code: String,
    pub status: ReadinessStatus,
    pub message: String,
}

/// 某资源排空失败的结构化原因。归中回执由手柄适配器保留并关联，不在此处推断成功。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct DrainFailure {
    pub resource: String,
    pub code: String,
    pub message: String,
}

/// 一个运行的最终排空结果。超时或部分失败仍产生报告，并记录尚未完成的资源。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct DrainReport {
    pub run_id: String,
    pub timed_out: bool,
    pub failures: Vec<DrainFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_clock_does_not_rewind() {
        let clock = VirtualClock::default();
        assert!(clock.advance_to(100));
        assert!(clock.advance_to(100));
        assert!(!clock.advance_to(99));
        assert_eq!(clock.now_ms(), 100);
    }

    #[test]
    fn cancellation_is_shared_only_by_clones() {
        let token = CancelToken::default();
        let clone = token.clone();
        assert!(clone.cancel());
        assert!(token.is_cancelled());
        assert!(!token.cancel());
        assert!(!CancelToken::default().is_cancelled());
    }
}
