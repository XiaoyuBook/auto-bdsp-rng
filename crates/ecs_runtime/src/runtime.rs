use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use ecs_assets::ScriptLocation;

use crate::{
    AdapterError, GamepadSink, LabelEvaluator, PauseSnapshot, ScriptInput, ScriptRunState,
    ScriptStatus,
    compile::{Address, Instruction, Op, ScriptError, ScriptProgram},
    expr::{self, Value},
};

/// 单调脚本时钟。单位为毫秒，原点由调用方决定，同一次运行内不得倒退。
/// 调度器可以与输入和采集层共用同一把时钟。
pub trait RuntimeClock {
    fn now_ms(&self) -> u64;
}

impl<T: RuntimeClock + ?Sized> RuntimeClock for &T {
    fn now_ms(&self) -> u64 {
        (**self).now_ms()
    }
}

/// 以构造时刻为原点的实时时钟。脚本运行时不读取系统墙钟。
#[derive(Clone, Debug)]
pub struct MonotonicClock(Instant);

impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl RuntimeClock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

/// 可由测试或回放驱动的毫秒时钟，克隆后共享同一个时间值。
#[derive(Clone, Debug, Default)]
pub struct VirtualClock(Arc<AtomicU64>);

impl VirtualClock {
    /// 在当前值上增加指定毫秒数，到达整数上限则饱和，返回更新后的时间。
    pub fn advance(&self, millis: u64) -> u64 {
        let old = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |now| {
                Some(now.saturating_add(millis))
            })
            .expect("更新始终有值");
        old.saturating_add(millis)
    }
}

impl RuntimeClock for VirtualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// `PRINT`、`ALERT` 与可选的 `BEEP` 输出通道。可将通知转发给宿主。
pub trait ScriptOutput {
    /// 处理来自 `location` 的日志文本。
    fn print(&mut self, message: &str, location: &ScriptLocation) -> Result<(), AdapterError>;
    /// 处理来自 `location` 的通知文本。适配器失败会在该行终止脚本。
    fn alert(&mut self, message: &str, location: &ScriptLocation) -> Result<(), AdapterError>;
    /// 处理蜂鸣频率（Hz）及持续时间（ms）。默认忽略声音。
    fn beep(
        &mut self,
        _frequency_hz: u16,
        _duration_ms: u32,
        _location: &ScriptLocation,
    ) -> Result<(), AdapterError> {
        Ok(())
    }
}

/// 通过闭包将解释器输出接到宿主。第一个参数表示 `ALERT`，否则为 `PRINT`。
impl<F> ScriptOutput for F
where
    F: FnMut(bool, &str, &ScriptLocation) -> Result<(), AdapterError>,
{
    fn print(&mut self, message: &str, location: &ScriptLocation) -> Result<(), AdapterError> {
        self(false, message, location)
    }

    fn alert(&mut self, message: &str, location: &ScriptLocation) -> Result<(), AdapterError> {
        self(true, message, location)
    }
}

/// 宿主显式注册的 `EXTERN FUNC` 回调。模块字符串来自 `FROM`，由宿主选择已注册的绑定。
/// `args` 按声明顺序传入。缺少绑定和调用失败均由解释器在调用行报告并释放输入。
pub trait ScriptExternal {
    fn call(
        &mut self,
        module: &str,
        function: &str,
        args: &[crate::ScriptValue],
        location: &ScriptLocation,
    ) -> Result<crate::ScriptValue, AdapterError>;
}

/// 一次调度的结果。`Waiting` 携带剩余毫秒，宿主可等待定时器或控制消息。
/// `Runnable` 表示当前还有工作，应在下一调度片继续驱动。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptProgress {
    Runnable,
    Waiting(u32),
    Paused,
    Finished,
}

type FirstInputHook<'a> = dyn FnMut(&ScriptLocation) -> Result<(), AdapterError> + 'a;

#[derive(Clone, Copy)]
enum Cursor {
    At(usize),
    After(usize),
}

impl Cursor {
    fn pc(self) -> usize {
        match self {
            Self::At(pc) => pc,
            Self::After(pc) => pc + 1,
        }
    }
}

struct Waiting {
    deadline: u64,
    remaining: u32,
    release: Option<ScriptInput>,
    instruction: usize,
}

struct CountedLoop {
    variable: Option<(bool, String)>,
    current: i64,
    bound: i64,
    step: i64,
    previous: Option<Value>,
}

#[derive(Default)]
struct Frame {
    // SPEC-30：键首位区分导入库单 $ 和入口变量。每次运行独立保存，暂停热改保留原键。
    vars: BTreeMap<(bool, String), Value>,
    loops: BTreeMap<Address, CountedLoop>,
    caller: Option<usize>,
    returns: String,
}

/// 单线程间歇驱动的脚本解释器。宿主串行调用所有控制方法，通常在收到取消、
/// 暂停、继续消息或定时器通知时驱动。`poll` 从不阻塞等待计时器。
/// 运行持有输入适配器的独占借用。暂停只调用归中，终态才通知适配器释放运行租约。
pub struct ScriptRuntime<'a, C: RuntimeClock> {
    program: ScriptProgram,
    clock: C,
    sink: &'a mut dyn GamepadSink,
    labels: &'a mut dyn LabelEvaluator,
    output: Option<&'a mut dyn ScriptOutput>,
    external: Option<&'a mut dyn ScriptExternal>,
    first_hook: Option<Box<FirstInputHook<'a>>>,
    run_id: String,
    started_at: u64,
    state: ScriptRunState,
    cursor: Cursor,
    last: Option<usize>,
    values: Vec<Value>,
    frames: Vec<Frame>,
    parameter_overrides: BTreeMap<String, Value>,
    visited: BTreeSet<Address>,
    wait: Option<Waiting>,
    held: Vec<ScriptInput>,
    paused_at: u64,
    output_started: bool,
    physically_neutral: bool,
    settled: bool,
    random: u64,
}

impl<'a, C: RuntimeClock> ScriptRuntime<'a, C> {
    /// 在正常完成后核对本次入口主流程是否执行了指定变量的赋值。只读，不启动或恢复脚本。
    /// 名称含前缀，未执行、仅在导入库或函数内执行均返回 `false`。失败或取消仍以执行结果为准。
    pub fn assigned_in_entry(&self, name: &str) -> bool {
        // SPEC-05/09：变量缺失时读取会得到零，不能据此认定已注入。复用热改保存的实际执行地址。
        self.program.code.iter().any(|ins| {
            matches!(&ins.op, Op::Set(key) if key == name)
                && ins.address[0] + 1 == self.program.units.len()
                && !self.program.in_function(&ins.address)
                && self.visited.contains(&ins.address)
        })
    }

    /// 创建运行状态。位置在第一条语句之前，此时未发送输入或调用视觉适配器。
    /// `run_id` 由宿主提供，用于对应暂停快照和租约。
    pub fn new(
        run_id: impl Into<String>,
        program: ScriptProgram,
        clock: C,
        sink: &'a mut dyn GamepadSink,
        labels: &'a mut dyn LabelEvaluator,
    ) -> Self {
        let started_at = clock.now_ms();
        Self {
            program,
            clock,
            sink,
            labels,
            run_id: run_id.into(),
            started_at,
            output: None,
            external: None,
            first_hook: None,
            state: ScriptRunState {
                status: ScriptStatus::Running,
                ..Default::default()
            },
            cursor: Cursor::At(0),
            last: None,
            values: Vec::new(),
            frames: vec![Frame::default()],
            parameter_overrides: BTreeMap::new(),
            visited: BTreeSet::new(),
            wait: None,
            held: Vec::new(),
            paused_at: 0,
            output_started: false,
            physically_neutral: true,
            settled: false,
            random: started_at ^ 0x9e3779b97f4a7c15,
        }
    }

    /// 为本次执行覆盖脚本 `_` 参数的声明值。冻结程序和其他运行保持独立。
    pub fn with_parameter_overrides(
        mut self,
        overrides: impl IntoIterator<Item = (String, crate::ScriptValue)>,
    ) -> Self {
        self.parameter_overrides.extend(
            overrides
                .into_iter()
                .filter(|(name, _)| name.starts_with('_')),
        );
        self
    }

    /// 覆盖入口指定的单 `$` 局部变量第一次赋值（保留类型检查和后续可写语义）。
    /// 名称含 `$`，非法名称忽略；覆盖只作用于当前解释器实例。
    pub fn with_local_initializer(mut self, name: &str, value: crate::ScriptValue) -> Self {
        // SPEC-05: 过场后的旧版脚本仍使用普通变量声明地下过帧开关。
        if name.starts_with('$') && !name.starts_with("$$") && expr::variable(name) {
            self.parameter_overrides.insert(name.into(), value);
        }
        self
    }

    /// 设置可选的日志、告警和声音接收器。未设置时依然执行表达式并忽略输出。
    pub fn with_output(mut self, output: &'a mut dyn ScriptOutput) -> Self {
        self.output = Some(output);
        self
    }

    /// 注册外部函数回调。脚本运行到相应调用时经宿主绑定执行。
    pub fn with_external(mut self, external: &'a mut dyn ScriptExternal) -> Self {
        self.external = Some(external);
        self
    }

    /// 设置首条物理输入前的复核。钩子在即将调用 `GamepadSink::apply` 时运行一次。
    /// 返回错误会终止脚本，适配器不会收到任何输入或归中报文。
    pub fn with_before_first_input(
        mut self,
        hook: impl FnMut(&ScriptLocation) -> Result<(), AdapterError> + 'a,
    ) -> Self {
        self.first_hook = Some(Box::new(hook));
        self
    }

    /// 读取运行状态。运行中的等待按当前毫秒时钟重新计算，暂停时返回冻结值。
    pub fn state(&self) -> ScriptRunState {
        let mut state = self.state.clone();
        state.wait_left_ms = self.wait.as_ref().map(|w| {
            if state.status == ScriptStatus::Paused {
                w.remaining
            } else {
                self.remaining(w)
            }
        });
        state
    }

    /// 返回当前暂停快照。无暂停时返回 `None`。快照仅用于观察，续跑由解释器管理。
    pub fn pause_snapshot(&self) -> Option<PauseSnapshot> {
        if self.state.status != ScriptStatus::Paused {
            return None;
        }
        Some(PauseSnapshot {
            run_id: self.run_id.clone(),
            position: self.location(),
            paused_at_ms: self.paused_at,
            wait_left_ms: self.wait.as_ref().map(|w| w.remaining),
            held_inputs: self.held.clone(),
        })
    }

    /// 执行最多 `budget` 条字节码指令。等待时立即返回当前剩余毫秒。
    /// 执行或 I/O 错误会上报原文行号，并先尝试归中及释放。同一运行不重复清理。
    pub fn poll(&mut self, budget: usize) -> Result<ScriptProgress, ScriptError> {
        match self.state.status {
            ScriptStatus::Paused | ScriptStatus::Pausing => return Ok(ScriptProgress::Paused),
            ScriptStatus::Running => {}
            _ => return Ok(ScriptProgress::Finished),
        }
        if let Some(wait) = &self.wait {
            let left = self.remaining(wait);
            if left > 0 {
                return Ok(ScriptProgress::Waiting(left));
            }
            let release = self.wait.take().and_then(|w| w.release);
            if let Some(release) = release
                && let Err(err) = self.send(release, &self.location())
            {
                return Err(self.fail(err));
            }
        }
        for _ in 0..budget {
            let pc = self.cursor.pc();
            let instruction = self.program.code[pc].clone();
            self.state.position = Some(instruction.location.clone());
            self.last = Some(pc);
            self.cursor = Cursor::After(pc);
            if self.program.signatures.contains_key(&instruction.address) {
                self.visited.insert(instruction.address.clone());
            }
            if let Err(err) = self.step(pc, instruction) {
                return Err(self.fail(err));
            }
            if let Some(wait) = &self.wait {
                return Ok(ScriptProgress::Waiting(self.remaining(wait)));
            }
            if self.state.status == ScriptStatus::Idle {
                return Ok(ScriptProgress::Finished);
            }
        }
        Ok(ScriptProgress::Runnable)
    }

    /// 冻结当前执行位置和等待剩余毫秒，并归中手柄。成功后仍持有原租约。
    /// 重复暂停返回同一快照。归中失败时运行进入错误终态并尝试清理。
    pub fn pause(&mut self) -> Result<PauseSnapshot, ScriptError> {
        if let Some(snapshot) = self.pause_snapshot() {
            return Ok(snapshot);
        }
        if self.state.status != ScriptStatus::Running {
            return Err(self.error("SCRIPT_STATE", "只有运行中的脚本可以暂停"));
        }
        self.paused_at = self.clock.now_ms();
        if let Some(wait) = &mut self.wait {
            wait.remaining = wait.deadline.saturating_sub(self.paused_at) as u32;
        }
        self.state.status = ScriptStatus::Pausing;
        // 首输入前已处于中立，无须写归中包。迟到复核因此仍能保证零报文。
        if self.output_started
            && let Err(err) = self.sink.neutral_for_pause()
        {
            let err = adapter(err, &self.location());
            return Err(self.fail(err));
        }
        self.physically_neutral = true;
        self.state.status = ScriptStatus::Paused;
        Ok(self.pause_snapshot().expect("已归中并进入暂停"))
    }

    /// 验证并安装新程序。只接受暂停状态，且已执行的语句和导入单元必须兼容。
    /// 原文行号可移动。任一检查失败时保留原程序、剩余等待及暂停状态。
    pub fn live_edit(&mut self, program: ScriptProgram) -> Result<(), ScriptError> {
        if self.state.status != ScriptStatus::Paused {
            return Err(self.error("SCRIPT_STATE", "只有暂停中的脚本可以热改"));
        }
        if self.program.units != program.units {
            return Err(self.error("SCRIPT_EDIT", "暂停后不能增删或重新排列导入库"));
        }
        for address in &self.visited {
            if self.program.signatures.get(address) != program.signatures.get(address) {
                let location = self
                    .program
                    .positions
                    .get(&(address.clone(), 0))
                    .map(|pc| self.program.code[*pc].location.clone())
                    .unwrap_or_else(|| self.location());
                return Err(ScriptError::new(
                    "SCRIPT_EDIT",
                    "这条语句已执行或正在执行，请恢复该处后再继续",
                    &location,
                ));
            }
        }
        let remap = |pc: usize| {
            let old = &self.program.code[pc];
            program
                .positions
                .get(&(old.address.clone(), old.phase))
                .copied()
                .ok_or_else(|| {
                    ScriptError::new("SCRIPT_EDIT", "找不到兼容的续跑位置", &old.location)
                })
        };
        let cursor = match self.cursor {
            Cursor::At(pc) => Cursor::At(remap(pc)?),
            Cursor::After(pc) => Cursor::After(remap(pc)?),
        };
        let last = self.last.map(remap).transpose()?;
        let wait = self
            .wait
            .as_ref()
            .map(|w| remap(w.instruction))
            .transpose()?;
        let callsites = self
            .frames
            .iter()
            .map(|f| f.caller.map(remap).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        self.program = program;
        self.cursor = cursor;
        self.last = last;
        self.state.position = last.map(|pc| self.program.code[pc].location.clone());
        if let (Some(wait), Some(pc)) = (&mut self.wait, wait) {
            wait.instruction = pc;
        }
        for (frame, caller) in self.frames.iter_mut().zip(callsites) {
            frame.caller = caller;
        }
        Ok(())
    }

    /// 按暂停前的顺序恢复持续输入。恢复完成时重设等待截止时间，保证冻结的毫秒数完整走完。
    /// 只能从暂停状态调用。输入失败会报告当前行并清理租约。
    pub fn resume(&mut self) -> Result<(), ScriptError> {
        if self.state.status != ScriptStatus::Paused {
            return Err(self.error("SCRIPT_STATE", "只有暂停中的脚本可以继续"));
        }
        let location = self.location();
        for input in self.held.clone() {
            // 恢复用原租约。归中后任意一次恢复发送失败，也要尝试释放之前已写出的输入。
            self.physically_neutral = false;
            if let Err(error) = self.sink.apply(&input) {
                return Err(self.fail(adapter(error, &location)));
            }
        }
        if let Some(wait) = &mut self.wait {
            wait.deadline = self
                .clock
                .now_ms()
                .saturating_add(u64::from(wait.remaining));
        }
        self.state.status = ScriptStatus::Running;
        Ok(())
    }

    /// 停止当前运行并清理租约。可在任意调度边界调用，包括等待或暂停期间。
    /// 重复停止不发送额外报文。清理失败返回错误并锁定终态。
    pub fn stop(&mut self) -> Result<(), ScriptError> {
        if self.settled {
            return Ok(());
        }
        self.state.status = ScriptStatus::Stopping;
        self.finish().map_err(|err| self.fail(err))
    }

    fn remaining(&self, wait: &Waiting) -> u32 {
        wait.deadline
            .saturating_sub(self.clock.now_ms())
            .try_into()
            .unwrap_or(u32::MAX)
    }
    fn location(&self) -> ScriptLocation {
        self.state
            .position
            .clone()
            .unwrap_or_else(|| self.program.code[0].location.clone())
    }
    fn error(&self, code: &str, reason: &str) -> ScriptError {
        ScriptError::new(code, reason, &self.location())
    }

    fn cleanup(&mut self) -> Result<(), ScriptError> {
        if self.settled {
            return Ok(());
        }
        self.settled = true;
        let location = self.location();
        let mut failure = None;
        if !self.physically_neutral {
            for input in &self.held {
                if let Err(err) = self.sink.apply(&release_for(input)) {
                    failure.get_or_insert(err);
                }
            }
            self.physically_neutral = failure.is_none();
        }
        // 终态由租约适配器确认。若从未尝试写入，回调必须按未使用的租约释放，不能发中立包。
        if let Err(err) = self
            .sink
            .release_after_run(self.output_started, self.physically_neutral)
        {
            failure.get_or_insert(err);
        }
        self.wait = None;
        self.held.clear();
        failure.map_or(Ok(()), |err| Err(adapter(err, &location)))
    }

    fn finish(&mut self) -> Result<(), ScriptError> {
        self.cleanup()?;
        self.state.status = ScriptStatus::Idle;
        self.state.position = None;
        Ok(())
    }

    fn fail(&mut self, mut error: ScriptError) -> ScriptError {
        if let Err(clean) = self.cleanup() {
            error
                .message
                .push_str(&format!("；释放失败：{}", clean.message));
        }
        self.state.status = ScriptStatus::Error;
        self.state.position = Some(error.location.clone());
        self.state.error = Some(error.to_string());
        error
    }

    fn send(&mut self, input: ScriptInput, location: &ScriptLocation) -> Result<(), ScriptError> {
        if !self.output_started {
            if let Some(mut before) = self.first_hook.take() {
                before(location).map_err(|err| adapter(err, location))?;
            }
            self.output_started = true;
        }
        // DOWN 的适配器错误可能发生在设备已经收到报文之后，因此提前记入应释放集合。
        let tracked = is_held(&input);
        if tracked && !self.held.iter().any(|old| same_input(old, &input)) {
            self.held.push(input.clone());
        }
        self.physically_neutral = self.held.is_empty();
        self.sink
            .apply(&input)
            .map_err(|err| adapter(err, location))?;
        if let ScriptInput::Button { key, pressed } = &input
            && let Some(bits) = crate::direction_bits(key)
        {
            // SPEC-29/30：方向按位生效。新按下的键接管重叠位，松开只留下未涉及的轴。
            // 例如先按住上，再点右上，抬起右上后不能在继续脚本时重新按上。
            self.held.retain_mut(|old| {
                let ScriptInput::Button { key: previous, .. } = old else {
                    return true;
                };
                let Some(held) = crate::direction_bits(previous) else {
                    return true;
                };
                if held & bits == 0 || (*pressed && previous == key) {
                    return true;
                }
                *previous = match held & !bits {
                    1 => "UP",
                    2 => "DOWN",
                    4 => "LEFT",
                    8 => "RIGHT",
                    _ => return false,
                }
                .into();
                true
            });
        } else if let Some(existing) = self.held.iter().position(|old| same_input(old, &input)) {
            if tracked {
                self.held[existing] = input;
            } else {
                self.held.remove(existing);
            }
        }
        self.physically_neutral = self.held.is_empty();
        Ok(())
    }

    fn begin_wait(&mut self, pc: usize, duration: u32, release: Option<ScriptInput>) {
        let deadline = self.clock.now_ms().saturating_add(u64::from(duration));
        self.wait = Some(Waiting {
            deadline,
            release,
            instruction: pc,
            remaining: duration,
        });
    }

    /// 变量在当前作用域的键，以及它是否在当前调用帧里。
    /// SPEC-30：库函数只查当前调用帧和库内声明的变量，不能取到入口的同名时长。
    fn variable(&self, address: &Address, name: &str) -> Result<((bool, String), bool), String> {
        let key = self.program.variable_key(address, name.to_owned());
        let local = self.frames.last().expect("有主帧").vars.contains_key(&key);
        let present = local || self.frames[0].vars.contains_key(&key);
        if !present
            && self.frames.len() > 1
            && !self.program.import_globals.contains(&key)
            && self
                .program
                .import_globals
                .contains(&(!key.0, key.1.clone()))
        {
            // 原版在未进入 WHILE 时，函数内局部变量未赋值，不能串用对方的值或按 0 发键。
            return Err(format!("变量 {} 尚未赋值", key.1));
        }
        Ok((key, local))
    }

    /// `Read` 之后紧跟「常量或普通变量 + Index」时，返回那个下标的值。
    fn plain_index(&self, pc: usize) -> Result<Option<Value>, ScriptError> {
        let (Some(next), Some(Instruction { op: Op::Index, .. })) =
            (self.program.code.get(pc + 1), self.program.code.get(pc + 2))
        else {
            return Ok(None);
        };
        match &next.op {
            Op::Push(value) => Ok(Some(value.clone())),
            Op::Read(name) if !name.starts_with('@') && !name.eq_ignore_ascii_case("$$TIME") => {
                let (key, local) = self.variable(&next.address, name).map_err(|message| {
                    ScriptError::new("SCRIPT_RUNTIME", message, &next.location)
                })?;
                let frame = if local {
                    self.frames.last().expect("有主帧")
                } else {
                    &self.frames[0]
                };
                Ok(Some(frame.vars.get(&key).cloned().unwrap_or(Value::Int(0))))
            }
            _ => Ok(None),
        }
    }

    fn pop(&mut self) -> Value {
        self.values.pop().expect("编译器保证操作数栈平衡")
    }
    fn args(&mut self, count: usize) -> Vec<Value> {
        self.values.split_off(self.values.len() - count)
    }
    fn frame(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("运行期间存在主帧")
    }

    fn step(
        &mut self,
        pc: usize,
        Instruction {
            op,
            location: loc,
            address,
            ..
        }: Instruction,
    ) -> Result<(), ScriptError> {
        let script = |message: String| ScriptError::new("SCRIPT_RUNTIME", message, &loc);
        let duration = |value: Value| {
            value
                .int()
                .and_then(|value| u32::try_from(value).map_err(|_| "持续毫秒数不能小于 0".into()))
                .map_err(script)
        };
        match op {
            Op::Mark => {}
            Op::Push(value) => self.values.push(value),
            Op::Read(name) => {
                let value = if let Some(label) = name.strip_prefix('@') {
                    let score = self
                        .labels
                        .evaluate(label, &loc)
                        .map_err(|err| adapter(err, &loc))?;
                    Value::Int(score)
                } else if name.eq_ignore_ascii_case("$$TIME") {
                    Value::Int(self.clock.now_ms().saturating_sub(self.started_at) as i32)
                } else {
                    let (key, local) = self.variable(&address, &name).map_err(script)?;
                    let value = if local {
                        self.frames.last().expect("有主帧").vars.get(&key)
                    } else {
                        self.frames[0].vars.get(&key)
                    };
                    // `$表[$i]`、`$表[3]`：紧随其后的是常量或变量下标再取元素时只取那一项，
                    // 不复制整表，遍历大表不再是平方级（FR-43）。下标没有副作用，先后求值结果相同。
                    if let Some(Value::Array(items)) = value
                        && let Some(index) = self.plain_index(pc)?
                    {
                        let offset = index.int().map_err(script)?;
                        let offset =
                            usize::try_from(offset).map_err(|_| script("索引超出范围".into()))?;
                        let item = items
                            .get(offset)
                            .cloned()
                            .ok_or_else(|| script("索引超出范围或不能索引该类型".into()))?;
                        self.values.push(item);
                        self.cursor = Cursor::After(pc + 2);
                        return Ok(());
                    }
                    // 紧随其后的元素赋值会立即把整表写回同一变量，直接取出避免每次整表复制。
                    let in_place = matches!(
                        self.program.code.get(pc + 1).map(|ins| &ins.op),
                        Some(Op::SetIndex { .. })
                    );
                    match value {
                        // 占位仍是数组，紧接的 Set 检查类型时与原值一致。
                        Some(Value::Array(_)) if in_place => {
                            let frame = if local {
                                self.frames.last_mut().expect("有主帧")
                            } else {
                                &mut self.frames[0]
                            };
                            let slot = frame.vars.get_mut(&key).expect("已确认存在");
                            std::mem::replace(slot, Value::Array(Vec::new()))
                        }
                        Some(value) => value.clone(),
                        None => Value::Int(0),
                    }
                };
                self.values.push(value);
            }
            Op::Set(name) => {
                let mut value = self.pop();
                let key = self.program.variable_key(&address, name);
                let name = &key.1;
                // SPEC-05/09：任务只覆盖入口的单 $ 初值，导入库先运行也不能消费该覆盖。
                if !key.0
                    && self.frames.len() == 1
                    && !self.frames[0].vars.contains_key(&key)
                    && let Some(overridden) = self.parameter_overrides.get(name)
                {
                    if std::mem::discriminant(overridden) != std::mem::discriminant(&value) {
                        return Err(script(format!("参数 {name} 的覆盖类型不匹配")));
                    }
                    value = overridden.clone();
                }
                if self
                    .frame()
                    .loops
                    .values()
                    .any(|state| state.variable.as_ref() == Some(&key))
                {
                    return Err(script(format!("循环计数变量 {name} 是只读的")));
                }
                let global = name.starts_with("$$")
                    || (!self.frame().vars.contains_key(&key)
                        && (self.frames[0].vars.contains_key(&key)
                            || self.program.import_globals.contains(&key)));
                let scope = if global {
                    &mut self.frames[0]
                } else {
                    self.frame()
                };
                if let Some(old) = scope.vars.get(&key) {
                    if name.starts_with('_') {
                        return Err(script(format!("参数 {name} 是只读的")));
                    }
                    if std::mem::discriminant(old) != std::mem::discriminant(&value) {
                        return Err(script(format!("不能修改变量 {name} 的类型")));
                    }
                }
                scope.vars.insert(key, value);
            }
            Op::Unary(op) => {
                let value = self.pop();
                self.values.push(expr::unary(&op, value).map_err(script)?);
            }
            Op::Binary(op) => {
                let right = self.pop();
                let left = self.pop();
                self.values
                    .push(expr::binary(&op, left, right).map_err(script)?);
            }
            Op::Bool => {
                let v = self.pop().truth();
                self.values.push(Value::Bool(v));
            }
            Op::Branch { truth, target } => {
                if self.pop().truth() == truth {
                    self.cursor = Cursor::At(target);
                }
            }
            Op::Jump(target) => self.cursor = Cursor::At(target),
            Op::Call(name, count) => {
                let args = self.args(count);
                self.call(pc, &name, args, &loc)?;
            }
            Op::Pop => {
                self.pop();
            }
            Op::Array(n) => {
                let values = self.args(n);
                if values
                    .windows(2)
                    .any(|v| std::mem::discriminant(&v[0]) != std::mem::discriminant(&v[1]))
                {
                    return Err(script("数组元素类型必须一致".into()));
                }
                self.values.push(Value::Array(values));
            }
            Op::Concat(n) => {
                let text = self.args(n).iter().map(ToString::to_string).collect();
                self.values.push(Value::Text(text));
            }
            Op::Index => {
                let offset = self.pop().int().map_err(script)?;
                let value = self.pop();
                let item = index_value(value, offset).map_err(script)?;
                self.values.push(item);
            }
            Op::SetIndex { depth, op } => {
                // 下标与右值先求值，最后才读取数组，函数调用对同一数组的修改不会被旧快照覆盖。
                let container = self.pop();
                let value = self.pop();
                let indices = self.args(depth);
                let replaced =
                    set_index(container, &indices, value, op.as_deref()).map_err(script)?;
                self.values.push(replaced);
            }
            Op::Slice => {
                let end = self.pop();
                let start = self.pop();
                let value = self.pop();
                self.values
                    .push(slice_value(value, start, end).map_err(script)?);
            }
            Op::Wait => {
                let time = duration(self.pop())?;
                self.begin_wait(pc, time, None);
            }
            Op::Button {
                key,
                pressed,
                timed,
            } => {
                let time = if timed {
                    Some(duration(self.pop())?)
                } else {
                    None
                };
                let input = ScriptInput::Button { key, pressed };
                let release = release_for(&input);
                self.send(input, &loc)?;
                if let Some(time) = time {
                    self.begin_wait(pc, time, Some(release));
                }
            }
            Op::Stick { side, polar, timed } => {
                let time = if timed {
                    Some(duration(self.pop())?)
                } else {
                    None
                };
                let (x, y) = if polar {
                    angle(self.pop().number().map_err(script)?)
                } else {
                    let convert = |v: Value| {
                        v.int()
                            .and_then(|n| {
                                u8::try_from(n).map_err(|_| "摇杆坐标必须在 0..=255".into())
                            })
                            .map_err(script)
                    };
                    let y = convert(self.pop())?;
                    (convert(self.pop())?, y)
                };
                let input = ScriptInput::Stick { side, x, y };
                let release = release_for(&input);
                self.send(input, &loc)?;
                if let Some(time) = time {
                    self.begin_wait(pc, time, Some(release));
                }
            }
            Op::Output { alert } => {
                let message = self.pop().to_string();
                self.output(alert, &message, &loc)?;
            }
            Op::LoopInit(variable) => {
                // SPEC-30：计数器只遮蔽本侧变量，NEXT 和多层 BREAK 按原键还原。
                let variable = variable.map(|name| self.program.variable_key(&address, name));
                let (current, bound, step) = if variable.is_some() {
                    let step = self.pop().int().map_err(script)?;
                    let bound = self.pop().int().map_err(script)?;
                    let current = self.pop().int().map_err(script)?;
                    if step == 0 {
                        return Err(script("FOR 步长不能为 0".into()));
                    }
                    (i64::from(current), i64::from(bound), i64::from(step))
                } else {
                    (1, i64::from(self.pop().int().map_err(script)?), 1)
                };
                let frame = self.frame();
                let previous = variable.as_ref().and_then(|v| frame.vars.get(v).cloned());
                frame.loops.insert(
                    address,
                    CountedLoop {
                        variable,
                        current,
                        bound,
                        step,
                        previous,
                    },
                );
            }
            Op::LoopTest { owner, target } => {
                let frame = self.frame();
                let state = &frame.loops[&owner];
                if (state.step > 0 && state.current > state.bound)
                    || (state.step < 0 && state.current < state.bound)
                {
                    self.cursor = Cursor::At(target);
                } else if let Some(name) = &state.variable {
                    frame
                        .vars
                        .insert(name.clone(), Value::Int(state.current as i32));
                }
            }
            Op::LoopNext(owner) => {
                let state = self.frame().loops.get_mut(&owner).expect("循环已经初始化");
                state.current += state.step;
            }
            Op::LoopDrop(owner) => {
                let frame = self.frame();
                if let Some(state) = frame.loops.remove(&owner)
                    && let Some(variable) = state.variable
                {
                    if let Some(value) = state.previous {
                        frame.vars.insert(variable, value);
                    } else {
                        frame.vars.remove(&variable);
                    }
                }
            }
            Op::Return => {
                let value = self.pop();
                let frame = self.frames.pop().expect("存在调用帧");
                let value = declared(value, &frame.returns).map_err(script)?;
                self.values.push(value);
                self.cursor = Cursor::After(frame.caller.expect("函数由调用进入"));
            }
            Op::Halt => self.finish()?,
        }
        Ok(())
    }

    fn output(
        &mut self,
        alert: bool,
        message: &str,
        loc: &ScriptLocation,
    ) -> Result<(), ScriptError> {
        if let Some(output) = &mut self.output {
            (if alert {
                output.alert(message, loc)
            } else {
                output.print(message, loc)
            })
            .map_err(|err| adapter(err, loc))?;
        }
        Ok(())
    }

    fn call(
        &mut self,
        pc: usize,
        name: &str,
        mut args: Vec<Value>,
        loc: &ScriptLocation,
    ) -> Result<(), ScriptError> {
        let script = |s: String| ScriptError::new("SCRIPT_RUNTIME", s, loc);
        let value = match name.to_ascii_uppercase().as_str() {
            "WAIT" => {
                let time = args
                    .first()
                    .unwrap_or(&Value::Int(50))
                    .int()
                    .map_err(script)?;
                self.begin_wait(
                    pc,
                    u32::try_from(time).map_err(|_| script("等待毫秒数不能小于 0".into()))?,
                    None,
                );
                Value::Void
            }
            "PRINT" | "ALERT" => {
                let message = args.first().map(ToString::to_string).unwrap_or_default();
                self.output(name.eq_ignore_ascii_case("ALERT"), &message, loc)?;
                Value::Void
            }
            "TIME" => Value::Int(self.clock.now_ms().saturating_sub(self.started_at) as i32),
            "RAND" => {
                let bound = args
                    .first()
                    .unwrap_or(&Value::Int(100))
                    .int()
                    .map_err(script)?
                    .max(0);
                let mut x = self.random.max(1);
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.random = x;
                Value::Int(if bound == 0 {
                    0
                } else {
                    (x % (bound as u64)) as i32
                })
            }
            "LEN" => length_value(&args[0]).map_err(script)?,
            // 文字识别交给宿主的外部函数表，模块名固定为 `@builtin`。
            "OCR" => {
                // 与自动任务预检一致：前四参为整数坐标，第五参为语言名。
                for arg in &args[..4] {
                    arg.int().map_err(script)?;
                }
                if !matches!(args[4], Value::Text(_)) {
                    return Err(script("OCR 的第 5 个参数必须是字符串".into()));
                }
                let provider = self
                    .external
                    .as_mut()
                    .ok_or_else(|| script("OCR 没有宿主实现".into()))?;
                let value = provider
                    .call("@builtin", "OCR", &args, loc)
                    .map_err(|err| adapter(err, loc))?;
                match value {
                    Value::Text(_) => value,
                    _ => return Err(script("OCR 必须返回字符串".into())),
                }
            }
            "APPEND" => {
                let value = args.pop().expect("已验证参数数量");
                append_value(args.pop().expect("已验证参数数量"), value).map_err(script)?
            }
            "BEEP" => {
                let freq = args[0].int().map_err(script)?;
                let time = args[1].int().map_err(script)?;
                if !(37..=32767).contains(&freq) || time < 0 {
                    return Err(script("BEEP 参数超出范围".into()));
                }
                if let Some(out) = &mut self.output {
                    out.beep(freq as u16, time as u32, loc)
                        .map_err(|err| adapter(err, loc))?;
                }
                Value::Void
            }
            _ => {
                if self.frames.len() >= 128 {
                    return Err(script("函数调用栈过深".into()));
                }
                let function = &self.program.functions[name];
                if let Some(module) = &function.external_module {
                    self.visited
                        .insert(self.program.code[function.entry].address.clone());
                    let converted = function
                        .parameters
                        .iter()
                        .zip(args)
                        .map(|((_, kind), arg)| declared(arg, kind))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(script)?;
                    let provider = self
                        .external
                        .as_mut()
                        .ok_or_else(|| script(format!("外部函数 {name} 没有宿主绑定")))?;
                    let value = provider
                        .call(module, name, &converted, loc)
                        .map_err(|err| adapter(err, loc))?;
                    self.values
                        .push(declared(value, &function.returns).map_err(script)?);
                    return Ok(());
                }
                let mut frame = Frame {
                    caller: Some(pc),
                    returns: function.returns.clone(),
                    ..Default::default()
                };
                for ((param, kind), arg) in function.parameters.iter().zip(args) {
                    // SPEC-30：形参按函数定义处绑定，即使从另一侧调用也优先于本侧根变量。
                    let key = self
                        .program
                        .variable_key(&self.program.code[function.entry].address, param.clone());
                    frame.vars.insert(key, declared(arg, kind).map_err(script)?);
                }
                self.frames.push(frame);
                // 调度可暂停在调用与函数首指令之间，此时形参已绑定，函数头也须锁定。
                self.visited
                    .insert(self.program.code[function.entry].address.clone());
                self.cursor = Cursor::At(function.entry);
                return Ok(());
            }
        };
        self.values.push(value);
        Ok(())
    }
}

impl<C: RuntimeClock> Drop for ScriptRuntime<'_, C> {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn adapter(error: AdapterError, location: &ScriptLocation) -> ScriptError {
    ScriptError::new(&error.code, error.message, location)
}

fn is_held(input: &ScriptInput) -> bool {
    match input {
        ScriptInput::Button { pressed, .. } => *pressed,
        ScriptInput::Stick { x, y, .. } => (*x, *y) != (128, 128),
    }
}

fn same_input(a: &ScriptInput, b: &ScriptInput) -> bool {
    match (a, b) {
        (ScriptInput::Button { key: a, .. }, ScriptInput::Button { key: b, .. }) => a == b,
        (ScriptInput::Stick { side: a, .. }, ScriptInput::Stick { side: b, .. }) => a == b,
        _ => false,
    }
}

// 每种手柄操作都有对应的释放，定时动作与终态清理共用。
fn release_for(input: &ScriptInput) -> ScriptInput {
    match input {
        ScriptInput::Button { key, .. } => ScriptInput::Button {
            key: key.clone(),
            pressed: false,
        },
        ScriptInput::Stick { side, .. } => ScriptInput::Stick {
            side: *side,
            x: 128,
            y: 128,
        },
    }
}

fn angle(degree: f64) -> (u8, u8) {
    if degree == -1.0 {
        return (128, 128);
    }
    let (sin, cos) = degree.to_radians().sin_cos();
    let scale = sin.abs().max(cos.abs());
    let quantize = |v: f64| {
        (((v / scale * 10_000.0).round() / 10_000.0 + 1.0) * 128.0).clamp(0.0, 255.0) as u8
    };
    (quantize(cos), quantize(-sin))
}

// SPEC-05：预检只用这段纯类型转换验证已知实参，不调用自定义函数或设备。
pub(crate) fn declared(value: Value, kind: &str) -> Result<Value, String> {
    if kind == "STRING" {
        return Ok(Value::Text(value.to_string()));
    }
    let valid = match kind {
        "VOID" => true,
        "INT" => matches!(value, Value::Int(_)),
        "PTR" => matches!(value, Value::Pointer(_) | Value::Int(0)),
        "DOUBLE" => matches!(value, Value::Double(_)),
        "BOOL" => matches!(value, Value::Bool(_)),
        _ => matches!(value, Value::Array(_)),
    };
    if valid {
        Ok(value)
    } else {
        Err(format!("需要 {kind} 类型"))
    }
}

// SPEC-05：预检和运行共用无副作用的数组、索引及长度运算，越界或类型错误必须一致。
pub(crate) fn length_value(value: &Value) -> Result<Value, String> {
    Ok(Value::Int(match value {
        Value::Text(v) => v.chars().count(),
        Value::Array(v) => v.len(),
        _ => return Err("LEN 需要字符串或数组".into()),
    } as i32))
}

pub(crate) fn append_value(array: Value, value: Value) -> Result<Value, String> {
    let Value::Array(mut values) = array else {
        return Err("APPEND 需要数组".into());
    };
    if values
        .first()
        .is_some_and(|first| std::mem::discriminant(first) != std::mem::discriminant(&value))
    {
        return Err("APPEND 元素类型与数组不符".into());
    }
    values.push(value);
    Ok(Value::Array(values))
}

/// 替换数组元素（可多级）。新值与原元素类型不同时，整数可升为小数，其余报错。
pub(crate) fn set_index(
    container: Value,
    indices: &[Value],
    value: Value,
    op: Option<&str>,
) -> Result<Value, String> {
    let Some((first, rest)) = indices.split_first() else {
        return Ok(value);
    };
    let Value::Array(mut items) = container else {
        return Err("数组元素赋值要求数组变量".into());
    };
    let index = usize::try_from(first.int()?)
        .ok()
        .filter(|&i| i < items.len())
        .ok_or("数组下标越界")?;
    let old = std::mem::replace(&mut items[index], Value::Void);
    let new = if rest.is_empty() {
        let mut new = match op {
            Some(op) => crate::expr::binary(op, old.clone(), value)?,
            None => value,
        };
        if let (Value::Double(_), Value::Int(n)) = (&old, &new) {
            new = Value::Double(f64::from(*n));
        }
        if std::mem::discriminant(&old) != std::mem::discriminant(&new) {
            return Err("数组元素类型必须一致".into());
        }
        new
    } else {
        set_index(old, rest, value, op)?
    };
    items[index] = new;
    Ok(Value::Array(items))
}

pub(crate) fn index_value(value: Value, index: i32) -> Result<Value, String> {
    let index = usize::try_from(index).map_err(|_| "索引超出范围")?;
    match value {
        // 数组在这里被丢弃，取走元素不必挪动后面的项。
        Value::Array(mut v) if index < v.len() => Ok(v.swap_remove(index)),
        Value::Text(v) => v
            .chars()
            .nth(index)
            .map(|c| Value::Text(c.to_string()))
            .ok_or_else(|| "索引超出范围".into()),
        _ => Err("索引超出范围或不能索引该类型".into()),
    }
}

pub(crate) fn slice_value(value: Value, start: Value, end: Value) -> Result<Value, String> {
    let offset = |v: Value, default: usize| match v {
        Value::Void => Ok(default),
        v => v
            .int()
            .and_then(|i| usize::try_from(i).map_err(|_| "切片索引超出范围".into())),
    };
    match value {
        Value::Array(values) => {
            let from = offset(start, 0)?;
            let to = offset(end, values.len())?;
            values
                .get(from..to)
                .map(|s| Value::Array(s.to_vec()))
                .ok_or_else(|| "切片索引超出范围".into())
        }
        Value::Text(text) => {
            let chars: Vec<_> = text.chars().collect();
            let from = offset(start, 0)?;
            let to = offset(end, chars.len())?;
            chars
                .get(from..to)
                .map(|s| Value::Text(s.iter().collect()))
                .ok_or_else(|| "切片索引超出范围".into())
        }
        _ => Err("切片需要字符串或数组".into()),
    }
}
