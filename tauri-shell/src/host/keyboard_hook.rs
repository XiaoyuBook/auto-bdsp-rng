//! Windows 手动游戏输入。原生回调仅处理已配置按键，不留存文本或输出扫描码。

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt, io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use controller_port::{
    ControllerError, ControllerOutput, ControllerPort, HatDir, MANUAL_INPUT_MAX_AGE,
    ManualChannelState, ManualInputChange, ManualInputEdge, StickPos, SwitchButton,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        SystemInformation::GetTickCount64,
        Threading::{GetCurrentProcessId, GetCurrentThreadId},
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VkKeyScanW},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
            KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE,
            PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

use ManualChannelState::{Closed, Enabled, Standby};
use Ordering::{Acquire, Relaxed, Release};

const KEYS: usize = 256;
const ESC: u8 = 0x1B;
// 映射键或 Esc 的这次按下已透传，必须等它松开才接管下一次按下。
const PASSED_DOWN: u64 = u64::MAX;
const DEVICE_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 37;
const CAPACITY: usize = 256;
const DISPATCH_INTERVAL: Duration = Duration::from_millis(4);
const WATCHDOG_MS: u32 = 100;
const ESC_ONLY: u8 = 1;
const GAMEPLAY: u8 = 2;
const LEASED_SHORTCUTS: u8 = 3;
const CLOSE_ONLY: u8 = 4;
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// 安装、线程退出、映射校验或手动通道状态切换的失败原因。
#[derive(Debug)]
pub enum KeyboardHookError {
    AlreadyInstalled,
    Thread(io::Error),
    Win32(windows::core::Error),
    ThreadExited,
    InvalidMapping,
    Controller(ControllerError),
}

impl fmt::Display for KeyboardHookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInstalled => f.write_str("键盘钩子已安装"),
            Self::Thread(error) => write!(f, "无法启动键盘线程：{error}"),
            Self::Win32(error) => write!(f, "无法安装键盘钩子：{error}"),
            Self::ThreadExited => f.write_str("键盘消息线程已退出"),
            Self::InvalidMapping => f.write_str("映射包含不支持或重复的按键"),
            Self::Controller(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for KeyboardHookError {}

impl From<ControllerError> for KeyboardHookError {
    fn from(error: ControllerError) -> Self {
        Self::Controller(error)
    }
}

/// 相互独立的输入抑制原因。必须释放全部原因才恢复已经启用的手动输入。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputBlock {
    Ui = 1,
    Modal = 4,
}

/// 回调在输入分发线程调用。回调应迅速转交给宿主事件循环，尤其不能同步关闭或销毁钩子。
#[derive(Clone)]
pub struct KeyboardActions {
    /// 独占控制中本应用前台收到显式停止请求。
    pub emergency_stop: Arc<dyn Fn() + Send + Sync>,
    /// Esc 已将手动通道置为关闭，由宿主执行浮窗与录制清理并销毁钩子。
    pub close: Arc<dyn Fn() + Send + Sync>,
    /// 用户可见的持久模式变化。本应用的显式模态抑制不改变此模式。
    pub mode_changed: Arc<dyn Fn(ManualChannelState) + Send + Sync>,
    /// 映射键首次到达各处理阶段时由分发线程报告，不附带物理键值或文本。
    pub pad_input: Arc<dyn Fn(&'static str) + Send + Sync>,
    /// 类别在同一前台类型中首次出现时报告，不携带按键值。
    pub hook_probe: Arc<dyn Fn(&'static str, &'static str) + Send + Sync>,
}

impl Default for KeyboardActions {
    fn default() -> Self {
        Self {
            emergency_stop: Arc::new(|| {}),
            close: Arc::new(|| {}),
            mode_changed: Arc::new(|_| {}),
            pad_input: Arc::new(|_| {}),
            hook_probe: Arc::new(|_, _| {}),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    Button(SwitchButton),
    Direction(i8, i8),
    LeftStick(i8, i8),
    RightStick(i8, i8),
}

type KeyTable = [[Option<Target>; KEYS]; 2];

/// 旧版键名和手柄动作的映射。物理按键使用 Windows VK，符号按当前 Windows 键盘布局解析。
#[derive(Clone)]
pub struct Keymap {
    bindings: BTreeMap<String, String>,
    targets: KeyTable,
}

impl Keymap {
    /// 键名大小写不敏感，动作沿用旧版大写名。空表允许，超过 128 项、未知键、未知动作或冲突返回错误。
    pub fn from_bindings(bindings: &BTreeMap<String, String>) -> Result<Self, KeyboardHookError> {
        let invalid = KeyboardHookError::InvalidMapping;
        if bindings.len() > 128 {
            return Err(invalid);
        }
        let mut map = Self {
            bindings: BTreeMap::new(),
            targets: [[None; KEYS]; 2],
        };
        for (key, action) in bindings {
            let key = key.to_ascii_lowercase();
            let vks = virtual_keys(&key).ok_or(KeyboardHookError::InvalidMapping)?;
            let target = target(action).ok_or(KeyboardHookError::InvalidMapping)?;
            for (vk, shift) in vks.into_iter().flatten() {
                for (index, table) in map.targets.iter_mut().enumerate() {
                    if shift.is_none_or(|shift| usize::from(shift) == index)
                        && table[usize::from(vk)].replace(target).is_some()
                    {
                        return Err(invalid);
                    }
                }
            }
            map.bindings.insert(key, action.clone());
        }
        // EasyCon 以物理 VK 接管，同一 VK 只有一个动作时，加 Shift 仍执行它。
        // 若已有配置分别绑定了普通符号与 Shift 符号，保留两个显式动作。
        let [plain, shifted] = &mut map.targets;
        for (plain, shifted) in plain.iter_mut().zip(shifted) {
            match (*plain, *shifted) {
                (Some(target), None) => *shifted = Some(target),
                (None, Some(target)) => *plain = Some(target),
                _ => {}
            }
        }
        Ok(map)
    }

    /// 返回已正规化的旧版键名与动作，可直接作为宿主命令响应。
    pub fn bindings(&self) -> &BTreeMap<String, String> {
        &self.bindings
    }
}

impl Default for Keymap {
    /// 默认键位对齐 EasyCon：
    /// ABXY=L/K/I/J，肩键 L/R/ZL/ZR=G/T/F/R，摇杆按下=Q/E，+/-=小键盘加 / 减，截图/Home=Z/C，
    /// 左摇杆=W/S/A/D，右摇杆=方向键，十字键默认未绑定。
    fn default() -> Self {
        Self::from_bindings(
            &[
                ("l", "A"),
                ("k", "B"),
                ("i", "X"),
                ("j", "Y"),
                ("g", "L"),
                ("t", "R"),
                ("f", "ZL"),
                ("r", "ZR"),
                ("q", "LCLICK"),
                ("e", "RCLICK"),
                ("numpadadd", "PLUS"),
                ("numpadsubtract", "MINUS"),
                ("z", "CAPTURE"),
                ("c", "HOME"),
                ("w", "LS_UP"),
                ("s", "LS_DOWN"),
                ("a", "LS_LEFT"),
                ("d", "LS_RIGHT"),
                ("arrowup", "RS_UP"),
                ("arrowdown", "RS_DOWN"),
                ("arrowleft", "RS_LEFT"),
                ("arrowright", "RS_RIGHT"),
            ]
            .into_iter()
            .map(|(key, action)| (key.to_owned(), action.to_owned()))
            .collect(),
        )
        .expect("内置按键映射使用固定 VK")
    }
}

type VirtualKeyBinding = (u8, Option<bool>);

/// 将配置键名解析为一个或多个 `(VK, Option<Shift>)`。
/// 旧配置 `+` / `-` 兼容主键盘及小键盘。新配置用独立的 OEM 和 numpad 键名。
fn virtual_keys(key: &str) -> Option<[Option<VirtualKeyBinding>; 2]> {
    match key {
        "+" => return Some([Some((0xBB, None)), Some((0x6B, None))]),
        "-" => return Some([Some((0xBD, None)), Some((0x6D, None))]),
        _ => {}
    }
    let vk = match key {
        "oemplus" => 0xBB,
        "oemminus" => 0xBD,
        "numpadadd" => 0x6B,
        "numpadsubtract" => 0x6D,
        "backspace" => 0x08,
        "enter" => 0x0D,
        " " => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "arrowleft" => 0x25,
        "arrowup" => 0x26,
        "arrowright" => 0x27,
        "arrowdown" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        _ => match key.as_bytes() {
            [letter @ b'a'..=b'z'] => letter.to_ascii_uppercase(),
            [digit @ b'0'..=b'9'] => return Some([Some((*digit, Some(false))), None]),
            [symbol @ b'!'..=b'~'] => {
                // SAFETY: 单个 UTF-16 代码单元按值传入，无指针或线程间数据。
                let raw = unsafe { VkKeyScanW(u16::from(*symbol)) };
                if !(0..=0x01FF).contains(&raw) || raw as u8 == ESC {
                    return None;
                }
                return Some([Some((raw as u8, Some((raw & 0x100) != 0))), None]);
            }
            [b'f', digit @ b'1'..=b'9'] => 0x70 + digit - b'1',
            [b'f', b'1', digit @ b'0'..=b'2'] => 0x79 + digit - b'0',
            _ => return None,
        },
    };
    Some([Some((vk, None)), None])
}

fn target(action: &str) -> Option<Target> {
    use SwitchButton::*;
    Some(Target::Button(match action {
        "A" => A,
        "B" => B,
        "X" => X,
        "Y" => Y,
        "L" => L,
        "R" => R,
        "ZL" => Zl,
        "ZR" => Zr,
        "MINUS" => Minus,
        "PLUS" => Plus,
        "LCLICK" => LStick,
        "RCLICK" => RStick,
        "HOME" => Home,
        "CAPTURE" => Capture,
        "UP" => return Some(Target::Direction(0, -1)),
        "DOWN" => return Some(Target::Direction(0, 1)),
        "LEFT" => return Some(Target::Direction(-1, 0)),
        "RIGHT" => return Some(Target::Direction(1, 0)),
        "UP_LEFT" => return Some(Target::Direction(-1, -1)),
        "UP_RIGHT" => return Some(Target::Direction(1, -1)),
        "DOWN_LEFT" => return Some(Target::Direction(-1, 1)),
        "DOWN_RIGHT" => return Some(Target::Direction(1, 1)),
        "LS_UP" => return Some(Target::LeftStick(0, -1)),
        "LS_DOWN" => return Some(Target::LeftStick(0, 1)),
        "LS_LEFT" => return Some(Target::LeftStick(-1, 0)),
        "LS_RIGHT" => return Some(Target::LeftStick(1, 0)),
        "RS_UP" => return Some(Target::RightStick(0, -1)),
        "RS_DOWN" => return Some(Target::RightStick(0, 1)),
        "RS_LEFT" => return Some(Target::RightStick(-1, 0)),
        "RS_RIGHT" => return Some(Target::RightStick(1, 0)),
        _ => return None,
    }))
}

#[derive(Clone, Copy, Debug)]
struct Edge {
    epoch: u64,
    at_ms: u64,
    // Win32 启动毫秒用于判定积压，独立于录制使用的进程时钟 at_ms。
    event_tick_ms: u64,
    vk: u8,
    down: bool,
    shifted: bool,
    ctrl: bool,
}

struct Slot {
    data: AtomicU64,
    at_ms: AtomicU64,
    event_tick_ms: AtomicU64,
}

// 单生产者（Win32 回调）、单消费者（分发线程）。索引用 Release/Acquire 发布和回收槽位，
// 槽位字段只做 Relaxed 读写。钩子不用通用队列的接收唤醒锁，也不等待空位。
struct EdgeRing {
    slots: [Slot; CAPACITY],
    read: AtomicUsize,
    write: AtomicUsize,
}

impl EdgeRing {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| Slot {
                data: AtomicU64::new(0),
                at_ms: AtomicU64::new(0),
                event_tick_ms: AtomicU64::new(0),
            }),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
        }
    }

    fn push(&self, edge: Edge) -> bool {
        let write = self.write.load(Relaxed);
        if write.wrapping_sub(self.read.load(Acquire)) == CAPACITY {
            return false;
        }
        let slot = &self.slots[write % CAPACITY];
        let data = (edge.epoch << 16)
            | (u64::from(edge.ctrl) << 10)
            | (u64::from(edge.shifted) << 9)
            | (u64::from(edge.down) << 8)
            | u64::from(edge.vk);
        slot.data.store(data, Relaxed);
        slot.at_ms.store(edge.at_ms, Relaxed);
        slot.event_tick_ms.store(edge.event_tick_ms, Relaxed);
        self.write.store(write.wrapping_add(1), Release);
        true
    }

    fn pop(&self) -> Option<Edge> {
        let read = self.read.load(Relaxed);
        if read == self.write.load(Acquire) {
            return None;
        }
        let slot = &self.slots[read % CAPACITY];
        let data = slot.data.load(Relaxed);
        let at_ms = slot.at_ms.load(Relaxed);
        let event_tick_ms = slot.event_tick_ms.load(Relaxed);
        self.read.store(read.wrapping_add(1), Release);
        Some(Edge {
            epoch: data >> 16,
            at_ms,
            event_tick_ms,
            vk: data as u8,
            down: data & (1 << 8) != 0,
            shifted: data & (1 << 9) != 0,
            ctrl: data & (1 << 10) != 0,
        })
    }
}

// 每次安装独享一个阶段位图。Win32 回调只置位，分发线程在业务锁外一次性报告。
#[derive(Clone, Copy)]
enum InputStage {
    HookAccepted,
    HookBlockedUi,
    HookStandby,
    HookInjected,
    HookHeld,
    ShortcutAccepted,
    ShortcutPassed,
    HookQueueReset,
    DispatchStale,
    DispatchFenced,
    SubmitAccepted,
    SubmitRejected,
}

const INPUT_STAGES: &[(InputStage, &str)] = &[
    (InputStage::HookAccepted, "hookAccepted"),
    (InputStage::HookBlockedUi, "hookBlockedUi"),
    (InputStage::HookStandby, "hookStandby"),
    (InputStage::HookInjected, "hookInjected"),
    (InputStage::HookHeld, "hookHeld"),
    (InputStage::ShortcutAccepted, "shortcutAccepted"),
    (InputStage::ShortcutPassed, "shortcutPassed"),
    (InputStage::HookQueueReset, "hookQueueReset"),
    (InputStage::DispatchStale, "dispatchStale"),
    (InputStage::DispatchFenced, "dispatchFenced"),
    (InputStage::SubmitAccepted, "submitAccepted"),
    (InputStage::SubmitRejected, "submitRejected"),
];

const FOREGROUND_NAMES: [&str; 4] = ["none", "main", "pad", "external"];
const PROBE_NAMES: [&str; 9] = [
    "entry",
    "mapped",
    "processKey",
    "packet",
    "unmapped",
    "shortcut",
    "injected",
    "blockedUi",
    "standby",
];

struct HookGate {
    // 前台事件循环单写，Win32 钩子线程单读。与向分发线程输出的环互相独立。
    device_edges: EdgeRing,
    seen_stages: AtomicU64,
    // 首见位图按前台窗口类别划分，回调只写原子位，不采集应用名或输入内容。
    seen_probe: AtomicU64,
    probe_active: AtomicBool,
    hwnd: AtomicIsize,
    pad_hwnd: AtomicIsize,
    block: AtomicU8,
    mode: AtomicU8,
    epoch: AtomicU64,
    vk_mask: [[AtomicU64; 4]; 2],
    // 安装或换图时已经按住的映射键，由 Win32 回调在实际松开时清除。
    initially_held: [AtomicU64; 4],
    reset_pending: AtomicBool,
    stop: AtomicBool,
    edges: EdgeRing,
}

impl HookGate {
    fn new() -> Self {
        Self {
            device_edges: EdgeRing::new(),
            seen_stages: AtomicU64::new(0),
            seen_probe: AtomicU64::new(0),
            probe_active: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
            pad_hwnd: AtomicIsize::new(0),
            block: AtomicU8::new(0),
            mode: AtomicU8::new(0),
            epoch: AtomicU64::new(1),
            vk_mask: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            initially_held: std::array::from_fn(|_| AtomicU64::new(0)),
            reset_pending: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            edges: EdgeRing::new(),
        }
    }

    fn mark_stage(&self, stage: InputStage) {
        self.seen_stages.fetch_or(1 << stage as u8, Relaxed);
    }

    fn mark_probe(&self, foreground: isize, categories: u64) {
        if !self.probe_active.load(Acquire) || self.stop.load(Relaxed) {
            return;
        }
        let window = if foreground == 0 {
            0
        } else if foreground == self.hwnd.load(Relaxed) {
            1
        } else if foreground == self.pad_hwnd.load(Relaxed) {
            2
        } else {
            3
        };
        self.seen_probe
            .fetch_or(categories << (window * PROBE_NAMES.len()), Relaxed);
    }

    fn sample_held(&self, vk: usize, pressed: impl FnOnce(i32) -> bool) {
        let word = &self.initially_held[vk / 64];
        let mask = 1 << (vk % 64);
        // 先标记再采样；采样时并发到达的物理松键有权清除此位。
        word.fetch_or(mask, Relaxed);
        if !pressed(vk as i32) {
            word.fetch_and(!mask, Relaxed);
        }
    }

    fn publish_mapping(&self, map: &Keymap) {
        for (shift, table) in map.targets.iter().enumerate() {
            for (index, group) in table.chunks_exact(64).enumerate() {
                let bits = group.iter().enumerate().fold(0, |bits, (i, target)| {
                    bits | (u64::from(target.is_some()) << i)
                });
                self.vk_mask[shift][index].store(bits, Relaxed);
            }
        }
    }

    fn mapped(&self, vk: usize, shifted: bool) -> bool {
        self.vk_mask[usize::from(shifted)][vk / 64].load(Relaxed) & (1 << (vk % 64)) != 0
    }

    fn fence(&self, interim_mode: u8) {
        self.mode.store(interim_mode, Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

struct Producer {
    gate: Arc<HookGate>,
    now_ms: fn() -> u64,
    down_epoch: [u64; KEYS],
    // 已由 LL 处理的物理按下/松开时间。Tao 可能在一次完整轻点后才交付相同的设备副本。
    native_press: [Option<u64>; KEYS],
    native_release: [Option<u64>; KEYS],
}

#[derive(Clone, Copy)]
struct NativeKey {
    remapped: bool,
    vk: u8,
    down: bool,
    at_ms: u64,
    event_tick_ms: u64,
    shifted: bool,
    ctrl: bool,
    foreground: isize,
}

impl Producer {
    fn offer(&mut self, key: NativeKey) -> bool {
        let index = usize::from(key.vk);
        let note = |stage| {
            if !key.down {
                return;
            }
            if key.vk == ESC {
                self.gate
                    .mark_stage(if matches!(stage, InputStage::HookAccepted) {
                        InputStage::ShortcutAccepted
                    } else {
                        InputStage::ShortcutPassed
                    });
            } else if self.gate.mapped(index, key.shifted) {
                self.gate.mark_stage(stage);
            }
        };
        // 对齐 EasyCon KeyEvent：保存首按处理结果，连发复用这个结果，真实松开清除记录。
        // 代数另外区分租约交接和手动停用前的旧键，防止重新启用时补按。
        let previous = self.down_epoch[index];
        let initial = &self.gate.initially_held[index / 64];
        let mask = 1 << (index % 64);
        if initial.load(Relaxed) & mask != 0 {
            if !key.down {
                initial.fetch_and(!mask, Relaxed);
                self.down_epoch[index] = 0;
            }
            note(InputStage::HookHeld);
            return false;
        }
        if !key.down {
            self.down_epoch[index] = 0;
            // 原版 Esc 只有按下处理关闭，松开总是交还给前台。
            if key.vk == ESC {
                return false;
            }
        } else if previous == 0 && (key.vk == ESC || self.gate.mapped(index, key.shifted)) {
            // 先标记已见首按，成功接管才写入代数；被抑制的首按保持透传直到松开。
            self.down_epoch[index] = PASSED_DOWN;
        }
        if previous == PASSED_DOWN {
            note(InputStage::HookHeld);
            return false;
        }
        let epoch = self.gate.epoch.load(Acquire);
        let mode = self.gate.mode.load(Acquire);
        if key.remapped && mode != GAMEPLAY {
            note(InputStage::HookInjected);
            return false;
        }
        // Esc 首按会让分发线程先关通道，再由窗口线程卸钩。其间的物理连发沿用首按结果。
        if mode == 0 && key.vk == ESC && key.down && previous != 0 && !self.gate.stop.load(Acquire)
        {
            return true;
        }
        if mode == 0 || self.gate.reset_pending.load(Acquire) {
            note(if mode == 0 {
                InputStage::HookStandby
            } else {
                InputStage::HookQueueReset
            });
            return false;
        }
        if key.down && previous != 0 {
            if previous != epoch {
                note(InputStage::HookHeld);
            }
            return previous == epoch;
        }
        let main = self.gate.hwnd.load(Acquire);
        let block = self.gate.block.load(Acquire);
        if !matches!(mode, GAMEPLAY | CLOSE_ONLY)
            && input_blocked(block, main, key.foreground, app_owns_window)
        {
            self.gate.mark_probe(key.foreground, 1 << 7);
            note(InputStage::HookBlockedUi);
            if previous == epoch && !key.down && key.vk != ESC {
                self.gate.reset_pending.store(true, Release);
            }
            return false;
        }
        let escape = key.vk == ESC;
        // EasyCon 的活动 Esc 在所有普通窗口关闭手柄。待机不从其它应用抢走 Esc；
        // 只有本应用内的 Ctrl+Esc 关闭与独占中的 Esc 紧停仍可接收。
        if escape
            && key.down
            && mode != GAMEPLAY
            && mode != CLOSE_ONLY
            && (!(key.ctrl || mode == LEASED_SHORTCUTS)
                || !(key.foreground != 0
                    && (main == key.foreground || app_owns_window(key.foreground))))
        {
            note(InputStage::HookStandby);
            return false;
        }
        if !key.down && previous == 0 {
            // EasyCon 的已注册松键处理器在控制态返回 true；未持有动作时无需排入串口。
            return mode == GAMEPLAY && self.gate.mapped(index, key.shifted);
        }
        if !key.down && (previous != epoch || mode != GAMEPLAY) {
            return false;
        }
        if key.down && !escape && (mode != GAMEPLAY || !self.gate.mapped(index, key.shifted)) {
            note(InputStage::HookStandby);
            return false;
        }
        if epoch != self.gate.epoch.load(Acquire) {
            note(InputStage::DispatchFenced);
            return false;
        }
        if !self.gate.edges.push(Edge {
            epoch,
            at_ms: key.at_ms,
            event_tick_ms: key.event_tick_ms,
            vk: key.vk,
            down: key.down,
            shifted: key.shifted,
            ctrl: key.ctrl,
        }) {
            // 丢失松键无法用后续边沿修复，立即透传，分发线程封存该代并归中。
            note(InputStage::HookQueueReset);
            self.gate.reset_pending.store(true, Release);
            return false;
        }
        if key.down {
            note(InputStage::HookAccepted);
            self.down_epoch[index] = epoch;
        }
        true
    }

    fn offer_observed(&mut self, mut key: NativeKey, callback_tick_ms: u64) -> bool {
        // 转换到页内输入共用的进程时钟。串口按输入年龄估算生效时刻，故先减去
        // 物理按键到回调的等待，避免在录制时间中重复计入。首次采样最早记为零。
        key.at_ms =
            (self.now_ms)().saturating_sub(callback_tick_ms.saturating_sub(key.event_tick_ms));
        self.offer(key)
    }

    fn drain_device(&mut self) {
        // 唯一的环写入者仍是原生线程。先排完早到的设备边沿，才能用同一份按住状态处理跨来源松开。
        for _ in 0..CAPACITY {
            let Some(edge) = self.gate.device_edges.pop() else {
                break;
            };
            let epoch = self.gate.epoch.load(Acquire);
            let previous = self.down_epoch[usize::from(edge.vk)];
            if edge.epoch != epoch {
                if !edge.down && previous == edge.epoch {
                    self.down_epoch[usize::from(edge.vk)] = 0;
                }
                continue;
            }
            if self.gate.mode.load(Acquire) != GAMEPLAY {
                if !edge.down {
                    self.down_epoch[usize::from(edge.vk)] = 0;
                } else if previous == 0 {
                    self.down_epoch[usize::from(edge.vk)] = PASSED_DOWN;
                }
                continue;
            }
            let index = usize::from(edge.vk);
            // LL 已观察到这一时刻的松开，等时或更早的设备按下不能重新按住。
            if edge.down
                && self.native_release[index].is_some_and(|release| edge.event_tick_ms <= release)
            {
                continue;
            }
            if !edge.down
                && self.native_press[index].is_some_and(|press| edge.event_tick_ms < press)
            {
                continue;
            }
            self.offer(NativeKey {
                remapped: false,
                vk: edge.vk,
                down: edge.down,
                at_ms: edge.at_ms,
                event_tick_ms: edge.event_tick_ms,
                shifted: edge.shifted,
                ctrl: edge.ctrl,
                foreground: 0,
            });
        }
    }

    fn hardware(
        &mut self,
        data: &KBDLLHOOKSTRUCT,
        down: bool,
        foreground_window: impl FnOnce() -> isize,
        key_down: impl Fn(i32) -> bool,
    ) -> bool {
        self.drain_device();
        // 活动映射与窗口无关。仅待机快捷键或已开启的诊断需要读取前台身份。
        let foreground =
            if self.gate.mode.load(Acquire) != GAMEPLAY || self.gate.probe_active.load(Relaxed) {
                foreground_window()
            } else {
                0
            };
        let vk = u8::try_from(data.vkCode).ok();
        let injected = data.flags.contains(LLKHF_INJECTED);
        let mapped = vk.is_some_and(|vk| {
            self.gate.mapped(usize::from(vk), false) || self.gate.mapped(usize::from(vk), true)
        });
        let category = match data.vkCode {
            0xE5 => 2,
            0xE7 => 3,
            code if code == u32::from(ESC) => 5,
            _ if mapped => 1,
            _ => 4,
        };
        let standby = self.gate.mode.load(Acquire) != GAMEPLAY;
        self.gate.mark_probe(
            foreground,
            (1 << category) | (u64::from(injected) << 6) | (u64::from(standby) << 8),
        );
        let Some(vk) = vk else { return false };
        let index = usize::from(vk);
        // Windows 已标记为较低完整性级别的输入始终透传，也不能清除已接管按键的生命周期。
        if data.flags.contains(LLKHF_LOWER_IL_INJECTED) {
            if down && vk == ESC {
                self.gate.mark_stage(InputStage::ShortcutPassed);
            } else if down && mapped {
                self.gate.mark_stage(InputStage::HookInjected);
            }
            return false;
        }
        if vk != ESC
            && self.down_epoch[index] == 0
            && !mapped
            && self.gate.initially_held[index / 64].load(Relaxed) & (1 << (index % 64)) == 0
        {
            return false;
        }
        let modifiers = down && self.down_epoch[index] == 0;
        let callback_tick_ms = system_tick_ms();
        let event_tick_ms = expand_event_tick(data.time, callback_tick_ms);
        if !injected && self.gate.mode.load(Acquire) == GAMEPLAY {
            if down && self.down_epoch[index] == 0 {
                self.native_press[index] = Some(event_tick_ms);
            } else if !down {
                self.native_release[index] = Some(event_tick_ms);
            }
        }
        self.offer_observed(
            NativeKey {
                remapped: injected,
                vk,
                down,
                at_ms: 0,
                event_tick_ms,
                shifted: modifiers && key_down(0x10),
                ctrl: vk == ESC && modifiers && key_down(0x11),
                foreground,
            },
            callback_tick_ms,
        )
    }
}

fn system_tick_ms() -> u64 {
    // SAFETY: 仅读取系统启动至今的毫秒数，无指针和句柄。
    unsafe { GetTickCount64() }
}

fn expand_event_tick(event_tick: u32, now_tick_ms: u64) -> u64 {
    // KBDLLHOOKSTRUCT.time 与 GetTickCount 共用时基，但只有低 32 位。先按 u32 回绕求差，
    // 再还原到 64 位时基；环内积压或系统休眠跨越回绕点也能计算年龄。
    let now_low = now_tick_ms as u32;
    // 系统计时器的采样粒度可达 16ms，消息略领先时按回调时刻计。更远的值按旧事件处理。
    if event_tick.wrapping_sub(now_low) <= 16 {
        return now_tick_ms;
    }
    let age = now_low.wrapping_sub(event_tick);
    now_tick_ms.saturating_sub(u64::from(age))
}

fn key_down(vk: i32) -> bool {
    // SAFETY: VK 以值传递，调用仅读取当前按下位。
    unsafe { GetAsyncKeyState(vk) < 0 }
}

fn foreground_window() -> isize {
    // SAFETY: 仅取得窗口身份用于比较，不解引用句柄。
    unsafe { GetForegroundWindow().0 as isize }
}

// UI 菜单/改键只抑制所属主窗，原生文件框还包括该进程的对话框 HWND。
// 切到其它应用时，旧主窗的模态状态不能中断已启用的游戏输入。
fn input_blocked(
    block: u8,
    main: isize,
    foreground: isize,
    owns: impl FnOnce(isize) -> bool,
) -> bool {
    foreground != 0
        && ((foreground == main && block != 0)
            || (block & InputBlock::Modal as u8 != 0 && owns(foreground)))
}

fn app_owns_window(hwnd: isize) -> bool {
    let mut owner = 0;
    // SAFETY: HWND 以值传递，Win32 校验有效性。进程 ID 写入当前栈上的 u32。
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut owner)) != 0
            && owner == GetCurrentProcessId()
    }
}

thread_local! {
    static PRODUCER: RefCell<Option<Producer>> = const { RefCell::new(None) };
    static PROBE_GATE: std::cell::OnceCell<Arc<HookGate>> = const { std::cell::OnceCell::new() };
}

fn message_down(message: u32) -> Option<bool> {
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
        WM_KEYUP | WM_SYSKEYUP => Some(false),
        _ => None,
    }
}

unsafe extern "system" fn hook_proc(code: i32, message: WPARAM, detail: LPARAM) -> LRESULT {
    let foreground = std::cell::OnceCell::new();
    let sample = || *foreground.get_or_init(foreground_window);
    PROBE_GATE.with(|slot| {
        if let Some(gate) = slot.get()
            && gate.probe_active.load(Relaxed)
        {
            gate.mark_probe(sample(), 1);
        }
    });
    if code == HC_ACTION as i32
        && let Some(down) = message_down(message.0 as u32)
    {
        // SAFETY: HC_ACTION 为规范的 WH_KEYBOARD_LL 事件，指针在本次回调期间有效。
        let data = unsafe { &*(detail.0 as *const KBDLLHOOKSTRUCT) };
        if PRODUCER.with(|slot| {
            slot.try_borrow_mut()
                .ok()
                .and_then(|mut slot| {
                    slot.as_mut()
                        .map(|producer| producer.hardware(data, down, sample, key_down))
                })
                .unwrap_or(false)
        }) {
            return LRESULT(1);
        }
    }
    // SAFETY: 原样交给系统钩子链，包括非 HC_ACTION 与范围外的输入。
    unsafe { CallNextHookEx(None, code, message, detail) }
}

fn run_hook(
    gate: Arc<HookGate>,
    now_ms: fn() -> u64,
    install_native: bool,
    ready: mpsc::SyncSender<Result<u32, KeyboardHookError>>,
) {
    // SAFETY: 消息队列与定时器仅属于当前线程，钩子回调常驻可执行模块，卸载也在此线程执行。
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        PROBE_GATE.with(|slot| {
            let _ = slot.set(Arc::clone(&gate));
        });
        let installed = install_native
            .then(|| {
                let module = GetModuleHandleW(None)?;
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(module.into()), 0)
            })
            .transpose();
        let hook = match installed {
            Ok(hook) => hook,
            Err(error) => {
                let _ = ready.send(Err(KeyboardHookError::Win32(error)));
                return;
            }
        };
        // WM_QUIT 正常唤醒。若投递失败，线程私有定时器再次检查停止位。
        let timer = SetTimer(None, 0, WATCHDOG_MS, None);
        if timer == 0 {
            let error = windows::core::Error::from_thread();
            if let Some(hook) = hook {
                let _ = UnhookWindowsHookEx(hook);
            }
            let _ = ready.send(Err(KeyboardHookError::Win32(error)));
            return;
        }
        // 安装前已按住的实体键不会有首按回调。仅采样已配置键及 Esc，之后以收到的消息为准。
        for vk in 0..KEYS {
            if install_native
                && (vk == usize::from(ESC) || gate.mapped(vk, false) || gate.mapped(vk, true))
            {
                gate.sample_held(vk, key_down);
            }
        }
        PRODUCER.with(|slot| {
            *slot.borrow_mut() = Some(Producer {
                gate: Arc::clone(&gate),
                now_ms,
                down_epoch: [0; KEYS],
                native_press: [None; KEYS],
                native_release: [None; KEYS],
            });
        });
        if ready.send(Ok(GetCurrentThreadId())).is_ok() {
            while !gate.stop.load(Acquire) {
                // 定时器也会唤醒设备队列。私有消息仅作唤醒，边沿取自本进程的有界通道。
                if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                    break;
                }
                PRODUCER.with(|slot| {
                    if let Some(producer) = slot.borrow_mut().as_mut() {
                        producer.drain_device();
                    }
                });
            }
        }
        gate.stop.store(true, Release);
        if let Some(hook) = hook {
            let _ = UnhookWindowsHookEx(hook);
        }
        let _ = KillTimer(None, timer);
        PRODUCER.with(|slot| *slot.borrow_mut() = None);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PortStamp {
    generation: u64,
    epoch: u64,
    hard_fence_epoch: u64,
    state: ManualChannelState,
    connected: bool,
    leased: bool,
}

impl From<ControllerOutput> for PortStamp {
    fn from(output: ControllerOutput) -> Self {
        Self {
            generation: output.connection_generation,
            epoch: output.manual_epoch,
            hard_fence_epoch: output.hard_fence_epoch,
            state: output.manual_state,
            connected: output.baud_rate.is_some(),
            // SPEC-LOCK: 准备和倒计时也要保持待机，仅保留任务停止快捷键。
            leased: output.input_locked(),
        }
    }
}

#[derive(PartialEq, Eq)]
enum Action {
    Stop,
    Close,
}

struct Dispatch {
    gate: Arc<HookGate>,
    port: Option<ControllerPort>,
    stamp: Option<PortStamp>,
    mode: ManualChannelState,
    focused: isize,
    block: u8,
    eligible: bool,
    map: Keymap,
    held: [Option<Target>; KEYS],
    // 普通封存同时废弃快捷键。仅游戏边沿超时时，已观察到的 Esc 仍可停机或关闭。
    first_shortcut_epoch: u64,
}

impl Dispatch {
    fn new(gate: Arc<HookGate>) -> Self {
        let map = Keymap::default();
        gate.publish_mapping(&map);
        Self {
            first_shortcut_epoch: gate.epoch.load(Acquire),
            gate,
            port: None,
            stamp: None,
            mode: Closed,
            focused: 0,
            block: 0,
            eligible: false,
            map,
            held: [None; KEYS],
        }
    }

    fn fence(&mut self) {
        self.fence_gameplay(0);
        self.first_shortcut_epoch = self.gate.epoch.load(Acquire);
    }

    fn fence_gameplay(&mut self, interim_mode: u8) {
        self.gate.fence(interim_mode);
        self.clear_held();
    }

    fn clear_held(&mut self) {
        // SPEC-29/30：代数封存必须同步清掉物理键持有，录制排空或失焦归中不能重放旧动作。
        self.held.fill(None);
    }

    fn replace_port(&mut self, port: Option<ControllerPort>) {
        self.fence();
        if let Some(old) = self.port.take() {
            let _ = old.manual_channel().set_state(Closed);
        }
        self.stamp = port.as_ref().map(|port| port.output().into());
        self.port = port;
        if self.mode == Enabled {
            self.mode = Standby;
        }
    }

    fn sync_port(&mut self) {
        let stamp = self.port.as_ref().map(|port| port.output().into());
        if stamp != self.stamp {
            let only_keyboard_timeout = self.stamp.zip(stamp).is_some_and(|(before, after)| {
                before.state == Enabled
                    && after.state == Enabled
                    && before.generation == after.generation
                    && before.epoch != after.epoch
                    && before.hard_fence_epoch == after.hard_fence_epoch
            });
            if only_keyboard_timeout {
                // 丢掉前代按住与排队游戏键，已观察到的活动 Esc 仍可关闭。
                self.fence_gameplay(CLOSE_ONLY);
            } else {
                self.fence();
                if self.mode == Enabled {
                    // 两次轮询之间取得又释放租约也属于控制权交接。
                    self.mode = Standby;
                }
            }
            self.stamp = stamp;
        }
    }

    fn apply_port_mode(&mut self, target: ManualChannelState) -> Result<(), ControllerError> {
        let (Some(port), Some(before)) = (&self.port, self.stamp) else {
            return Ok(());
        };
        if before.state == target {
            return Ok(());
        }
        let channel = port.manual_channel();
        let result = channel.set_state(target);
        let after: PortStamp = port.output().into();
        self.stamp = Some(after);
        result?;
        // set_state 只推进一代。若租约/重连夹在快照与写入之间，立即封存该次启用。
        if target == Enabled
            && (before.generation != after.generation
                || before.epoch.wrapping_add(1) != after.epoch
                || after.state != target
                || after.leased)
        {
            channel.set_state(Standby)?;
            self.stamp = Some(port.output().into());
            return Err(ControllerError::Busy);
        }
        // 临时抑制或超时归中正好撞上租约时，同时封存旧快捷键，恢复焦点不能自动启用。
        if self.mode == Enabled
            && target == Standby
            && (before.generation != after.generation
                || before.epoch.wrapping_add(1) != after.epoch
                || after.leased)
        {
            self.fence();
            self.mode = Standby;
        }
        Ok(())
    }

    fn reconcile(&mut self, foreground: isize) {
        self.sync_port();
        self.gate.hwnd.store(self.focused, Release);
        self.gate.block.store(self.block, Release);
        // 显式控制在所有前台窗口接管。模态过滤仅限定待机时的本应用快捷键。
        let eligible = self.mode == Enabled
            || !input_blocked(self.block, self.focused, foreground, app_owns_window);
        if self.eligible && !eligible {
            self.fence();
        }
        self.eligible = eligible;
        if self.apply_port_mode(self.mode).is_err() {
            self.mode = Standby;
            self.fence();
        }
        let mode = if self.gate.stop.load(Acquire) {
            0
        } else {
            match self.mode {
                Closed => 0,
                Standby if self.stamp.is_some_and(|stamp| stamp.leased) => LEASED_SHORTCUTS,
                Standby => ESC_ONLY,
                Enabled => GAMEPLAY,
            }
        };
        self.gate.mode.store(mode, Release);
    }

    fn set_mode(
        &mut self,
        mode: ManualChannelState,
        foreground: isize,
    ) -> Result<(), ControllerError> {
        self.sync_port();
        if mode == Enabled {
            let stamp = self.stamp.ok_or(ControllerError::ControllerLost)?;
            if !stamp.connected {
                return Err(ControllerError::ControllerLost);
            }
            if stamp.leased {
                return Err(ControllerError::Busy);
            }
        }
        if self.mode != mode {
            self.mode = mode;
            self.fence();
        }
        self.reconcile(foreground);
        if mode == Enabled && self.mode != Enabled {
            return Err(ControllerError::Busy);
        }
        Ok(())
    }

    fn release_output(&mut self, foreground: isize) {
        // SPEC-LOCK：所有主动归中先封存输入代数，再降为待机并核对租约，避免释放边沿跨代写出。
        self.sync_port();
        self.fence();
        self.reset_output(foreground);
    }

    fn reconcile_output(&mut self, foreground: isize) {
        // 映射切换已经完成一次 fence，这里只核对连接并归中，避免重复推进输入代数。
        self.sync_port();
        self.reset_output(foreground);
    }

    fn neutralize(&mut self, foreground: isize) {
        self.release_output(foreground);
    }

    fn reset_output(&mut self, foreground: isize) {
        if self.mode == Enabled {
            let _ = self.apply_port_mode(Standby);
        }
        self.reconcile(foreground);
    }

    fn process(
        &mut self,
        edge: Edge,
        foreground: isize,
        tick_ms: impl FnOnce() -> u64,
    ) -> Option<Action> {
        self.reconcile(foreground);
        if !self.eligible || self.mode == Closed {
            if edge.down && edge.vk != ESC {
                self.gate.mark_stage(InputStage::DispatchFenced);
            }
            return None;
        }
        if edge.vk == ESC {
            if !edge.down || edge.epoch < self.first_shortcut_epoch {
                return None;
            }
            return match self.mode {
                Enabled => {
                    let _ = self.set_mode(Closed, foreground);
                    Some(Action::Close)
                }
                Standby if edge.ctrl => {
                    let _ = self.set_mode(Closed, foreground);
                    Some(Action::Close)
                }
                Standby if self.stamp.is_some_and(|stamp| stamp.leased) => Some(Action::Stop),
                _ => None,
            };
        }
        if self.mode == Enabled && edge.epoch == self.gate.epoch.load(Acquire) {
            let change = self.mapped_change(edge);
            let age = Duration::from_millis(tick_ms().saturating_sub(edge.event_tick_ms));
            if age >= MANUAL_INPUT_MAX_AGE {
                // 丢失过期松键会卡住手柄。封存同代待发游戏边沿、清空已按状态，再接受新按键。
                self.fence_gameplay(CLOSE_ONLY);
                if edge.down {
                    self.gate.mark_stage(InputStage::DispatchStale);
                }
                self.reset_output(foreground);
            } else if let (Some(change), Some(port), Some(stamp)) = (change, &self.port, self.stamp)
            {
                // 键盘与页内输入共享进程序号和录制时钟。串口排队沿用剩余时间预算。
                let submitted = port.manual_channel().submit_keyboard_in_epoch(
                    ManualInputEdge {
                        connection_generation: stamp.generation,
                        edge_seq: bdsp_core_gateway::next_manual_edge(),
                        observed_at_ms: edge.at_ms,
                        change,
                    },
                    age,
                    stamp.epoch,
                );
                if edge.down {
                    self.gate.mark_stage(if matches!(submitted, Ok(true)) {
                        InputStage::SubmitAccepted
                    } else {
                        InputStage::SubmitRejected
                    });
                }
            }
        } else if edge.down {
            self.gate.mark_stage(InputStage::DispatchFenced);
        }
        None
    }

    fn mapped_change(&mut self, edge: Edge) -> Option<ManualInputChange> {
        let index = usize::from(edge.vk);
        let target = if edge.down {
            let target = self.map.targets[usize::from(edge.shifted)][index]?;
            if self.held[index].replace(target).is_some() {
                return None;
            }
            target
        } else {
            self.held[index].take()?
        };
        Some(match target {
            Target::Button(button) => {
                // 同一手柄按键可由多个物理键持有，最后一个松开才发松键。
                if self
                    .held
                    .iter()
                    .enumerate()
                    .any(|(i, held)| i != index && *held == Some(target))
                {
                    return None;
                }
                ManualInputChange::Button {
                    button,
                    pressed: edge.down,
                }
            }
            Target::Direction(..) => ManualInputChange::Hat(self.hat()),
            Target::LeftStick(..) => ManualInputChange::LeftStick(self.stick(true)),
            Target::RightStick(..) => ManualInputChange::RightStick(self.stick(false)),
        })
    }

    fn hat(&self) -> HatDir {
        let (mut left, mut right, mut up, mut down) = (false, false, false, false);
        for target in self.held.iter().flatten() {
            if let Target::Direction(x, y) = *target {
                left |= x < 0;
                right |= x > 0;
                up |= y < 0;
                down |= y > 0;
            }
        }
        match (
            i8::from(right) - i8::from(left),
            i8::from(down) - i8::from(up),
        ) {
            (-1, -1) => HatDir::UpLeft,
            (0, -1) => HatDir::Up,
            (1, -1) => HatDir::UpRight,
            (-1, 0) => HatDir::Left,
            (1, 0) => HatDir::Right,
            (-1, 1) => HatDir::DownLeft,
            (0, 1) => HatDir::Down,
            (1, 1) => HatDir::DownRight,
            _ => HatDir::Center,
        }
    }

    fn stick(&self, left_side: bool) -> StickPos {
        let (mut left, mut right, mut up, mut down) = (false, false, false, false);
        for target in self.held.iter().flatten() {
            let (x, y) = match (*target, left_side) {
                (Target::LeftStick(x, y), true) | (Target::RightStick(x, y), false) => (x, y),
                _ => continue,
            };
            left |= x < 0;
            right |= x > 0;
            up |= y < 0;
            down |= y > 0;
        }
        StickPos {
            x: match (left, right) {
                (true, false) => 0,
                (false, true) => 255,
                _ => 128,
            },
            y: match (up, down) {
                (true, false) => 0,
                (false, true) => 255,
                _ => 128,
            },
        }
    }
}

fn report_probe(gate: &HookGate, actions: &KeyboardActions, reported: &mut u64) {
    let seen = gate.seen_probe.load(Relaxed);
    let new = seen & !*reported;
    if new != 0 {
        for (window, foreground) in FOREGROUND_NAMES.into_iter().enumerate() {
            for (index, category) in PROBE_NAMES.into_iter().enumerate() {
                if new & (1 << (window * PROBE_NAMES.len() + index)) != 0 {
                    (actions.hook_probe)(foreground, category);
                }
            }
        }
        *reported = seen;
    }
}

fn run_dispatch(gate: Arc<HookGate>, dispatch: Arc<Mutex<Dispatch>>, actions: KeyboardActions) {
    let mut reported = (Closed, gate.epoch.load(Acquire));
    let mut reported_stages = 0;
    let mut reported_probe = 0;
    while !gate.stop.load(Acquire) {
        let (snapshot, action, remaining) = {
            let mut state = dispatch.lock().unwrap();
            let foreground = foreground_window();
            if gate.reset_pending.swap(false, Ordering::AcqRel) {
                state.neutralize(foreground);
            }
            state.reconcile(foreground);
            let edge = gate.edges.pop();
            let action = edge.and_then(|edge| state.process(edge, foreground, system_tick_ms));
            (
                (state.mode, gate.epoch.load(Acquire)),
                action,
                edge.is_some(),
            )
        };
        report_probe(&gate, &actions, &mut reported_probe);
        let stages = gate.seen_stages.load(Relaxed);
        if stages != reported_stages {
            for &(stage, name) in INPUT_STAGES {
                if (stages & !reported_stages) & (1 << stage as u8) != 0 {
                    (actions.pad_input)(name);
                }
            }
            reported_stages = stages;
        }
        if snapshot.0 != reported.0 || (snapshot.0 == Enabled && snapshot.1 != reported.1) {
            (actions.mode_changed)(snapshot.0);
            reported = snapshot;
        }
        match action {
            Some(Action::Stop) => (actions.emergency_stop)(),
            Some(Action::Close) => (actions.close)(),
            None => {}
        }
        if !remaining {
            // 原生回调不唤醒、不争用分发线程的等待锁。宿主命令可主动唤醒以发布状态。
            thread::park_timeout(DISPATCH_INTERVAL);
        }
    }
    report_probe(&gate, &actions, &mut reported_probe);
    let _ = dispatch.lock().unwrap().set_mode(Closed, 0);
}

/// 唯一的进程内 Windows 游戏键盘钩子。宿主提供控制权、键图和主窗模态状态。
/// Drop 先停止接收并关闭手动通道，再退出、卸钩及等待两个线程完成。
pub struct KeyboardHook {
    gate: Arc<HookGate>,
    dispatch: Arc<Mutex<Dispatch>>,
    thread_id: u32,
    native: Option<JoinHandle<()>>,
    worker: Option<JoinHandle<()>>,
    owns_installation: bool,
}

impl KeyboardHook {
    /// 创建原生消息队列、安装钩子并启动分发线程。初始关闭，未附加控制器。
    /// 安装失败或重复安装返回错误，已启动的线程会被回收。
    pub fn start(actions: KeyboardActions) -> Result<Self, KeyboardHookError> {
        if INSTALLED.swap(true, Ordering::AcqRel) {
            return Err(KeyboardHookError::AlreadyInstalled);
        }
        let result = Self::start_threads(actions, video_hub::monotonic_ms, true);
        if result.is_err() {
            INSTALLED.store(false, Release);
        }
        result
    }

    fn start_threads(
        actions: KeyboardActions,
        now_ms: fn() -> u64,
        install_native: bool,
    ) -> Result<Self, KeyboardHookError> {
        let gate = Arc::new(HookGate::new());
        let dispatch = Arc::new(Mutex::new(Dispatch::new(Arc::clone(&gate))));
        let (tx, rx) = mpsc::sync_channel(1);
        let native = {
            let gate = Arc::clone(&gate);
            thread::Builder::new()
                .name("bdsp-keyboard-win32".into())
                .spawn(move || run_hook(gate, now_ms, install_native, tx))
                .map_err(KeyboardHookError::Thread)?
        };
        let thread_id = match rx.recv() {
            Ok(Ok(thread_id)) => thread_id,
            other => {
                let _ = native.join();
                return Err(match other {
                    Ok(Err(error)) => error,
                    _ => KeyboardHookError::ThreadExited,
                });
            }
        };
        let mut hook = Self {
            gate,
            dispatch,
            thread_id,
            native: Some(native),
            worker: None,
            owns_installation: false,
        };
        let gate = Arc::clone(&hook.gate);
        let dispatch = Arc::clone(&hook.dispatch);
        hook.worker = Some(
            thread::Builder::new()
                .name("bdsp-keyboard-dispatch".into())
                .spawn(move || run_dispatch(gate, dispatch, actions))
                .map_err(KeyboardHookError::Thread)?,
        );
        hook.owns_installation = install_native;
        Ok(hook)
    }

    fn update<T>(&self, operation: impl FnOnce(&mut Dispatch, isize) -> T) -> T {
        let mut dispatch = self.dispatch.lock().unwrap();
        let foreground = foreground_window();
        let result = operation(&mut dispatch, foreground);
        dispatch.reconcile(foreground);
        drop(dispatch);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
        result
    }

    /// 供本应用窗口同步拦截默认文本输入。仅在当前游戏控制代提供已注册的 VK。
    pub(super) fn window_keys(&self) -> (u64, Vec<u8>) {
        self.update(|state, fg| {
            state.reconcile(fg);
            let gate = &state.gate;
            let epoch = gate.epoch.load(Acquire);
            let keys = if gate.mode.load(Acquire) == GAMEPLAY {
                (0..=u8::MAX)
                    .filter(|&vk| {
                        vk == ESC
                            || gate.mapped(usize::from(vk), false)
                            || gate.mapped(usize::from(vk), true)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (epoch, keys)
        })
    }

    /// 本应用前台从 Tao 收到设备按键后调用，vk 和 down 来自 Windows 原始设备输入。
    pub(super) fn device_key(&self, vk: u8, down: bool) {
        let gate = &self.gate;
        let index = usize::from(vk);
        let epoch = gate.epoch.load(Acquire);
        if gate.stop.load(Acquire)
            || (vk != ESC
                && !gate.mapped(index, false)
                && !gate.mapped(index, true)
                && gate.initially_held[index / 64].load(Relaxed) & (1 << (index % 64)) == 0)
        {
            return;
        }
        // Tao 的设备事件在 WM_INPUT 所属 UI 线程交付，使用消息入队时间与 LL 时间戳比对。
        let now = system_tick_ms();
        let tick = unsafe { windows::Win32::UI::WindowsAndMessaging::GetMessageTime() } as u32;
        let event_tick_ms = if tick == 0 {
            now
        } else {
            expand_event_tick(tick, now)
        };
        self.queue_device(Edge {
            epoch,
            vk,
            down,
            at_ms: video_hub::monotonic_ms().saturating_sub(now.saturating_sub(event_tick_ms)),
            event_tick_ms,
            shifted: down && key_down(0x10),
            ctrl: vk == ESC && down && key_down(0x11),
        });
    }

    fn queue_device(&self, edge: Edge) {
        let gate = &self.gate;
        if !gate.device_edges.push(edge) {
            gate.reset_pending.store(true, Release);
        }
        if self.native.is_some() {
            // SAFETY: 目标是创建本实例的消息线程。消息本身不能提交按键。
            let _ =
                unsafe { PostThreadMessageW(self.thread_id, DEVICE_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    /// 替换连接提供方。先关闭旧通道与封存旧边沿，原控制态降为待机，重新启用由玩家决定。
    pub fn attach(&self, port: Option<ControllerPort>) {
        self.update(|state, _| state.replace_port(port));
    }

    /// 设置用户模式。启用需要已连接且无自动化租约，失败保留安全状态。
    /// 关闭与待机触发归中。关闭浮窗后还应丢弃此实例以卸载原生钩子。
    pub fn set_mode(&self, mode: ManualChannelState) -> Result<(), KeyboardHookError> {
        if self.gate.stop.load(Acquire) {
            return Err(KeyboardHookError::ThreadExited);
        }
        self.update(|state, fg| state.set_mode(mode, fg))?;
        Ok(())
    }

    /// 返回用户模式，同时核对连接与租约。短暂抑制保留用户模式。
    pub fn mode(&self) -> ManualChannelState {
        self.update(|state, fg| {
            state.reconcile(fg);
            state.mode
        })
    }

    /// 设置主窗 HWND 与待机快捷键的界面过滤状态。手动控制启用后始终处理映射键。
    pub fn set_main_ui(&self, main: Option<isize>, blocked: bool) {
        self.update(|state, _| {
            state.focused = main.filter(|hwnd| app_owns_window(*hwnd)).unwrap_or(0);
            state.block = (state.block & !(InputBlock::Ui as u8))
                | if blocked { InputBlock::Ui as u8 } else { 0 };
        });
    }

    /// 网关登记窗口后启用诊断，避免分发线程先消费尚无归属的样本。
    pub(super) fn start_probe(&self) {
        self.gate.probe_active.store(true, Release);
    }

    /// 登记浮窗句柄，仅用于区分前台诊断类别。
    pub(super) fn set_pad_hwnd(&self, hwnd: Option<isize>) {
        self.gate.pad_hwnd.store(hwnd.unwrap_or(0), Release);
    }

    /// 更新待机快捷键的抑制状态。玩家已经启用的游戏键可以跨模态和焦点切换。
    pub fn set_block(&self, reason: InputBlock, blocked: bool) {
        self.update(|state, _| {
            let mask = reason as u8;
            if blocked {
                state.block |= mask;
            } else {
                state.block &= !mask;
            }
        });
    }

    /// 在松键或摇杆拖拽无法正常完成时请求全键归中。刷新输入代数，后续新边沿仍可生效。
    pub fn neutralize(&self) {
        self.update(Dispatch::neutralize);
    }

    /// 应用映射，先释放当前手动状态。仍按住的旧键等待物理松开，新按键使用此映射。
    pub fn set_keymap(&self, map: Keymap) {
        self.update(|state, fg| {
            state.fence();
            // 钩子先以默认图安装。载入自定义映射时，只为新增的映射键采样当前按住状态。
            for vk in 0..KEYS {
                if (map.targets[0][vk].is_some() || map.targets[1][vk].is_some())
                    && !state.gate.mapped(vk, false)
                    && !state.gate.mapped(vk, true)
                {
                    state.gate.sample_held(vk, key_down);
                }
            }
            state.gate.publish_mapping(&map);
            state.map = map;
            // SPEC-LOCK：set_keymap 已在映射前封存旧代，归中阶段不能再次 fence。
            state.reconcile_output(fg);
        });
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        self.gate.stop.store(true, Release);
        self.update(|state, _| {
            let _ = state.set_mode(Closed, 0);
        });
        if let Some(native) = self.native.take() {
            // SAFETY: thread_id 由原生线程在建立消息队列后发送，失败时线程的定时器负责唤醒。
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = native.join();
        }
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
        if self.owns_installation {
            INSTALLED.store(false, Release);
        }
    }
}

/// 用于在宿主显示浮窗的精确时刻驱动真实的边沿队列和分发逻辑。仅模拟 Win32 观察与调度。
#[cfg(test)]
pub(super) struct TestKeyboardInput {
    producer: Producer,
    dispatch: Arc<Mutex<Dispatch>>,
}

#[cfg(test)]
impl KeyboardHook {
    /// 窗口回归仅用受控边沿生产者取代桌面输入，生产分发线程和宿主回调按正常方式运行。
    pub(super) fn test_dispatcher(actions: KeyboardActions) -> Result<Self, KeyboardHookError> {
        Self::start_threads(actions, video_hub::monotonic_ms, false)
    }

    pub(super) fn test_input(&self) -> TestKeyboardInput {
        TestKeyboardInput {
            producer: Producer {
                gate: Arc::clone(&self.gate),
                now_ms: video_hub::monotonic_ms,
                down_epoch: [0; KEYS],
                native_press: [None; KEYS],
                native_release: [None; KEYS],
            },
            dispatch: Arc::clone(&self.dispatch),
        }
    }

    pub(super) fn test_fixture() -> (Self, TestKeyboardInput) {
        let gate = Arc::new(HookGate::new());
        let dispatch = Arc::new(Mutex::new(Dispatch::new(Arc::clone(&gate))));
        let input = TestKeyboardInput {
            producer: Producer {
                gate: Arc::clone(&gate),
                now_ms: video_hub::monotonic_ms,
                down_epoch: [0; KEYS],
                native_press: [None; KEYS],
                native_release: [None; KEYS],
            },
            dispatch: Arc::clone(&dispatch),
        };
        let hook = Self {
            gate,
            dispatch,
            thread_id: 0,
            native: None,
            worker: None,
            owns_installation: false,
        };
        (hook, input)
    }
}

#[cfg(test)]
impl TestKeyboardInput {
    /// 使用调用方指定的前台采样源执行 Win32 路由；边沿只进入测试钩子的队列。
    pub(super) fn enqueue_in_foreground(
        &mut self,
        vk: u8,
        down: bool,
        foreground: impl FnOnce() -> isize,
    ) -> bool {
        self.producer.hardware(
            &KBDLLHOOKSTRUCT {
                vkCode: u32::from(vk),
                time: system_tick_ms() as u32,
                ..Default::default()
            },
            down,
            foreground,
            |_| false,
        )
    }

    pub(super) fn enqueue(&mut self, vk: u8, down: bool, foreground: isize) -> bool {
        let tick = system_tick_ms();
        self.producer.offer_observed(
            NativeKey {
                remapped: false,
                vk,
                down,
                at_ms: 0,
                event_tick_ms: tick,
                shifted: false,
                ctrl: false,
                foreground,
            },
            tick,
        )
    }

    /// 输入未带修饰键的 VK 按下或松开，返回生产回调是否吞键。分发使用同一毫秒观察值以固定调度。
    pub(super) fn edge(&mut self, vk: u8, down: bool, foreground: isize) -> bool {
        let consumed = self.enqueue(vk, down, foreground);
        if let Some(edge) = self.producer.gate.edges.pop() {
            let tick = edge.event_tick_ms;
            self.dispatch
                .lock()
                .unwrap()
                .process(edge, foreground, || tick);
        }
        consumed
    }
}

#[cfg(test)]
mod easycon_capture_parity;

#[cfg(test)]
mod tests {
    use super::*;
    use controller_port::{MockEasyConTransport, SwitchReport};
    use std::time::Instant;

    const APP: isize = 42;

    struct Fixture {
        state: Dispatch,
        input: Producer,
        transport: MockEasyConTransport,
    }

    impl Fixture {
        fn new() -> Self {
            let gate = Arc::new(HookGate::new());
            let mut state = Dispatch::new(Arc::clone(&gate));
            let port = ControllerPort::new();
            let transport = MockEasyConTransport::new();
            port.connect_with("COM-test", Box::new(transport.clone()))
                .unwrap();
            state.replace_port(Some(port));
            state.focused = APP;
            state.set_mode(Enabled, APP).unwrap();
            Self {
                state,
                transport,
                input: Producer {
                    gate,
                    now_ms: video_hub::monotonic_ms,
                    down_epoch: [0; KEYS],
                    native_press: [None; KEYS],
                    native_release: [None; KEYS],
                },
            }
        }

        fn event(
            &mut self,
            vk: u8,
            down: bool,
            at_ms: u64,
            ctrl: bool,
            foreground: isize,
        ) -> (bool, Option<Action>) {
            self.state.reconcile(foreground);
            let consumed = self.input.offer(NativeKey {
                remapped: false,
                vk,
                down,
                at_ms,
                event_tick_ms: at_ms,
                ctrl,
                foreground,
                shifted: false,
            });
            let action = self
                .state
                .gate
                .edges
                .pop()
                .and_then(|edge| self.state.process(edge, foreground, || at_ms));
            (consumed, action)
        }

        fn queue_key(&mut self, vk: u8, down: bool, ctrl: bool, tick: u32, callback_ms: u64) {
            assert!(self.input.offer_observed(
                NativeKey {
                    remapped: false,
                    vk,
                    down,
                    ctrl,
                    at_ms: 0,
                    event_tick_ms: expand_event_tick(tick, callback_ms),
                    shifted: false,
                    foreground: APP,
                },
                callback_ms
            ));
        }

        fn dispatch_at(&mut self, tick_ms: u64) -> Option<Action> {
            let edge = self.state.gate.edges.pop().unwrap();
            self.state.process(edge, APP, || tick_ms)
        }

        fn report_ends_in(&self, count: usize, report: &SwitchReport) {
            assert!(
                self.transport
                    .wait_for_reports(count, Instant::now() + Duration::from_secs(2))
            );
            assert_eq!(self.transport.reports().last(), Some(report));
        }
    }

    #[test]
    fn property_fence_clears_held_keys_for_all_small_input_sequences() {
        // 属性：任意有限输入序列只要触发封存，旧按键都不能跨代残留；枚举 4^6 个边沿/封存序列覆盖最小反例。
        // SPEC-29/30：录制排空、失焦和任务抢占都依赖同一条释放不变量。
        for mut code in 0usize..4usize.pow(6) {
            let gate = Arc::new(HookGate::new());
            let mut state = Dispatch::new(Arc::clone(&gate));
            let mut fences = 0;
            for index in 0..6 {
                let action = code % 4;
                code /= 4;
                match action {
                    0 => state.held[index] = Some(Target::Button(SwitchButton::A)),
                    1 => state.held[index] = Some(Target::Direction(1, 0)),
                    2 => state.held[index] = Some(Target::LeftStick(-1, 0)),
                    _ => {
                        let before = gate.epoch.load(Acquire);
                        state.fence();
                        assert!(state.held.iter().all(Option::is_none));
                        assert!(gate.epoch.load(Acquire) > before);
                        fences += 1;
                    }
                }
            }
            state.fence();
            assert!(state.held.iter().all(Option::is_none));
            assert!(gate.epoch.load(Acquire) > fences);
        }
    }

    #[test]
    fn recording_preserves_native_and_page_edges_after_reopening() {
        use arbiter::VirtualClock;
        use bdsp_core_gateway::{CoreGateway, GatewayOptions};
        use std::sync::atomic::AtomicU64;

        static NATIVE_MS: AtomicU64 = AtomicU64::new(0);
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(VirtualClock::default());
        let mut options = GatewayOptions::new(dir.path(), dir.path());
        options.clock = Some(clock.clone());
        let core = CoreGateway::new(options).unwrap();
        let port = core.controller_port();
        let transport = MockEasyConTransport::new();
        port.connect_with("COM-test", Box::new(transport.clone()))
            .unwrap();
        let events = core.subscribe_events();
        let request = |cmd, payload| core.request(cmd, payload).unwrap();
        for (generation, opening) in [(1, 60_000), (2, 120_000)] {
            clock.advance_to(opening);
            let mut f = Fixture::new();
            f.state.replace_port(Some(port.clone()));
            f.state.set_mode(Enabled, APP).unwrap();
            f.input.now_ms = || NATIVE_MS.load(Acquire);
            core.gamepad_opened(generation);
            let start = opening + 1_000;
            clock.advance_to(start);
            request("scripts.record", serde_json::json!({"action": "start"}));
            let report_count = transport.reports().len();
            let mut lines = Vec::new();
            for (offset, down, native) in [
                (10, true, true),
                (20, true, false),
                (30, false, true),
                (40, false, false),
            ] {
                clock.advance_to(start + offset);
                if native {
                    // 消息泵晚 7 ms 收到按键；脚本 WAIT 使用回推后的物理观察时刻。
                    NATIVE_MS.store(start + offset + 7, Release);
                    assert!(f.input.offer_observed(
                        NativeKey {
                            remapped: false,
                            vk: b'L',
                            down,
                            at_ms: 0,
                            event_tick_ms: 100 + offset,
                            shifted: false,
                            ctrl: false,
                            foreground: APP,
                        },
                        100 + offset + 7
                    ));
                    let edge = f.state.gate.edges.pop().unwrap();
                    assert_eq!(edge.at_ms, start + offset);
                    f.state.process(edge, APP, || 100 + offset + 7);
                } else {
                    request(
                        "controller.key",
                        serde_json::json!({"key": "B", "pressed": down}),
                    );
                }
                loop {
                    let event = events.recv_timeout(Duration::from_secs(2)).unwrap().event;
                    if event["type"] == "script.recorded" {
                        lines.extend(
                            event["lines"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|line| line.as_str().unwrap().to_owned()),
                        );
                        break;
                    }
                }
            }
            // SPEC-30: 首次操作前的静默不录入，原生键盘与页面按键之间的间隔照常保留。
            assert_eq!(
                lines,
                [
                    "A DOWN", "WAIT 10", "B DOWN", "WAIT 10", "A UP", "WAIT 10", "B UP"
                ]
            );
            let reports = transport.reports();
            assert_eq!(
                reports[report_count..]
                    .iter()
                    .map(|report| report.buttons.clone())
                    .collect::<Vec<_>>(),
                [
                    vec![SwitchButton::A],
                    vec![SwitchButton::B, SwitchButton::A],
                    vec![SwitchButton::B],
                    vec![]
                ]
            );
            core.gamepad_closed(generation);
            f.state.set_mode(Closed, APP).unwrap();
        }
        core.shutdown_drain().unwrap();
    }

    #[test]
    fn recording_clock_saturates_for_an_event_before_process_clock_initialization() {
        let mut f = Fixture::new();
        f.input.now_ms = || 0;
        f.queue_key(b'L', true, false, 100, 130);
        assert_eq!(f.state.gate.edges.pop().unwrap().at_ms, 0);
    }

    #[test]
    fn event_tick_handles_wrap_and_bounded_timer_skew() {
        const WRAP: u64 = 1 << 32;
        assert_eq!(expand_event_tick(u32::MAX - 9, WRAP + 20), WRAP - 10);
        assert_eq!(expand_event_tick(116, WRAP + 100), WRAP + 100);
        assert_eq!(expand_event_tick(117, WRAP + 100), 117);
        assert_eq!(expand_event_tick(4, WRAP - 2), WRAP - 2);
    }

    #[test]
    fn legacy_pad_release_matches_wire_and_never_replays_an_old_tap() {
        // 六帧取自归档 PySide6 4aeb226 的 MemoryTransport，并以 EasyCon ECKeyUtil + GetBytes 复核。
        // 按实际键位 L=A、D=左摇杆右、K=B。
        // 直接比对线上 8 字节，避免用当前编码器同时生成实测值与期望值。
        const A: u64 = 0x0001_0108_0402_0180;
        const A_RIGHT: u64 = 0x0001_010f_7c02_0180;
        const RIGHT: u64 = 0x0000_010f_7c02_0180;
        const NEUTRAL: u64 = 0x0000_0108_0402_0180;
        const B: u64 = 0x0000_4108_0402_0180;

        let mut f = Fixture::new();
        let start = f.transport.writes().len(); // 跳过握手
        let taps = f.state.port.as_ref().unwrap().subscribe_manual_tap();
        let timeout = Duration::from_secs(2);
        for (vk, down, ms, changes_state) in [
            (b'L', true, 100, true),
            (b'L', true, 140, false), // 系统长按连发不会改变状态
            (b'D', true, 180, true),
            (b'L', false, 220, true), // 只释放 A，方向仍保持
            (b'D', false, 260, true),
        ] {
            assert!(f.event(vk, down, ms, false, APP).0);
            if changes_state {
                taps.recv_timeout(timeout).expect("等待本次按键状态成帧");
            }
        }

        // HOME 已按下又松开。三秒内未再触键，在恢复分发时排完环队列。
        f.queue_key(b'C', true, false, 400, 400);
        f.queue_key(b'C', false, false, 450, 450);
        assert!(f.dispatch_at(3450).is_none());
        assert!(f.dispatch_at(3450).is_none());
        assert!(f.state.gate.edges.pop().is_none());

        // 用下一次真实 B 的写出作为 FIFO 屏障，防止只检查某一瞬间的中立快照而漏掉补按。
        for (down, ms) in [(true, 3500), (false, 3540)] {
            assert!(f.event(b'K', down, ms, false, APP).0);
            assert_eq!(
                taps.recv_timeout(timeout).unwrap().edge.change,
                ManualInputChange::Button {
                    button: SwitchButton::B,
                    pressed: down
                }
            );
        }
        let packets: Vec<_> = f.transport.writes()[start..]
            .iter()
            .map(|bytes| {
                u64::from_be_bytes(bytes.as_slice().try_into().expect("手柄报告为 8 字节"))
            })
            .collect();
        let idle = packets
            .strip_prefix(&[A, A_RIGHT, RIGHT, NEUTRAL][..])
            .and_then(|rest| rest.strip_suffix(&[B, NEUTRAL][..]))
            .expect("按下、逐键释放及下一次新输入必须匹配原版串口报文");
        assert!(
            idle.iter().all(|packet| *packet == NEUTRAL),
            "空闲期间出现旧动作：{idle:x?}"
        );
    }

    #[test]
    fn native_and_ring_delays_fence_gameplay_and_release_held_keys() {
        // 系统单独积压、分发单独积压、两处各小于时限但合计达标。
        for (os_delay, ring_delay) in [(101, 0), (0, 100), (60, 40)] {
            let mut f = Fixture::new();
            f.input.now_ms = || 0; // 首次进程时间读数也能区分已经过期的系统消息。
            let first = f.transport.reports().len();
            assert!(f.event(b'C', true, 0, false, APP).0);
            let pressed = SwitchReport {
                buttons: vec![SwitchButton::Home],
                ..SwitchReport::NEUTRAL
            };
            f.report_ends_in(first + 1, &pressed);
            let tick: u64 = (1 << 32) - 32;
            let dispatch_ms = tick + os_delay + ring_delay;
            f.queue_key(b'C', false, false, tick as u32, tick + os_delay);
            f.queue_key(b'L', true, false, dispatch_ms as u32, dispatch_ms);
            let epoch = f.state.gate.epoch.load(Acquire);
            assert!(f.dispatch_at(dispatch_ms).is_none());
            assert!(f.state.gate.epoch.load(Acquire) > epoch);
            assert!(f.dispatch_at(dispatch_ms).is_none());
            assert!(f.state.held.iter().all(Option::is_none));
            assert_eq!(f.state.mode, Enabled);
            f.report_ends_in(first + 2, &SwitchReport::NEUTRAL);
            // 同批后续 L 已封存。新按键正常接管，用最后一帧确认中间没有重放。
            assert!(f.event(b'C', true, 1, false, APP).0);
            f.report_ends_in(first + 3, &pressed);
            assert_eq!(f.transport.reports().len(), first + 3);
        }
    }

    #[test]
    fn queued_shortcuts_survive_gameplay_timeout_only_in_the_same_input_scope() {
        for ctrl in [false, true] {
            for block in [false, true] {
                let mut f = Fixture::new();
                f.queue_key(b'L', true, false, 100, 100);
                f.queue_key(ESC, true, ctrl, 101, 101);
                assert!(f.dispatch_at(300).is_none());
                if block {
                    f.state.set_mode(Standby, APP).unwrap();
                    f.state.set_mode(Enabled, APP).unwrap();
                    assert!(f.dispatch_at(300).is_none());
                    assert_eq!(f.state.mode, Enabled);
                } else {
                    assert!(f.dispatch_at(300) == Some(Action::Close));
                    assert_eq!(f.state.mode, Closed);
                }
            }
        }
    }

    #[test]
    fn lease_taken_during_backlog_reset_fences_queued_close() {
        let mut f = Fixture::new();
        f.queue_key(b'L', true, false, 100, 100);
        f.queue_key(ESC, true, true, 101, 101);
        let edge = f.state.gate.edges.pop().unwrap();
        let port = f.state.port.clone().unwrap();
        let mut lease = None;
        // 在分发线程取完快照、即将发出归中时接管，模拟两次核对间的交接。
        f.state.process(edge, APP, || {
            lease = Some(port.acquire().unwrap());
            300
        });
        assert_eq!(f.state.mode, Standby);
        assert!(f.dispatch_at(300).is_none());
        assert_eq!(f.state.mode, Standby);
        drop(lease);
    }

    #[test]
    fn native_hook_thread_pumps_messages_with_its_producer_until_quit() {
        use windows::Win32::UI::WindowsAndMessaging::{WH_GETMESSAGE, WM_APP};

        const PROBE: u32 = WM_APP + 11;
        static OBSERVER: Mutex<Option<mpsc::Sender<(usize, u32, bool)>>> = Mutex::new(None);
        unsafe extern "system" fn observe(code: i32, kind: WPARAM, detail: LPARAM) -> LRESULT {
            if code == HC_ACTION as i32 {
                // SAFETY: WH_GETMESSAGE 在目标线程返回当前 MSG。只辨认此测试的私有消息。
                let msg = unsafe { &*(detail.0 as *const MSG) };
                if msg.message == PROBE
                    && let Some(tx) = OBSERVER.lock().unwrap().as_ref()
                {
                    let ready = PRODUCER.with(|slot| slot.borrow().is_some());
                    let _ = tx.send((msg.wParam.0, unsafe { GetCurrentThreadId() }, ready));
                }
            }
            unsafe { CallNextHookEx(None, code, kind, detail) }
        }

        let gate = Arc::new(HookGate::new()); // 关闭态、空映射，仅测试本线程的 USER32 队列。
        let (ready, tid) = mpsc::sync_channel(1);
        let worker_gate = gate.clone();
        let worker =
            thread::spawn(move || run_hook(worker_gate, video_hub::monotonic_ms, true, ready));
        let deadline = Duration::from_secs(2);
        let tid = tid.recv_timeout(deadline).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        *OBSERVER.lock().unwrap() = Some(tx);
        // SAFETY: 观察钩子只作用于此测试创建的线程，不处理任何键盘消息。
        // 系统在线程退出时移除属于它的钩子；提前卸下观察钩子再退出生产消息泵。
        unsafe {
            let observer = SetWindowsHookExW(WH_GETMESSAGE, Some(observe), None, tid).unwrap();
            for id in 1..=32 {
                PostThreadMessageW(tid, PROBE, WPARAM(id), LPARAM(0)).unwrap();
            }
            let delivered: Vec<_> = (1..=32)
                .map(|_| rx.recv_timeout(deadline))
                .take_while(Result::is_ok)
                .map(Result::unwrap)
                .collect();
            UnhookWindowsHookEx(observer).unwrap();
            PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)).unwrap();
            worker.join().unwrap();
            OBSERVER.lock().unwrap().take();
            assert_eq!(
                delivered,
                (1..=32).map(|id| (id, tid, true)).collect::<Vec<_>>()
            );
        }
        assert!(gate.stop.load(Acquire));
    }

    #[test]
    fn hook_probe_classifies_native_messages_and_escape_routes() {
        const PAD: isize = 44;
        for (foreground, window_index) in [(0, 0), (APP, 1), (PAD, 2), (APP + 1, 3)] {
            for (vk, category) in [(b'L', 1), (b'P', 4), (ESC, 5), (0xE5, 2), (0xE7, 3)] {
                for (blocked, standby, injected) in [
                    (false, false, false),
                    (true, false, false),
                    (false, true, false),
                    (false, false, true),
                    (true, true, true),
                ] {
                    let mut f = Fixture::new();
                    if blocked {
                        f.state.block = InputBlock::Ui as u8;
                    }
                    if standby {
                        f.state.set_mode(Standby, foreground).unwrap();
                    }
                    f.state.reconcile(foreground);
                    let gate = &f.state.gate;
                    gate.pad_hwnd.store(PAD, Relaxed);
                    gate.probe_active.store(true, Relaxed);
                    let data = KBDLLHOOKSTRUCT {
                        vkCode: u32::from(vk),
                        time: system_tick_ms() as u32,
                        flags: if injected {
                            LLKHF_INJECTED
                        } else {
                            Default::default()
                        },
                        ..Default::default()
                    };
                    let consumed = f.input.hardware(&data, true, || foreground, |_| false);
                    let expected_consumed = !standby && matches!(vk, b'L' | ESC);
                    assert_eq!(
                        consumed, expected_consumed,
                        "vk={vk} foreground={foreground}"
                    );
                    let blocked_input = standby
                        && blocked
                        && foreground == APP
                        && !injected
                        && matches!(vk, b'L' | ESC);
                    let expected = (1 << category)
                        | (u64::from(injected) << 6)
                        | (u64::from(blocked_input) << 7)
                        | (u64::from(standby) << 8);
                    assert_eq!(
                        gate.seen_probe.load(Relaxed),
                        expected << (window_index * PROBE_NAMES.len())
                    );
                    if vk == ESC {
                        let stage = if consumed {
                            InputStage::ShortcutAccepted
                        } else {
                            InputStage::ShortcutPassed
                        };
                        assert_ne!(gate.seen_stages.load(Relaxed) & (1 << stage as u8), 0);
                    }
                }
            }
        }
        // 即使回调没有可路由的键或尚无 Producer，入口分类也能确认 Win32 曾调用。
        let gate = Arc::new(HookGate::new());
        gate.probe_active.store(true, Relaxed);
        let worker_gate = Arc::clone(&gate);
        thread::spawn(move || {
            PROBE_GATE.with(|slot| assert!(slot.set(worker_gate).is_ok()));
            unsafe {
                hook_proc(-1, WPARAM(0), LPARAM(0));
            }
        })
        .join()
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let actions = KeyboardActions {
            hook_probe: Arc::new(move |window, category| tx.send((window, category)).unwrap()),
            ..Default::default()
        };
        let mut reported = 0;
        report_probe(&gate, &actions, &mut reported);
        report_probe(&gate, &actions, &mut reported);
        let entries: Vec<_> = rx.try_iter().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1, "entry");
    }

    #[test]
    fn native_first_down_and_repeats_follow_observed_edges_across_windows() {
        for vk in [b'L', ESC, b'P'] {
            for foreground in [APP + 1, APP] {
                for async_down in [true, false] {
                    for prior in ["fresh", "standby", "blocked", "injected", "heldAtInstall"] {
                        let mut f = Fixture::new();
                        let taps = f.state.port.as_ref().unwrap().subscribe_manual_tap();
                        f.state.reconcile(foreground);
                        let mut data = KBDLLHOOKSTRUCT {
                            vkCode: u32::from(vk),
                            time: system_tick_ms() as u32,
                            ..Default::default()
                        };
                        let deliver = |input: &mut Producer, data: &KBDLLHOOKSTRUCT, down, fg| {
                            input.hardware(
                                data,
                                down,
                                || fg,
                                |key| key == i32::from(vk) && async_down,
                            )
                        };
                        match prior {
                            "heldAtInstall" if vk != b'P' => {
                                f.state.gate.sample_held(usize::from(vk), |_| true)
                            }
                            "standby" => f.state.set_mode(Standby, APP).unwrap(),
                            "blocked" => {
                                f.state.set_mode(Standby, APP).unwrap();
                                f.state.block = InputBlock::Ui as u8;
                                f.state.reconcile(APP);
                            }
                            "injected" => data.flags = LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED,
                            _ => (),
                        }
                        if prior != "fresh" && prior != "heldAtInstall" {
                            assert!(!deliver(&mut f.input, &data, true, APP));
                            assert!(f.state.gate.edges.pop().is_none());
                            data.flags = Default::default();
                            f.state.block = 0;
                            f.state.set_mode(Enabled, foreground).unwrap();
                        }
                        if matches!(prior, "standby" | "blocked" | "heldAtInstall") {
                            assert!(
                                !deliver(&mut f.input, &data, true, foreground),
                                "转移时的连发 {prior}, vk={vk}"
                            );
                            assert!(!deliver(&mut f.input, &data, false, foreground));
                            assert!(f.state.gate.edges.pop().is_none());
                        }
                        for _ in 0..3 {
                            assert_eq!(
                                deliver(&mut f.input, &data, true, foreground),
                                vk != b'P',
                                "vk={vk} foreground={foreground} async_down={async_down} prior={prior}"
                            );
                        }
                        assert_eq!(deliver(&mut f.input, &data, false, foreground), vk == b'L');
                        if vk != b'P' {
                            let down = f.state.gate.edges.pop().unwrap();
                            let up = f.state.gate.edges.pop();
                            assert!(down.down && up.is_some() == (vk != ESC));
                            let now = down.event_tick_ms;
                            let action = f.state.process(down, foreground, || now);
                            assert_eq!(action == Some(Action::Close), vk == ESC);
                            if let Some(up) = up {
                                assert!(!up.down);
                                f.state.process(up, foreground, || now);
                            }
                            if vk == b'L' {
                                for pressed in [true, false] {
                                    assert_eq!(
                                        taps.recv_timeout(Duration::from_secs(1))
                                            .unwrap()
                                            .edge
                                            .change,
                                        ManualInputChange::Button {
                                            button: SwitchButton::A,
                                            pressed
                                        }
                                    );
                                }
                            }
                        }
                        assert!(taps.try_recv().is_err());
                        assert!(f.state.gate.edges.pop().is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn original_routing_accepts_remapped_keys_only_in_control() {
        use windows::Win32::UI::WindowsAndMessaging::LLKHF_LOWER_IL_INJECTED;
        for foreground in [APP, APP + 1] {
            for vk in [b'L', ESC, b'P'] {
                for flags in [
                    LLKHF_INJECTED,
                    LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED,
                    LLKHF_LOWER_IL_INJECTED,
                ] {
                    for mode in [Enabled, Standby, Closed] {
                        let mut f = Fixture::new();
                        f.state.set_mode(mode, foreground).unwrap();
                        let data = KBDLLHOOKSTRUCT {
                            vkCode: u32::from(vk),
                            flags,
                            time: system_tick_ms() as u32,
                            ..Default::default()
                        };
                        let routed = mode == Enabled && flags == LLKHF_INJECTED && vk != b'P';
                        assert_eq!(
                            f.input.hardware(&data, true, || foreground, |_| false),
                            routed,
                            "mode={mode:?}, vk={vk}, flags={flags:?}"
                        );
                        assert_eq!(
                            f.input.hardware(&data, false, || foreground, |_| false),
                            routed && vk != ESC
                        );
                        assert_eq!(f.state.gate.edges.pop().is_some(), routed);
                        assert_eq!(f.state.gate.edges.pop().is_some(), routed && vk != ESC);
                        assert!(f.state.gate.edges.pop().is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn original_routing_passes_escape_up_even_before_close_dispatch() {
        for foreground in [APP, APP + 1] {
            for repeats in [0, 1, 4] {
                let mut f = Fixture::new();
                let data = KBDLLHOOKSTRUCT {
                    vkCode: u32::from(ESC),
                    time: system_tick_ms() as u32,
                    ..Default::default()
                };
                for _ in 0..=repeats {
                    assert!(f.input.hardware(&data, true, || foreground, |_| false));
                }
                assert!(
                    !f.input.hardware(&data, false, || foreground, |_| false),
                    "Esc 松开属于前台程序"
                );
                let close = f.state.gate.edges.pop().unwrap();
                assert!(close.down);
                assert!(
                    f.state.process(close, foreground, || close.event_tick_ms)
                        == Some(Action::Close)
                );
                assert!(f.state.gate.edges.pop().is_none());
            }
        }
    }

    #[test]
    fn native_release_before_delayed_device_press_cannot_leave_a_held_key() {
        // SPEC-LOCK：逐键检查原生松开先于设备按下到达的情况。
        for vk in *b"CL" {
            let mut f = Fixture::new();
            let now = system_tick_ms() - 10;
            assert!(f.input.hardware(
                &KBDLLHOOKSTRUCT {
                    vkCode: u32::from(vk),
                    time: now as u32,
                    ..Default::default()
                },
                false,
                || APP + 1,
                |_| false
            ));
            for delta in [0, 1, 5] {
                let edge = Edge {
                    epoch: f.state.gate.epoch.load(Acquire),
                    at_ms: 0,
                    event_tick_ms: now - delta,
                    vk,
                    down: true,
                    shifted: false,
                    ctrl: false,
                };
                assert!(f.state.gate.device_edges.push(edge));
                f.input.drain_device();
                assert!(f.state.gate.edges.pop().is_none(), "vk={vk}, delta={delta}");
            }
        }
    }

    #[test]
    fn device_and_native_edges_share_each_press_and_release_across_epochs() {
        for vk in *b"CL" {
            for sequence in ["dU", "Du", "DdUu", "dDuU", "D d U u", "DUdu", "DUDUdudu"] {
                let (hook, mut input) = KeyboardHook::test_fixture();
                let port = ControllerPort::new();
                port.connect_with("COM-test", Box::new(MockEasyConTransport::new()))
                    .unwrap();
                hook.attach(Some(port));
                hook.set_mode(Enabled).unwrap();
                let gate = &hook.gate;
                let epoch = gate.epoch.load(Acquire);
                let base = system_tick_ms().saturating_sub(60);
                let mut seen = [0u64; 2];
                for ch in sequence.chars().filter(|ch| !ch.is_whitespace()) {
                    let native = ch.is_ascii_uppercase();
                    let down = ch.eq_ignore_ascii_case(&'d');
                    let source = usize::from(native);
                    let tick = base + 10 * seen[source] + if down { 0 } else { 4 };
                    if !down {
                        seen[source] += 1;
                    }
                    if native {
                        input.producer.hardware(
                            &KBDLLHOOKSTRUCT {
                                vkCode: u32::from(vk),
                                time: tick as u32,
                                ..Default::default()
                            },
                            down,
                            || APP + 1,
                            |_| false,
                        );
                    } else {
                        hook.queue_device(Edge {
                            epoch,
                            at_ms: 0,
                            event_tick_ms: tick,
                            vk,
                            down,
                            shifted: false,
                            ctrl: false,
                        });
                        input.producer.drain_device();
                    }
                }
                let edges: Vec<_> = std::iter::from_fn(|| gate.edges.pop())
                    .map(|edge| edge.down)
                    .collect();
                assert_eq!(
                    edges,
                    if sequence == "DUDUdudu" {
                        vec![true, false, true, false]
                    } else {
                        vec![true, false]
                    },
                    "{vk} {sequence}"
                );
                hook.neutralize();
                let new_epoch = gate.epoch.load(Acquire);
                let stale = Edge {
                    epoch,
                    at_ms: 1,
                    event_tick_ms: base + 100,
                    vk,
                    down: true,
                    shifted: false,
                    ctrl: false,
                };
                hook.queue_device(stale);
                hook.queue_device(Edge {
                    epoch: new_epoch,
                    ..stale
                });
                hook.queue_device(Edge {
                    down: false,
                    ..stale
                });
                input.producer.drain_device();
                assert_eq!(
                    gate.edges.pop().map(|e| (e.down, e.epoch)),
                    Some((true, new_epoch))
                );
                assert!(gate.edges.pop().is_none());
                assert_eq!(input.producer.down_epoch[usize::from(vk)], new_epoch);
            }
        }
    }

    #[test]
    fn device_only_keys_drive_serial_and_close_through_the_native_pump() {
        for (vk, button) in [(b'C', SwitchButton::Home), (b'L', SwitchButton::A)] {
            let (closed, close_rx) = mpsc::channel();
            let actions = KeyboardActions {
                close: Arc::new(move || {
                    let _ = closed.send(());
                }),
                ..Default::default()
            };
            let hook = KeyboardHook::test_dispatcher(actions).unwrap();
            let port = ControllerPort::new();
            port.connect_with("COM-test", Box::new(MockEasyConTransport::new()))
                .unwrap();
            let taps = port.subscribe_manual_tap();
            hook.attach(Some(port));
            hook.set_mode(Enabled).unwrap();
            for down in [true, true, false, false] {
                hook.device_key(vk, down);
            }
            for pressed in [true, false] {
                assert_eq!(
                    taps.recv_timeout(Duration::from_secs(1))
                        .expect("窗口设备边沿缺少串口报告")
                        .edge
                        .change,
                    ManualInputChange::Button { button, pressed }
                );
            }
            hook.device_key(ESC, true);
            close_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("设备 Esc 未触发关闭");
            assert_eq!(hook.mode(), Closed);
        }
    }

    #[test]
    fn enabled_epoch_changes_notify_window_consumers() {
        for count in [1, 2, 4] {
            let (tx, rx) = mpsc::channel();
            let hook = KeyboardHook::test_dispatcher(KeyboardActions {
                mode_changed: Arc::new(move |mode| {
                    let _ = tx.send(mode);
                }),
                ..Default::default()
            })
            .unwrap();
            let port = ControllerPort::new();
            port.connect_with("COM-test", Box::new(MockEasyConTransport::new()))
                .unwrap();
            hook.attach(Some(port));
            hook.set_mode(Enabled).unwrap();
            let wait_enabled = || loop {
                if rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("等待同模式新代通知")
                    == Enabled
                {
                    break;
                }
            };
            wait_enabled();
            for _ in 0..count {
                hook.neutralize();
                wait_enabled();
            }
        }
    }

    #[test]
    fn original_escape_repeat_after_close_keeps_first_result_until_unhook() {
        for foreground in [APP, APP + 1] {
            for repeats in [1, 3] {
                let mut f = Fixture::new();
                let (first, action) = f.event(ESC, true, 1, false, foreground);
                assert!(first && action == Some(Action::Close));
                for _ in 0..repeats {
                    let (swallowed, action) = f.event(ESC, true, 2, false, foreground);
                    assert!(swallowed && action.is_none(), "关闭回调已发出且钩子仍安装");
                }
                assert!(!f.event(ESC, false, 3, false, foreground).0);
                assert!(!f.event(ESC, true, 4, false, foreground).0);
            }
        }
    }

    #[test]
    fn original_routing_mixed_sources_respect_lease_and_release_history() {
        use windows::Win32::UI::WindowsAndMessaging::LLKHF_UP;
        for first_software in [false, true] {
            for stop in ["none", "standby", "lease"] {
                let mut f = Fixture::new();
                let source = |software, down| KBDLLHOOKSTRUCT {
                    vkCode: u32::from(b'L'),
                    time: system_tick_ms() as u32,
                    flags: (if software {
                        LLKHF_INJECTED
                    } else {
                        Default::default()
                    }) | (if down { Default::default() } else { LLKHF_UP }),
                    ..Default::default()
                };
                let send = |input: &mut Producer, data: &KBDLLHOOKSTRUCT, down| {
                    input.hardware(data, down, || APP, |_| false)
                };
                assert!(send(&mut f.input, &source(first_software, true), true));
                let edge = f.state.gate.edges.pop().unwrap();
                f.state.process(edge, APP, || edge.event_tick_ms);
                let port = f.state.port.clone().unwrap();
                let lease = (stop == "lease").then(|| port.acquire().unwrap());
                if stop == "standby" {
                    f.state.set_mode(Standby, APP).unwrap();
                }
                f.state.reconcile(APP);
                assert_eq!(
                    send(&mut f.input, &source(!first_software, true), true),
                    stop == "none"
                );
                let mut lower_up = source(true, false);
                lower_up.flags |= LLKHF_LOWER_IL_INJECTED;
                assert!(!send(&mut f.input, &lower_up, false));
                assert_eq!(
                    send(&mut f.input, &source(!first_software, false), false),
                    stop == "none"
                );
                if stop != "none" {
                    assert!(f.state.gate.edges.pop().is_none());
                    assert!(!send(&mut f.input, &source(true, true), true));
                    if let Some(lease) = lease {
                        assert!(matches!(
                            lease.release_with_deadline(Instant::now() + Duration::from_secs(2)),
                            controller_port::NeutralReceipt::SerialWrite { .. }
                        ));
                    }
                    f.state.set_mode(Enabled, APP).unwrap();
                    assert!(!send(&mut f.input, &source(false, true), true));
                    assert!(!send(&mut f.input, &source(false, false), false));
                    assert!(send(&mut f.input, &source(true, true), true));
                }
            }
        }
    }

    #[test]
    fn release_during_keymap_snapshot_does_not_block_the_next_press() {
        for vk in *b"LK" {
            for was_down in [true, false] {
                let mut f = Fixture::new();
                let snapshot = Arc::clone(&f.state.gate);
                let data = KBDLLHOOKSTRUCT {
                    vkCode: u32::from(vk),
                    time: system_tick_ms() as u32,
                    ..Default::default()
                };
                snapshot.sample_held(usize::from(vk), |_| {
                    // 自定义映射在宿主线程设置。Win32 线程可能在采样后立即收到物理松开。
                    assert!(!f.input.hardware(&data, false, || APP, |_| false));
                    was_down
                });
                assert!(f.input.hardware(&data, true, || APP, |_| false));
                assert!(f.input.hardware(&data, false, || APP, |_| false));
            }
        }
    }

    #[test]
    fn active_escape_closes_globally_and_standby_reserves_only_app_ctrl_escape() {
        for foreground in [APP, APP + 1] {
            for ctrl in [false, true] {
                let mut f = Fixture::new();
                let (consumed, action) = f.event(ESC, true, 1, ctrl, foreground);
                assert!(consumed && action == Some(Action::Close));
                assert_eq!(f.state.mode, Closed);
                assert!(f.event(ESC, true, 2, ctrl, foreground).1.is_none());
            }
        }
        let mut f = Fixture::new();
        f.state.set_mode(Standby, APP).unwrap();
        for (ctrl, foreground) in [(false, APP), (false, APP + 1), (true, APP + 1)] {
            assert!(!f.event(ESC, true, 10, ctrl, foreground).0);
            f.event(ESC, false, 11, ctrl, foreground);
            assert_eq!(f.state.mode, Standby);
        }
        let (consumed, action) = f.event(ESC, true, 12, true, APP);
        assert!(consumed && action == Some(Action::Close));
        assert_eq!(f.state.mode, Closed);
    }

    #[test]
    fn lease_allows_only_app_escape_to_request_stop() {
        let mut f = Fixture::new();
        let port = f.state.port.clone().unwrap();
        let _lease = port.acquire().unwrap();
        for vk in [b'C', ESC] {
            assert!(!f.event(vk, true, 1, false, APP + 1).0);
            assert!(!f.event(vk, false, 2, false, APP + 1).0);
        }
        let (consumed, action) = f.event(ESC, true, 3, false, APP);
        assert!(consumed && action == Some(Action::Stop));
        assert!(f.event(ESC, true, 4, false, APP).1.is_none());
        assert_eq!(f.state.mode, Standby);
    }

    #[test]
    fn global_gameplay_keeps_held_keys_across_focus() {
        let mut f = Fixture::new();
        let first = f.transport.reports().len();
        let pressed = SwitchReport {
            buttons: vec![SwitchButton::A],
            ..SwitchReport::NEUTRAL
        };
        assert!(!f.event(b'U', true, 1, true, APP + 1).0);
        assert!(!f.event(b'U', false, 2, true, APP + 1).0);
        assert!(f.event(b'L', true, 3, true, APP + 1).0);
        f.report_ends_in(first + 1, &pressed);
        let epoch = f.state.gate.epoch.load(Acquire);
        assert!(f.event(b'L', true, 4, false, APP + 2).0);
        assert!(f.event(b'L', false, 5, false, APP).0);
        assert_eq!(f.state.gate.epoch.load(Acquire), epoch);
        f.report_ends_in(first + 2, &SwitchReport::NEUTRAL);
        assert_eq!(f.transport.reports().len(), first + 2);
    }

    #[test]
    fn bindings_distinguish_oem_and_numpad_and_read_legacy_aliases() {
        let custom = Keymap::from_bindings(&BTreeMap::from([
            ("1".into(), "A".into()),
            ("numpadadd".into(), "A".into()),
            ("numpadsubtract".into(), "B".into()),
            ("oemplus".into(), "X".into()),
            ("oemminus".into(), "Y".into()),
        ]))
        .unwrap();
        let legacy = Keymap::from_bindings(&BTreeMap::from([
            ("+".into(), "PLUS".into()),
            ("-".into(), "MINUS".into()),
        ]))
        .unwrap();
        for shift in [0, 1] {
            assert_eq!(
                custom.targets[shift][usize::from(b'1')],
                Some(Target::Button(SwitchButton::A))
            );
            for (vk, button, old) in [
                (0x6B, SwitchButton::A, SwitchButton::Plus),
                (0x6D, SwitchButton::B, SwitchButton::Minus),
                (0xBB, SwitchButton::X, SwitchButton::Plus),
                (0xBD, SwitchButton::Y, SwitchButton::Minus),
            ] {
                assert_eq!(custom.targets[shift][vk], Some(Target::Button(button)));
                assert_eq!(legacy.targets[shift][vk], Some(Target::Button(old)));
            }
        }
    }

    #[test]
    fn enabled_pad_accepts_first_key_in_any_foreground_with_ui_signals() {
        for flags in [InputBlock::Ui as u8, InputBlock::Modal as u8, 5, 0] {
            for first in [APP, APP + 1] {
                for last in [APP, APP + 1] {
                    let mut f = Fixture::new();
                    let taps = f.state.port.as_ref().unwrap().subscribe_manual_tap();
                    f.state.block = flags;
                    assert!(
                        f.event(b'L', true, 1, false, first).0,
                        "first={first}, last={last}, flags={flags}"
                    );
                    assert!(f.event(b'L', true, 2, false, last).0);
                    assert!(!f.event(b'P', true, 3, false, last).0);
                    assert!(f.event(b'L', false, 4, false, last).0);
                    assert!(f.event(b'L', false, 5, false, last).0);
                    for pressed in [true, false] {
                        assert_eq!(
                            taps.recv_timeout(Duration::from_secs(1))
                                .unwrap()
                                .edge
                                .change,
                            ManualInputChange::Button {
                                button: SwitchButton::A,
                                pressed
                            }
                        );
                    }
                    assert!(f.event(ESC, true, 6, false, last).1 == Some(Action::Close));
                    assert!(!f.event(b'L', true, 7, false, first).0);
                }
            }
        }
    }

    #[test]
    fn owned_native_dialog_inherits_only_the_modal_block() {
        const DIALOG: isize = APP + 1;
        const EXTERNAL: isize = APP + 2;
        let owned = |window| window == APP || window == DIALOG;
        for foreground in [APP, DIALOG, EXTERNAL] {
            assert!(!input_blocked(0, APP, foreground, owned));
            assert_eq!(
                input_blocked(InputBlock::Ui as u8, APP, foreground, owned),
                foreground == APP
            );
            assert_eq!(
                input_blocked(InputBlock::Modal as u8, APP, foreground, owned),
                foreground != EXTERNAL
            );
        }
    }

    #[test]
    fn pointer_cancel_fences_pending_edges_and_centers_external_stick() {
        let mut f = Fixture::new();
        let port = f.state.port.as_ref().unwrap();
        let first = f.transport.reports().len();
        let stick = StickPos { x: 20, y: 10 };
        port.manual_channel()
            .submit(ManualInputEdge {
                connection_generation: port.output().connection_generation,
                edge_seq: 0,
                observed_at_ms: 0,
                change: ManualInputChange::LeftStick(stick),
            })
            .unwrap();
        f.report_ends_in(
            first + 1,
            &SwitchReport {
                left_stick: stick,
                ..SwitchReport::NEUTRAL
            },
        );
        let stale = Edge {
            epoch: f.state.gate.epoch.load(Acquire),
            at_ms: 1,
            event_tick_ms: 1,
            vk: b'C',
            down: true,
            shifted: false,
            ctrl: false,
        };
        f.state.neutralize(APP);
        f.state.process(stale, APP, || 1);
        f.report_ends_in(first + 2, &SwitchReport::NEUTRAL);
        assert_eq!(f.transport.reports().len(), first + 2);
        assert_eq!(f.state.mode, Enabled);
    }

    #[test]
    fn mapped_input_stages_are_reported_once_without_unmapped_keys_or_key_releases() {
        // 固定反例：有效 L 已在模拟串口入队，但开启浮窗后的诊断仍然为空。
        let injected = |input: &mut Producer, vk: u8, down| {
            input.hardware(
                &KBDLLHOOKSTRUCT {
                    vkCode: u32::from(vk),
                    flags: LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED,
                    ..Default::default()
                },
                down,
                || 0,
                |_| false,
            )
        };
        for taps in [0, 1, 2, 8] {
            let (hook, mut input) = KeyboardHook::test_fixture();
            let port = ControllerPort::new();
            port.connect_with("COM-qa", Box::new(MockEasyConTransport::new()))
                .unwrap();
            hook.attach(Some(port));
            hook.set_keymap(Keymap::from_bindings(&[("l".into(), "A".into())].into()).unwrap());
            hook.set_mode(Standby).unwrap();
            for vk in 0..=u8::MAX {
                if vk != b'L' && vk != ESC {
                    assert!(!injected(&mut input.producer, vk, true));
                    assert!(!injected(&mut input.producer, vk, false));
                    assert!(!input.edge(vk, true, 0));
                    assert!(!input.edge(vk, false, 0));
                }
            }
            assert!(!injected(&mut input.producer, b'L', false));
            assert!(!input.edge(b'L', false, 0));
            for _ in 0..taps {
                assert!(!injected(&mut input.producer, b'L', true));
                assert!(!input.edge(b'L', true, 0));
                assert!(!input.edge(b'L', false, 0));
            }
            hook.set_mode(Enabled).unwrap();
            for _ in 0..taps {
                assert!(input.edge(b'L', true, 0));
                assert!(input.edge(b'L', false, 0));
            }
            let (tx, rx) = mpsc::channel();
            let stop = Arc::clone(&hook.gate);
            run_dispatch(
                Arc::clone(&hook.gate),
                Arc::clone(&hook.dispatch),
                KeyboardActions {
                    mode_changed: Arc::new(move |_| stop.stop.store(true, Release)),
                    pad_input: Arc::new(move |stage| tx.send(stage).unwrap()),
                    ..Default::default()
                },
            );
            let mut stages: Vec<_> = rx.try_iter().collect();
            stages.sort_unstable();
            if taps == 0 {
                assert!(stages.is_empty(), "未绑定键和单独松键不应产生诊断");
            } else {
                assert_eq!(
                    stages,
                    [
                        "hookAccepted",
                        "hookInjected",
                        "hookStandby",
                        "submitAccepted"
                    ],
                    "taps={taps}"
                );
            }
        }
    }

    #[test]
    fn bounded_queue_preserves_edge_order_and_fails_open_when_full() {
        let mut f = Fixture::new();
        let key = NativeKey {
            remapped: false,
            vk: b'C',
            down: true,
            at_ms: 0,
            event_tick_ms: 0,
            shifted: false,
            ctrl: false,
            foreground: APP,
        };
        for i in 0..CAPACITY {
            assert!(f.input.offer(NativeKey {
                at_ms: i as u64,
                down: i % 2 == 0,
                ..key
            }));
        }
        assert!(!f.input.offer(key));
        assert!(f.state.gate.reset_pending.swap(false, Ordering::AcqRel));
        let epoch = f.state.gate.epoch.load(Acquire);
        f.state.neutralize(APP);
        for i in 0..CAPACITY {
            let edge = f.state.gate.edges.pop().unwrap();
            assert_eq!(edge.at_ms, i as u64);
            assert_eq!(edge.epoch, epoch);
            assert_eq!(edge.down, i % 2 == 0);
            f.state.process(edge, APP, || i as u64);
        }
        assert!(f.state.gate.edges.pop().is_none());
        assert!(!f.input.offer(key));
        assert!(!f.input.offer(NativeKey { down: false, ..key }));
        assert!(f.input.offer(key));
        assert!(f.state.gate.edges.pop().unwrap().epoch > epoch);
    }

    #[test]
    fn keyboard_timeout_between_dispatch_check_and_submission_discards_the_old_key() {
        let mut f = Fixture::new();
        let port = f.state.port.clone().unwrap();
        let taps = port.subscribe_manual_tap();
        f.queue_key(b'L', true, false, 1, 1);
        let previous = f.state.gate.edges.pop().unwrap();
        f.state.process(previous, APP, || {
            port.manual_channel()
                .submit_keyboard_with_age(
                    ManualInputEdge {
                        connection_generation: port.output().connection_generation,
                        edge_seq: bdsp_core_gateway::next_manual_edge(),
                        observed_at_ms: 1,
                        change: ManualInputChange::Button {
                            button: SwitchButton::Home,
                            pressed: true,
                        },
                    },
                    MANUAL_INPUT_MAX_AGE,
                )
                .unwrap();
            assert!(
                f.transport
                    .wait_for_reports(1, Instant::now() + Duration::from_secs(2))
            );
            1
        });
        // 同队列的显式后续输入应是首个写出的边沿，超时前分发的 L 不得抢在它前面。
        let next = ManualInputEdge {
            connection_generation: port.output().connection_generation,
            edge_seq: bdsp_core_gateway::next_manual_edge(),
            observed_at_ms: 2,
            change: ManualInputChange::Button {
                button: SwitchButton::B,
                pressed: true,
            },
        };
        assert!(port.manual_channel().submit(next).unwrap());
        assert_eq!(
            taps.recv_timeout(Duration::from_secs(2)).unwrap().edge,
            next
        );
    }

    #[test]
    fn queued_keyboard_timeout_preserves_only_the_current_background_session() {
        const BACKGROUND: isize = APP + 3;
        for repeats in 1..=3 {
            for handoff in ["none", "lease", "reconnect", "previous-esc"] {
                let mut f = Fixture::new();
                let port = f.state.port.clone().unwrap();
                let channel = port.manual_channel();
                assert!(f.event(b'L', true, 1, false, BACKGROUND).0);
                f.report_ends_in(
                    1,
                    &SwitchReport {
                        buttons: vec![SwitchButton::A],
                        ..SwitchReport::NEUTRAL
                    },
                );
                if handoff == "previous-esc" {
                    f.queue_key(ESC, true, false, 10, 10);
                }
                for n in 0..repeats {
                    let edge = ManualInputEdge {
                        connection_generation: port.output().connection_generation,
                        edge_seq: bdsp_core_gateway::next_manual_edge(),
                        observed_at_ms: 2,
                        change: ManualInputChange::Button {
                            button: SwitchButton::Home,
                            pressed: true,
                        },
                    };
                    assert!(
                        channel
                            .submit_keyboard_with_age(edge, MANUAL_INPUT_MAX_AGE)
                            .unwrap()
                    );
                    f.report_ends_in(2 + n, &SwitchReport::NEUTRAL);
                }
                match handoff {
                    "lease" => {
                        port.acquire().unwrap().release_neutral().unwrap();
                    }
                    "reconnect" => {
                        port.connect_with("COM-new", Box::new(MockEasyConTransport::new()))
                            .unwrap();
                    }
                    "previous-esc" => {
                        assert!(matches!(f.dispatch_at(20), Some(Action::Close)));
                        continue;
                    }
                    _ => {}
                }
                let active = handoff == "none";
                // 跨归中一直按住的旧键，松开并重新按下才可发新帧。
                assert!(!f.event(b'L', true, 20, false, BACKGROUND).0);
                assert!(!f.event(b'L', false, 21, false, BACKGROUND).0);
                assert_eq!(
                    f.event(b'L', true, 22, false, BACKGROUND).0,
                    active,
                    "{handoff} {repeats}"
                );
                if active {
                    f.report_ends_in(
                        2 + repeats,
                        &SwitchReport {
                            buttons: vec![SwitchButton::A],
                            ..SwitchReport::NEUTRAL
                        },
                    );
                }
                assert_eq!(
                    matches!(
                        f.event(ESC, true, 23, false, BACKGROUND).1,
                        Some(Action::Close)
                    ),
                    active
                );
            }
        }
    }

    #[test]
    fn easycon_default_keymap_drives_sticks_shoulders_and_numpad_plus_minus() {
        let mut f = Fixture::new();
        let mut count = f.transport.reports().len();

        // 左摇杆 W+D 斜向，再同时按 A 抵消水平轴，最后全松开归中。
        assert!(f.event(b'W', true, 10, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                left_stick: StickPos { x: 128, y: 0 },
                ..SwitchReport::NEUTRAL
            },
        );
        assert!(f.event(b'D', true, 20, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                left_stick: StickPos { x: 255, y: 0 },
                ..SwitchReport::NEUTRAL
            },
        );
        assert!(f.event(b'A', true, 30, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                left_stick: StickPos { x: 128, y: 0 },
                ..SwitchReport::NEUTRAL
            },
        );
        for (vk, at_ms, x) in [(b'W', 40, 128), (b'D', 50, 0), (b'A', 60, 128)] {
            assert!(f.event(vk, false, at_ms, false, APP).0);
            count += 1;
            f.report_ends_in(
                count,
                &SwitchReport {
                    left_stick: StickPos { x, y: 128 },
                    ..SwitchReport::NEUTRAL
                },
            );
        }

        // 右摇杆方向键（ArrowUp=0x26, ArrowLeft=0x25）。
        assert!(f.event(0x26, true, 70, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                right_stick: StickPos { x: 128, y: 0 },
                ..SwitchReport::NEUTRAL
            },
        );
        assert!(f.event(0x25, true, 80, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                right_stick: StickPos { x: 0, y: 0 },
                ..SwitchReport::NEUTRAL
            },
        );
        assert!(f.event(0x26, false, 90, false, APP).0);
        count += 1;
        f.report_ends_in(
            count,
            &SwitchReport {
                right_stick: StickPos { x: 0, y: 128 },
                ..SwitchReport::NEUTRAL
            },
        );
        assert!(f.event(0x25, false, 100, false, APP).0);
        count += 1;
        f.report_ends_in(count, &SwitchReport::NEUTRAL);

        // EasyCon 默认功能键，+/- 只占用小键盘。
        for vk in [0xBB, 0xBD] {
            assert!(!f.event(vk, true, 101, false, APP).0);
            assert!(!f.event(vk, false, 102, false, APP).0);
        }
        for (vk, button, at_ms) in [
            (b'G', SwitchButton::L, 110),
            (b'T', SwitchButton::R, 120),
            (b'F', SwitchButton::Zl, 130),
            (b'R', SwitchButton::Zr, 140),
            (b'Q', SwitchButton::LStick, 150),
            (b'E', SwitchButton::RStick, 160),
            (b'Z', SwitchButton::Capture, 170),
            (b'C', SwitchButton::Home, 180),
            (0x6B, SwitchButton::Plus, 200),
            (0x6D, SwitchButton::Minus, 220),
        ] {
            assert!(f.event(vk, true, at_ms, false, APP).0);
            count += 1;
            f.report_ends_in(
                count,
                &SwitchReport {
                    buttons: vec![button],
                    ..SwitchReport::NEUTRAL
                },
            );
            assert!(f.event(vk, false, at_ms + 5, false, APP).0);
            count += 1;
            f.report_ends_in(count, &SwitchReport::NEUTRAL);
        }
    }
}
