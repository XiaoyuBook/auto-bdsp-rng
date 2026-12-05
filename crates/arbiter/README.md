# Arbiter

仲裁器管理同一组自动化、交互式硬件动作和后台作业的准入、取消与收尾。由宿主创建一个 `AutomationRunSlot`，再从它取得同组 `interactive_tools()`、`background_jobs()` 和 `drain_gate()`。

- 用 `ReadinessChecker::check` 查询只读预检详情。启动时对同一个配置快照调用 `check_and_prepare`，把该会话的 `StopPlan` 一起交给主槽。只有必需项 `Missing` 会阻塞启动。旧网关可通过 `ReadinessItem::from(&detail)` 获取二态契约。
- 签发成功后在 `Preparing` 初始化资源，随后用 `mark_running` 确认进入 `Running`。初始化失败、运行完成或用户停止时调用 `request_stop`。持有同一个令牌的调用者共享一次排空及回执。交互工具在完成硬件收尾后释放守卫。纯静态试算或预览使用 `read_only()` 标记。后台工作通过 `register` 取得守卫、报告进度，并在最后一次写入完成后注销。
- 关窗或更新时调用 `DrainGate::drain`，它封门并广播取消。宿主传入真实单调 `Instant` 截止时间、当前连接的归中操作及待落盘钩子。运行中的同代归中会被复用。`DrainOutcome` 含归中、落盘和聚合报告，记录超时或具体失败。
- 归中操作必须在设备适配器中封存旧输出租约，并核对连接代数和截止时间。`SerialWrite` 只确认宿主写入。`DeviceAck` 要求本次归中的设备确认。阻塞的宿主 I/O 可能在结果返回后仍占用线程，设备和持久化适配器负责有界 I/O 与提交边界。单元测试使用模拟回执，实体设备写入与归中仍需实机确认。

从仓库根目录执行验证：

```powershell
cargo test --manifest-path crates/Cargo.toml -p arbiter --all-features
cargo test --manifest-path crates/Cargo.toml --workspace
cargo clippy --manifest-path crates/Cargo.toml -p arbiter --all-features -- -D warnings
.\scripts\check-rust-architecture.ps1 -Offline
```
