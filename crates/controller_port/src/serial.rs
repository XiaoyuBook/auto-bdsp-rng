use std::{
    io,
    time::{Duration, Instant},
};

use crate::{ControllerError, protocol::io_error};

/// 伊机控每次协议交换的最大读写预算，单位毫秒。
pub const SERIAL_TIMEOUT: Duration = Duration::from_millis(200);

/// 单个连接的字节传输。由同一个串口线程依次调用，一个实例按打开、读写、关闭的顺序使用。
/// 各方法须遵守共享单调时钟 `Instant` 的绝对截止时间，发生超时应返回 `TimedOut`。
/// 写失败可能已提交部分字节，仲裁器会废弃该连接，不会重发旧帧。
pub trait SerialTransport: Send + 'static {
    /// 打开端口。`port` 为设备名，`baud_rate` 单位位/秒，采用 8N1、无流控。
    /// 成功后可收发，失败后实例会先关闭，才会以备用波特率重试。
    fn open(&mut self, port: &str, baud_rate: u32, deadline: Instant) -> io::Result<()>;

    /// 在截止时间前提交完整字节序列。成功只证明串口写入，设备应答须另读。
    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()>;

    /// 读最多 `buffer.len()` 字节，在截止时间前返回已读数据，`0` 表示流结束。
    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize>;

    /// 丢弃已缓存的输入字节。握手和槽位指令发送前调用，防止上一条命令的残留字节被当成本次应答。
    fn clear_input(&mut self, deadline: Instant) -> io::Result<()>;

    /// 空闲时快速查询当前句柄，不收发字节。返回 false 使连接失效；不支持探测时沿用读写判错。
    fn is_connected(&self) -> bool {
        true
    }

    /// 关闭当前端口并丢弃残留数据。可在打开失败后调用，须能在短时间内完成。
    fn close(&mut self);
}

/// 基于系统驱动的真实串口传输。实例初始未打开，从首选波特率开始握手。
#[derive(Default)]
pub struct SystemSerialTransport {
    port: Option<Box<dyn serialport::SerialPort>>,
}

impl SystemSerialTransport {
    /// 创建未打开的真实串口传输，不枚举端口，也不发送字节。
    pub fn new() -> Self {
        Self::default()
    }

    /// 同步枚举原生串口名。Windows 仅返回 `COM` 设备，枚举失败返回错误。
    pub fn available_ports() -> Result<Vec<String>, ControllerError> {
        let mut ports: Vec<_> = serialport::available_ports()
            .map_err(serial_error)
            .map_err(io_error)?
            .into_iter()
            .map(|port| port.port_name)
            .filter(|name| {
                !cfg!(windows)
                    || name
                        .get(..3)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("COM"))
            })
            .collect();
        ports.sort_unstable();
        ports.dedup();
        Ok(ports)
    }

    fn port(&mut self, deadline: Instant) -> io::Result<&mut dyn serialport::SerialPort> {
        let port = self
            .port
            .as_deref_mut()
            .ok_or(io::ErrorKind::NotConnected)?;
        let timeout = remaining(deadline)?;
        // Windows 串口库的配置接口只保留错误种类和本地化描述。对已打开端口设置有效超时失败时，
        // 将端口视为不可继续使用，避免拔线发生在配置阶段时丢失原生错误码所代表的掉线语义。
        port.set_timeout(timeout).map_err(|error| {
            if cfg!(windows) {
                io::Error::new(io::ErrorKind::NotConnected, error)
            } else {
                serial_error(error)
            }
        })?;
        Ok(port)
    }
}

impl SerialTransport for SystemSerialTransport {
    fn open(&mut self, port: &str, baud_rate: u32, deadline: Instant) -> io::Result<()> {
        self.close();
        self.port = Some(
            serialport::new(port, baud_rate)
                .data_bits(serialport::DataBits::Eight)
                .parity(serialport::Parity::None)
                .stop_bits(serialport::StopBits::One)
                .flow_control(serialport::FlowControl::None)
                .timeout(remaining(deadline)?)
                .open()
                .map_err(serial_error)?,
        );
        Ok(())
    }

    fn write_all(&mut self, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
        // 每次部分写入后以剩余预算重设超时，整帧共享同一截止时间。
        while !bytes.is_empty() {
            match self.port(deadline)?.write(bytes) {
                // Windows WriteFile 可能在驱动写超时时成功返回零字节。
                Ok(0) => {
                    return Err(if cfg!(windows) {
                        io::ErrorKind::TimedOut
                    } else {
                        io::ErrorKind::WriteZero
                    }
                    .into());
                }
                Ok(count) => bytes = &bytes[count..],
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        && error.raw_os_error() != Some(995) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize> {
        loop {
            match self.port(deadline)?.read(buffer) {
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        && error.raw_os_error() != Some(995) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }

    fn clear_input(&mut self, deadline: Instant) -> io::Result<()> {
        self.port(deadline)?
            .clear(serialport::ClearBuffer::Input)
            .map_err(|error| io::Error::new(io::ErrorKind::NotConnected, error))
    }

    fn is_connected(&self) -> bool {
        // Windows 通过 ClearCommError 查询原句柄，空队列有效，同名端口重插不能替代旧句柄。
        self.port
            .as_ref()
            .is_some_and(|port| port.bytes_to_read().is_ok())
    }

    fn close(&mut self) {
        self.port = None;
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        // Windows 网关的原生字段以整毫秒计，向上取整防止亚毫秒变为 0 的特殊值。
        Ok(Duration::from_millis(
            left.as_nanos().div_ceil(1_000_000).min(200) as u64,
        ))
    }
}

fn serial_error(error: serialport::Error) -> io::Error {
    match error.kind() {
        serialport::ErrorKind::NoDevice => io::Error::new(io::ErrorKind::NotConnected, error),
        serialport::ErrorKind::InvalidInput => io::Error::new(io::ErrorKind::InvalidInput, error),
        serialport::ErrorKind::Io(kind) => io::Error::new(kind, error),
        _ => io::Error::other(error),
    }
}
