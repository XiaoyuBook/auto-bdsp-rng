# 伊机控串口与控制权

`ControllerPort` 管理单条串口连接。先从 `SystemSerialTransport::available_ports()` 枚举端口，再用 `port.connect("COM3")` 建立连接。握手按 `115200`、`9600` 位/秒顺序尝试，每档最多使用 200 ms 协议预算。普通报告按 EasyCon 的 7 位分组规则发出 8 字节，最后一字节的最高位标记结束。
真实串口空闲时每 500 ms 查询原句柄的接收队列状态，不发送按键。查询失败按连接丢失处理，重新插入同名端口也须重新握手。

- 宿主持有 `port.manual_channel()`，显式设为 `Enabled` 后调用 `submit`。输入的连接代数取自 `port.output()`，序号由宿主递增分配，观察时间单位为毫秒。关闭、待机、显式模态抑制或任务接管时封存手动输入；全局键盘跨普通窗口继续控制。宿主负责抑制旧物理按键的重复事件，直至收到对应松开。显式页内输入用 `submit` 逐边沿排队，时限内保留按下与松开的顺序。
- 原生键盘钩子用 `submit_keyboard_in_epoch(edge, age, manual_epoch)` 传入物理观察后经过的时长和映射时的手动通道代数。每次进入控制态后，首个非中立键盘变化独立保留。刚打开或重开浮窗就短按时，即使串口正在完成待机归中，按下仍先发，松开在按下写完至少 `KEYBOARD_REPORT_INTERVAL`（30 ms）后发送。后续发送窗口继续按控件合并，同一按钮、方向帽或同侧摇杆保留最新状态。例如 HOME 已经按下，窗口内松开、按下、松开，下一帧只有 HOME 松开。已写出的按下与下一窗口的松开仍为两帧。
- 队首手动报告从物理观察起等满 `MANUAL_INPUT_MAX_AGE`（100 ms）时，串口线程清空待发手动报告并归中。键盘报告过期后继续接收新按键和活动态 `Esc`。宿主用 `submit_keyboard_in_epoch` 提交同代边沿，之前一直按住的键须松开再按。显式页内报告过期仍进入待机，可显式重新启用。已交给驱动的写入使用自己的 I/O 时限。归中或租约接管会立即取消仍在发送窗中等待的键盘帧。
- 自动动作先 `port.acquire()`，待抢占归中成功后使用 `lease.send_report(report)`。调用 `lease.neutral_keep_lease()` 暂停，归中成功后可用同一租约继续。停止后用 `lease.release_with_deadline(deadline)` 读取共享归中回执。普通归中成功为 `SerialWrite`。达到截止时间且不能确认写出时废弃旧连接，重连前不能继续发键。
- `port.subscribe_output()` 提供最新状态快照，适用于页内手柄和状态浮窗。`port.subscribe_manual_tap()` 提供成功写出的手动状态变化。键盘一帧可产生多个 `ManualTap`，各自保留最后一次源边沿，共享同一份已写报告及保留赋值中最晚的源观察时刻 `effective_at_ms`。串口排队的时长不计入录制。前后状态相同的控件不产生录制事件。显式边沿的录制时刻仍为其观察时刻。SPEC-29 的录制暂停和停止会先排空已发布边沿，调用 `port.send_neutral()` 同步发送中立报告，再补收归中之前已成功的在途写入。
- `port.acquire_neutral()` 等待先前写入结算，只在同一连接已中立且无在途写入时零报文接管。主动断开使用 `port.disconnect_neutral()`。断开和换口封存旧输入，在旧端点最后写入中立报告，再关闭或开始新端点握手。I/O 失败会隔离旧端点并返回错误。`port.disconnect()` 用于已经归中的关闭路径或立即隔离。

无硬件回放可用同一入口 `port.connect_with("COM3", Box::new(mock.clone()))` 注入 `MockEasyConTransport`。在生产路径上使用 `block_next_write()` 注入慢写，并通过 `writes()`、`reports()` 和输出快照核对顺序。

在仓库根目录运行

```powershell
cargo test --manifest-path crates/Cargo.toml -p controller_port --all-features
cargo clippy --manifest-path crates/Cargo.toml -p controller_port --all-features -- -D warnings
```

虚拟传输测试覆盖握手、报告字节、慢写、30 ms 键盘窗口、过期归中、抢占、暂停与释放、故障和换代。实际 COM 口枚举、固件应答、设备休眠和 USB 拔插仍需 Windows 实机验收。
