//! 手柄报告、手动输入边沿、连接代数与独占租约契约。

use std::fmt;

mod controller;
mod mock;
mod protocol;
mod serial;

pub use controller::{
    ControllerLease, ControllerOutput, ControllerOutputSubscription, ControllerPort, ManualChannel,
    ManualTap,
};
pub use mock::{MockEasyConTransport, MockWriteGate};
pub use serial::{SERIAL_TIMEOUT, SerialTransport, SystemSerialTransport};

/// 数字按键。方向键通过 `HatDir` 表示，串口位序由协议编码器负责。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum SwitchButton {
    A,
    B,
    X,
    Y,
    L,
    R,
    Zl,
    Zr,
    Minus,
    Plus,
    LStick,
    RStick,
    Home,
    Capture,
}

/// 方向帽的八个方向与居中。居中表示没有按住任何方向键。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum HatDir {
    Up,
    UpRight,
    Right,
    DownRight,
    Down,
    DownLeft,
    Left,
    UpLeft,
    #[default]
    Center,
}

/// 摇杆绝对坐标，以控制器原始单位 `0..=255` 表示。右、下递增，`128` 为中心。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct StickPos {
    pub x: u8,
    pub y: u8,
}

impl StickPos {
    /// 双轴均为原始坐标 `128`，表示摇杆归中。
    pub const CENTER: Self = Self { x: 128, y: 128 };
}

/// 一次完整手柄状态。`buttons` 表示按住的集合，顺序和重复项不改变编码结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct SwitchReport {
    pub buttons: Vec<SwitchButton>,
    pub hat: HatDir,
    pub left_stick: StickPos,
    pub right_stick: StickPos,
}

impl SwitchReport {
    /// 全键松开、方向帽居中、双摇杆回 `(128, 128)` 的完整状态。
    pub const NEUTRAL: Self = Self {
        buttons: Vec::new(),
        hat: HatDir::Center,
        left_stick: StickPos::CENTER,
        right_stick: StickPos::CENTER,
    };
}

/// 平台已映射的输入变化。键盘扫描码、焦点和透传决策由宿主处理。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualInputChange {
    Button { button: SwitchButton, pressed: bool },
    Hat(HatDir),
    LeftStick(StickPos),
    RightStick(StickPos),
}

/// 手动输入从观察到提交串口写的最长等待时间。归中、独占脚本与在途串口 I/O 超时另行处理。
pub const MANUAL_INPUT_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(100);

/// EasyCon 原生虚拟手柄的最短键盘报告间隔，从上一次键盘写完开始计时。
pub const KEYBOARD_REPORT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(30);

/// 已映射的输入边沿。按下与松开各占一个序号。显式输入逐边沿写，虚拟键盘按发送窗口合并。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ManualInputEdge {
    /// 入队时的连接代数。重连后迟到的旧边沿丢弃，不重放。
    pub connection_generation: u64,
    /// 同一连接代内严格递增。同一序号重试不可重复产生输出。
    pub edge_seq: u64,
    /// 输入观察时刻，按共享单调时钟原点起算，单位毫秒。
    pub observed_at_ms: u64,
    pub change: ManualInputChange,
}

/// 手动通道状态。关闭与待机都会封存旧输入并请求一次归中。
/// 独占租约接管后转入待机，接管结束后仍需玩家显式启用。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ManualChannelState {
    #[default]
    Closed,
    Enabled,
    Standby,
}

/// 当前连接的一次独占租约标识。协议写端须在实际发送前匹配当前持有者和连接代数。
/// 续跑时沿用原租约。释放后，即使仍在同一代，迟到的写请求也不得发送。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LeaseToken {
    pub connection_generation: u64,
    pub lease_id: u64,
}

/// 有界归中操作的最终回执。重复停止共享同一个归中结果，重连不能把旧回执变成成功。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NeutralReceipt {
    /// 串口已写完普通归中报文。此结果只确认宿主串口写入。
    SerialWrite { connection_generation: u64 },
    /// 支持设备确认的协议已确认本次操作。其他命令的确认不得复用。
    DeviceAck { connection_generation: u64 },
    /// 归中未能在当前连接内完成，包含失败原因。
    Failed {
        connection_generation: u64,
        error: ControllerError,
    },
}

impl NeutralReceipt {
    /// 返回执行归中时的连接代数。失败也保留请求所绑定的旧代。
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

/// 控制器传输或控制权操作失败的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControllerError {
    /// I/O 掉线或请求绑定了旧连接代数。不得向新连接重试旧动作。
    ControllerLost,
    /// 同一连接里的租约已停止或已释放。
    LeaseExpired,
    /// 当前控制权被占用，或队列中的动作被归中屏障取消。
    Busy,
    /// 调用方设定的归中截止时间到期。
    TimedOut,
    /// 参数无效、端口操作失败，或驱动返回未归类的写入错误。字符串保留诊断详情。
    WriteFailed(String),
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControllerLost => f.write_str("CONTROLLER_LOST"),
            Self::LeaseExpired => f.write_str("LEASE_EXPIRED"),
            Self::Busy => f.write_str("CONTROLLER_BUSY"),
            Self::TimedOut => f.write_str("CONTROLLER_TIMEOUT"),
            Self::WriteFailed(message) => write!(f, "CONTROLLER_WRITE_FAILED: {message}"),
        }
    }
}

impl std::error::Error for ControllerError {}
