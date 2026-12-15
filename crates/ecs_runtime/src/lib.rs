//! 脚本执行、暂停热改与外部输入适配接口。

#![forbid(unsafe_code)]

mod compile;
mod expr;
mod recorder;
mod runtime;

pub use compile::{ScriptAssignment, ScriptError, ScriptProgram, compile_bundle, compile_text};
pub use ecs_assets::{ImageLabel, ScriptBundle, ScriptLocation};
pub use expr::ScriptValue;
pub use recorder::ScriptRecorder;
pub use runtime::{
    MonotonicClock, RuntimeClock, ScriptExternal, ScriptOutput, ScriptProgress, ScriptRuntime,
    VirtualClock,
};

/// 脚本执行器使用的动作。适配器在命令下发前检查它绑定的手柄租约。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScriptInput {
    /// `key` 是脚本语言里的按键名称，按下与释放按脚本顺序写出。
    Button { key: String, pressed: bool },
    /// 摇杆绝对坐标，`x`、`y` 均为 `0..=255`，中立为 `128`。
    Stick { side: StickSide, x: u8, y: u8 },
}

/// 读出 EasyCon 方向按键的位集（上、下、左、右分别占 1、2、4、8）。其他按键返回 `None`。
/// SPEC-29/30：串口报文和暂停快照必须用相同的方向位，斜向一次改变两个开关。
pub fn direction_bits(key: &str) -> Option<u8> {
    Some(match key {
        "UP" => 1,
        "DOWN" => 2,
        "LEFT" => 4,
        "RIGHT" => 8,
        "UPLEFT" => 1 | 4,
        "UPRIGHT" => 1 | 8,
        "DOWNLEFT" => 2 | 4,
        "DOWNRIGHT" => 2 | 8,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StickSide {
    Left,
    Right,
}

/// 注入的脚本手柄输出端。由调用方以当前运行的租约及连接代数构造。
pub trait GamepadSink {
    /// 发送一个动作。相同动作可来自不同语句，输出端不得合并。
    /// 若归中或连接换代后该运行已无法输出，返回 `AdapterError`，不向新连接写出。
    fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError>;

    /// 暂停时有界归中，保留当前租约。重复暂停共享结果，成功后才进入 `Paused`。
    /// 终止时的归中与释放由运行所有者完成。
    fn neutral_for_pause(&mut self) -> Result<(), AdapterError>;

    /// 终态释放原租约的回调，每次运行最多调用一次。默认由外部租约所有者负责释放。
    /// `attempted_input` 为假时释放不得发送任何报文，`neutral` 为真时无需重复发送归中。
    /// 若尚未归中，适配器在同一代租约内完成归中和释放。失败返回适配器错误。
    fn release_after_run(
        &mut self,
        _attempted_input: bool,
        _neutral: bool,
    ) -> Result<(), AdapterError> {
        Ok(())
    }
}

/// 注入的搜图或文字标签求值器。资源和帧通过实现者获取。
pub trait LabelEvaluator {
    /// 仅在进入含标签的表达式时调用。`label` 是资产名称，返回原始有符号整数分值，文字标签使用百分制。
    /// 无可用帧或标签损坏时返回错误，运行时在 `location` 对应行报告失败并触发清理。
    fn evaluate(&mut self, label: &str, location: &ScriptLocation) -> Result<i32, AdapterError>;
}

/// 适配器的结构化错误。`code` 用于调用方分类，`message` 用于诊断。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterError {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ScriptStatus {
    #[default]
    Idle,
    Running,
    Pausing,
    Paused,
    Stopping,
    Error,
}

/// 面向观察者的脚本状态。暂停先进入 `Pausing`，确认归中后才进入 `Paused`。
/// 重复暂停与停止不得二次清理。旧运行的回调不可覆盖新运行状态。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ScriptRunState {
    pub status: ScriptStatus,
    pub position: Option<ScriptLocation>,
    /// 当前 WAIT 的剩余毫秒。暂停期间保持不变。未处于 WAIT 时为 `None`。
    pub wait_left_ms: Option<u32>,
    pub error: Option<String>,
}

/// 归中成功后的内部续跑快照。仅可用于创建它的运行与原租约。
/// 恢复前验证脚本修改，以冻结位置继续新后缀。不会重放已执行的一次性命令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseSnapshot {
    pub run_id: String,
    pub position: ScriptLocation,
    /// 自共享单调时钟原点起算的暂停时间，单位毫秒。
    pub paused_at_ms: u64,
    /// 冻结的等待时间，单位毫秒。`None` 表示没有正在执行的 WAIT。
    pub wait_left_ms: Option<u32>,
    /// 续跑时按原顺序恢复的持续输入，包含按住的键及非中立的摇杆。
    pub held_inputs: Vec<ScriptInput>,
}
