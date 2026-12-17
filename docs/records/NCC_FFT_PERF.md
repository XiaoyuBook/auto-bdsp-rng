# NCC 精确 FFT 互相关与模板频谱缓存性能验收

日期为 2026-12-17，环境为 Windows x64 release，起点提交 `e943e02`。本轮将[模板匹配](../../crates/vision_ops/src/template.rs)中的逐窗点积改为按成本模型在 `f64` 2D FFT 互相关与逐块 `u64` 直接点积之间自动选择，并在 `NccTemplate` 内缓存最近一次搜索尺寸的模板频谱。真实采集卡与入门机效果待实机复测（`HW-05`、`HW-08`、`HW-09`、`HW-12`）。

## 复现命令

从仓库根目录运行：

```powershell
cargo test --release --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops --lib -- --ignored --nocapture --test-threads=1 paired
cargo test --release --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops --test bench -- --ignored --nocapture --test-threads=1 bench_ncc bench_image_label
cargo test --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_actions --test bench_blink -- --ignored --nocapture --test-threads=1 bench_blink bench_capture_to_blink
cargo test -j 2 --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops -p bdsp_actions -p video_hub -p bdsp_core_gateway -p bdsp_automation -p core_scenarios
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_actions --test blink_replay --test frame_cursor_wake
node scripts/verify-docs.mjs
```

## 同进程四路配对基准

[`bench_ncc_paired`](../../crates/vision_ops/src/template/tests.rs) 在同一 release 进程中预热 FFT 计划与模板频谱缓存后，交替运行 15 轮参照（`reference::find`）、直接点积（`DotStrategy::Direct`，等价于本轮前生产实现）、强制 FFT（`DotStrategy::Fft`）与生产自动策略（`DotStrategy::Auto`），并逐位断言四路 `Match` 的 `(x, y, score.to_bits())` 完全一致。本轮运行期间主机并发负载偏高，绝对耗时高于[视频链路性能验证](VIDEO_PERF_VALIDATION.md)中的历史单机记录，加速比以同进程交替计时为准。

| 分组（搜索区 / 模板） | 参照 中位 / 最大（ms） | Direct 中位 / 最大（ms） | FFT 中位 / 最大（ms） | Auto 中位 / 最大（ms） | Direct→Auto | 参照→Auto |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `small`（32×44 / 13×9） | 0.096 / 0.109 | 0.062 / 0.073 | 0.079 / 0.114 | 0.070 / 0.075 | 0.89×（选 Direct） | 1.36× |
| `regular`（250×128 / 156×63） | 34.598 / 43.118 | 13.157 / 18.474 | 1.229 / 2.625 | 1.286 / 2.123 | **10.23×** | **26.90×** |
| `large`（384×216 / 156×63） | 172.747 / 201.783 | 75.620 / 90.256 | 4.749 / 5.446 | 4.606 / 5.397 | **16.42×** | **37.50×** |

成本系数初值 `K = 2.0` 时 `small` 组误选 FFT（0.080 ms 慢于 Direct 0.067 ms）；校准为 `K = 4.0` 后，`small` 组稳定走 Direct，`regular`、`large` 与 `.IL` 标签（75×69 / 25×25）走 FFT。

## 独立算子与判眼每帧耗时

| 基准 | 输入 | 中位 | 最大 |
| --- | --- | ---: | ---: |
| `bench_ncc` | 250×128 / 156×63 | 1.301 ms | 1.495 ms |
| `bench_ncc` | 384×216 / 156×63 | 4.275 ms | 5.053 ms |
| `bench_blink_capture` | NV12 250×128 / 156×63（含裁剪与判眼） | 2.438 ms/帧 | 3.040 ms/帧 |
| `bench_blink_capture` | YUY2 250×128 / 156×63 | 2.432 ms/帧 | 3.123 ms/帧 |
| `bench_blink_capture` | BGRA 250×128 / 156×63 | 2.559 ms/帧 | 2.833 ms/帧 |
| `bench_image_label` | `CcoeffNormed` 75×69 / 25×25 | 0.815 ms | 0.907 ms |

## 真实节拍端到端对照（`cursor_wake`）

[`bench_capture_to_blink`](../../crates/bdsp_actions/tests/bench_blink/cadence.rs) 各组 60 帧，含 4 次单帧闭眼。下表列出本轮 `cursor_wake` 实测值，并与[V5B_VALIDATION](V5B_VALIDATION.md)及[视频链路性能验证](VIDEO_PERF_VALIDATION.md)中的历史记录对照（MJPG 经 JPEG 解码入口进入，日志中格式记为 `Rgba8`）：

| FPS / 搜索区 | 格式 | 历史端到端 p95 / 跳帧 / 召回 | 本轮端到端 p95（ms） | 本轮计算 p95（ms） | 本轮跳帧 | 本轮召回 / 误判 |
| --- | --- | --- | ---: | ---: | ---: | --- |
| 30 / 250×128 | NV12 | 7.495 ms / 0 / 4/4（V5b） | 4.836 | 3.093 | 0 | 4/4 / 0 |
| 60 / 250×128 | NV12 | 7.188 ms / 0 / 4/4（V5b） | 4.396 | 2.754 | 0 | 4/4 / 0 |
| 30 / 250×128 | MJPG（`Rgba8`） | 18.670 ms / 0 / 4/4（V5a） | 19.312 | 3.189 | 0 | 4/4 / 0 |
| 60 / 250×128 | MJPG（`Rgba8`） | 18.850 ms / 3 / 4/4（V5a） | 21.770 | 3.076 | 0 | 4/4 / 0 |
| 30 / 250×128 | BGRA | 15.658 ms / 0 / 4/4（V5a） | 8.333 | 2.591 | 0 | 4/4 / 0 |
| 60 / 250×128 | BGRA | 16.411 ms / 1 / 4/4（V5a） | 5.321 | 2.001 | 0 | 4/4 / 0 |
| 30 / 384×216 | NV12 | 69.694 ms / 0 / 4/4（V5b） | **8.532** | 6.785 | 0 | 4/4 / 0 |
| 60 / 384×216 | NV12 | 59.235 ms（V5b）；V5a 跳 14 帧、召回 2/4 | **7.762** | 5.987 | **0** | **4/4 / 0** |
| 30 / 384×216 | MJPG（`Rgba8`） | 39.404 ms / 0 / 4/4（V5a） | **21.031** | 7.051 | 0 | 4/4 / 0 |
| 60 / 384×216 | MJPG（`Rgba8`） | 44.038 ms / 跳 16 帧 / 2/4（V5a） | **33.551** | 9.316 | **0** | **4/4 / 0** |
| 30 / 384×216 | BGRA | 35.587 ms / 0 / 4/4（V5a） | **10.535** | 5.976 | 0 | 4/4 / 0 |
| 60 / 384×216 | BGRA | 41.927 ms / 跳 17 帧 / 2/4（V5a） | **10.726** | 6.546 | **0** | **4/4 / 0** |

60 FPS 大框（384×216）此前因单帧计算超 16.67 ms 帧周期导致大量跳帧与漏判，改用 FFT 后计算降至 6.0–9.3 ms，全部 6 组 `cursor_wake` 均达到 0 跳帧、4/4 单帧闭眼召回、0 误判。

## 逐位等价与变异自检

属性测试位于[fft_tests.rs](../../crates/vision_ops/src/template/fft_tests.rs)，已纳入常规 `cargo test`：

- **P1 灰度等价**：种子 1–64 覆盖宽高 1–64 及 1×1、同尺寸、半尺寸与随机模板，6 种 `Method` × 2 种 `Precision` 下 `Direct`、`Fft` 与 `reference::find` 的 `(x, y, score.to_bits())` 逐位一致。
- **P2 多通道等价**：覆盖 RGB（`step=3`）与 RGBA（`step=4`，篡改 alpha 通道不得影响点积与匹配结果）。
- **P3 点积逐位**：直接比对 `fft::correlate` 与朴素 `u64` 逐窗点积在所有输出位置的值。
- **P4 边界模式**：覆盖全 255、全 0、0/255 棋盘、并列最大值取逐行扫描首位，以及 1920×1080 BGRA 裁剪的 384×216 搜索。
- **P5 误差上界兜底**：将上界阈值压到 0 时 `correlate_with_bound` 返回 `None`，`find_with(..., DotStrategy::Fft, ...)` 仍回退直接计算并保持逐位一致。
- **P6 缓存切换与克隆**：同一 `NccTemplate` 依次搜索 `250×128 → 384×216 → 250×128` 及 `Clone` 后结果均与新建模板逐位一致，并静态断言 `Send + Sync`。

变异自检（验证后已还原）：
1. 临时去掉频域乘积中的 `.conj()`：`p1_gray_fft_matches_direct_and_reference_bits`（seed=1）与 `p3_correlate_matches_naive_dots_at_every_position`（seed=1，141177 vs 158354）均立即失败。
2. 临时将四舍五入 `round()` 改为截断 `trunc()`：`p1`（seed=2）与 `p3`（seed=2，多处差 1 如 39009 vs 39010）均立即失败。

## 实现要点与回归范围

- **精确取整与兜底**：[fft.rs](../../crates/vision_ops/src/template/fft.rs) 使用 `rustfft 6.4.1`（已在工作区 `Cargo.lock` 中，零新增下载）计算 5-smooth 长度 `fw × fh` 的 `f64` 2D FFT；当误差上界 `32 * ceil(log2(fw*fh)) * f64::EPSILON * ||s||2 * ||t||2 >= 0.25` 或取整残差 `> 0.25` 或为负时返回 `None` 退回直接整数点积，满足 `SPEC-15`。
- **成本模型与缓存**：`prefer_fft` 以 `K = 4.0` 在直接点积与 FFT 间自动选择；`NccTemplate` 单槽 `SpectrumCache` 按 `(fw, fh, tw, th, channels)` 校验输入版本，每次 FFT 调用的临时复数缓冲约为每块 `fw × fh × 16 B`（250×128 单份约 0.5 MB，384×216 单份约 1.3 MB）。
- **回归结果**：六包常规测试 522 通过、0 失败、34 忽略（51 套件）；release 下 `blink_replay` 与 `frame_cursor_wake` 16 通过、0 失败；`vision_ops` 全目标 `clippy` 在本次改动文件上零告警。
