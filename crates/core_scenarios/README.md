# M2 无外设场景回放

从仓库根目录执行下列命令。测试使用生产网关、真实任务仲裁器和动作模块，游戏时间用虚拟时钟，串口和视频使用虚拟设备。相对时间以毫秒计。超时等待只用于检测测试线程停滞。

```powershell
cargo test --manifest-path crates/Cargo.toml -p core_scenarios --all-features
cargo clippy --manifest-path crates/Cargo.toml -p core_scenarios --all-features --all-targets -- -D warnings
powershell -ExecutionPolicy Bypass -File scripts/check-rust-architecture.ps1 -Offline
```

| 剧本 | 测试入口 | 基线 |
| --- | --- | --- |
| A-core 与关窗 | `a_core`、`script` | `test_corpus/controller/easycon_protocol_and_keepalive.json`，以及 Electron `c2f8a8f` 的慢写边沿和接管行为 |
| 普通测种与重连 | `blink` | `test_corpus/rng/blink_40_seed.json` 和 `test_corpus/actions/first_blink_entry_diff.json` |
| B · 自动定点与托管御三家 | `hunt`、`advance_parameters`、`starter` | `test_corpus/scenarios/tid_and_hunt_golden.json` |
| C · TID | `tid` | `test_corpus/rng/blink_64_munchlax.json` 和 `test_corpus/scenarios/tid_and_hunt_golden.json` |
| D · 脚本 | `script` | `test_corpus/scripts/ecs_and_il_vectors.json` |

反查保护回放的通知只发往本机临时回环端口。无鉴权头、无正文的根路径 GET 和 HEAD 返回 404，不进入通知队列。测试仍核对鉴权、消息和上传的请求方法、路径、顺序、内容和重复投递。

## 导出真实宿主快照

[tauri_snapshot.json](tests/fixtures/tauri_snapshot.json) 来自真实 `CoreGateway::snapshot_bundle()`，设备清单保留合成相机和虚拟串口。可用完整对象作为前端 `TauriBackend` 测试的 `host_snapshot` 返回值。新会话的 `sessionEpoch` 及日历时间每次生成，测试对比七个切片的十进制字符串水位、三个追加流的十进制字符串游标，以及事件依赖与游标前后关系。A-core 收到 `run.stopped` 后查询 `app.activity` 核实空闲，空闲广播可先于终态。以下命令可重新导出 UTF-8 JSON。

```powershell
$env:BDSP_SCENARIO_SNAPSHOT_OUT = Join-Path (Resolve-Path crates/core_scenarios) 'snapshot.local.json'
cargo test --manifest-path crates/Cargo.toml -p core_scenarios --test a_core real_snapshot_seeds_tauri_watermarks_and_replays_task_in_causal_order -- --exact
Remove-Item Env:BDSP_SCENARIO_SNAPSHOT_OUT
```

真实 EasyCon、采集卡、游戏 OCR 模型的准确率以及 Windows 键盘钩子和焦点行为，在 M1/A-win 与分发验收中确认。
