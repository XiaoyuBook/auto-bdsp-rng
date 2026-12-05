# 通用列式表格和日志

`ColumnarTable<C>` 共享调用方实现的 `ColumnStore` 列。首次排序创建一个 `u32` 行号排列，之后应复用视图分页。`sorted` 依次比较调用方提供的字段，等值行按物理顺序排列。`filtered` 保留视图顺序。`find_prefix` 假定匹配区在当前排序下连续，`find_text_prefix` 和 `find_unsigned_prefix` 分别定位按 UTF-8 字符串和无符号数值排序的首列。用 `TableSource::Manual` 和 `TableSource::Round` 在 `TableRegistry` 中注册不同来源。

宿主选路径前创建 `ExportJob`，保存其 `control()` 以接收取消。选好路径后在 I/O 线程调用 `prepare` 和 `commit`。`Preparing` 阶段流式写到同目录临时文件。文件完成 `flush` 和 `sync_all` 后进入 `Saving`，`commit` 原子替换目标。`prepare_guarded` 可以在短临界区内核对数据来源是否仍有效。`format_clipboard` 返回带表头的 UTF-8 文本，容量以字节计。宿主负责系统保存框和剪贴板写入。

`LogHub::query` 返回按序号排列的共享记录和全局水位。使用相同过滤条件续读时将 `latest_seq` 传为下一次的 `since_seq`。收到缺口标记时用本次窗口替换旧视图。`open_session` 创建独立的 UTF-8 JSON Lines 会话日志，宿主可定期或在退出时调用 `flush`。

采用 [csv 1.4](https://docs.rs/csv/1.4.0/csv/struct.WriterBuilder.html) 进行流式字段转义，采用 [tempfile 3](https://docs.rs/tempfile/3.27.0/tempfile/struct.TempPath.html#method.persist) 清理同目录临时文件并替换目标。测试覆盖 Windows 中文路径、取消、替换失败和原文件保留。

从工作区根目录验证。

```powershell
cargo test --manifest-path crates/Cargo.toml -p table_and_logs --all-features
cargo clippy --manifest-path crates/Cargo.toml -p table_and_logs --all-features -- -D warnings
```
