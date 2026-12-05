use crate::{
    CancelToken, DrainFailure, DrainReport,
    slot::{Shared, StopTicket, outstanding},
};
use std::{
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// 当前连接的一次归中回执。宿主适配器应从实际 I/O 结果映射此值。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NeutralReceipt {
    /// 宿主串口写入成功。此结果只确认串口写入。
    SerialWrite {
        /// 写入绑定的连接代数。
        connection_generation: u64,
    },
    /// 支持设备确认的协议收到了此次归中的确认。
    DeviceAck {
        /// 实际确认的连接代数。
        connection_generation: u64,
    },
    /// 未成功写入或确认。失败理由也会传入排空报告。
    Failed {
        /// 原操作绑定的连接代数。
        connection_generation: u64,
        /// 稳定错误码与具体原因。
        failure: DrainFailure,
    },
}

impl NeutralReceipt {
    /// 返回此回执所绑定的连接代数。
    pub fn connection_generation(&self) -> u64 {
        match *self {
            Self::SerialWrite {
                connection_generation,
            }
            | Self::DeviceAck {
                connection_generation,
            }
            | Self::Failed {
                connection_generation,
                ..
            } => connection_generation,
        }
    }
}

/// 归中与落盘钩子共享的真实单调时钟预算，适用于实际阻塞 I/O。
#[derive(Clone, Copy, Debug)]
pub struct DrainContext {
    deadline: Instant,
}

impl DrainContext {
    /// 此次操作必须完成的绝对时刻。适配器应把该截止时间传入底层 I/O。
    pub fn deadline(self) -> Instant {
        self.deadline
    }

    /// 返回剩余时长；到期后为零。适配器应在产生不可逆副作用之前再次检查。
    pub fn remaining(self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

/// 当前连接的一次归中操作。适配器应先封存旧输出租约，再按截止时间等待归中结果。
/// 适配器必须将副作用绑定到指定连接代数，防止迟到的归中覆盖新连接或新租约。
pub struct NeutralOperation {
    generation: u64,
    run: Box<dyn FnOnce(DrainContext) -> NeutralReceipt + Send>,
}

impl NeutralOperation {
    /// 绑定连接代数和一次性归中回调。回调在工作线程运行，返回实际 I/O 回执。
    pub fn new(
        connection_generation: u64,
        run: impl FnOnce(DrainContext) -> NeutralReceipt + Send + 'static,
    ) -> Self {
        Self {
            generation: connection_generation,
            run: Box::new(run),
        }
    }
}

/// 一项有界的待写数据提交工作，例如配置、样本或日志刷新。
pub struct FlushHook {
    resource: String,
    run: Box<dyn FnOnce(DrainContext) -> Result<(), DrainFailure> + Send>,
}

impl FlushHook {
    /// 注册 `resource` 标识的落盘回调。操作应遵守预算并返回可报告的失败。
    /// 同一批钩子独立并发执行。有先后依赖的操作应合并在同一钩子中。
    pub fn new(
        resource: impl Into<String>,
        run: impl FnOnce(DrainContext) -> Result<(), DrainFailure> + Send + 'static,
    ) -> Self {
        Self {
            resource: resource.into(),
            run: Box::new(run),
        }
    }
}

/// 会话准入前绑定的停止计划。无硬件会话可使用 `default`，不用伪造归中回执。
#[derive(Default)]
pub struct StopPlan {
    neutral: Option<NeutralOperation>,
    flush: Vec<FlushHook>,
}

impl StopPlan {
    /// 构造一次停止操作的归中与落盘计划。归中和各落盘钩子并行执行并共享同一截止时间。
    pub fn new(neutral: Option<NeutralOperation>, flush: Vec<FlushHook>) -> Self {
        Self { neutral, flush }
    }

    pub(crate) fn generation(&self) -> Option<u64> {
        self.neutral.as_ref().map(|neutral| neutral.generation)
    }
}

/// 一次停止的稳定结果，重复请求共享同一对象。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StopOutcome {
    /// 结束的会话代数，用于识别迟到的事件。
    pub session_epoch: u64,
    /// 当前会话的原始归中回执。无归中操作时为 `None`。
    pub neutral: Option<NeutralReceipt>,
    /// 落盘钩子逐项结果，包含成功项与未能提交的具体失败。
    pub flush: Vec<FlushOutcome>,
    /// 归中与落盘的失败汇总。
    pub report: DrainReport,
}

/// 单个落盘钩子的执行结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlushOutcome {
    /// 注册钩子时指定的资源标识。
    pub resource: String,
    /// 提交成功为 `Ok(())`，失败、超时或未能启动均为 `Err`。
    pub result: Result<(), DrainFailure>,
}

/// 一次关窗或更新的最终排空结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DrainOutcome {
    /// 当前连接的归中回执，可复用同代会话的结果。没有适用的归中操作时为 `None`。
    pub neutral: Option<NeutralReceipt>,
    /// 关门时提交的全局落盘结果，按注册顺序排列。
    pub flush: Vec<FlushOutcome>,
    /// 任务退出、归中和落盘的联合报告。
    pub report: DrainReport,
}

/// 同组准入的不可逆排空门。多次调用复用第一次关门的计划、截止时间和最终结果。
#[derive(Clone)]
pub struct DrainGate(pub(crate) Arc<Shared>);

impl DrainGate {
    /// 查询此组是否已关闭准入。关门后重复查询始终返回 `true`。
    pub fn is_closed(&self) -> bool {
        self.0.state.lock().unwrap().shutdown.is_some()
    }

    /// 关门，取消同组任务并等待排空。从工作线程调用。
    /// `deadline` 是真实单调时钟时刻，逾期的工作会形成结构化失败。
    /// `current_neutral` 应绑定当前连接；已有同代归中时直接复用原操作。
    /// 全局落盘钩子在生产者退出后提交；已超时的生产者和未能启动的钩子均记录失败。
    /// 自行阻塞的钩子可能在返回后仍持有线程，适配器须在底层执行截止时间和租约约束。
    pub fn drain(
        &self,
        deadline: Instant,
        current_neutral: Option<NeutralOperation>,
        flush: Vec<FlushHook>,
    ) -> Arc<DrainOutcome> {
        let mut state = self.0.state.lock().unwrap();
        if let Some(existing) = state.shutdown.clone() {
            drop(state);
            return existing.wait();
        }
        let completion = Arc::new(Completion::default());
        state.shutdown = Some(completion.clone());
        let stop = state.begin_stop();
        let interactive = state.interactive.clone();
        let jobs = state
            .jobs
            .values()
            .map(|job| job.cancel.clone())
            .collect::<Vec<_>>();
        drop(state);

        let ticket = stop.map(|(ticket, plan)| {
            if let Some(plan) = plan {
                finish_stop(self.0.clone(), ticket.clone(), plan, deadline);
            }
            ticket
        });
        CancelToken::cancel_group(interactive.into_iter().chain(jobs));
        // 同一个连接代数只等待已有归中。如果关门时已重连，应单独对当前连接归中。
        let run_generation = ticket.as_ref().and_then(|ticket| ticket.0.generation);
        let idle_neutral = current_neutral
            .filter(|operation| Some(operation.generation) != run_generation)
            .map(|operation| start_neutral(operation, deadline));

        let mut neutral = None;
        let mut failures = Vec::new();
        let mut run_id = String::new();
        if let Some(ticket) = ticket {
            run_id.clone_from(&ticket.0.id);
            match ticket.wait_until(deadline) {
                Some(outcome) => {
                    failures.extend(outcome.report.failures.iter().cloned());
                    neutral.clone_from(&outcome.neutral);
                }
                None => {
                    failures.push(DrainFailure::new(
                        "automation",
                        "timed_out",
                        "自动化停止未在关门截止时间前完成",
                    ));
                    if let Some(generation) = run_generation {
                        let receipt = ticket
                            .0
                            .neutral
                            .get_until(deadline)
                            .map(|receipt| (*receipt).clone())
                            .unwrap_or_else(|| failed_neutral(generation, WorkError::Timeout));
                        if let NeutralReceipt::Failed { failure, .. } = &receipt {
                            failures.push(failure.clone());
                        }
                        neutral = Some(receipt);
                    }
                }
            }
        }
        let producers = wait_for_producers(&self.0, deadline);
        let flush = start_flush(flush, deadline);
        // 全局提交只等待生产者，空闲连接的归中可与落盘并行。
        if let Some(idle_neutral) = idle_neutral {
            let receipt = resolve_neutral(idle_neutral);
            if let NeutralReceipt::Failed { failure, .. } = &receipt {
                failures.push(failure.clone());
            }
            neutral = Some(receipt);
        }
        failures.extend(producers);
        let flush = finish_flush(flush);
        failures.extend(flush_failures(&flush));
        completion.publish(DrainOutcome {
            neutral,
            flush,
            report: report(run_id, failures),
        })
    }
}

fn wait_for_producers(shared: &Shared, deadline: Instant) -> Vec<DrainFailure> {
    let mut state = shared.state.lock().unwrap();
    while state.interactive.is_some() || !state.jobs.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return outstanding(&state);
        }
        state = shared.changed.wait_timeout(state, remaining).unwrap().0;
    }
    Vec::new()
}

pub(crate) fn finish_stop(
    shared: Arc<Shared>,
    ticket: StopTicket,
    plan: StopPlan,
    deadline: Instant,
) {
    CancelToken::cancel_group([ticket.0.cancel.clone()]);
    let worker_shared = shared.clone();
    let worker_ticket = ticket.clone();
    let flush_resources: Vec<String> = plan
        .flush
        .iter()
        .map(|hook| hook.resource.clone())
        .collect();
    if let Err(error) = thread::Builder::new()
        .name("arbiter-stop".into())
        .spawn(move || {
            let ticket = worker_ticket;
            let neutral = plan
                .neutral
                .map(|operation| start_neutral(operation, deadline));
            let flush = start_flush(plan.flush, deadline);
            let neutral = neutral.map(resolve_neutral);
            if let Some(receipt) = &neutral {
                ticket.0.neutral.publish(receipt.clone());
            }
            publish_stop(
                &worker_shared,
                &ticket,
                neutral,
                finish_flush(flush),
                vec![],
            );
        })
    {
        let neutral = ticket
            .0
            .generation
            .map(|generation| failed_neutral(generation, WorkError::Spawn(error.to_string())));
        if let Some(receipt) = &neutral {
            ticket.0.neutral.publish(receipt.clone());
        }
        let failure = DrainFailure::new("automation", "spawn_failed", error.to_string());
        let flush = flush_resources
            .into_iter()
            .map(|resource| FlushOutcome {
                result: Err(DrainFailure::new(
                    &resource,
                    "spawn_failed",
                    error.to_string(),
                )),
                resource,
            })
            .collect();
        publish_stop(&shared, &ticket, neutral, flush, vec![failure]);
    }
}

fn publish_stop(
    shared: &Shared,
    ticket: &StopTicket,
    neutral: Option<NeutralReceipt>,
    flush: Vec<FlushOutcome>,
    mut failures: Vec<DrainFailure>,
) {
    failures.extend(flush_failures(&flush));
    if let Some(NeutralReceipt::Failed { failure, .. }) = &neutral {
        failures.push(failure.clone());
    }
    let outcome = StopOutcome {
        session_epoch: ticket.0.epoch,
        neutral,
        flush,
        report: report(ticket.0.id.clone(), failures),
    };
    let mut state = shared.state.lock().unwrap();
    // 停止计划只能被取走一次。清理状态和发布结果在同一个临界区，阻止下一次准入提前发生。
    state.run = None;
    ticket.0.outcome.publish(outcome);
    drop(state);
    shared.changed.notify_all();
}

fn report(run_id: String, failures: Vec<DrainFailure>) -> DrainReport {
    let timed_out = failures.iter().any(|failure| failure.code == "timed_out");
    DrainReport {
        run_id,
        timed_out,
        failures,
    }
}

#[derive(Debug)]
enum WorkError {
    Timeout,
    Spawn(String),
    Panicked,
}

impl WorkError {
    fn into_failure(self, resource: impl Into<String>) -> DrainFailure {
        match self {
            Self::Timeout => DrainFailure::new(resource, "timed_out", "操作未在截止时间内完成"),
            Self::Spawn(message) => DrainFailure::new(resource, "spawn_failed", message),
            Self::Panicked => DrainFailure::new(resource, "callback_panicked", "排空回调异常退出"),
        }
    }
}

struct Timed<T> {
    deadline: Instant,
    receiver: Result<mpsc::Receiver<(Instant, T)>, WorkError>,
}

impl<T: Send + 'static> Timed<T> {
    fn start(deadline: Instant, run: impl FnOnce(DrainContext) -> T + Send + 'static) -> Self {
        let receiver = if deadline <= Instant::now() {
            Err(WorkError::Timeout)
        } else {
            let (sender, receiver) = mpsc::sync_channel(1);
            let spawned = thread::Builder::new()
                .name("arbiter-drain-io".into())
                .spawn(move || {
                    let context = DrainContext { deadline };
                    if !context.remaining().is_zero() {
                        let value = run(context);
                        let _ = sender.send((Instant::now(), value));
                    }
                });
            spawned
                .map(|_| receiver)
                .map_err(|error| WorkError::Spawn(error.to_string()))
        };
        Self { deadline, receiver }
    }

    fn finish(self) -> Result<T, WorkError> {
        let receiver = self.receiver?;
        match receiver.recv_timeout(self.deadline.saturating_duration_since(Instant::now())) {
            Ok((completed_at, value)) if completed_at <= self.deadline => Ok(value),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => Err(WorkError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) if Instant::now() >= self.deadline => {
                Err(WorkError::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WorkError::Panicked),
        }
    }
}

fn start_neutral(operation: NeutralOperation, deadline: Instant) -> (u64, Timed<NeutralReceipt>) {
    (operation.generation, Timed::start(deadline, operation.run))
}

fn resolve_neutral((generation, work): (u64, Timed<NeutralReceipt>)) -> NeutralReceipt {
    match work.finish() {
        Ok(receipt) if receipt.connection_generation() == generation => receipt,
        Ok(_) => NeutralReceipt::Failed {
            connection_generation: generation,
            failure: DrainFailure::new(
                "controller",
                "connection_changed",
                "归中回执的连接代数与请求不一致",
            ),
        },
        Err(error) => failed_neutral(generation, error),
    }
}

fn failed_neutral(connection_generation: u64, error: WorkError) -> NeutralReceipt {
    NeutralReceipt::Failed {
        connection_generation,
        failure: error.into_failure("controller"),
    }
}

type FlushWork = (String, Timed<Result<(), DrainFailure>>);

fn start_flush(hooks: Vec<FlushHook>, deadline: Instant) -> Vec<FlushWork> {
    hooks
        .into_iter()
        .map(|hook| (hook.resource, Timed::start(deadline, hook.run)))
        .collect()
}

fn finish_flush(work: Vec<FlushWork>) -> Vec<FlushOutcome> {
    work.into_iter()
        .map(|(resource, work)| {
            let result = work
                .finish()
                .map_err(|error| error.into_failure(&resource))
                .and_then(|result| result);
            FlushOutcome { resource, result }
        })
        .collect()
}

fn flush_failures(flush: &[FlushOutcome]) -> impl Iterator<Item = DrainFailure> {
    flush
        .iter()
        .filter_map(|outcome| outcome.result.as_ref().err().cloned())
}

pub(crate) struct Completion<T> {
    value: Mutex<Option<(Instant, Arc<T>)>>,
    changed: Condvar,
}

impl<T> Default for Completion<T> {
    fn default() -> Self {
        Self {
            value: Mutex::new(None),
            changed: Condvar::new(),
        }
    }
}

impl<T> Completion<T> {
    pub(crate) fn get(&self) -> Option<Arc<T>> {
        self.value
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, value)| value.clone())
    }

    fn get_until(&self, deadline: Instant) -> Option<Arc<T>> {
        self.value
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(received, _)| *received <= deadline)
            .map(|(_, value)| value.clone())
    }

    pub(crate) fn publish(&self, value: T) -> Arc<T> {
        let value = Arc::new(value);
        *self.value.lock().unwrap() = Some((Instant::now(), value.clone()));
        self.changed.notify_all();
        value
    }

    pub(crate) fn wait(&self) -> Arc<T> {
        self.changed
            .wait_while(self.value.lock().unwrap(), |value| value.is_none())
            .unwrap()
            .as_ref()
            .unwrap()
            .1
            .clone()
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Option<Arc<T>> {
        let mut value = self.value.lock().unwrap();
        while value.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            value = self.changed.wait_timeout(value, remaining).unwrap().0;
        }
        value
            .as_ref()
            .filter(|(received, _)| *received <= deadline)
            .map(|(_, value)| value.clone())
    }
}
