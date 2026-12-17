# 第二轮性能优化验收记录（MJPG 解码、实数打包 FFT、密集候选分块建列）

日期为 2026-12-17，环境为 Windows x64 release，起点提交 `91355ca`（[NCC_FFT_PERF.md](NCC_FFT_PERF.md)）。本轮按「结果逐位等价、逐项基线复测、独立提交」完成 A、B、C 三项优化。本机测试期间并发负载可能偏高，绝对耗时以同轮对照及倍率为准。真实采集卡、窗口下载及入门机整机表现待实机复测（`HW-05`、`HW-08`、`HW-09`、`HW-12`）。

## 复现命令

从仓库根目录运行（编译加 `-j 2` 防止多进程链接大体积测试产物时触发 LLVM 内存不足）：

```powershell
# A. MJPG 1080p 采集解码基准与常规测试
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 bench_dshow_capture_1080p
cargo test -j 2 --manifest-path crates/Cargo.toml --locked --all-features -p video_hub -p bdsp_actions -p bdsp_core_gateway

# B. 判眼实数打包 FFT 与真实节拍基准
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops --lib -- --ignored --nocapture --test-threads=1 paired
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops --test bench -- --ignored --nocapture --test-threads=1 bench_ncc
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_actions --test bench_blink -- --ignored --nocapture --test-threads=1 bench_blink bench_capture_to_blink
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_actions --test blink_replay --test frame_cursor_wake
cargo test -j 2 --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops -p bdsp_actions

# C. 密集候选锁帧与临时堆基准
cargo test -j 2 --release --manifest-path crates/Cargo.toml --locked --all-features -p core_scenarios --test hunt -- --ignored --nocapture --test-threads=1 bench_last_blink_to_input bench_search_memory
cargo test -j 2 --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_ledger -p bdsp_automation -p core_scenarios -p bdsp_core_gateway

# 文档门禁
node scripts/verify-docs.mjs
```

---

## A. MJPG 采集帧直接解码为 RGBA（提交 `ee29778`）

### 改动要点
- 在 `video_hub` 接入工作区已锁定的 `zune-jpeg 0.5.15` 与 `zune-core 0.5.4`（`Cargo.lock` 无版本变动）。
- [pixels.rs](../../crates/video_hub/src/pixels.rs) 新增 `decode_jpeg_rgba`：对 `ImageFormat::Jpeg` 且输入色彩空间为 `YCbCr` 的标准完整 JPEG，在构造 `DecoderOptions` 时提前设置 `ColorSpace::RGBA` 与 `strict_mode(true)`，一步解码至 `Rgba8`，省去 `image` 原路径先解 RGB 再整帧转 RGBA 的额外分配与拷贝；非严格/截断流、灰度等其余色彩空间及任何解码错误均返回 `None` 退回 `image` 路径，保留完全一致的容错填充与原错误。

### 前后对照（`bench_dshow_capture_1080p`，同等负载）

| 指标（`DS/MJPG 1080p`） | 优化前 | 优化后 | 变化 |
| --- | ---: | ---: | ---: |
| 中位 / 最大耗时（ms） | 13.827 / 16.202 | **12.015 / 14.867** | **1.15×（−13.1%）** |
| 每帧堆申请次数 | 14 | **10** | −28.6% |
| 每帧堆申请总量（B） | 14,840,116 | **8,388,245** | **−43.5%（省 6.45 MB/帧）** |

### 等价证据、变异自检与实机风险
- [jpeg.rs](../../crates/video_hub/src/pixels/tests/jpeg.rs) 覆盖：P-A1（48 组 1–64 随机/渐变多质量 + 1920×1080）、P-A2（Windows WIC 4:2:0 / 4:2:2 / 4:4:4 / 4:4:0 四种色度采样及奇数宽高）、P-A3（灰度 JPEG 退回、损坏/头部截断保留原错误、中段截断与 `image` 结论逐字节一致）。
- 变异自检（验证后还原）：将快速路径输出像素 alpha 篡改为 0，P-A1 在 seed=1 立即失败。
- `video_hub`、`bdsp_actions`、`bdsp_core_gateway` 常规测试全部通过，`video_hub` 改动文件 clippy 零告警。
- **待实机风险（`HW-05` / `HW-08`）**：快速路径启用 `strict_mode(true)`，若某款采集卡输出带尾部垃圾或非标准截断帧，会先在快速路径失败再退回 `image` 解码（此类异常帧会解码两次）；标准完整 MJPG 帧不受影响。

---

## B. 判眼 FFT 实数两行打包与线程缓冲复用（提交 `248d397`）

### 改动要点
- [fft.rs](../../crates/vision_ops/src/template/fft.rs) 利用实数信号共轭对称性，行阶段将相邻两行打包为 `a_r + i·a_{r+1}` 做一次长度 `fw` 的复数 FFT，列变换及模板 `Spectrum` 仅保留前 `fw / 2 + 1` 列；输出行同样两两打包做逆变换。
- 通过 `thread_local! RefCell<FftScratch>` 复用行、列、累加与 `rustfft` 工作缓冲（重入时退回临时分配），避免每帧重复清零分配。
- 重新校准 [template.rs](../../crates/vision_ops/src/template.rs) 中 `prefer_fft` 的成本系数 `K = 2.0`，使小框 `32×44 / 13×9` 也自动选走更快的 FFT。

### 同进程四路配对对照（`bench_ncc_paired`，release，15 轮）

| 分组（搜索区 / 模板） | 第一轮 FFT `auto`（ms） | 本轮 `ref` / `direct` / `auto` 中位（ms） | 较第一轮 FFT | Direct→Auto | 参照→Auto |
| --- | ---: | ---: | ---: | ---: | ---: |
| `small`（32×44 / 13×9） | 0.107 | 0.116 / 0.091 / **0.043** | **2.49×** | **2.11×** | **2.71×** |
| `regular`（250×128 / 156×63） | 1.583 | 33.145 / 14.375 / **0.626** | **2.53×** | **22.97×** | **52.96×** |
| `large`（384×216 / 156×63） | 6.432 | 196.553 / 88.255 / **2.798** | **2.30×** | **31.54×** | **70.24×** |

独立算子与判眼每帧（`bench_ncc`、`bench_blink_capture`）：
- `bench_ncc`：250×128 从 `1.261 → 0.507 ms`（2.49×），384×216 从 `5.184 → 2.285 ms`（2.27×）。
- `bench_blink_capture`（250×128 含裁剪与判眼）：NV12 `2.438 → 0.834 ms/帧`，YUY2 `2.432 → 1.044 ms/帧`，BGRA `2.559 → 0.740 ms/帧`。

### 真实节拍端到端（`cadence::bench_capture_to_blink`，`cursor_wake`）

全部 12 组（30/60 FPS × 250×128 与 384×216 × NV12/MJPG/BGRA）均实现 **0 跳帧、4/4 单帧闭眼召回、0 误判**：

| FPS / 搜索区 | 格式 | 计算 p95（ms） | 端到端 p95（ms） | 跳帧 / 召回 / 误判 |
| --- | --- | ---: | ---: | --- |
| 30 / 250×128 | NV12 / MJPG / BGRA | 1.248 / 1.072 / 1.226 | 3.049 / 9.512 / 4.743 | 0 / 4/4 / 0 |
| 60 / 250×128 | NV12 / MJPG / BGRA | 1.243 / 0.862 / 1.061 | 3.118 / 8.326 / 4.339 | 0 / 4/4 / 0 |
| 30 / 384×216 | NV12 / MJPG / BGRA | 3.264 / 2.988 / 2.932 | **5.373** / 11.611 / 6.246 | 0 / 4/4 / 0 |
| 60 / 384×216 | NV12 / MJPG / BGRA | 2.928 / 3.234 / 2.899 | **4.643** / 11.627 / 6.262 | 0 / 4/4 / 0 |

### 等价证据与变异自检
- [fft_tests.rs](../../crates/vision_ops/src/template/fft_tests.rs) 在既有 P1–P6 基础上新增 P7（奇数行数与奇数 `fft_len`，含 `45×27` / `44×25`）与 P8（同线程跨尺寸交替复用对比独立新线程，防串数据），`vision_ops --lib` 15/15 逐位通过。
- 变异自检（验证后还原）：将解包系数 `-0.5i` 改为 `+0.5i`，P3 立即捕获失败（`correlate` 因残差超限返回 `None`），P1 经残差兜底退回直接计算仍保持逐位一致。
- `vision_ops`、`bdsp_actions` 常规测试及 release `blink_replay`/`frame_cursor_wake` 全部 0 失败，`vision_ops` 改动文件 clippy 零告警。

---

## C. 密集候选锁帧前分块并行建列（提交 `6d424cf`）

### 前置量化（临时插桩，已移除）
在 `prepare_search` 分段计时 `bench_last_blink_to_input`：
- `dense`（20 万行，锁定中位 `222.6 ms`）：`scan` 56.9 ms（25.6%）、`search_result` 7.6 ms（3.4%）、展示行补齐 0.45 ms（0.2%）、**`CandidateColumns::from_rows` 建列 155.4 ms（69.8%）**，超过 30% 门槛。
- `sync`（20 万行，锁定中位 `422.8 ms`）：建列约 `187.8 ms`（44.4%）。

### 改动要点
- [rows.rs](../../crates/bdsp_ledger/src/rows.rs) 为 `CandidateColumns` 及底层列宏增加 `with_capacity` 预分配。
- `bdsp_automation` 接入工作区已锁定的 `rayon 1.12.0`（`Cargo.lock` 无版本变动），[search/mod.rs](../../crates/bdsp_automation/src/hunt/search/mod.rs) 新增 `build_candidate_columns`：按 8,192 行分块并行构造 `Candidate` 后按展示顺序写入列，并逐块释放 `StaticRow::matched_groups`（块大小从 16,384 调至 8,192，将 `dense` 临时堆增幅从 `+10.81%` 压至 `+5.23%`）。

### 前后对照（`bench_last_blink_to_input` & `bench_search_memory`，release）

| 场景 | 锁定中位前 → 后（ms） | 倍率 | 临时堆前 → 后（B） | 临时堆变化 | 释放残留 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `dense`（20 万帧，3 轮） | 222.6 → **131.9** | **1.69×** | 30,524,861 → 32,121,992 | **+5.23%**（≤ 10%） | 0 B |
| `sync`（双表 20 万帧） | 422.8 → **318.7** | **1.33×** | 36,751,596 → 38,318,371 | +4.26% | 0 B |
| `overflow`（320 万帧，实钟） | 874.4 → **758.8** | **1.15×** | 79,561,088 → 81,160,839 | +2.01% | 0 B |
| `sparse`（100 万帧） | 8.0 → **6.6** | 1.21× | 257,598 → 256,225 | −0.53% | 0 B |

`overflow` 实钟组首键余量中位从 `451.5 ms` 提升至 `567.1 ms`（+115.6 ms），跳过数不变。

### 等价证据与回归
- [search.rs](../../crates/bdsp_automation/src/hunt/tests/search.rs) 新增属性测试 `spec07_and_21_chunked_parallel_columns_match_sequential_from_rows`，覆盖 1、8,191、8,192、8,193、40,000 行（含同步与非同步混合来源），逐行核对与顺序 `from_rows` 完全相等且 `matched_groups` 全部释放。
- `bdsp_ledger`、`bdsp_automation`、`core_scenarios`、`bdsp_core_gateway` 常规测试 **386 通过、0 失败**（35 套件）。
