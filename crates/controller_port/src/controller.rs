use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};

use crate::{
    ControllerError, KEYBOARD_REPORT_INTERVAL, LeaseToken, MANUAL_INPUT_MAX_AGE,
    ManualChannelState, ManualInputChange, ManualInputEdge, NeutralReceipt, SERIAL_TIMEOUT,
    SerialTransport, SwitchReport, SystemSerialTransport,
    protocol::{BAUD_RATES, HELLO, HELLO_REPLY, exchange, io_error},
};

/// 当前连接和手柄输出的快照。`report` 为最后一帧成功写入的状态，断开时重置为中立。
/// `baud_rate` 的单位为位/秒，未通过握手时为 `None`。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ControllerOutput {
    /// 当前连接代数。断开、重连或传输故障时递增。
    pub connection_generation: u64,
    /// 握手成功后的波特率（位/秒）。断开或握手期间为 `None`。
    pub baud_rate: Option<u32>,
    /// 手动通道当前开放状态。
    pub manual_state: ManualChannelState,
    /// 每次封存此前手动输入时递增。
    pub manual_epoch: u64,
    /// 最近一次由关闭、租约等控制权变化引起的封存代数。只供宿主判别连续的键盘超时归中。
    #[serde(skip)]
    #[cfg_attr(feature = "specta", specta(skip))]
    pub hard_fence_epoch: u64,
    /// 已保留独占控制权，包含接管归中和有界释放期间。
    pub lease_active: bool,
    /// 已为自动任务预留控制器。覆盖准备、动作之间的空档和停机收尾，仅供宿主仲裁。
    #[serde(skip)]
    #[cfg_attr(feature = "specta", specta(skip))]
    pub automation_reserved: bool,
    /// 最新成功写入的报告。断开后为全中立。
    pub report: SwitchReport,
}

impl ControllerOutput {
    /// 返回手动输入是否因任务预留或动作租约而不可用。连接状态须另外检查。
    pub fn input_locked(&self) -> bool {
        self.automation_reserved || self.lease_active
    }
}

/// 已写出的手动状态变化，按串口发送次序发布。`edge.observed_at_ms` 保留输入源的原始单调时间。
/// 强制归中、握手和自动动作由输出快照观察，不是录制用的人为输入边沿。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManualTap {
    /// 实际发送的输入边沿。
    pub edge: ManualInputEdge,
    /// 录制时刻，沿用输入源的单调原点，单位毫秒。显式边沿用观察时刻，键盘帧共用保留赋值的最新观察时刻。
    pub effective_at_ms: u64,
    /// 该次写入的完整手柄状态，同一帧的各个变化共享该状态。
    pub report: SwitchReport,
}

/// 最新状态订阅。每位读者独立观察版本，读取缓慢时合并中间快照，串口线程不等待读者。
pub struct ControllerOutputSubscription {
    shared: Arc<Shared>,
    seen_revision: Option<u64>,
}

impl ControllerOutputSubscription {
    /// 首次读取返回当时的最新快照。之后等待新版本，超出绝对单调截止时间或控制器销毁时返回 `None`。
    pub fn next_until(&mut self, deadline: Instant) -> Option<ControllerOutput> {
        let mut state = self.shared.state.lock().unwrap();
        loop {
            if self.seen_revision != Some(state.revision) {
                self.seen_revision = Some(state.revision);
                return Some(state.output.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || state.shutdown {
                return None;
            }
            (state, _) = self.shared.changed.wait_timeout(state, remaining).unwrap();
        }
    }
}

/// 生产手柄入口。克隆共享一条独占串口线程及其仲裁状态，使用同一连接代数。
#[derive(Clone)]
pub struct ControllerPort {
    reservation: Option<Arc<AutomationReservation>>,
    handle: Arc<Handle>,
}

struct AutomationReservation {
    handle: Arc<Handle>,
    token: LeaseToken,
}

impl AutomationReservation {
    fn release(&self) {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        if state.automation_reservation == Some(self.token) {
            // SPEC-LOCK: 收尾后也不恢复原有按住状态，必须由玩家重新启用手动控制。
            state.automation_reservation = None;
            state.output.automation_reserved = false;
            state.bump_revision();
            shared.changed.notify_all();
        }
    }
}

impl Drop for AutomationReservation {
    fn drop(&mut self) {
        self.release();
    }
}

impl Default for ControllerPort {
    fn default() -> Self {
        Self::new()
    }
}

impl ControllerPort {
    /// 启动单个串口线程，初始连接代数为 `0`，手动通道关闭。
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("easycon-serial".into())
            .spawn(move || worker.run())
            .expect("无法启动伊机控串口线程");
        Self {
            reservation: None,
            handle: Arc::new(Handle { shared }),
        }
    }

    /// 在串口线程打开真实端口并握手，成功返回新连接代数。调用会等待握手，不应在键盘钩子调用。
    pub fn connect(&self, port: &str) -> Result<u64, ControllerError> {
        self.connect_with(port, Box::new(SystemSerialTransport::new()))
    }

    /// 在串口线程打开注入的端口并握手，成功返回新连接代数。
    /// 先废弃旧代、归中并关闭旧端点，再依次试 `115200` 和 `9600` 位/秒。旧端点归中失败时不打开新端口。
    /// 空端口名直接报错。两档均失败或被并发换代时返回错误，手动通道保持关闭。
    pub fn connect_with(
        &self,
        port: &str,
        transport: Box<dyn SerialTransport>,
    ) -> Result<u64, ControllerError> {
        let port = port.trim();
        if port.is_empty() {
            return Err(ControllerError::WriteFailed("串口名不能为空".into()));
        }
        let shared = &self.handle.shared;
        let _transition = shared.transition.lock().unwrap();
        self.retire_endpoint()?;
        let done = Arc::new(Completion::default());
        let mut state = shared.state.lock().unwrap();
        let generation = state.output.connection_generation;
        state.jobs.push_back(Job::Connect {
            generation,
            port: port.to_owned(),
            transport,
            done: Arc::clone(&done),
        });
        shared.changed.notify_all();
        shared.wait(state, generation, &done).map(|()| generation)
    }

    /// 立即隔离旧连接及其排队动作，并请求串口线程关闭其端点。
    /// 正常停止先用当前持有者归中，再调用本方法。正在执行的驱动 I/O 仍受传输截止时间约束。
    pub fn disconnect(&self) {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        state.invalidate();
        state.jobs.push_back(Job::Close);
        shared.changed.notify_all();
    }

    /// 主动断开。先封存旧代的输入，再等待旧端点写出中立报告并关闭。
    /// I/O 错误或超过串口截止时间时返回失败，旧租约仍然失效。
    pub fn disconnect_neutral(&self) -> Result<(), ControllerError> {
        let _transition = self.handle.shared.transition.lock().unwrap();
        self.retire_endpoint()
    }

    fn retire_endpoint(&self) -> Result<(), ControllerError> {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let neutralize = state.output.baud_rate.is_some();
        state.invalidate();
        let done = Arc::new(Completion::default());
        let deadline = Instant::now() + SERIAL_TIMEOUT * 2;
        state.jobs.push_back(Job::Retire {
            neutralize,
            deadline,
            done: Arc::clone(&done),
        });
        shared.changed.notify_all();
        loop {
            if let Some(result) = done.0.lock().unwrap().take() {
                return result;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ControllerError::TimedOut);
            }
            (state, _) = shared.changed.wait_timeout(state, left).unwrap();
        }
    }

    /// 读取最新状态。已掉线时 `baud_rate` 为 `None`。
    pub fn output(&self) -> ControllerOutput {
        self.handle.shared.state.lock().unwrap().output.clone()
    }

    /// 从订阅后的首次读取开始接收最新状态。慢读者会跳过中间快照。
    pub fn subscribe_output(&self) -> ControllerOutputSubscription {
        ControllerOutputSubscription {
            shared: Arc::clone(&self.handle.shared),
            seen_revision: None,
        }
    }

    /// 订阅成功写出的手动边沿。SPEC-29 要求结束录制前排空本段已发布的事件。
    /// 订阅保留全部已发布的事件，不再观察时应丢弃接收端。
    pub fn subscribe_manual_tap(&self) -> mpsc::Receiver<ManualTap> {
        let (tx, rx) = mpsc::channel();
        self.handle
            .shared
            .state
            .lock()
            .unwrap()
            .manual_taps
            .push(tx);
        rx
    }

    /// 返回共享的低优先级输入通道。初始及换代后需要显式启用。
    pub fn manual_channel(&self) -> ManualChannel {
        ManualChannel { port: self.clone() }
    }

    /// 为一次自动任务预留 `expected_generation`（连接代数），封存未发送的手动边沿并按需归中。
    /// 返回的句柄及其克隆可在原连接上获取动作租约，最后一份释放预留但不启用手动。
    /// 已占用返回 `Busy`，未连接或换代返回 `ControllerLost`，串口归中失败则撤销预留并返回错误。
    pub fn reserve_for_automation(
        &self,
        expected_generation: u64,
    ) -> Result<Self, ControllerError> {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.connected_generation()?;
        if generation != expected_generation {
            return Err(ControllerError::ControllerLost);
        }
        if self.reservation.is_some() || state.output.input_locked() {
            return Err(ControllerError::Busy);
        }
        // SPEC-LOCK: 准备、搜索、倒计时和脚本间隔都可能无动作租约，必须在同一仲裁锁内持续封住手动串口入口。
        state.fence_manual();
        state.output.manual_state = ManualChannelState::Standby;
        state.next_lease_id += 1;
        let token = LeaseToken {
            connection_generation: generation,
            lease_id: state.next_lease_id,
        };
        state.automation_reservation = Some(token);
        state.output.automation_reserved = true;
        state.bump_revision();
        shared.changed.notify_all();
        let reservation = Arc::new(AutomationReservation {
            handle: Arc::clone(&self.handle),
            token,
        });
        if state.in_flight_ops != 0 || state.output.report != SwitchReport::NEUTRAL {
            shared.enqueue_and_wait(state, generation, Operation::Neutral(None))?;
        }
        Ok(Self {
            handle: Arc::clone(&self.handle),
            reservation: Some(reservation),
        })
    }

    /// 主动释放当前任务句柄持有的自动任务预留；未持有或已释放时为无操作。
    /// 仅解除任务级锁定并递增输出修订号，不恢复手动通道，也不发送额外串口报文。
    pub fn release_automation_reservation(&self) {
        if let Some(reservation) = &self.reservation {
            reservation.release();
        }
    }

    /// 请求高优先级控制权。在仲裁锁内切待机、丢弃未开始写入的手动边沿并排入归中。
    /// 已开始的写保留原顺序。归中写成功后返回租约，无连接或任务句柄换代返回 `ControllerLost`。
    /// 已有动作持有者或任务预留不属于本句柄时返回 `Busy`。
    pub fn acquire(&self) -> Result<ControllerLease, ControllerError> {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.connected_generation()?;
        state.check_automation_reservation(self.reservation.as_deref())?;
        let owner = state.reserve(generation)?;
        shared.enqueue_and_wait(state, generation, Operation::Neutral(None))?;
        Ok(ControllerLease {
            port: self.clone(),
            owner,
        })
    }

    /// 等待既有写入完成，只在同代、已中立且队列空闲时无报文接管。
    /// 连线丢失返回 `ControllerLost`，非中立或其他持有者已预留时返回 `Busy`，写入超时返回 `TimedOut`。
    pub fn acquire_neutral(&self) -> Result<ControllerLease, ControllerError> {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.connected_generation()?;
        let deadline = Instant::now() + SERIAL_TIMEOUT;
        loop {
            if state.connected_generation()? != generation {
                return Err(ControllerError::ControllerLost);
            }
            state.check_automation_reservation(self.reservation.as_deref())?;
            if state.owner.is_some() {
                return Err(ControllerError::Busy);
            }
            // 封存未开始的手动输入，已经出队的写仍按原顺序结算。
            if state.output.manual_state == ManualChannelState::Enabled {
                state.fence_manual();
                state.output.manual_state = ManualChannelState::Standby;
                state.bump_revision();
                shared.changed.notify_all();
            }
            if state.in_flight_ops == 0 && state.jobs.is_empty() {
                if state.output.report != SwitchReport::NEUTRAL {
                    return Err(ControllerError::Busy);
                }
                let owner = state.reserve(generation)?;
                shared.changed.notify_all();
                return Ok(ControllerLease {
                    port: self.clone(),
                    owner,
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ControllerError::TimedOut);
            }
            (state, _) = shared.changed.wait_timeout(state, left).unwrap();
        }
    }

    /// 无动作租约时清空手动按住状态、封存旧手动输入，并同步等待归中回执。
    /// SPEC-29 的归中回执晚于先前已开始且成功的写所发布的手动边沿。
    /// 掉线、写失败、已有动作持有者或任务预留不属于本句柄时返回 `Failed`；
    /// 动作持有者应调用自己的 `neutral_keep_lease()`。
    pub fn send_neutral(&self) -> NeutralReceipt {
        let shared = &self.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.output.connection_generation;
        let result = state.connected_generation().and_then(|_| {
            state.check_automation_reservation(self.reservation.as_deref())?;
            if state.owner.is_some() {
                return Err(ControllerError::Busy);
            }
            state.fence_manual();
            state.bump_revision();
            shared.enqueue_and_wait(state, generation, Operation::Neutral(None))
        });
        receipt(generation, result)
    }
}

/// 低优先级手动入口。宿主负责按键映射、显式模态抑制、透传和序号生成。
#[derive(Clone)]
pub struct ManualChannel {
    port: ControllerPort,
}

impl ManualChannel {
    /// 设置手动状态。进入待机或关闭会清空此前排队及已按住的状态，并在串口线程请求归中。
    /// 归中接到已开始的写之后。重复相同状态没有额外报文。
    /// 宿主进入待机或显式抑制时调用；全局键盘可跨窗口持续按住。归中完成可通过输出订阅观察。
    /// 有任务预留或动作租约时禁止启用。断开时禁止启用，其余状态仅更新本地状态。
    pub fn set_state(&self, target: ManualChannelState) -> Result<(), ControllerError> {
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        if target == ManualChannelState::Enabled {
            state.connected_generation()?;
            if state.output.input_locked() {
                return Err(ControllerError::Busy);
            }
        }
        if state.output.manual_state == target {
            return Ok(());
        }
        state.fence_manual();
        if target == ManualChannelState::Enabled {
            state.first_keyboard_seq = None;
        }
        state.output.manual_state = target;
        state.bump_revision();
        // SPEC-LOCK: 任务期间关浮窗只改手动状态，不能发归中覆盖任务自己的控制器报告。
        if target != ManualChannelState::Enabled
            && !state.output.input_locked()
            && let Ok(generation) = state.connected_generation()
        {
            state.jobs.push_back(Job::Run {
                generation,
                operation: Operation::Neutral(None),
                done: None,
            });
        }
        shared.changed.notify_all();
        Ok(())
    }

    /// 提交一个手动边沿。排队成功返回 `true`，重复序号、无变化、待机或已被租约接管时返回 `false`。
    /// 序号必须在同一连接代内严格递增，包含拦截的边沿。连接失效或边沿代数不符时返回 `ControllerLost`。
    /// 本方法仅入队。短暂慢写保留每个边沿，队首手动帧等待达到 `MANUAL_INPUT_MAX_AGE` 时，
    /// 串口线程封存本批待发手动帧并归中，通道转为待机，等待用户重新启用。
    pub fn submit(&self, edge: ManualInputEdge) -> Result<bool, ControllerError> {
        self.submit_with_age(edge, Duration::ZERO)
    }

    /// 提交已经在输入源等待过的边沿。`age` 是从物理观察到调用时的单调时长，串口排队只使用
    /// `MANUAL_INPUT_MAX_AGE` 的剩余预算。返回值和错误语义同 `submit`，实际写出可由 `ManualTap` 确认。
    pub fn submit_with_age(
        &self,
        edge: ManualInputEdge,
        age: Duration,
    ) -> Result<bool, ControllerError> {
        self.submit_edge(edge, age, false, None)
    }

    /// 提交原生虚拟键盘映射后的控件状态。`age` 为物理观察到本次调用的单调时长。
    /// 每次启用后的首个非中立变化单独保留，下一键盘帧在前一键盘帧写完至少 30 ms 后发送。后续等待期间同一按键、
    /// 方向帽或同侧摇杆只保留最新赋值，不同控件合入一帧。返回 `true` 表示已接收，实际变化以 `ManualTap` 为准。
    /// 与 `submit` 共享序号和代数检查。待发的最终赋值耗尽总等待预算时封存手动通道并归中。
    pub fn submit_keyboard_with_age(
        &self,
        edge: ManualInputEdge,
        age: Duration,
    ) -> Result<bool, ControllerError> {
        self.submit_edge(edge, age, true, None)
    }

    /// 提交宿主按 `manual_epoch` 映射的键盘边沿。`age` 为物理观察后经过的时间。
    /// 校验与入队共用仲裁锁，归中或交接先发生时返回 `Ok(false)`，连接失效返回错误。
    pub fn submit_keyboard_in_epoch(
        &self,
        edge: ManualInputEdge,
        age: Duration,
        manual_epoch: u64,
    ) -> Result<bool, ControllerError> {
        self.submit_edge(edge, age, true, Some(manual_epoch))
    }

    fn submit_edge(
        &self,
        edge: ManualInputEdge,
        age: Duration,
        keyboard: bool,
        manual_epoch: Option<u64>,
    ) -> Result<bool, ControllerError> {
        let expires = Instant::now() + MANUAL_INPUT_MAX_AGE.saturating_sub(age);
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.connected_generation()?;
        if edge.connection_generation != generation {
            return Err(ControllerError::ControllerLost);
        }
        if manual_epoch.is_some_and(|epoch| epoch != state.output.manual_epoch)
            || state.last_edge_seq.is_some_and(|seq| seq >= edge.edge_seq)
        {
            return Ok(false);
        }
        state.last_edge_seq = Some(edge.edge_seq);
        if state.output.input_locked() || state.output.manual_state != ManualChannelState::Enabled {
            return Ok(false);
        }
        let changed = apply_edge(&mut state.manual_report, edge.change);
        if !changed && !keyboard {
            return Ok(false);
        }
        let report = state.manual_report.clone();
        let queued = QueuedEdge { edge, expires };
        let frame = if keyboard {
            if changed && report != SwitchReport::NEUTRAL && state.first_keyboard_seq.is_none() {
                state.first_keyboard_seq = Some(edge.edge_seq);
            }
            let first = state.first_keyboard_seq;
            // 归中慢写或线程尚未调度时，队尾仍可能是首按。让松开进入下一发送窗口。
            if let Some(Job::Run {
                operation: Operation::Report(pending_report, Some(ManualFrame::Keyboard(edges))),
                ..
            }) = state.jobs.back_mut()
                && !edges
                    .last()
                    .is_some_and(|tail| Some(tail.edge.edge_seq) == first)
            {
                edges.retain(|old| !same_control(old.edge.change, edge.change));
                edges.push(queued);
                *pending_report = report;
                shared.changed.notify_all();
                return Ok(true);
            }
            ManualFrame::Keyboard(vec![queued])
        } else {
            ManualFrame::Explicit(queued)
        };
        state.jobs.push_back(Job::Run {
            generation,
            operation: Operation::Report(report, Some(frame)),
            done: None,
        });
        shared.changed.notify_all();
        Ok(true)
    }
}

/// 当前连接内的独占写入许可。暂停沿用原实例，多个停止调用可共享同一个 `Arc<ControllerLease>`。
/// 正常结束请显式等待释放回执。丢弃时异步请求兜底归中，保留已经产生的回执。
pub struct ControllerLease {
    port: ControllerPort,
    owner: Arc<LeaseState>,
}

impl ControllerLease {
    /// 返回本次持有的租约标识。暂停后标识不变，换代或释放后旧标识无法写入。
    pub fn token(&self) -> LeaseToken {
        self.owner.token
    }

    /// 同步写出一次完整报告，成功表示主机写完串口。掉线或换代返回 `ControllerLost`。
    /// 已释放或正在停止后返回 `LeaseExpired`，暂停归中清掉的排队写返回 `Busy`。
    pub fn send_report(&self, report: SwitchReport) -> Result<(), ControllerError> {
        self.execute(Operation::Report(report, None))
    }

    /// 封住此前排队的自动输入并等待中立帧写入。成功后仍持有原租约，手动输入继续拦截。
    /// 恢复时调用方可沿用本租约重放其需保持的按键或摇杆状态。
    pub fn neutral_keep_lease(&self) -> NeutralReceipt {
        receipt(
            self.token().connection_generation,
            self.execute(Operation::Neutral(None)),
        )
    }

    /// 停止接受当前租约的动作，清空未开始写入的动作，等待归中并释放租约。
    /// 截止时间为单调时钟 `Instant`。并发调用共享同一次操作和最终回执，采用最早提交的截止时间。
    /// 超期即隔离当前连接，同时缓存失败回执，避免新持有者接到未知手柄状态。释放后仍须显式启用手动。
    pub fn release_with_deadline(&self, deadline: Instant) -> NeutralReceipt {
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        self.begin_stop(&mut state, deadline);
        shared.changed.notify_all();
        loop {
            let expires = match &*self.owner.stop.lock().unwrap() {
                Stop::Done(result) => return result.clone(),
                Stop::Pending(expires) => *expires,
                Stop::Active => unreachable!("停止必须进入等待或终态"),
            };
            let left = expires.saturating_duration_since(Instant::now());
            if left.is_zero() {
                state.finish_stop(&self.owner, Err(ControllerError::TimedOut));
                shared.changed.notify_all();
            } else {
                (state, _) = shared.changed.wait_timeout(state, left).unwrap();
            }
        }
    }

    /// 在已确认当前连接同代、无排队及在途写入且控制器状态已全中立时，静默释放独占租约。
    /// 适用于脚本因首键前迟到复核被拒（`attempted_input == false`）或暂停已归中后的零报文退出；
    /// 释放后 `Drop` 不会补发任何串口字节，手动通道仍保持待机直到显式启用。
    /// 若仍有未完成写入或当前非中立状态，返回 `Busy`，调用方应改用 `release_with_deadline`。
    pub fn release_neutral(&self) -> Result<(), ControllerError> {
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let mut stop = self.owner.stop.lock().unwrap();
        match &*stop {
            Stop::Done(NeutralReceipt::SerialWrite { .. } | NeutralReceipt::DeviceAck { .. }) => {
                return Ok(());
            }
            Stop::Done(NeutralReceipt::Failed { error, .. }) => return Err(error.clone()),
            Stop::Pending(_) => return Err(ControllerError::Busy),
            Stop::Active => {}
        }
        let generation = state.match_owner(&self.owner)?;
        let has_pending_lease_op = state.jobs.iter().any(|job| {
            matches!(
                job,
                Job::Run {
                    generation: g,
                    operation: Operation::Report(_, None) | Operation::Neutral(_),
                    ..
                } if *g == generation
            )
        });
        if state.in_flight_ops > 0
            || has_pending_lease_op
            || state.output.report != SwitchReport::NEUTRAL
        {
            return Err(ControllerError::Busy);
        }
        *stop = Stop::Done(NeutralReceipt::SerialWrite {
            connection_generation: generation,
        });
        drop(stop);
        state.owner = None;
        state.output.lease_active = false;
        state.bump_revision();
        shared.changed.notify_all();
        Ok(())
    }

    fn execute(&self, operation: Operation) -> Result<(), ControllerError> {
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        let generation = state.check_owner(&self.owner)?;
        if matches!(operation, Operation::Neutral(_)) {
            state.cancel_actions(ControllerError::Busy);
        }
        shared.enqueue_and_wait(state, generation, operation)
    }

    fn begin_stop(&self, state: &mut State, deadline: Instant) {
        let mut stop = self.owner.stop.lock().unwrap();
        let generation = self.token().connection_generation;
        match &mut *stop {
            Stop::Done(_) => return,
            Stop::Pending(previous) => {
                *previous = (*previous).min(deadline);
                return;
            }
            Stop::Active => {}
        }
        if let Err(error) = state.match_owner(&self.owner) {
            *stop = Stop::Done(receipt(generation, Err(error)));
            return;
        }
        *stop = Stop::Pending(deadline);
        state.cancel_actions(ControllerError::LeaseExpired);
        state.jobs.push_back(Job::Run {
            generation,
            operation: Operation::Neutral(Some(Arc::clone(&self.owner))),
            done: None,
        });
    }
}

impl Drop for ControllerLease {
    fn drop(&mut self) {
        let shared = &self.port.handle.shared;
        let mut state = shared.state.lock().unwrap();
        self.begin_stop(&mut state, Instant::now() + SERIAL_TIMEOUT);
        shared.changed.notify_all();
    }
}

fn same_control(left: ManualInputChange, right: ManualInputChange) -> bool {
    use ManualInputChange::*;
    match (left, right) {
        (Button { button: a, .. }, Button { button: b, .. }) => a == b,
        (Hat(_), Hat(_)) | (LeftStick(_), LeftStick(_)) | (RightStick(_), RightStick(_)) => true,
        _ => false,
    }
}

fn apply_edge(report: &mut SwitchReport, change: ManualInputChange) -> bool {
    fn replace<T: Eq>(current: &mut T, next: T) -> bool {
        if *current == next {
            return false;
        }
        *current = next;
        true
    }
    match change {
        ManualInputChange::Button { button, pressed } => match (
            report.buttons.iter().position(|key| *key == button),
            pressed,
        ) {
            (Some(index), false) => {
                report.buttons.remove(index);
                true
            }
            (None, true) => {
                report.buttons.push(button);
                true
            }
            _ => false,
        },
        ManualInputChange::Hat(hat) => replace(&mut report.hat, hat),
        ManualInputChange::LeftStick(pos) => replace(&mut report.left_stick, pos),
        ManualInputChange::RightStick(pos) => replace(&mut report.right_stick, pos),
    }
}

fn receipt(connection_generation: u64, result: Result<(), ControllerError>) -> NeutralReceipt {
    match result {
        Ok(()) => NeutralReceipt::SerialWrite {
            connection_generation,
        },
        Err(error) => NeutralReceipt::Failed {
            connection_generation,
            error,
        },
    }
}

#[derive(Default)]
struct Completion(Mutex<Option<Result<(), ControllerError>>>);

struct LeaseState {
    token: LeaseToken,
    stop: Mutex<Stop>,
}

enum Stop {
    Active,
    Pending(Instant),
    Done(NeutralReceipt),
}

enum Job {
    Connect {
        generation: u64,
        port: String,
        transport: Box<dyn SerialTransport>,
        done: Arc<Completion>,
    },
    Run {
        generation: u64,
        operation: Operation,
        done: Option<Arc<Completion>>,
    },
    Retire {
        neutralize: bool,
        deadline: Instant,
        done: Arc<Completion>,
    },
    Close,
}

struct QueuedEdge {
    edge: ManualInputEdge,
    // 源端和串口共享同一份等待预算，排队判断使用 Instant，录制保留源端时间戳。
    expires: Instant,
}

enum ManualFrame {
    Explicit(QueuedEdge),
    // 每个控件至多一个最终赋值，按保留边沿的序号排序。
    Keyboard(Vec<QueuedEdge>),
}

impl ManualFrame {
    fn edges(&self) -> &[QueuedEdge] {
        match self {
            Self::Explicit(edge) => std::slice::from_ref(edge),
            Self::Keyboard(edges) => edges,
        }
    }

    fn expires(&self) -> Instant {
        self.edges()
            .iter()
            .map(|edge| edge.expires)
            .min()
            .expect("手动帧至少有一个输入")
    }
}

enum Operation {
    Report(SwitchReport, Option<ManualFrame>),
    Neutral(Option<Arc<LeaseState>>),
}

struct State {
    output: ControllerOutput,
    revision: u64,
    manual_report: SwitchReport,
    keyboard_ready_at: Option<Instant>,
    first_keyboard_seq: Option<u64>,
    last_edge_seq: Option<u64>,
    next_lease_id: u64,
    owner: Option<Arc<LeaseState>>,
    automation_reservation: Option<LeaseToken>,
    in_flight_ops: usize,
    jobs: VecDeque<Job>,
    manual_taps: Vec<mpsc::Sender<ManualTap>>,
    shutdown: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            output: ControllerOutput {
                connection_generation: 0,
                baud_rate: None,
                manual_state: ManualChannelState::Closed,
                manual_epoch: 0,
                hard_fence_epoch: 0,
                lease_active: false,
                automation_reserved: false,
                report: SwitchReport::NEUTRAL,
            },
            revision: 0,
            manual_report: SwitchReport::NEUTRAL,
            keyboard_ready_at: None,
            first_keyboard_seq: None,
            last_edge_seq: None,
            next_lease_id: 0,
            owner: None,
            automation_reservation: None,
            in_flight_ops: 0,
            jobs: VecDeque::new(),
            manual_taps: Vec::new(),
            shutdown: false,
        }
    }
}

impl State {
    fn bump_revision(&mut self) {
        self.revision += 1;
    }

    fn publish_manual(
        &mut self,
        frame: &ManualFrame,
        mut previous: SwitchReport,
        finished: Instant,
    ) {
        let effective_at_ms = match frame {
            ManualFrame::Explicit(queued) => queued.edge.observed_at_ms,
            ManualFrame::Keyboard(edges) => {
                // 原版在 WriteReport 返回后启动下一窗口，慢写期间接收的最终状态仍需等待完整间隔。
                self.keyboard_ready_at = Some(finished + KEYBOARD_REPORT_INTERVAL);
                // 录制跟随原版 Down/Up 的观察时刻，串口等待只影响发帧，不写入脚本等待。
                edges
                    .iter()
                    .map(|queued| queued.edge.observed_at_ms)
                    .max()
                    .expect("键盘帧至少有一个输入")
            }
        };
        for queued in frame.edges() {
            // 同一窗口可能按下又松开，线上虽有报告但该键没有变化，不能录出虚构的按键。
            if matches!(frame, ManualFrame::Keyboard(_))
                && !apply_edge(&mut previous, queued.edge.change)
            {
                continue;
            }
            let tap = ManualTap {
                edge: queued.edge,
                effective_at_ms,
                report: self.output.report.clone(),
            };
            self.manual_taps.retain(|tx| tx.send(tap.clone()).is_ok());
        }
    }

    fn reserve(&mut self, generation: u64) -> Result<Arc<LeaseState>, ControllerError> {
        if self.owner.is_some() {
            return Err(ControllerError::Busy);
        }
        self.fence_manual();
        self.output.manual_state = ManualChannelState::Standby;
        self.next_lease_id += 1;
        let owner = Arc::new(LeaseState {
            token: LeaseToken {
                connection_generation: generation,
                lease_id: self.next_lease_id,
            },
            stop: Mutex::new(Stop::Active),
        });
        self.owner = Some(Arc::clone(&owner));
        self.output.lease_active = true;
        self.bump_revision();
        Ok(owner)
    }

    fn check_automation_reservation(
        &self,
        reservation: Option<&AutomationReservation>,
    ) -> Result<(), ControllerError> {
        if let Some(reservation) = reservation {
            // SPEC-LOCK: 换代后的手柄仍等任务收尾，但旧任务不得向新连接发送保活或停机按键。
            if reservation.token.connection_generation != self.output.connection_generation {
                return Err(ControllerError::ControllerLost);
            }
        }
        if reservation.map(|reservation| reservation.token) != self.automation_reservation {
            return Err(ControllerError::Busy);
        }
        Ok(())
    }

    fn connected_generation(&self) -> Result<u64, ControllerError> {
        self.output
            .baud_rate
            .map(|_| self.output.connection_generation)
            .ok_or(ControllerError::ControllerLost)
    }

    fn match_owner(&self, owner: &LeaseState) -> Result<u64, ControllerError> {
        let generation = self.connected_generation()?;
        if generation != owner.token.connection_generation {
            return Err(ControllerError::ControllerLost);
        }
        if self
            .owner
            .as_ref()
            .is_none_or(|current| current.token != owner.token)
        {
            return Err(ControllerError::LeaseExpired);
        }
        Ok(generation)
    }

    fn check_owner(&self, owner: &LeaseState) -> Result<u64, ControllerError> {
        let generation = self.match_owner(owner)?;
        if !matches!(*owner.stop.lock().unwrap(), Stop::Active) {
            return Err(ControllerError::LeaseExpired);
        }
        Ok(generation)
    }

    /// 返回队首键盘帧的下一次唤醒时间。先到期就先归中，控制权切换可直接唤醒并删除待发帧。
    fn keyboard_wakeup(&self) -> Option<Instant> {
        let Job::Run {
            operation: Operation::Report(_, Some(frame @ ManualFrame::Keyboard(_))),
            ..
        } = self.jobs.front()?
        else {
            return None;
        };
        self.keyboard_ready_at
            .map(|ready| ready.min(frame.expires()))
    }

    fn next_job(&mut self, now: Instant) -> Option<Job> {
        let job = self.jobs.pop_front()?;
        if let Job::Run {
            generation,
            operation: Operation::Report(_, Some(frame)),
            ..
        } = &job
            && now >= frame.expires()
        {
            // 和接管/关闭共用仲裁锁。到期的队首仍在队中才可能走到这里；此前若已交接，
            // fence_manual 已删除该代的所有待发帧。已交给驱动的上一帧只能在此后归中。
            if matches!(frame, ManualFrame::Keyboard(_)) {
                self.discard_manual_queue();
                self.first_keyboard_seq = None;
            } else {
                self.fence_manual();
                self.output.manual_state = ManualChannelState::Standby;
            }
            self.bump_revision();
            return Some(Job::Run {
                generation: *generation,
                operation: Operation::Neutral(None),
                done: None,
            });
        }
        Some(job)
    }

    fn fence_manual(&mut self) {
        self.discard_manual_queue();
        self.output.hard_fence_epoch = self.output.manual_epoch;
    }

    fn discard_manual_queue(&mut self) {
        self.output.manual_epoch += 1;
        self.manual_report = SwitchReport::NEUTRAL;
        self.jobs.retain(|job| {
            !matches!(
                job,
                Job::Run {
                    operation: Operation::Report(_, Some(_)),
                    ..
                }
            )
        });
    }

    fn cancel_actions(&mut self, error: ControllerError) {
        self.jobs.retain(|job| {
            if let Job::Run {
                operation: Operation::Report(_, None),
                done,
                ..
            } = job
            {
                if let Some(done) = done {
                    *done.0.lock().unwrap() = Some(Err(error.clone()));
                }
                return false;
            }
            true
        });
    }

    fn invalidate(&mut self) {
        if let Some(owner) = self.owner.take() {
            let mut stop = owner.stop.lock().unwrap();
            if matches!(*stop, Stop::Pending(_)) {
                *stop = Stop::Done(receipt(
                    owner.token.connection_generation,
                    Err(ControllerError::ControllerLost),
                ));
            }
        }
        self.jobs.clear();
        self.output.connection_generation += 1;
        self.output.baud_rate = None;
        self.output.manual_state = ManualChannelState::Closed;
        // SPEC-LOCK: 连接换代只撤销旧动作租约，任务收尾前仍不准手动接管新连接。
        self.output.lease_active = false;
        self.output.report = SwitchReport::NEUTRAL;
        self.last_edge_seq = None;
        self.keyboard_ready_at = None;
        self.fence_manual();
        self.bump_revision();
    }

    fn finish_stop(&mut self, owner: &LeaseState, result: Result<(), ControllerError>) {
        let failed = result.is_err();
        {
            let mut stop = owner.stop.lock().unwrap();
            if !matches!(*stop, Stop::Pending(_)) {
                return;
            }
            *stop = Stop::Done(receipt(owner.token.connection_generation, result));
        }
        if failed {
            self.invalidate();
            self.jobs.push_back(Job::Close);
        } else {
            self.owner = None;
            self.output.lease_active = false;
            self.bump_revision();
        }
    }
}

struct Handle {
    shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        // 租约的 Drop 可能刚排入兜底归中。串口线程排空后退出。
        state.shutdown = true;
        state.manual_taps.clear();
        self.shared.changed.notify_all();
    }
}

#[derive(Default)]
struct Shared {
    transition: Mutex<()>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn enqueue_and_wait(
        &self,
        mut state: MutexGuard<'_, State>,
        generation: u64,
        operation: Operation,
    ) -> Result<(), ControllerError> {
        let done = Arc::new(Completion::default());
        state.jobs.push_back(Job::Run {
            generation,
            operation,
            done: Some(Arc::clone(&done)),
        });
        self.changed.notify_all();
        self.wait(state, generation, &done)
    }

    fn wait(
        &self,
        mut state: MutexGuard<'_, State>,
        generation: u64,
        done: &Completion,
    ) -> Result<(), ControllerError> {
        loop {
            if let Some(result) = done.0.lock().unwrap().take() {
                return result;
            }
            if state.output.connection_generation != generation {
                return Err(ControllerError::ControllerLost);
            }
            state = self.changed.wait(state).unwrap();
        }
    }

    fn run(&self) {
        let mut active: Option<Box<dyn SerialTransport>> = None;
        loop {
            let job = {
                let mut state = self.state.lock().unwrap();
                let next = loop {
                    let now = Instant::now();
                    if let Some(wakeup) = state.keyboard_wakeup()
                        && wakeup > now
                    {
                        (state, _) = self.changed.wait_timeout(state, wakeup - now).unwrap();
                    } else if state.jobs.is_empty() && !state.shutdown {
                        let Some(transport) = active.as_ref() else {
                            state = self.changed.wait(state).unwrap();
                            continue;
                        };
                        // 空闲拔线没有读写错误可触发失联。任务入队立即唤醒，探测不占仲裁锁。
                        let timeout;
                        (state, timeout) = self
                            .changed
                            .wait_timeout_while(state, Duration::from_millis(500), |s| {
                                s.jobs.is_empty() && !s.shutdown
                            })
                            .unwrap();
                        if timeout.timed_out() && state.jobs.is_empty() && !state.shutdown {
                            let generation = state.output.connection_generation;
                            drop(state);
                            let connected = transport.is_connected();
                            state = self.state.lock().unwrap();
                            // SPEC-LOCK：只撤销探测时的旧连接，保留任务预留和并发换代的交接作业。
                            if !connected && state.output.connection_generation == generation {
                                state.invalidate();
                                self.changed.notify_all();
                                break Some(Job::Close);
                            }
                        }
                    } else {
                        // 出队即提交给串口线程。接管或换代仍可取消在 30 ms 窗口内等待的键盘动作。
                        break state.next_job(now);
                    }
                };
                if matches!(next, Some(Job::Run { .. })) {
                    state.in_flight_ops += 1;
                }
                next
            };
            match job {
                None => break,
                Some(Job::Close) => close(&mut active),
                Some(Job::Retire {
                    neutralize,
                    deadline,
                    done,
                }) => {
                    // 此写排在已出队的旧报文之后。旧代已封存，不可能有后续按键。
                    let result = if !neutralize {
                        Ok(())
                    } else if Instant::now() >= deadline {
                        Err(ControllerError::TimedOut)
                    } else {
                        active
                            .as_deref_mut()
                            .ok_or(ControllerError::ControllerLost)
                            .and_then(|transport| {
                                transport
                                    .write_all(&SwitchReport::NEUTRAL.to_easycon_bytes(), deadline)
                                    .map_err(io_error)
                            })
                    };
                    close(&mut active);
                    let _state = self.state.lock().unwrap();
                    *done.0.lock().unwrap() = Some(result);
                    self.changed.notify_all();
                }
                Some(Job::Connect {
                    generation,
                    port,
                    mut transport,
                    done,
                }) => {
                    close(&mut active);
                    let result = handshake(transport.as_mut(), &port);
                    let mut state = self.state.lock().unwrap();
                    if state.output.connection_generation == generation {
                        match result {
                            Ok(baud_rate) => {
                                state.output.baud_rate = Some(baud_rate);
                                state.bump_revision();
                                *done.0.lock().unwrap() = Some(Ok(()));
                                active = Some(transport);
                                self.changed.notify_all();
                                continue;
                            }
                            Err(error) => {
                                *done.0.lock().unwrap() = Some(Err(error));
                                state.invalidate();
                            }
                        }
                    }
                    self.changed.notify_all();
                    drop(state);
                    transport.close();
                }
                Some(Job::Run {
                    generation,
                    operation,
                    done,
                }) => {
                    self.run_operation(generation, operation, done.as_deref(), &mut active);
                }
            }
        }
        close(&mut active);
    }

    fn run_operation(
        &self,
        generation: u64,
        operation: Operation,
        done: Option<&Completion>,
        active: &mut Option<Box<dyn SerialTransport>>,
    ) {
        let release = match &operation {
            Operation::Neutral(Some(release)) => Some(release),
            _ => None,
        };
        let (deadline, release_deadline) = {
            let mut state = self.state.lock().unwrap();
            if state.output.connection_generation != generation {
                state.in_flight_ops = state.in_flight_ops.saturating_sub(1);
                return;
            }
            let now = Instant::now();
            let mut deadline = now + SERIAL_TIMEOUT;
            let release_deadline = release.map(|owner| match *owner.stop.lock().unwrap() {
                Stop::Pending(expires) => expires,
                _ => unreachable!("同代归中操作必须正在停止"),
            });
            if let Some(expires) = release_deadline {
                deadline = deadline.min(expires);
            }
            (deadline, release_deadline)
        };
        // SPEC-30: 写入作业只发送手柄报告，归中也是完整的中立报告。
        let report = match &operation {
            Operation::Report(report, _) => report,
            Operation::Neutral(_) => &SwitchReport::NEUTRAL,
        };
        let mut result = if release_deadline.is_some_and(|expires| Instant::now() >= expires) {
            Err(ControllerError::TimedOut)
        } else if let Some(transport) = active.as_deref_mut() {
            transport
                .write_all(&report.to_easycon_bytes(), deadline)
                .map_err(io_error)
        } else {
            Err(ControllerError::ControllerLost)
        };
        let finished = Instant::now();
        let mut state = self.state.lock().unwrap();
        state.in_flight_ops = state.in_flight_ops.saturating_sub(1);
        if state.output.connection_generation != generation {
            return;
        }
        if let Some(owner) = release
            && result.is_ok()
            && matches!(*owner.stop.lock().unwrap(), Stop::Pending(expires) if Instant::now() >= expires)
        {
            result = Err(ControllerError::TimedOut);
        }
        if result.is_ok() {
            let previous = std::mem::replace(&mut state.output.report, report.clone());
            state.bump_revision();
            if let Operation::Report(_, Some(frame)) = &operation {
                state.publish_manual(frame, previous, finished);
            }
        }
        let failed = result.is_err();
        if let Some(done) = done {
            *done.0.lock().unwrap() = Some(result.clone());
        }
        if let Some(owner) = release {
            state.finish_stop(owner, result);
        } else if failed {
            // 部分帧或丢失应答会使设备状态不确定，旧租约和旧端点一起隔离。
            state.invalidate();
            state.jobs.push_back(Job::Close);
        }
        self.changed.notify_all();
    }
}

fn close(active: &mut Option<Box<dyn SerialTransport>>) {
    if let Some(mut old) = active.take() {
        old.close();
    }
}

fn handshake(transport: &mut dyn SerialTransport, port: &str) -> Result<u32, ControllerError> {
    let mut error = ControllerError::ControllerLost;
    for baud_rate in BAUD_RATES {
        let deadline = Instant::now() + SERIAL_TIMEOUT;
        match transport
            .open(port, baud_rate, deadline)
            .and_then(|()| exchange(transport, &HELLO, HELLO_REPLY, deadline))
        {
            Ok(()) => return Ok(baud_rate),
            Err(reason) => {
                error = io_error(reason);
                transport.close();
            }
        }
    }
    Err(error)
}
