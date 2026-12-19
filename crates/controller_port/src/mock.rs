use std::{
    collections::{BTreeMap, VecDeque},
    io,
    sync::{Arc, Condvar, Mutex},
    time::Instant,
};

use crate::{
    SerialTransport, SwitchReport,
    protocol::{HELLO, HELLO_REPLY},
};

type ReportObserver = Box<dyn Fn(&SwitchReport) + Send>;

#[derive(Default)]
struct MockState {
    disconnected: bool,
    hello_replies: BTreeMap<u32, Vec<u8>>,
    writes: Vec<Vec<u8>>,
    reports: Vec<SwitchReport>,
    report_observer: Option<ReportObserver>,
    opens: Vec<(String, u32)>,
    next_error: Option<io::Error>,
    gate: Option<Arc<GateState>>,
}

#[derive(Default)]
struct MockShared {
    state: Mutex<MockState>,
    changed: Condvar,
}

/// 虚拟伊机控。使用与实机相同的协议与仲裁器，默认所有波特率均可握手并确认槽位指令。
/// `clone()` 共享故障配置与记录，克隆本身创建独立的、尚未打开的传输端点。
#[derive(Default)]
pub struct MockEasyConTransport {
    shared: Arc<MockShared>,
    baud_rate: Option<u32>,
    replies: VecDeque<u8>,
}

impl Clone for MockEasyConTransport {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            baud_rate: None,
            replies: VecDeque::new(),
        }
    }
}

impl MockEasyConTransport {
    /// 创建未打开的虚拟端点。保留一个克隆可在生产串口线程运行期间注入故障、检查记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 替换指定波特率（位/秒）的握手应答。空序列模拟无应答，错误字节被协议忽略。
    pub fn set_handshake_reply(&self, baud_rate: u32, bytes: impl Into<Vec<u8>>) {
        self.shared
            .state
            .lock()
            .unwrap()
            .hello_replies
            .insert(baud_rate, bytes.into());
    }

    /// 故障状态为真时打开与收发返回 `NotConnected`，并唤醒已挂起的 I/O。
    /// 恢复虚拟设备后由调用方显式建立新连接。
    pub fn set_disconnected(&self, disconnected: bool) {
        let mut state = self.shared.state.lock().unwrap();
        state.disconnected = disconnected;
        self.shared.changed.notify_all();
    }

    /// 下一次通过门控的写入返回指定 I/O 错误，不记录字节。可传入 `TimedOut` 或系统错误码。
    pub fn fail_next_write(&self, error: io::Error) {
        self.shared.state.lock().unwrap().next_error = Some(error);
    }

    /// 挂起下一次写入，直到门控放行、设备掉线或写入到期。再次设置会替换尚未开始的门控。
    pub fn block_next_write(&self) -> MockWriteGate {
        self.block_write(false)
    }

    /// 记录下一次写入的字节后挂起其完成回执，用于模拟串口写入阻塞在返回阶段。
    pub fn block_next_write_completion(&self) -> MockWriteGate {
        self.block_write(true)
    }

    fn block_write(&self, after_send: bool) -> MockWriteGate {
        let gate = Arc::new(GateState {
            after_send,
            ..GateState::default()
        });
        self.shared.state.lock().unwrap().gate = Some(Arc::clone(&gate));
        MockWriteGate {
            shared: Arc::clone(&self.shared),
            gate,
        }
    }

    /// 返回所有已提交的写入批次，包含握手与控制命令，按实际发送顺序排列。
    pub fn writes(&self) -> Vec<Vec<u8>> {
        self.shared.state.lock().unwrap().writes.clone()
    }

    /// 返回已解析的全部有效手柄报告。握手、命令及失败写入不计入报告。
    pub fn reports(&self) -> Vec<SwitchReport> {
        self.shared.state.lock().unwrap().reports.clone()
    }

    /// 注册在模拟端收到有效报告时执行的探针。探针在报告锁内执行，不能重入此模拟端。
    pub fn observe_reports(&self, observer: impl Fn(&SwitchReport) + Send + 'static) {
        self.shared.state.lock().unwrap().report_observer = Some(Box::new(observer));
    }

    /// 返回已尝试打开的端口名及波特率（位/秒），按实际尝试顺序排列。
    pub fn opens(&self) -> Vec<(String, u32)> {
        self.shared.state.lock().unwrap().opens.clone()
    }

    /// 等待报告总数至少为 `count`。达到时返回真，到单调截止时刻仍不足则返回假。
    pub fn wait_for_reports(&self, count: usize, deadline: Instant) -> bool {
        let state = self.shared.state.lock().unwrap();
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                |state| state.reports.len() < count,
            )
            .unwrap();
        state.reports.len() >= count
    }
}

#[derive(Default)]
struct GateState {
    after_send: bool,
    // 修改与检查均持有虚拟设备状态锁，避免错过条件变量通知。
    state: Mutex<(bool, bool)>,
}

/// 一次慢写门控。可在串口接收字节前或等待完成回执时挂起。
/// 丢弃句柄等效于放行，避免失败的测试留下挂起线程。
pub struct MockWriteGate {
    shared: Arc<MockShared>,
    gate: Arc<GateState>,
}

impl MockWriteGate {
    /// 等到写线程已到门控，或到达单调截止时间。返回是否已进入写入。
    pub fn wait_until_entered(&self, deadline: Instant) -> bool {
        let state = self.shared.state.lock().unwrap();
        let (_state, _) = self
            .shared
            .changed
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                |_| !self.gate.state.lock().unwrap().0,
            )
            .unwrap();
        self.gate.state.lock().unwrap().0
    }

    /// 放行该次写入，可重复调用。掉线和超时优先于放行。
    pub fn release(&self) {
        let _state = self.shared.state.lock().unwrap();
        self.gate.state.lock().unwrap().1 = true;
        self.shared.changed.notify_all();
    }
}

impl Drop for MockWriteGate {
    fn drop(&mut self) {
        self.release();
    }
}

impl SerialTransport for MockEasyConTransport {
    fn open(&mut self, port: &str, baud_rate: u32, deadline: Instant) -> io::Result<()> {
        self.close();
        let mut state = self.shared.state.lock().unwrap();
        state.opens.push((port.to_owned(), baud_rate));
        if state.disconnected {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.baud_rate = Some(baud_rate);
        Ok(())
    }

    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        let baud_rate = self.baud_rate.ok_or(io::ErrorKind::NotConnected)?;
        let mut state = self.shared.state.lock().unwrap();
        let gate = state.gate.take();
        if let Some(gate) = gate.as_ref().filter(|gate| !gate.after_send) {
            gate.state.lock().unwrap().0 = true;
            self.shared.changed.notify_all();
            (state, _) = self
                .shared
                .changed
                .wait_timeout_while(
                    state,
                    deadline.saturating_duration_since(Instant::now()),
                    |state| !state.disconnected && !gate.state.lock().unwrap().1,
                )
                .unwrap();
        }
        if state.disconnected {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(error) = state.next_error.take() {
            return Err(error);
        }
        state.writes.push(bytes.to_vec());
        match bytes {
            bytes if bytes == HELLO => {
                self.replies.extend(
                    state
                        .hello_replies
                        .get(&baud_rate)
                        .map(Vec::as_slice)
                        .unwrap_or(&[HELLO_REPLY]),
                );
            }
            _ => {
                if let Some(report) = <[u8; 8]>::try_from(bytes)
                    .ok()
                    .and_then(SwitchReport::from_easycon_bytes)
                {
                    if let Some(observe) = &state.report_observer {
                        observe(&report);
                    }
                    state.reports.push(report);
                }
            }
        }
        if let Some(gate) = gate.filter(|gate| gate.after_send) {
            gate.state.lock().unwrap().0 = true;
            self.shared.changed.notify_all();
            (state, _) = self
                .shared
                .changed
                .wait_timeout_while(
                    state,
                    deadline.saturating_duration_since(Instant::now()),
                    |state| !state.disconnected && !gate.state.lock().unwrap().1,
                )
                .unwrap();
            if state.disconnected {
                return Err(io::ErrorKind::NotConnected.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        self.shared.changed.notify_all();
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize> {
        if self.baud_rate.is_none() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let mut state = self.shared.state.lock().unwrap();
        if self.replies.is_empty() {
            (state, _) = self
                .shared
                .changed
                .wait_timeout_while(
                    state,
                    deadline.saturating_duration_since(Instant::now()),
                    |state| !state.disconnected,
                )
                .unwrap();
        }
        if state.disconnected {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = buffer.len().min(self.replies.len());
        for (target, value) in buffer.iter_mut().zip(self.replies.drain(..count)) {
            *target = value;
        }
        Ok(count)
    }

    fn clear_input(&mut self, deadline: Instant) -> io::Result<()> {
        if self.baud_rate.is_none() || self.shared.state.lock().unwrap().disconnected {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.replies.clear();
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.baud_rate.is_some() && !self.shared.state.lock().unwrap().disconnected
    }

    fn close(&mut self) {
        self.baud_rate = None;
        self.replies.clear();
    }
}
