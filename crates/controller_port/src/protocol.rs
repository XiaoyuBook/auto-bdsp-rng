use std::{io, time::Instant};

use crate::{ControllerError, HatDir, SerialTransport, StickPos, SwitchButton, SwitchReport};

pub(crate) const BAUD_RATES: [u32; 2] = [115_200, 9_600];
pub(crate) const HELLO: [u8; 3] = [0xA5, 0xA5, 0x81];
pub(crate) const HELLO_REPLY: u8 = 0x80;
pub(crate) const AMIIBO_COMMAND: u8 = 0x91;
pub(crate) const ACK: u8 = 0xFF;

const BUTTONS: [SwitchButton; 14] = {
    use SwitchButton::*;
    [
        Y, B, A, X, L, R, Zl, Zr, Minus, Plus, LStick, RStick, Home, Capture,
    ]
};

const HATS: [HatDir; 9] = {
    use HatDir::*;
    [
        Up, UpRight, Right, DownRight, Down, DownLeft, Left, UpLeft, Center,
    ]
};

impl StickPos {
    /// 从极坐标换算绝对摇杆值。角度单位为度，`0°` 向右、`90°` 向上，角度按一圈循环。
    /// 半径 `0.0..=1.0` 表示从中心到方形摇杆边界的比例，超范围值钳制。
    /// 全幅在斜向可到达方形角点。非有限角度或半径返回中心。
    pub fn from_polar(angle_degrees: f64, radius: f64) -> Self {
        if !angle_degrees.is_finite() || !radius.is_finite() {
            return Self::CENTER;
        }
        let (y, x) = angle_degrees.rem_euclid(360.0).to_radians().sin_cos();
        let scale = radius.clamp(0.0, 1.0) / x.abs().max(y.abs());
        // 和旧脚本一样先对方向量取四位小数，再截断到原始字节。
        let byte =
            |v: f64| ((1.0 + (v * 10_000.0).round() / 10_000.0) * 128.0).clamp(0.0, 255.0) as u8;
        Self {
            x: byte(x * scale),
            y: byte(-y * scale),
        }
    }
}

impl SwitchReport {
    /// 编成 EasyCon 的 8 字节串口帧。将 7 字节原始状态视为大端位流，
    /// 每 7 位取一组，最后一组置最高位结束标记。按键次序及重复项不影响帧。
    pub fn to_easycon_bytes(&self) -> [u8; 8] {
        let buttons = BUTTONS
            .iter()
            .enumerate()
            .fold(0_u16, |mask, (bit, button)| {
                if self.buttons.contains(button) {
                    mask | (1 << bit)
                } else {
                    mask
                }
            });
        let hat = HATS
            .iter()
            .position(|dir| *dir == self.hat)
            .expect("完整方向帽映射") as u8;
        let [high, low] = buttons.to_be_bytes();
        let word = u64::from_be_bytes([
            0,
            high,
            low,
            hat,
            self.left_stick.x,
            self.left_stick.y,
            self.right_stick.x,
            self.right_stick.y,
        ]);
        let mut frame = std::array::from_fn(|i| ((word >> ((7 - i) * 7)) & 0x7F) as u8);
        frame[7] |= 0x80;
        frame
    }

    /// 解码单个 8 字节帧。结束标记、按键保留位或方向帽值无效时返回 `None`。
    /// 返回的按键按设备位序排列，每种键只出现一次。
    pub fn from_easycon_bytes(frame: [u8; 8]) -> Option<Self> {
        if frame[..7].iter().any(|byte| byte & 0x80 != 0) || frame[7] & 0x80 == 0 {
            return None;
        }
        let word = frame
            .iter()
            .fold(0_u64, |word, byte| (word << 7) | u64::from(byte & 0x7F));
        let [_, high, low, hat, lx, ly, rx, ry] = word.to_be_bytes();
        let buttons = u16::from_be_bytes([high, low]);
        if buttons & 0xC000 != 0 {
            return None;
        }
        Some(Self {
            buttons: BUTTONS
                .iter()
                .enumerate()
                .filter_map(|(bit, key)| (buttons & (1 << bit) != 0).then_some(*key))
                .collect(),
            hat: *HATS.get(hat as usize)?,
            left_stick: StickPos { x: lx, y: ly },
            right_stick: StickPos { x: rx, y: ry },
        })
    }
}

pub(crate) fn exchange(
    transport: &mut dyn SerialTransport,
    bytes: &[u8],
    expected: u8,
    deadline: Instant,
) -> io::Result<()> {
    transport.clear_input(deadline)?;
    transport.write_all(bytes, deadline)?;
    let mut buffer = [0; 32];
    loop {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = transport.read(&mut buffer, deadline)?;
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if buffer[..count].contains(&expected) {
            return Ok(());
        }
    }
}

pub(crate) fn io_error(error: io::Error) -> ControllerError {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    ) || matches!(error.raw_os_error(), Some(22 | 31 | 995 | 1167))
    {
        ControllerError::ControllerLost
    } else {
        ControllerError::WriteFailed(error.to_string())
    }
}
