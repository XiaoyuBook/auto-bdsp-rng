use std::{
    collections::{HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    DeliveryState, NotificationError, NotificationImage, QqClient, QqTargetReport, TerminalEvent,
    TerminalStatus, ToastSink,
};

const RETAINED_REPORTS: usize = 100;

/// 通知工作线程配置。此过滤器作用于本地通知及 QQ 自动通知，手动测试独立调用客户端。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DispatchSettings {
    /// 待处理通知上限，单位为事件数。默认 20，不含当前正在执行的一项，必须大于零。
    pub queue_capacity: usize,
    /// 是否通知正常结束，默认开启。
    pub on_completed: bool,
    /// 是否通知保护终止，默认开启。
    pub on_protected_stop: bool,
    /// 是否通知异常终止，默认开启。
    pub on_failed: bool,
    /// 是否通知手动停止，默认关闭。
    pub on_stopped: bool,
    /// 是否通知自定义终态，默认开启。
    pub on_custom: bool,
}

impl Default for DispatchSettings {
    fn default() -> Self {
        Self {
            queue_capacity: 20,
            on_completed: true,
            on_protected_stop: true,
            on_failed: true,
            on_stopped: false,
            on_custom: true,
        }
    }
}

impl DispatchSettings {
    fn accepts(self, status: TerminalStatus) -> bool {
        match status {
            TerminalStatus::Completed => self.on_completed,
            TerminalStatus::ProtectedStop => self.on_protected_stop,
            TerminalStatus::Failed => self.on_failed,
            TerminalStatus::Stopped => self.on_stopped,
            TerminalStatus::Custom => self.on_custom,
        }
    }
}

/// 通知工作线程为一次投递写入的结构化记录，与业务状态独立。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct NotificationReport {
    /// 已提交终态对应的运行标识。
    pub run_id: String,
    /// 投递时观察到的终态。
    pub status: TerminalStatus,
    /// 本地通知结果。未注入本地通知端时为 `NotAttempted`。
    pub toast: DeliveryState,
    /// 已启用 QQ 目标的结果，按私聊、群聊顺序排列。
    pub qq_targets: Vec<QqTargetReport>,
    /// 无法开始按目标投递的原因，例如所有接收方都未启用。
    pub qq_error: Option<NotificationError>,
}

/// 向通知旁路投递后的立即结果。通知发送错误由收据和报告提供。
#[derive(Debug)]
pub enum DispatchOutcome {
    /// 工作队列接受。可丢弃收据，工作线程仍继续发送和记录。
    Queued(DispatchReceipt),
    /// 相同运行在本派发器生命周期内已成功入队。
    Duplicate,
    /// 当前终态未开启通知，或未配置任何渠道。
    Filtered,
    /// 运行标识为空，无法进行终态去重。
    InvalidRunId,
    /// 队列已满，本次事件被丢弃，运行标识仍可由调用方重新投递。
    QueueFull,
    /// 工作线程不可用，本次事件未入队。
    Closed,
}

/// 等待单条通知记录的可选收据。适合后台诊断与测试，请勿在停机路径等待。
#[derive(Debug)]
pub struct DispatchReceipt(Receiver<NotificationReport>);

impl DispatchReceipt {
    /// 在给定时限内读取一次最终报告。超时可再次读取，工作线程退出或报告已读时返回断开。
    pub fn wait(&self, timeout: Duration) -> Result<NotificationReport, RecvTimeoutError> {
        self.0.recv_timeout(timeout)
    }
}

/// 跨应用的异步通知入口。请在上游提交终态后调用 [`Self::dispatch`]。
/// 生命周期内按运行标识保留去重记录。各渠道结果不写回上游，也不会触发自动重投。
pub struct NotificationDispatcher {
    queue: SyncSender<Pending>,
    seen: Mutex<HashSet<String>>,
    recent: Arc<Mutex<VecDeque<NotificationReport>>>,
    settings: DispatchSettings,
    enabled: bool,
}

struct Pending {
    event: TerminalEvent,
    image: Option<NotificationImage>,
    result: SyncSender<NotificationReport>,
}

impl NotificationDispatcher {
    /// 启动单个通知工作线程。`None` 表示关闭对应渠道。零容量或线程创建失败时返回错误。
    /// 派发器析构后，工作线程异步处理已入队事件并退出，析构不等待网络。
    pub fn new(
        settings: DispatchSettings,
        toast: Option<Arc<dyn ToastSink>>,
        qq: Option<Arc<QqClient>>,
    ) -> Result<Self, NotificationError> {
        if settings.queue_capacity == 0 {
            return Err(NotificationError::new(
                "notify_queue_capacity",
                "通知队列容量必须大于零。",
            ));
        }
        let enabled = toast.is_some() || qq.is_some();
        let (queue, incoming) = mpsc::sync_channel::<Pending>(settings.queue_capacity);
        let recent = Arc::new(Mutex::new(VecDeque::with_capacity(RETAINED_REPORTS)));
        let worker_recent = recent.clone();
        std::thread::Builder::new()
            .name("notification-dispatch".into())
            .spawn(move || {
                for pending in incoming {
                    let report = deliver(&pending, toast.as_deref(), qq.as_deref());
                    {
                        let mut recent =
                            worker_recent.lock().unwrap_or_else(|err| err.into_inner());
                        if recent.len() == RETAINED_REPORTS {
                            recent.pop_front();
                        }
                        recent.push_back(report.clone());
                    }
                    // 收据只接收一个结果。调用方未等待或已丢弃收据都不影响工作线程。
                    let _ = pending.result.try_send(report);
                }
            })
            .map_err(|_| NotificationError::new("notify_worker_start", "无法启动通知工作线程。"))?;
        Ok(Self {
            queue,
            seen: Mutex::default(),
            recent,
            settings,
            enabled,
        })
    }

    /// 将已提交事件和可选的已编码内存帧交给工作线程。不等待队列空间、网络及宿主调用。
    /// 并发调用时，同一 `run_id` 仅有一个调用能入队，依据是队列接受，与发送是否成功无关。
    pub fn dispatch(
        &self,
        event: TerminalEvent,
        image: Option<NotificationImage>,
    ) -> DispatchOutcome {
        if !self.enabled || !self.settings.accepts(event.status) {
            return DispatchOutcome::Filtered;
        }
        if event.run_id.trim().is_empty() {
            return DispatchOutcome::InvalidRunId;
        }
        let mut seen = self.seen.lock().unwrap_or_else(|err| err.into_inner());
        let run_id = event.run_id.clone();
        if seen.contains(&run_id) {
            return DispatchOutcome::Duplicate;
        }
        let (result, receipt) = mpsc::sync_channel(1);
        // 去重登记与队列接受在同一锁内，避免两个出口同时成功提交同一终态。
        match self.queue.try_send(Pending {
            event,
            image,
            result,
        }) {
            Ok(()) => {
                seen.insert(run_id);
                DispatchOutcome::Queued(DispatchReceipt(receipt))
            }
            Err(TrySendError::Full(_)) => DispatchOutcome::QueueFull,
            Err(TrySendError::Disconnected(_)) => DispatchOutcome::Closed,
        }
    }

    /// 复制最新的 100 条以内投递记录，按完成顺序从旧到新排列。
    /// 记录只包含已处理的事件，失败的投递也会写入。
    pub fn recent_reports(&self) -> Vec<NotificationReport> {
        self.recent
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

fn deliver(
    pending: &Pending,
    toast: Option<&dyn ToastSink>,
    qq: Option<&QqClient>,
) -> NotificationReport {
    let event = &pending.event;
    let mut report = NotificationReport {
        run_id: event.run_id.clone(),
        status: event.status,
        toast: DeliveryState::NotAttempted,
        qq_targets: Vec::new(),
        qq_error: None,
    };
    if let Some(sink) = toast {
        report.toast = match sink.show(event) {
            Ok(()) => DeliveryState::Sent,
            Err(error) => {
                warn(event, "toast", &error);
                DeliveryState::Failed(error)
            }
        };
    }
    if let Some(qq) = qq {
        // 空标题也提供可投递的通用状态文字，避免无内容事件被误判为已发送。
        let title = if event.title.trim().is_empty() {
            "运行终态"
        } else {
            &event.title
        };
        let text = if event.detail.trim().is_empty() {
            title.to_owned()
        } else {
            format!("{title}\n{}", event.detail)
        };
        match qq.send_notification(&text, pending.image.as_ref()) {
            Ok(targets) => {
                for target in &targets {
                    if let DeliveryState::Failed(error) = &target.text {
                        warn(event, &format!("qq_{:?}_text", target.target), error);
                    }
                    if let DeliveryState::Failed(error) = &target.image {
                        warn(event, &format!("qq_{:?}_image", target.target), error);
                    }
                }
                report.qq_targets = targets;
            }
            Err(error) => {
                warn(event, "qq_config", &error);
                report.qq_error = Some(error);
            }
        }
    }
    report
}

fn warn(event: &TerminalEvent, stage: &str, error: &NotificationError) {
    log::warn!(target: "notifier", "run_id={:?} stage={} code={:?} message={:?}", event.run_id, stage, error.code, error.message);
}
