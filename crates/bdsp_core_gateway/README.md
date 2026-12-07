# BDSP 业务网关

`CoreGateway` 组装视频、伊机控、配置、测种与 OCR、脚本、自动流程、账本、表格及通知。宿主管理窗口、权限、全局键盘和更新。

## 宿主接入

- 使用 `GatewayOptions::new(config_dir, scripts_dir)` 指定目录，可提供 `legacy_root`、`host`、`clock` 和 `ocr`。无头端口提供内存剪贴板、内存加密及保存对话框取消语义。
- 宿主校验窗口权限后从工作线程调用 `request(command, payload)`，并透传 `GatewayError`。`app.activity` 返回核心阻塞项，宿主合并关窗与更新状态。
- 先调用 `subscribe_events()`，再读取 `snapshot_bundle()`。按顺序回放 `events`，再用 `sessionEpoch`、`sliceSeq` 或 `cursor` 去重。收到 `gap: true` 的 `log.reset` 时替换日志窗口和游标。`core_snapshot()` 保留既有 Specta 契约。
- `frame_hub()`、`pinned_frames()` 和 `video_capture()` 共享视频连接代数。`preview_frame(key)` 返回近期原始帧，`template_drafts().png(id)` 返回草稿 PNG。已保存的 Seed 与搜图标签模板通过业务响应返回的原尺寸 PNG data URL 读取。
- `controller_port()` 提供共享手柄。宿主和页面使用 `next_manual_edge()` 分配同一手动输入序号。`GatewayHostPorts::takeover()` 将宿主键盘切至待机，网关结束录制。
- `emergency_stop()` 请求停止当前自动化，`gamepad_opened(generation)` 与 `gamepad_closed(generation)` 绑定浮窗的录制生命周期。`shutdown_drain()` 在 5 秒真实单调时间内关闭准入、取消任务、核对归中回执、刷新日志并停止采集。失败返回 `DRAIN_FAILED`。用户再次关窗时，宿主可在资源已经释放后调用 `confirm_shutdown_exit()`，期间仅重试可恢复的日志写盘。

## 兼容行为

- `records.clear` 接收可选 `runId`。同时指定 `runId` 和 `round` 时只删除该已结束轮，事件通过 `round` 指示精确删除。按运行清理时，`throughRound` 为同一次提交删除的最大轮次。
- 旧 Windows QSettings 的 Delay 基线在样本库首次打开时导入。测试或离线回放可以在 `GatewayOptions.legacy_delay_file` 提供旧 `delay_profiles_json` 的文件路径。导入结果按物种写入日志。
- 手动测种、配置试测和校正把开始与结束记录写入 `capture` 日志。结束记录的 `context` 包含阶段、计数和识别参数。主角 40 眨求解失败时，`context.observation` 与 `context.npc` 可直接回放。`logs.export` 在 TSV 末列附带 JSON 格式的 `context`，自动保存沿用用户设置。
- 编辑器和自动化脚本都通过 `log` 流发布 `PRINT` 与 `ALERT`。`entry.context` 提供 `command` 和 `location`，自动化输出还带 `runId` 及 `round`。
- `devices.disconnectEasyCon` 或换口连接先封存旧输入并确认旧端点归中写入。归中失败时返回串口错误。手动 20、40 和 64 眨采集在手柄可用时每满 10 眨且采集未结束发一次 100 ms 的 L。

- `labels.*` 通过脚本仓库编辑可见 `.IL`，用户标签覆盖随包资源。截取和测试按帧号与来源会话取原始像素，帧失效返回 `FRAME_EXPIRED`。标签草稿与 Seed 草稿独立。脚本分数转换与 `labels.test` 共用实现，脚本运行中使用已打包的标签。

## 无硬件验证

启用 `SyntheticOptions.enabled` 后，`devices.list` 提供 `测试彩条 · 实时眨眼模拟 (Synthetic)` 和 `VIRTUAL-EASYCON`。合成视频为 1920×1080 BGRA8。在 `(904, 488, 16, 16)` 可选取睁眼模板。用相同大小的 ROI、阈值 `0.85` 和 `npc=0` 测普通主角 Seed。`blink64` 或 `tid_punctual` 选择小卡比兽时序。虚拟串口的八字节手柄报告进入 `easycon` 调试日志。

回放清单示例为 `{"fps":30,"looping":true,"frames":[{"path":"frames/0001.png","atMs":0}]}`。路径相对于清单，显式毫秒时间戳严格递增。裸帧可使用 `raw` 对象指定 `width`、`height`、`pixelFormat` 和 `planes`。每个平面的 `offset` 与 `stride` 单位为字节。

默认时钟与视频总线共享原点。注入时钟时，合成彩条按该时钟登记帧时间。网关依次尝试从配置目录、宿主资源目录和可执行文件同级的 `ocr/` 加载 `det.onnx`、`rec.onnx`、`dict.txt` 和 ONNX Runtime 动态库。Windows 发布包自带这组资源。实际采集画面的识别、物理设备、全局键盘与 QQ 联网需实机确认。QQ 支持测试与已绑定接收人推送，开放平台实时绑定待后续联网验证。

## 验证

```powershell
cargo test --manifest-path crates/Cargo.toml -p bdsp_core_gateway --all-features
cargo clippy --manifest-path crates/Cargo.toml -p bdsp_core_gateway --all-features --all-targets -- -D warnings
cargo run --manifest-path crates/Cargo.toml -p bdsp_core_gateway --features specta --bin export-core-contract
powershell -ExecutionPolicy Bypass -File scripts/check-rust-architecture.ps1
```
