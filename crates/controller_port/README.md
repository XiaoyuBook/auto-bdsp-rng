# 伊机控串口与控制权

`ControllerPort` 管理单条串口连接。先从 `SystemSerialTransport::available_ports()` 枚举端口，再用 `port.connect("COM3")` 建立连接。握手按 `115200`、`9600` 位/秒顺序尝试，每档最多使用 200 ms 协议预算。普通报告按 EasyCon 的 7 位分组规则发出 8 字节，最后一字节的最高位标记结束。`ControllerLease::change_amiibo(0..=15)` 的 `FF` 应答只用于该槽位指令。

- 宿主持有 `port.manual_channel()`，显式设为 `Enabled` 后调用 `submit`。输入的连接代数取自 `port.output()`，序号由宿主递增分配，观察时间单位为毫秒。失焦、文本框或退出手动控制时设为 `Standby` 或 `Closed`。宿主负责抑制旧物理按键的重复事件，直至收到对应松开。
- 自动动作先 `port.acquire()`，待抢占归中成功后使用 `lease.send_report(report)`。调用 `lease.neutral_keep_lease()` 暂停，归中成功后可用同一租约继续。停止后用 `lease.release_with_deadline(deadline)` 读取共享归中回执。普通归中成功为 `SerialWrite`。达到截止时间且不能确认写出时废弃旧连接，重连前不能继续发键。
- `port.subscribe_output()` 提供最新状态快照，适用于页内手柄和状态浮窗。`port.subscribe_manual_tap()` 提供成功写出的手动边沿及当时状态，保留输入的单调时间戳，适用于录制。
- `port.acquire_neutral()` 等待先前写入结算，只在同一连接已中立且无在途写入时零报文接管。主动断开使用 `port.disconnect_neutral()`。断开和换口封存旧输入，在旧端点最后写入中立报告，再关闭或开始新端点握手。I/O 失败会隔离旧端点并返回错误。`port.disconnect()` 用于已经归中的关闭路径或立即隔离。

无硬件回放可用同一入口 `port.connect_with("COM3", Box::new(mock.clone()))` 注入 `MockEasyConTransport`。在生产路径上使用 `block_next_write()` 注入慢写，并通过 `writes()`、`reports()` 和输出快照核对顺序。

在仓库根目录运行

```powershell
cargo test --manifest-path crates/Cargo.toml -p controller_port --all-features
cargo clippy --manifest-path crates/Cargo.toml -p controller_port --all-features -- -D warnings
```

虚拟传输测试覆盖握手、报告字节、槽位应答、慢写、抢占、暂停与释放、故障和换代。实际 COM 口枚举、固件应答、设备休眠和 USB 拔插仍需 Windows 实机验收。
