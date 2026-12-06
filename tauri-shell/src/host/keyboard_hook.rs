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
    ControllerError, ControllerOutput, ControllerPort, HatDir, ManualChannelState,
    ManualInputChange, ManualInputEdge, StickPos, SwitchButton,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{GetCurrentProcessId, GetCurrentThreadId},
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VkKeyScanW},
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
            KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
            WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

use ManualChannelState::{Closed, Enabled, Standby};
use Ordering::{Acquire, Relaxed, Release};

const KEYS: usize = 256;
const ESC: u8 = 0x1B;
const ESC_DEBOUNCE_MS: u64 = 200;
const CAPACITY: usize = 256;
const DISPATCH_INTERVAL: Duration = Duration::from_millis(4);
const WATCHDOG_MS: u32 = 100;
const ESC_ONLY: u8 = 1;
const GAMEPLAY: u8 = 2;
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
    Typing = 1,
    Ime = 2,
    Modal = 4,
}

/// 回调在输入分发线程调用。回调应迅速转交给宿主事件循环，尤其不能同步关闭或销毁钩子。
#[derive(Clone)]
pub struct KeyboardActions {
    /// 普通 Esc 进入待机，或独占控制中收到显式停止请求。
    pub emergency_stop: Arc<dyn Fn() + Send + Sync>,
    /// Ctrl+Esc 已将手动通道置为关闭，由宿主执行浮窗与录制清理并销毁钩子。
    pub close: Arc<dyn Fn() + Send + Sync>,
    /// 用户可见的持久模式变化。短暂的焦点、IME、文本框抑制不改变此模式。
    pub mode_changed: Arc<dyn Fn(ManualChannelState) + Send + Sync>,
}

impl Default for KeyboardActions {
    fn default() -> Self {
        Self {
            emergency_stop: Arc::new(|| {}),
            close: Arc::new(|| {}),
            mode_changed: Arc::new(|_| {}),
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
        Ok(map)
    }

    /// 返回已正规化的旧版键名与动作，可直接作为宿主命令响应。
    pub fn bindings(&self) -> &BTreeMap<String, String> {
        &self.bindings
    }
}

impl Default for Keymap {
    /// 对齐 PySide6 版 `DEFAULT_KEY_MAPPING`：
    /// ABXY=L/K/I/J，肩键 L/R/ZL/ZR=G/T/F/R，摇杆按下=Q/E，+/-=+ / -，截图/Home=Z/C，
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
                ("+", "PLUS"),
                ("-", "MINUS"),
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
/// `+` / `-` 对齐 PySide6：同时响应主键盘 `VK_OEM_PLUS`/`VK_OEM_MINUS`（不区分 Shift）与小键盘 `VK_ADD`/`VK_SUBTRACT`。
fn virtual_keys(key: &str) -> Option<[Option<VirtualKeyBinding>; 2]> {
    match key {
        "+" => return Some([Some((0xBB, None)), Some((0x6B, None))]),
        "-" => return Some([Some((0xBD, None)), Some((0x6D, None))]),
        _ => {}
    }
    let vk = match key {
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
    vk: u8,
    down: bool,
    shifted: bool,
    ctrl: bool,
}

struct Slot {
    data: AtomicU64,
    at_ms: AtomicU64,
}

// 单生产者（Win32 回调）、单消费者（分发线程）。索引用 Release/Acquire 发布和回收槽位，
// 两个槽位字段只做 Relaxed 读写。钩子不用通用队列的接收唤醒锁，也不等待空位。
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
        self.read.store(read.wrapping_add(1), Release);
        Some(Edge {
            epoch: data >> 16,
            at_ms,
            vk: data as u8,
            down: data & (1 << 8) != 0,
            shifted: data & (1 << 9) != 0,
            ctrl: data & (1 << 10) != 0,
        })
    }
}

struct HookGate {
    hwnd: AtomicIsize,
    mode: AtomicU8,
    epoch: AtomicU64,
    vk_mask: [[AtomicU64; 4]; 2],
    reset_pending: AtomicBool,
    stop: AtomicBool,
    edges: EdgeRing,
}

impl HookGate {
    fn new() -> Self {
        Self {
            hwnd: AtomicIsize::new(0),
            mode: AtomicU8::new(0),
            epoch: AtomicU64::new(1),
            vk_mask: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            reset_pending: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            edges: EdgeRing::new(),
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

    fn fence(&self) {
        self.mode.store(0, Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

struct Producer {
    gate: Arc<HookGate>,
    now_ms: fn() -> u64,
    down_epoch: [u64; KEYS],
}

#[derive(Clone, Copy)]
struct NativeKey {
    vk: u8,
    down: bool,
    at_ms: u64,
    shifted: bool,
    ctrl: bool,
    other_modifier: bool,
    already_down: bool,
    foreground: isize,
}

impl Producer {
    fn offer(&mut self, key: NativeKey) -> bool {
        let index = usize::from(key.vk);
        let previous = self.down_epoch[index];
        if !key.down {
            self.down_epoch[index] = 0;
        }
        let epoch = self.gate.epoch.load(Acquire);
        let mode = self.gate.mode.load(Acquire);
        if mode == 0 || self.gate.reset_pending.load(Acquire) {
            return false;
        }
        if key.foreground == 0 || key.foreground != self.gate.hwnd.load(Acquire) {
            // 前台切出再切回可能发生在两次轮询之间。若在外窗松键，仍须归中。
            if !key.down && previous == epoch && key.vk != ESC {
                self.gate.reset_pending.store(true, Release);
            }
            return false;
        }
        let escape = key.vk == ESC;
        if key.down && previous != 0 {
            return escape || (mode == GAMEPLAY && previous == epoch);
        }
        if !key.down && (previous == 0 || (!escape && (previous != epoch || mode != GAMEPLAY))) {
            return false;
        }
        if key.down
            && (key.already_down
                || key.other_modifier
                || if escape {
                    key.shifted
                } else {
                    mode != GAMEPLAY || key.ctrl || !self.gate.mapped(index, key.shifted)
                })
        {
            return false;
        }
        if epoch != self.gate.epoch.load(Acquire) {
            return false;
        }
        if !self.gate.edges.push(Edge {
            epoch,
            at_ms: key.at_ms,
            vk: key.vk,
            down: key.down,
            shifted: key.shifted,
            ctrl: key.ctrl,
        }) {
            // 丢失松键无法用后续边沿修复，立即透传，分发线程封存该代并归中。
            self.gate.reset_pending.store(true, Release);
            return false;
        }
        if key.down {
            self.down_epoch[index] = epoch;
        }
        true
    }

    fn offer_observed(&mut self, mut key: NativeKey) -> bool {
        // 原生回调与页内输入使用同一个进程时钟，创建新钩子不会改变时间原点。
        key.at_ms = (self.now_ms)();
        self.offer(key)
    }

    fn hardware(&mut self, vk: u8, down: bool) -> bool {
        // 仅查询已映射按键及必要的修饰键。其他应用的输入与未配置的键均不入队。
        let configured = vk == ESC
            || self.down_epoch[usize::from(vk)] != 0
            || (self.gate.mode.load(Acquire) == GAMEPLAY
                && (self.gate.mapped(usize::from(vk), false)
                    || self.gate.mapped(usize::from(vk), true)));
        if !configured {
            return false;
        }
        let foreground = foreground_window();
        let in_scope = foreground != 0 && foreground == self.gate.hwnd.load(Acquire);
        let modifiers = in_scope && down && self.down_epoch[usize::from(vk)] == 0;
        self.offer_observed(NativeKey {
            vk,
            down,
            at_ms: 0,
            shifted: modifiers && key_down(0x10),
            ctrl: modifiers && key_down(0x11),
            other_modifier: modifiers && (key_down(0x12) || key_down(0x5B) || key_down(0x5C)),
            // LL 回调先于本次系统按键状态更新。之前已按下表示跨窗口或抑制边界的连发。
            already_down: modifiers && key_down(i32::from(vk)),
            foreground,
        })
    }
}

fn key_down(vk: i32) -> bool {
    // SAFETY: VK 以值传递，调用仅读取当前按下位。
    unsafe { GetAsyncKeyState(vk) < 0 }
}

fn foreground_window() -> isize {
    // SAFETY: 仅取得窗口身份用于比较，不解引用句柄。
    unsafe { GetForegroundWindow().0 as isize }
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
}

unsafe extern "system" fn hook_proc(code: i32, message: WPARAM, detail: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && let Some(down) = match message.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
            WM_KEYUP | WM_SYSKEYUP => Some(false),
            _ => None,
        }
    {
        // SAFETY: HC_ACTION 为规范的 WH_KEYBOARD_LL 事件，指针在本次回调期间有效。
        let data = unsafe { &*(detail.0 as *const KBDLLHOOKSTRUCT) };
        if !data.flags.contains(LLKHF_INJECTED)
            && let Ok(vk) = u8::try_from(data.vkCode)
            && PRODUCER.with(|slot| {
                slot.try_borrow_mut()
                    .ok()
                    .and_then(|mut slot| slot.as_mut().map(|producer| producer.hardware(vk, down)))
                    .unwrap_or(false)
            })
        {
            return LRESULT(1);
        }
    }
    // SAFETY: 原样交给系统钩子链，包括非 HC_ACTION 与范围外的输入。
    unsafe { CallNextHookEx(None, code, message, detail) }
}

fn run_hook(
    gate: Arc<HookGate>,
    now_ms: fn() -> u64,
    ready: mpsc::SyncSender<Result<u32, KeyboardHookError>>,
) {
    // SAFETY: 消息队列与定时器仅属于当前线程，钩子回调常驻可执行模块，卸载也在此线程执行。
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let installed = (|| {
            let module = GetModuleHandleW(None)?;
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(module.into()), 0)
        })();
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
            let _ = UnhookWindowsHookEx(hook);
            let _ = ready.send(Err(KeyboardHookError::Win32(error)));
            return;
        }
        PRODUCER.with(|slot| {
            *slot.borrow_mut() = Some(Producer {
                gate: Arc::clone(&gate),
                now_ms,
                down_epoch: [0; KEYS],
            });
        });
        if ready.send(Ok(GetCurrentThreadId())).is_ok() {
            while !gate.stop.load(Acquire) {
                // GetMessageW 阻塞并派送发送给低级钩子的系统消息。无需处理其他线程消息。
                if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                    break;
                }
            }
        }
        gate.stop.store(true, Release);
        let _ = UnhookWindowsHookEx(hook);
        let _ = KillTimer(None, timer);
        PRODUCER.with(|slot| *slot.borrow_mut() = None);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PortStamp {
    generation: u64,
    epoch: u64,
    state: ManualChannelState,
    connected: bool,
    leased: bool,
}

impl From<ControllerOutput> for PortStamp {
    fn from(output: ControllerOutput) -> Self {
        Self {
            generation: output.connection_generation,
            epoch: output.manual_epoch,
            state: output.manual_state,
            connected: output.baud_rate.is_some(),
            leased: output.lease_active,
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
    last_escape_ms: Option<u64>,
}

impl Dispatch {
    fn new(gate: Arc<HookGate>) -> Self {
        let map = Keymap::default();
        gate.publish_mapping(&map);
        Self {
            gate,
            port: None,
            stamp: None,
            mode: Closed,
            focused: 0,
            block: 0,
            eligible: false,
            map,
            held: [None; KEYS],
            last_escape_ms: None,
        }
    }

    fn fence(&mut self) {
        self.gate.fence();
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
            self.fence();
            if self.mode == Enabled {
                // 自动化可能在两次轮询之间取得并释放租约。比较代数可识别这种交接。
                self.mode = Standby;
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
        // 临时抑制正好撞上了租约时，仍不能通过焦点恢复自动启用。
        if self.mode == Enabled
            && target == Standby
            && (before.generation != after.generation
                || before.epoch.wrapping_add(1) != after.epoch
                || after.leased)
        {
            self.mode = Standby;
        }
        Ok(())
    }

    fn reconcile(&mut self, foreground: isize) {
        self.sync_port();
        let eligible = self.block == 0 && self.focused != 0 && self.focused == foreground;
        if self.eligible != eligible {
            self.eligible = eligible;
            self.fence();
        }
        let target = if self.mode == Enabled && !eligible {
            Standby
        } else {
            self.mode
        };
        if self.apply_port_mode(target).is_err() {
            self.mode = Standby;
            self.fence();
        }
        self.gate.hwnd.store(self.focused, Relaxed);
        let mode = if !eligible || self.gate.stop.load(Acquire) {
            0
        } else {
            match self.mode {
                Closed => 0,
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

    fn neutralize(&mut self, foreground: isize) {
        self.sync_port();
        self.fence();
        if self.mode == Enabled {
            let _ = self.apply_port_mode(Standby);
        }
        self.reconcile(foreground);
    }

    fn process(&mut self, edge: Edge, foreground: isize) -> Option<Action> {
        self.reconcile(foreground);
        if !self.eligible || self.mode == Closed || edge.epoch != self.gate.epoch.load(Acquire) {
            return None;
        }
        if edge.vk == ESC {
            if !edge.down {
                return None;
            }
            if edge.ctrl {
                let _ = self.set_mode(Closed, foreground);
                return Some(Action::Close);
            }
            if self
                .last_escape_ms
                .is_some_and(|last| edge.at_ms.saturating_sub(last) < ESC_DEBOUNCE_MS)
            {
                return None;
            }
            self.last_escape_ms = Some(edge.at_ms);
            return match self.mode {
                Enabled => {
                    let _ = self.set_mode(Standby, foreground);
                    Some(Action::Stop)
                }
                Standby => self
                    .set_mode(Enabled, foreground)
                    .is_err()
                    .then_some(Action::Stop),
                Closed => None,
            };
        }
        if self.mode == Enabled {
            self.mapped_edge(edge);
        }
        None
    }

    fn mapped_edge(&mut self, edge: Edge) {
        let index = usize::from(edge.vk);
        let target = if edge.down {
            let Some(target) = self.map.targets[usize::from(edge.shifted)][index] else {
                return;
            };
            if self.held[index].replace(target).is_some() {
                return;
            }
            target
        } else {
            let Some(target) = self.held[index].take() else {
                return;
            };
            target
        };
        let change = match target {
            Target::Button(button) => {
                // 同一手柄按键可由多个物理键持有，最后一个松开才发松键。
                if self
                    .held
                    .iter()
                    .enumerate()
                    .any(|(i, held)| i != index && *held == Some(target))
                {
                    return;
                }
                ManualInputChange::Button {
                    button,
                    pressed: edge.down,
                }
            }
            Target::Direction(..) => ManualInputChange::Hat(self.hat()),
            Target::LeftStick(..) => ManualInputChange::LeftStick(self.stick(true)),
            Target::RightStick(..) => ManualInputChange::RightStick(self.stick(false)),
        };
        if let (Some(port), Some(stamp)) = (&self.port, self.stamp) {
            // 键盘与页内虚拟手柄共享进程序号，重开浮窗也不会让序号回退。
            let _ = port.manual_channel().submit(ManualInputEdge {
                connection_generation: stamp.generation,
                edge_seq: bdsp_core_gateway::next_manual_edge(),
                observed_at_ms: edge.at_ms,
                change,
            });
        }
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

fn run_dispatch(gate: Arc<HookGate>, dispatch: Arc<Mutex<Dispatch>>, actions: KeyboardActions) {
    let mut reported = Closed;
    while !gate.stop.load(Acquire) {
        let (mode, action, remaining) = {
            let mut state = dispatch.lock().unwrap();
            let foreground = foreground_window();
            if gate.reset_pending.swap(false, Ordering::AcqRel) {
                state.neutralize(foreground);
            }
            state.reconcile(foreground);
            let edge = gate.edges.pop();
            let action = edge.and_then(|edge| state.process(edge, foreground));
            (state.mode, action, edge.is_some())
        };
        if mode != reported {
            (actions.mode_changed)(mode);
            reported = mode;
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
    let _ = dispatch.lock().unwrap().set_mode(Closed, 0);
}

/// 唯一的进程内 Windows 键盘钩子。控制权、键图和焦点由宿主注入。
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
        let result = Self::start_threads(actions, video_hub::monotonic_ms);
        if result.is_err() {
            INSTALLED.store(false, Release);
        }
        result
    }

    fn start_threads(
        actions: KeyboardActions,
        now_ms: fn() -> u64,
    ) -> Result<Self, KeyboardHookError> {
        let gate = Arc::new(HookGate::new());
        let dispatch = Arc::new(Mutex::new(Dispatch::new(Arc::clone(&gate))));
        let (tx, rx) = mpsc::sync_channel(1);
        let native = {
            let gate = Arc::clone(&gate);
            thread::Builder::new()
                .name("bdsp-keyboard-win32".into())
                .spawn(move || run_hook(gate, now_ms, tx))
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
        hook.owns_installation = true;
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

    /// 标记可接收游戏输入的窗口 HWND（以 isize 表示）。必须同时匹配系统前台窗口。
    /// `None`、无效或外进程窗口均清除焦点并封存按住状态。应用窗口切换也会执行归中。
    pub fn set_focused_window(&self, hwnd: Option<isize>) {
        self.update(|state, fg| {
            let hwnd = hwnd.filter(|hwnd| app_owns_window(*hwnd)).unwrap_or(0);
            if state.focused != hwnd {
                state.focused = hwnd;
                state.neutralize(fg);
            }
        });
    }

    /// 仅在失焦通知来自当前目标时清除，避免迟到的失焦事件抹掉新窗口焦点。
    pub fn clear_focused_window(&self, hwnd: isize) {
        self.update(|state, fg| {
            if state.focused == hwnd && hwnd != 0 {
                state.focused = 0;
                state.neutralize(fg);
            }
        });
    }

    /// 更新一个输入抑制原因。进入抑制时归中并透传，所有原因解除后才可恢复游戏输入。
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

    /// 同时更新输入框和 IME 两个抑制位。组合态与输入框切换交错时，不会瞬间重新接受按键。
    pub fn set_editor_blocks(&self, typing: bool, ime: bool) {
        self.update(|state, _| {
            let typing_mask = InputBlock::Typing as u8;
            let ime_mask = InputBlock::Ime as u8;
            state.block &= !(typing_mask | ime_mask);
            if typing {
                state.block |= typing_mask;
            }
            if ime {
                state.block |= ime_mask;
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
            state.gate.publish_mapping(&map);
            state.map = map;
            state.neutralize(fg);
        });
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        self.gate.stop.store(true, Release);
        self.update(|state, _| {
            let _ = state.set_mode(Closed, 0);
        });
        // SAFETY: thread_id 由原生线程在建立消息队列后发送，失败时线程的定时器负责唤醒。
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(native) = self.native.take() {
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
            let consumed = self.input.offer(NativeKey {
                vk,
                down,
                at_ms,
                ctrl,
                foreground,
                shifted: false,
                other_modifier: false,
                already_down: false,
            });
            let action = self
                .state
                .gate
                .edges
                .pop()
                .and_then(|edge| self.state.process(edge, foreground));
            (consumed, action)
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
                    NATIVE_MS.store(start + offset, Release);
                    assert!(f.input.offer_observed(NativeKey {
                        vk: b'L',
                        down,
                        at_ms: 0,
                        shifted: false,
                        ctrl: false,
                        other_modifier: false,
                        already_down: false,
                        foreground: APP,
                    }));
                    let edge = f.state.gate.edges.pop().unwrap();
                    assert_eq!(edge.at_ms, start + offset);
                    f.state.process(edge, APP);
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
            assert_eq!(
                lines,
                [
                    "WAIT 10", "A DOWN", "WAIT 10", "B DOWN", "WAIT 10", "A UP", "WAIT 10", "B UP"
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
    fn escape_is_edge_triggered_and_debounced_without_blocking_close() {
        let mut f = Fixture::new();
        assert!(f.event(ESC, true, 1, false, APP).1 == Some(Action::Stop));
        assert_eq!(f.state.mode, Standby);
        assert!(f.event(ESC, true, 250, false, APP).0);
        assert_eq!(f.state.mode, Standby);
        assert!(!f.event(b'C', true, 251, false, APP).0);
        assert!(f.event(ESC, false, 252, false, APP).0);
        assert!(f.event(ESC, true, 253, false, APP).0);
        assert_eq!(f.state.mode, Enabled);
        f.event(ESC, false, 254, false, APP);
        assert!(f.event(ESC, true, 255, false, APP).1.is_none());
        assert_eq!(f.state.mode, Enabled);
        f.event(ESC, false, 256, false, APP);
        assert!(f.event(ESC, true, 257, true, APP).1 == Some(Action::Close));
        assert_eq!(f.state.mode, Closed);
        assert!(!f.event(ESC, true, 258, true, APP).0);
    }

    #[test]
    fn independently_blocked_input_keeps_old_keys_released() {
        let mut f = Fixture::new();
        let pressed = SwitchReport {
            buttons: vec![SwitchButton::Home],
            ..SwitchReport::NEUTRAL
        };
        let first = f.transport.reports().len();
        assert!(f.event(b'C', true, 10, false, APP).0);
        f.report_ends_in(first + 1, &pressed);

        f.state.block = InputBlock::Typing as u8 | InputBlock::Ime as u8 | InputBlock::Modal as u8;
        f.state.reconcile(APP);
        f.report_ends_in(first + 2, &SwitchReport::NEUTRAL);
        assert!(!f.event(b'C', true, 11, false, APP).0);
        assert!(!f.event(ESC, true, 12, false, APP).0);
        f.state.block &= !(InputBlock::Typing as u8 | InputBlock::Ime as u8);
        f.state.reconcile(APP);
        assert!(!f.event(b'C', true, 13, false, APP).0);
        f.state.block = 0;
        f.state.reconcile(APP);
        assert!(!f.event(b'C', true, 14, false, APP).0);
        assert!(!f.event(b'C', false, 15, false, APP).0);
        assert!(f.event(b'C', true, 16, false, APP).0);
        f.report_ends_in(first + 3, &pressed);

        // 前台在两次轮询之间切出并切回，外窗松键通过失效位通知，不投递按键内容。
        assert!(!f.event(b'C', false, 17, false, APP + 1).0);
        assert!(f.state.gate.reset_pending.swap(false, Ordering::AcqRel));
        f.state.neutralize(APP);
        f.report_ends_in(first + 4, &SwitchReport::NEUTRAL);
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
            vk: b'C',
            down: true,
            shifted: false,
            ctrl: false,
        };
        f.state.neutralize(APP);
        f.state.process(stale, APP);
        f.report_ends_in(first + 2, &SwitchReport::NEUTRAL);
        assert_eq!(f.transport.reports().len(), first + 2);
        assert_eq!(f.state.mode, Enabled);
    }

    #[test]
    fn bounded_queue_preserves_edge_order_and_fails_open_when_full() {
        let mut f = Fixture::new();
        let key = NativeKey {
            vk: b'C',
            down: true,
            at_ms: 0,
            shifted: false,
            ctrl: false,
            other_modifier: false,
            already_down: false,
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
            f.state.process(edge, APP);
        }
        assert!(f.state.gate.edges.pop().is_none());
        assert!(f.input.offer(key));
        assert!(f.state.gate.edges.pop().unwrap().epoch > epoch);
    }

    #[test]
    fn pyside6_default_keymap_drives_sticks_shoulders_and_plus_minus() {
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
        for (vk, at_ms) in [(b'W', 40), (b'D', 50), (b'A', 60)] {
            assert!(f.event(vk, false, at_ms, false, APP).0);
            count += 1;
        }
        f.report_ends_in(count, &SwitchReport::NEUTRAL);

        // 右摇杆方向键（ArrowUp=0x26, ArrowLeft=0x25）。
        assert!(f.event(0x26, true, 70, false, APP).0);
        count += 1;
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
        assert!(f.event(0x25, false, 100, false, APP).0);
        count += 2;
        f.report_ends_in(count, &SwitchReport::NEUTRAL);

        // PySide6 肩键/功能键与主键盘/小键盘 +/-。
        for (vk, button, at_ms) in [
            (b'G', SwitchButton::L, 110),
            (b'T', SwitchButton::R, 120),
            (b'F', SwitchButton::Zl, 130),
            (b'R', SwitchButton::Zr, 140),
            (b'Q', SwitchButton::LStick, 150),
            (b'E', SwitchButton::RStick, 160),
            (b'Z', SwitchButton::Capture, 170),
            (b'C', SwitchButton::Home, 180),
            (0xBB, SwitchButton::Plus, 190),
            (0x6B, SwitchButton::Plus, 200),
            (0xBD, SwitchButton::Minus, 210),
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
