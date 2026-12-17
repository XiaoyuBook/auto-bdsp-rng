# 第三轮性能优化验收记录（MJPG 按需解码、预览按档位编码、20 眨噪声校正并行）

日期为 2026-12-17，环境为 Windows x64 release，起点提交 `7705955`（[PERF_ROUND2_1217.md](PERF_ROUND2_1217.md)）。本轮通过多 worktree 并行开发、串行合入 `main` 并在空闲环境下于 `baseline@7705955` 与 `main@69a696b` 串行各跑 2 轮统一对照（取两轮中位均值）。

本轮结果总览：
- **R4（提交 `ebfd3a8`）**：20 眨噪声校正按起点分块并行，晚命中 **6.79×**、落空 **6.56×**、早命中 **2.16×**。
- **R3（已按验收门限回滚）**：定点初扫外层批量并行与 `generate_static` 内部 rayon 嵌套并行冲突，锁帧反降且取消延迟退化 8×，已完整回滚。
- **R2（提交 `7fc9839`）**：实时预览按画布档位 `{480, 640, 800, 960, 1280}` 编码，NV12/YUY2 800 档提速 **2.04–2.18×**、JPEG 体积降约 **46–48%**。
- **R1（提交 `69a696b`）**：MJPG 采集帧按需解码，无读者时每秒解码由 30/60 次降至 **4.4 次**，进程 CPU 降 **86–94%**。
- **不做项**：启动时 OCR 并发初始化在 [HOST_PERF_RESULTS.md](HOST_PERF_RESULTS.md)（H6）已实测最多仅省 0.016%，本轮不做。

真实采集卡（`HW-05`、`HW-08`）与多 DPI 显示器独立预览观感待实机复测。

## 复现命令

```powershell
# 全量常规回归
cargo test -j 4 --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_rng -p vision_ops -p video_hub -p bdsp_actions -p bdsp_ledger -p bdsp_automation -p bdsp_core_gateway -p core_scenarios
cargo test -j 2 --manifest-path tauri-shell/Cargo.toml --offline
Push-Location frontend; npx vitest run; Pop-Location
node scripts/verify-docs.mjs

# 统一前后基准（在 baseline@7705955 与 main 上串行各跑 2 轮）
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_rng --lib -- --ignored --nocapture --test-threads=1 bench_noisy_windows
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 --exact pixels::tests::benchmark_preview_1080p
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 capture_1080p
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 bench_mjpg_demand
```

---

## R4. 20 眨噪声校正按起点分块并行（提交 `ebfd3a8`）

### 改动与验证
- [blink.rs](../../crates/bdsp_rng/src/blink.rs) 的 `noisy_match` 在起点超过单块（`8,192`）且无 `u64::MAX` 溢出风险时，主线程先扫描第 0 块（命中零跳过立即返回，否则以其跳过数为剪枝上界），再按 8,192 起点用 rayon 并行扫描剩余块，以原子 `best_skipped` 与 `zero_block` 提前剪枝，归约严格按 `(skipped, i)` 字典序取最小（`SPEC-03/25`）。
- [noisy_tests.rs](../../crates/bdsp_rng/src/blink/noisy_tests.rs) 新增 256 组随机属性测试 `spec03_and_25_parallel_noisy_match_matches_serial_property`（覆盖单块内、整数倍块、多块、跨块平局与零跳过、溢出边界），与串行参照逐字段一致；变异自检将归约平局改为取更大 `i`，在 `case=42` 立即捕获失败并还原。`bdsp_rng` 常规测试 39/39 通过。

### 统一前后对照（`bench_noisy_windows`，两轮均值，单位 ms）

| 用例 | 基线 `7705955` | 优化后 `69a696b` | 相对基线 | 相对原始参照 |
| --- | ---: | ---: | ---: | ---: |
| `noisy 20 early` | 5.7061 | **2.6368** | **2.16×** | 2.84× |
| `noisy 20 late` | 59.7020 | **8.7977** | **6.79×** | 38.4× |
| `noisy 20 miss` | 63.7982 | **9.7225** | **6.56×** | 36.5× |

---

## R3. 定点锁帧剩余部分并行（已按验收门限回滚）

在 `r3-core` 开发期实测表明：`bdsp_rng::generator::generate_static` 内部已按 `4,096` 帧使用 rayon 并行，外层按 8 块并行初扫导致嵌套并行与 Windows 堆分配竞争（每行 `StaticRow::matched_groups` 均为小 `Vec`），结果全部未达标并已完整回滚：

| 指标 | 改前基线 | R3 实测（已回滚） | 变化 |
| --- | ---: | ---: | --- |
| `dense` `lock_us` | 166,175 µs | 303,395 µs | 0.55×（退化 1.83×） |
| `sync` `lock_us` | 343,828 µs | 524,487 µs | 0.66×（退化 1.53×） |
| `overflow` `lock_us` | 1,104,147 µs (`missed=1`) | 1,238,489 µs (`missed=1`) | 0.89×（退化 1.12×） |
| `cancel_search` | 7.015 ms | 56.312 ms | 退化 8.03×（超 ≤ 2× 门限） |

展示补行并行子项在四组基准中待重建块数均 ≤ 1，无实际收益。后续若继续压缩密集锁帧，应先消除 `StaticRow::matched_groups` 的逐行堆分配及满 20 万行后的冗余构造。

---

## R2. 实时预览按画布显示尺寸档位编码（提交 `7fc9839`）

### 改动与验证
- 前端 [live-preview.ts](../../frontend/src/desktop/live-preview.ts) 对非编辑实时预览按画布 CSS 尺寸 × `devicePixelRatio` 向上取档 `{480, 640, 800, 960, 1280}`（超 1280 夹紧，编辑页与无画布时不附带 `maxEdge`）。
- 宿主 [protocol.rs](../../tauri-shell/src/host/protocol.rs) 校验 `maxEdge`（缺省 1280，非法返回 `400 INVALID_PREVIEW_PARAM`），经网关 `preview_reader_sized` 传入 [hub.rs](../../crates/video_hub/src/hub.rs)；`encode_preview` 取当前在线订阅的最大档位共享编码，多窗同帧逐字节一致。
- 同步更新 [video_hub/README.md](../../crates/video_hub/README.md)、[BACKEND_CONTRACT.md](../../frontend/BACKEND_CONTRACT.md) 与 [tauri-shell/README.md](../../tauri-shell/README.md)。新增 Rust 与前端属性/回归测试，全量通过。

### 统一前后对照（`benchmark_preview_1080p`，WIC 路径两轮均值，q=80）

| 格式 | 基线 1280（ms） | 优化后 1280（ms） | 优化后 960（ms） | 优化后 800（ms） | 800 相对 1280 | JPEG 字节（1280 → 800） |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `Nv12` | 11.209 | 11.301 | 9.189 | **5.174** | **2.18×（45.8%）** | 43,766 → 23,448（−46.4%） |
| `Yuy2` | 11.343 | 12.373 | 7.191 | **6.058** | **2.04×（49.0%）** | 43,766 → 23,448（−46.4%） |
| `Bgra8` | 12.466 | 11.856 | 10.559 | **8.029** | **1.48×（67.7%）** | 170,144 → 89,066（−47.7%） |
| `Rgba8` | 14.140 | 14.415 | 12.464 | **11.942** | **1.21×（82.8%）** | 170,144 → 89,066（−47.7%） |
| `Gray8` | 7.280 | 7.471 | 5.834 | **5.201** | **1.44×（69.6%）** | 37,321 → 19,668（−47.3%） |

`image` 软编路径各格式 800 档较 1280 档提速约 **2.0–2.5×**；不带 `maxEdge` 的默认 1280 路径字节与改动前逐位一致。

---

## R1. MJPG 采集帧按需解码（提交 `69a696b`）

### 改动与验证
- 采集端（[dshow.rs](../../crates/video_hub/src/dshow.rs)、[msmf.rs](../../crates/video_hub/src/msmf.rs)、[pixels.rs](../../crates/video_hub/src/pixels.rs)）对 MJPG 帧仅解析帧头校验宽高并复制压缩字节封装为内部 `PendingJpeg`（帧头失败仍走原 `Pixels::from_image` 保留原错误）；`RawFrame` 与公开 trait 已有签名均不变。
- [hub.rs](../../crates/video_hub/src/hub.rs) 在无发布钩子时将 `PendingJpeg` 挂入 `Snapshot.pending`，像素读取入口经 `OnceLock` 单次物化并 CAS 提升；存活判定入口（`SPEC-06`）按 250 ms 节流物化最新 `pending`，保持 1 秒 `NoFrames` 与 5 秒硬故障含边界语义不变。
- 新增 5 组单元测试验证零解码、并发 8 读者单次解码、有钩子立即解码、坏帧保留上一帧及 `SPEC-06` 5 秒边界一致性。全量 8 个核心 Rust crate、前端 `vitest`（567 通过）与 `tauri-shell`（101 通过）均 0 失败。

### 统一基准（`bench_mjpg_demand`，1080p 合成 MJPG，两轮均值，基线为每帧立即解码）

| 采集 FPS | 场景 | 解码次数/秒 | 进程 CPU（ms / 2s） | 预览编码 / 钩子交付 | 相对每帧解码变化 |
| --- | --- | ---: | ---: | --- | --- |
| 30 | `no_reader` | **4.49** | **78.1** | 0 / 0 | 解码 −85.2%，CPU 约 −88% |
| 30 | `preview_30fps` | **20.85** | 1,086.0 | 42 / 0（严格 1:1） | 按预览实际帧率解码 |
| 30 | `with_hook` | 30.27 | 671.9 | 0 / 60 | 与每帧解码一致 |
| 60 | `no_reader` | **4.40** | **93.8** | 0 / 0 | 解码 −92.5%，CPU 约 −94% |
| 60 | `preview_30fps` | **20.61** | 1,148.5 | 41.5 / 0（严格 1:1） | 60 FPS 不触发多余解码 |
| 60 | `with_hook` | 58.05 | 1,539.1 | 0 / 116.5 | 与每帧解码一致 |

单帧解码基准 `DS/MJPG 1080p`：基线 `11.394 ms`、优化后 `11.981 ms`，堆申请同为 `10 allocs / 8,388,245 B`，单帧路径无回归。

## 遗留与待实机项
- **待实机**：真实 MJPG 采集卡硬件流（含损坏帧与拔线断流，`HW-05`/`HW-08`）；多 DPI 显示器上主窗与独立预览窗口的 800/960 档视觉清晰度。
- **锁文件提示**：`tauri-shell/Cargo.lock` 存在自 `6d424cf` 遗留的与 `crates/Cargo.lock` 同步差异，本次测试以 `--offline` 验证并在测试后还原，建议后续在专门提交中统一同步 `tauri-shell/Cargo.lock`。
