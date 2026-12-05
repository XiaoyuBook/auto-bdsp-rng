use crate::{
    CancelToken, DrainFailure, RunSlotState, StopOutcome, StopPlan,
    shutdown::{Completion, finish_stop},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(0);

/// 准入拒绝原因。封门优先于占用状态，编号用尽后永久拒绝对应类型的新任务。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionError {
    /// 已启动关窗或更新流程。
    Closed,
    /// 自动化槽处于准备、运行或停止状态。
    AutomationBusy,
    /// 交互式工具仍持有独占槽。
    InteractiveBusy,
    /// 当前编号范围已用尽，编号不会回绕或重用。
    IdExhausted,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) state: Mutex<State>,
    pub(crate) changed: Condvar,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) shutdown: Option<Arc<Completion<crate::DrainOutcome>>>,
    pub(crate) run: Option<ActiveRun>,
    pub(crate) interactive: Option<CancelToken>,
    pub(crate) jobs: BTreeMap<JobId, JobEntry>,
    last_epoch: u64,
    last_job: JobId,
}

pub(crate) struct ActiveRun {
    pub session: Arc<RunSession>,
    pub state: RunSlotState,
    plan: Option<StopPlan>,
}

pub(crate) struct RunSession {
    group: Weak<Shared>,
    pub id: String,
    pub epoch: u64,
    pub cancel: CancelToken,
    pub generation: Option<u64>,
    pub neutral: Completion<crate::NeutralReceipt>,
    pub outcome: Completion<StopOutcome>,
}

/// 一组相互关联的准入槽的根入口。`default` 创建新组，克隆沿用同组。
/// 交互槽、后台表与排空门应从同一个根入口取得。
#[derive(Clone, Default)]
pub struct AutomationRunSlot(pub(crate) Arc<Shared>);

/// 一次会话的不可伪造标识。失效后不能影响新会话。调用方应在所有出口请求停止。
#[must_use = "应保留运行令牌以启动会话并在结束时请求停止"]
#[derive(Clone)]
pub struct RunPermit(Arc<RunSession>);

impl RunPermit {
    /// 进程内唯一运行编号，可用于关联事件或写入报告。
    pub fn run_id(&self) -> &str {
        &self.0.id
    }

    /// 同一准入组内严格递增的会话代数，从 1 起算。
    pub fn session_epoch(&self) -> u64 {
        self.0.epoch
    }

    /// 取得当前会话的协作取消令牌。槽状态由 `request_stop` 推进。
    pub fn cancel_token(&self) -> CancelToken {
        self.0.cancel.clone()
    }
}

/// 一次已开始的停止操作的等待句柄。所有副本共享同一 `Arc<StopOutcome>`。
#[derive(Clone)]
pub struct StopTicket(pub(crate) Arc<RunSession>);

impl StopTicket {
    /// 返回已发布的回执。仍在释放或落盘时返回 `None`。
    pub fn try_outcome(&self) -> Option<Arc<StopOutcome>> {
        self.0.outcome.get()
    }

    /// 等待最终回执。应从工作线程调用；重复调用共享同一回执。
    pub fn wait(&self) -> Arc<StopOutcome> {
        self.0.outcome.wait()
    }

    /// 等到真实单调时钟的 `deadline`。到期仍无回执时返回 `None`，停止操作可继续收尾。
    pub fn wait_until(&self, deadline: Instant) -> Option<Arc<StopOutcome>> {
        self.0.outcome.wait_until(deadline)
    }
}

impl AutomationRunSlot {
    /// 返回当前主槽状态快照。状态可能在返回后改变。
    pub fn state(&self) -> RunSlotState {
        self.0
            .state
            .lock()
            .unwrap()
            .run
            .as_ref()
            .map_or(RunSlotState::Idle, |run| run.state)
    }

    /// 取得与该主槽双向互斥的交互工具槽。
    pub fn interactive_tools(&self) -> InteractiveToolSlot {
        InteractiveToolSlot(self.0.clone())
    }

    /// 取得同一排空门管理的后台作业表。作业可以与所有硬件槽并行。
    pub fn background_jobs(&self) -> BackgroundJobRegistry {
        BackgroundJobRegistry(self.0.clone())
    }

    /// 取得同组停机排空门。封门同时关闭主槽、交互槽和后台作业准入。
    pub fn drain_gate(&self) -> crate::DrainGate {
        crate::DrainGate(self.0.clone())
    }

    pub(crate) fn prepare(&self, plan: StopPlan) -> Result<RunPermit, AdmissionError> {
        let mut state = self.0.state.lock().unwrap();
        state.ensure_hardware_available()?;
        let epoch = state
            .last_epoch
            .checked_add(1)
            .ok_or(AdmissionError::IdExhausted)?;
        let id = NEXT_RUN_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| AdmissionError::IdExhausted)?
            + 1;
        let session = Arc::new(RunSession {
            group: Arc::downgrade(&self.0),
            id: id.to_string(),
            epoch,
            cancel: CancelToken::default(),
            generation: plan.generation(),
            neutral: Completion::default(),
            outcome: Completion::default(),
        });
        state.last_epoch = epoch;
        state.run = Some(ActiveRun {
            session: session.clone(),
            state: RunSlotState::Preparing,
            plan: Some(plan),
        });
        Ok(RunPermit(session))
    }

    /// 将匹配的活跃会话从 `Preparing` 推进至 `Running`。已停止、取消、封门或过期时返回 `false`。
    pub fn mark_running(&self, permit: &RunPermit) -> bool {
        let mut state = self.0.state.lock().unwrap();
        if state.shutdown.is_none()
            && let Some(run) = &mut state.run
            && run.state == RunSlotState::Preparing
            && Arc::ptr_eq(&run.session, &permit.0)
            && !run.session.cancel.is_cancelled()
        {
            run.state = RunSlotState::Running;
            true
        } else {
            false
        }
    }

    /// 停止指定会话。第一次请求设置真实单调时钟 `deadline`，进入 `Stopping` 并取消任务。
    /// 重复停止复用原回执，即使后来已准入新会话。其他槽发放的令牌返回 `None`。
    pub fn request_stop(&self, permit: &RunPermit, deadline: Instant) -> Option<StopTicket> {
        self.stop_matching(Some(permit), deadline)
    }

    /// 原子选中当前会话并停止。空闲时返回 `None`，重复请求沿用首个停止请求的截止时间。
    pub fn request_stop_current(&self, deadline: Instant) -> Option<StopTicket> {
        self.stop_matching(None, deadline)
    }

    fn stop_matching(&self, permit: Option<&RunPermit>, deadline: Instant) -> Option<StopTicket> {
        if permit.is_some_and(|permit| permit.0.group.as_ptr() != Arc::as_ptr(&self.0)) {
            return None;
        }
        let mut state = self.0.state.lock().unwrap();
        if let Some(permit) = permit
            && !state
                .run
                .as_ref()
                .is_some_and(|run| Arc::ptr_eq(&run.session, &permit.0))
        {
            // 已结束会话只读复用结果，不对任何槽产生副作用。
            return permit.0.outcome.get().map(|_| StopTicket(permit.0.clone()));
        }
        let (ticket, plan) = state.begin_stop()?;
        drop(state);
        if let Some(plan) = plan {
            finish_stop(self.0.clone(), ticket.clone(), plan, deadline);
        }
        Some(ticket)
    }
}

impl State {
    fn ensure_open(&self) -> Result<(), AdmissionError> {
        if self.shutdown.is_some() {
            Err(AdmissionError::Closed)
        } else {
            Ok(())
        }
    }

    fn ensure_hardware_available(&self) -> Result<(), AdmissionError> {
        self.ensure_open()?;
        if self.run.is_some() {
            return Err(AdmissionError::AutomationBusy);
        }
        if self.interactive.is_some() {
            return Err(AdmissionError::InteractiveBusy);
        }
        Ok(())
    }

    pub(crate) fn begin_stop(&mut self) -> Option<(StopTicket, Option<StopPlan>)> {
        let run = self.run.as_mut()?;
        // 与两类硬件准入使用同一把锁。只有进入 Stopping 的调用可以取走停止计划。
        run.state = RunSlotState::Stopping;
        Some((StopTicket(run.session.clone()), run.plan.take()))
    }
}

/// 短时硬件动作槽。一组内最多一个交互式动作，与任何活跃自动化会话互斥。
#[derive(Clone)]
pub struct InteractiveToolSlot(Arc<Shared>);

/// 明确标识不读写硬件、不改变连接或租约的只读工作。取得此标记不会查询或占用共享槽。
#[derive(Clone, Copy, Debug)]
pub struct ReadOnlyTool {
    _private: (),
}

/// 持有交互槽的守卫。工作必须在设备 I/O 及交接收尾后才完成或销毁守卫。
#[must_use = "交互式工作期间应保留槽位守卫"]
pub struct InteractivePermit {
    shared: Arc<Shared>,
    cancel: CancelToken,
}

impl InteractiveToolSlot {
    /// 立即尝试取得交互槽。主槽、交互槽或排空门拒绝时返回具体原因。
    pub fn try_acquire(&self) -> Result<InteractivePermit, AdmissionError> {
        let mut state = self.0.state.lock().unwrap();
        state.ensure_hardware_available()?;
        let cancel = CancelToken::default();
        state.interactive = Some(cancel.clone());
        Ok(InteractivePermit {
            shared: self.0.clone(),
            cancel,
        })
    }

    /// 返回交互槽当前是否被持有。只用于展示，准入应使用 `try_acquire`。
    pub fn is_occupied(&self) -> bool {
        self.0.state.lock().unwrap().interactive.is_some()
    }

    /// 标记静态试算、预览或离线查询等无硬件操作。此调用无锁，封门时仍可取得标记。
    pub const fn read_only(&self) -> ReadOnlyTool {
        ReadOnlyTool { _private: () }
    }
}

impl InteractivePermit {
    /// 取得令牌供工作线程观察关窗或更新取消。取消后守卫仍负责完成有界收尾。
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 收尾完毕后归还交互槽。析构同样归还。
    pub fn complete(self) {}
}

impl Drop for InteractivePermit {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().interactive = None;
        self.shared.changed.notify_all();
    }
}

/// 同一后台表内唯一、从 1 开始的作业编号。直到组释放前不会重用。
pub type JobId = u64;

/// 后台作业的进度。计数单位由作业类型定义，未知总量用 `None` 表示。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct JobProgress {
    /// 已处理的工作单位数。
    pub completed: u64,
    /// 总工作单位数。
    pub total: Option<u64>,
}

/// 某个作业在查询时的只读快照。收到取消信号后仍保留，直到最后收尾结束。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobSnapshot {
    /// 作业编号。
    pub job_id: JobId,
    /// 调用方定义的稳定作业类型。
    pub kind: String,
    /// 最近公布的进度。
    pub progress: JobProgress,
    /// 标记已收到取消请求。
    pub cancelled: bool,
}

pub(crate) struct JobEntry {
    kind: String,
    progress: JobProgress,
    pub cancel: CancelToken,
}

/// 后台作业注册表。更新快照仅短暂使用元数据锁，计算和导出过程从不占用硬件槽。
#[derive(Clone, Default)]
pub struct BackgroundJobRegistry(Arc<Shared>);

/// 作业守卫。完成或析构会注销作业并通知排空；应持有至作业停止写入。
#[must_use = "后台作业期间应保留作业守卫"]
pub struct JobPermit {
    shared: Arc<Shared>,
    id: JobId,
    cancel: CancelToken,
}

impl BackgroundJobRegistry {
    /// 登记 `kind` 类型后台作业并分配编号。封门或编号用尽时拒绝登记。
    pub fn register(&self, kind: impl Into<String>) -> Result<JobPermit, AdmissionError> {
        let kind = kind.into();
        let mut state = self.0.state.lock().unwrap();
        state.ensure_open()?;
        let id = state
            .last_job
            .checked_add(1)
            .ok_or(AdmissionError::IdExhausted)?;
        state.last_job = id;
        let cancel = CancelToken::default();
        state.jobs.insert(
            id,
            JobEntry {
                kind,
                progress: JobProgress::default(),
                cancel: cancel.clone(),
            },
        );
        Ok(JobPermit {
            shared: self.0.clone(),
            id,
            cancel,
        })
    }

    /// 请求取消 `job_id`。作业仍在表中且本次首次发出取消时返回 `true`。
    pub fn cancel(&self, job_id: JobId) -> bool {
        let cancel = self
            .0
            .state
            .lock()
            .unwrap()
            .jobs
            .get(&job_id)
            .map(|job| job.cancel.clone());
        cancel.is_some_and(|token| token.cancel())
    }

    /// 按编号递增返回仍登记的作业快照，锁内只复制元数据。
    pub fn snapshots(&self) -> Vec<JobSnapshot> {
        self.0
            .state
            .lock()
            .unwrap()
            .jobs
            .iter()
            .map(|(&job_id, job)| JobSnapshot {
                job_id,
                kind: job.kind.clone(),
                progress: job.progress,
                cancelled: job.cancel.is_cancelled(),
            })
            .collect()
    }
}

impl JobPermit {
    /// 返回登记时分配的编号。
    pub fn job_id(&self) -> JobId {
        self.id
    }

    /// 取得令牌供工作线程在等待或提交边界观察取消。
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// 更新快照，已取消但正在收尾的作业也可更新。
    pub fn set_progress(&self, progress: JobProgress) {
        self.shared
            .state
            .lock()
            .unwrap()
            .jobs
            .get_mut(&self.id)
            .expect("job permit owns the entry")
            .progress = progress;
    }

    /// 在已结束写入和清理后完成作业。析构同样注销。
    pub fn complete(self) {}
}

impl Drop for JobPermit {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().jobs.remove(&self.id);
        self.shared.changed.notify_all();
    }
}

pub(crate) fn outstanding(state: &State) -> Vec<DrainFailure> {
    let mut failures = Vec::new();
    if state.interactive.is_some() {
        failures.push(DrainFailure::new(
            "interactive",
            "timed_out",
            "交互工具到期仍未归还槽位",
        ));
    }
    for job in state.jobs.keys() {
        failures.push(DrainFailure::new(
            format!("job:{job}"),
            "timed_out",
            "后台作业到期仍未退出",
        ));
    }
    failures
}
