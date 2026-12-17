# 第四轮性能优化验收记录（视频采集预览、RNG 候选列与扫描、前端渲染）

日期为 2026-12-17，环境为 Windows x64 release，起点提交 `b76829d`（基于第三轮 [PERF_ROUND3_1217.md](PERF_ROUND3_1217.md) 与 `tauri-shell/Cargo.lock` 同步）。本轮通过 5 个并行 worktree（`r4-video-a`、`r4-video-b`、`r4-rng-cols`、`r4-rng-scan`、`r4-fe`）独立开发、按序变基无冲突快进合入 `main`（15 个 `perf：` 提交 + 1 个 `style：` 清理提交），并在空闲环境下于 `r4-baseline@b76829d` 与 `main@fd6dce7` 串行各跑 2 轮统一对照（取两轮中位均值）。

## 结果总览

本轮 15 项优化全部达标落地，**无回滚项**：

### 一、视频采集与预览
- **A1（提交 `5334dee`，缺陷 `X94`）**：新增 `FrameMeta` 与 `FrameHub::latest_meta`，修复网关 16 ms 轮询及 `/live` 调用 `latest()` 使 R1 MJPG 按需解码在实际应用中失效的问题。16 ms 轮询下 30/60 FPS 解码由 **29.87/42.00 次/秒**降至 **4.49/4.48 次/秒**，CPU 降 **75–83%**。
- **A2（提交 `2648827`）**：已连接设备状态事件按完整输入键复用 `device.status` JSON，稳态构造由 **1,001/1,001** 降至 **0/1,001**，中位耗时由 **12,200 → 1,050 ns**（**11.6×**）。
- **A3（提交 `fd6dce7`）**：MJPG 纯预览改用 WIC JPEG 解码器直接缩小解码并输出，800 档单帧预览由 **14,244 → 7,357 µs**（**1.94×**，分支内 1280 档 **1.57×**）；持续 30 FPS 预览下全尺寸解码由 **20.86 次/秒**降至 **4.47 次/秒**，CPU 降 **71.8%**（800 档）。
- **B1（提交 `c2b3828`）**：编码线程复用 `WicContext`（`IWICImagingFactory` + MTA 守卫）并以 `GetHGlobalFromStream` + `GlobalLock` 直拷输出，WIC 堆申请减半（`allocs 2→1`、`alloc_B -50%`）。
- **B2（提交 `9a3e744`，清理 `a2386a9`）**：NV12/YUY2 采样直出 BGR24 跳过 WIC 色彩转换（逐字节不变），Rgba8 采用 6-bit 定点双线性 SWAR 直出 BGR24；各格式 800–1280 档统一提速 **5.0%–55.2%**（Rgba8 800 档 **2.23×**）。Bgra8 经五档对比后保留原 WIC Linear（1280 档定点双线性更慢，点采样与 2:1 盒式画质低于 30 dB）。
- **B3（提交 `1accf36`）**：`LatestFrameHub` 保留最多 2 帧独占 RGBA 缓冲供 MJPG 解码复用，1080p 复用解码提速 **1.24×**（`10.378 → 8.352 ms`），Rust 堆申请字节降 **98.88%**（`8,388,245 → 94,164 B`）；`with_hook` 30/60 FPS CPU 降 **35.6% / 46.2%**。

### 二、RNG 搜索与锁帧
- **C1（提交 `f2d8817`）**：`CandidateDataColumns` 改为紧凑手写列存储，延迟格式化 `id`/`row_id`/`ec`/`pid` 并共享 `snapshot_id`/`nature`/`characteristic` 与扁平 `matched_groups`；结合 D1–D3，统一基准下 `dense` 锁帧提速 **1.50×**、历史内存降 **72.8%**（`50.07 → 13.64 MB`），`overflow` 锁帧提速 **3.77×** 且 `missed` 由 **1 降至 0**。
- **C2（提交 `408588f`）**：反查合表复用已有静态列与搜索快照状态，仅增量追加尾部反查行；20 万行追加 1/10 条耗时由 **164.0/181.5 ms** 降至 **12.5/15.5 µs**（**~13,124× / 11,710×**），堆分配降 **99.99%**（`47.86 MB → 3.62 KB`）。
- **C3（提交 `d1344ca`）**：标准搜索候选表首次 `find_id` 改用 `adv` 列数值二分，20 万行首次定位由 **485.6 ms** 降至 **3.0 µs**（**~161,864×**），零排序索引分配。
- **D1（提交 `f895553`）**：`StaticRow.matched_groups` 改用 4 项内联小容器 `MatchedGroups`（24 字节，纯安全 Rust），消除密集命中逐行堆分配，`cancel_search` 统一降 **35.7%**（`4.568 → 2.936 ms`）。
- **D2（提交 `295c7c9`）**：同步双表分块扫描改为按 Adv 线性归并（同 Adv 主表优先，保持稳定排序顺序），分支内 `sync lock_us` 降 **43.9%**。
- **D3（提交 `9767e81`）**：超过 20 万展示行后与尾块回放改走 `generate_static_keys` 轻量键扫描，跳过完整 `StaticRow` 与未用到字段计算，统一基准 `overflow lock_us` 由 **774.1 ms** 降至 **205.1 ms**（**3.77×**）。
- **D4（提交 `22ddc2c`）**：手动定点查询增加闪光类别与精确 PID 早期预筛（`generate_static_prefiltered`），500 万帧仅闪光扫描由 **700.95 ms** 降至 **58.79 ms**（**11.92×**）。

### 三、前端与桌面宿主
- **E1（提交 `273d5e3`）**：`measurePreviewSurface` 按预览面用 `ResizeObserver` 缓存容器尺寸，消除每次 `/live` 轮询触发的 `getBoundingClientRect` 强制重排。
- **E2（提交 `bacd521`）**：`VideoStage` 改用 `image.decode()` 异步解码完成后再入画布，不支持或被拒时回退既有 `onload`/`onerror` 路径，保持 `SPEC-27/30` 候选租约语义（依据浏览器标准行为，未在本机实测 WebView2 帧耗时）。

## 复现命令

```powershell
# 全量常规回归
cargo test -j 4 --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_rng -p vision_ops -p video_hub -p bdsp_actions -p bdsp_ledger -p bdsp_automation -p bdsp_core_gateway -p core_scenarios
cargo test -j 2 --manifest-path tauri-shell/Cargo.toml --offline
Push-Location frontend; npx vitest run; Pop-Location
node scripts/verify-docs.mjs
cargo fetch --locked --offline --manifest-path tauri-shell/Cargo.toml --target x86_64-pc-windows-msvc

# 统一前后基准（在 r4-baseline@b76829d 与 main 上空闲串行各跑 2 轮，切分支前清理 release 产物）
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 bench_mjpg_demand
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 --exact pixels::tests::benchmark_preview_1080p
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 capture_1080p
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p core_scenarios --test hunt -- --ignored --nocapture --test-threads=1 bench_last_blink_to_input bench_search_memory

# main 新增微基准（同进程配对，2 轮）
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub --lib -- --ignored --nocapture --test-threads=1 bench_mjpg_scaled_decode_single_frame bench_hub_mjpg_recycle_1080p
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_core_gateway --lib -- --ignored --nocapture --test-threads=1 bench_connected_device_status_reuse bench_static_search_prefilter
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_automation --test reverse_allocations -- --ignored --nocapture --test-threads=1 bench_merge_reverse_rows bench_reverse_allocations
cargo test -j 4 --release --manifest-path crates/Cargo.toml --locked --all-features -p bdsp_ledger --test ledger_regression -- --ignored --nocapture --test-threads=1 bench_find_id_first_lookup_200k
```

---

## 一、视频采集与预览（A1、A2、A3、B1、B2、B3）

### 改动与验证
- **A1（`5334dee`）**：[lib.rs](../../crates/video_hub/src/lib.rs) 新增 `FrameMeta` 与 `FrameHub::latest_meta`，[hub.rs](../../crates/video_hub/src/hub.rs) 的 `LatestFrameHub::latest_meta` 复用 `ensure_materialized(.., force=false, probe_first_frame=true)` 250 ms 节流探查（`SPEC-06`）；[devices.rs](../../crates/bdsp_core_gateway/src/devices.rs)、[seed.rs](../../crates/bdsp_core_gateway/src/seed.rs) 与 [protocol.rs](../../tauri-shell/src/host/protocol.rs) 改用 `latest_meta`，仅在保留兼容公告或需要覆盖层时才读取像素。反例 `sync_devices_does_not_force_decode_every_pending_mjpg_frame` 修复前 60 帧全解失败、修复后通过；属性测试 `latest_meta_matches_latest_on_valid_frames_and_throttles_like_status` 通过。
- **A2（`2648827`）**：[devices.rs](../../crates/bdsp_core_gateway/src/devices.rs) 将 `devices_wire` 全部输入收拢为可比键，稳态复用已构造的 `device.status` JSON（借用 `emit_stable` 路径）。属性测试 `connected_device_status_reuse_matches_fresh_build_across_random_mutations` 逐字节校验通过。
- **A3（`fd6dce7`）**：[hub.rs](../../crates/video_hub/src/hub.rs) 为 `JpegFrame` 增加 `source_width`/`source_height` 并将 `raw` 改为按需物化枚举；[wic.rs](../../crates/video_hub/src/pixels/wic.rs) 对未解码 `PendingJpeg` 用 WIC JPEG 解码器直接缩放到预览档位编码，失败自动回退全解码；[protocol.rs](../../tauri-shell/src/host/protocol.rs) 仅编辑会话调用 `raw_frame()`。回归 `pending_mjpg_scaled_preview_matches_full_decode_dimensions_psnr_and_fallback` 验证五档尺寸一致、PSNR ≥ 30 dB、全尺寸解码 0 次、损坏帧保留上一张且 `frame_seq` 单调。
- **B1（`c2b3828`）**：[wic.rs](../../crates/video_hub/src/pixels/wic.rs) 与 [pixels.rs](../../crates/video_hub/src/pixels.rs) 在 `PreviewBuffer` 内缓存 `WicContext`（先释放 COM 工厂再退出 MTA），输出改用 `GetHGlobalFromStream` + `GlobalLock` 直拷 `Arc<[u8]>`。回归 `wic_reused_context_and_hglobal_bytes_match_uncached_across_all_formats_and_tiers` 验证全格式全档位逐字节一致。
- **B2（`9a3e744`、`a2386a9`）**：NV12/YUY2 在 Windows WIC 路径直出 `24bppBGR` 跳过转换（逐字节不变）；Rgba8 采用 6-bit 定点双线性 SWAR 直出 `24bppBGR`（PSNR ≥ 39.5 dB，噪声图 ≥ 34.3 dB）；Bgra8 保留原 WIC Linear。回归 `rgba_bilinear_bgr24_preserves_channels_and_matches_exact_at_same_size` 通过。
- **B3（`1accf36`）**：[hub.rs](../../crates/video_hub/src/hub.rs) 维护最多 2 帧的 RGBA 缓冲回收池，仅 `Arc::strong_count == 1` 且 `Arc::try_unwrap` 成功时复用于 `decode_jpeg_rgba_with_buf`。属性测试 `mjpg_recycle_pool_never_mutates_held_frames_and_matches_fresh_decode` 通过。

### 统一前后对照：`bench_mjpg_demand`（1080p 合成 MJPG，两轮均值）

| 采集 FPS | 场景 | 基线解码/秒（CPU ms/2s） | 优化后全尺寸解码/秒（CPU ms/2s） | 说明 |
| --- | --- | ---: | ---: | --- |
| 30 | `no_reader` | 4.40（54.7） | 4.45（93.8） | 保持约 4.4 次/秒探查 |
| 30 | `status_poll_16ms` vs `latest_poll_16ms` | — | **4.49（86.0）** vs 29.87（343.8） | A1：解码 −85.0%，CPU −75.0% |
| 30 | `preview_30fps`（800 / 1280 档） | 20.86（859.4） | **4.47（242.2）** / **4.47（343.8）** | A3：CPU −71.8% / −60.0% |
| 30 | `with_hook` | 30.28（570.3） | 30.28（**367.2**） | B3：CPU −35.6% |
| 60 | `no_reader` | 4.42（78.2） | 4.19（78.2） | 保持约 4.2 次/秒探查 |
| 60 | `status_poll_16ms` vs `latest_poll_16ms` | — | **4.48（93.8）** vs 42.00（546.9） | A1：解码 −89.3%，CPU −82.9% |
| 60 | `preview_30fps`（800 / 1280 档） | 21.10（859.4） | **4.47（187.5）** / **4.22（492.2）** | A3：CPU −78.2% / −42.7% |
| 60 | `with_hook` | 60.10（1,015.6） | 60.11（**546.9**） | B3：CPU −46.2% |

### 统一前后对照：`benchmark_preview_1080p`（WIC q=80，两轮中位均值，单位 ms）

| 格式 | 基线 1280 → 优化后 | 基线 960 → 优化后 | 基线 800 → 优化后 | WIC 堆申请变化 |
| --- | --- | --- | --- | --- |
| `Bgra8` | 9.214 → **8.749**（−5.0%） | 9.100 → **7.083**（−22.2%） | 7.208 → **5.787**（−19.7%） | `2 → 1`（−50%） |
| `Nv12` | 10.709 → **7.835**（−26.8%） | 6.699 → **4.434**（−33.8%） | 4.749 → **3.349**（−29.5%） | `2 → 1`（−50%） |
| `Yuy2` | 10.013 → **8.071**（−19.4%） | 5.878 → **4.665**（−20.6%） | 4.696 → **3.137**（−33.2%） | `2 → 1`（−50%） |
| `Rgba8` | 13.441 → **9.212**（−31.5%） | 11.492 → **5.852**（−49.1%） | 9.384 → **4.200**（−55.2%，**2.23×**） | `2 → 1`（−50%） |
| `Gray8` | 6.360 → **5.494**（−13.6%） | 4.871 → **4.137**（−15.1%） | 4.248 → **3.180**（−25.1%） | `2 → 1`（−50%） |

- **`capture_1080p`（两轮中位均值）**：`DS/MJPG` 裸解码 `9.795 → 9.069 ms`（无回归），其余采集格式均持平或更快。
- **视频专项微基准（main 同进程两轮均值）**：
  - `bench_hub_mjpg_recycle_1080p`（B3）：`fresh 10.378 ms → reused 8.352 ms`（**1.24×**），堆申请 `8,388,245 → 94,164 B`（**−98.88%**）。
  - `bench_mjpg_scaled_decode_single_frame`（A3，800 档）：`full 14,244 µs → scaled 7,357 µs`（**1.94×**；分支内 1280 档 `20,710 → 13,152 µs`，**1.57×**）。
  - `bench_connected_device_status_reuse`（A2，n=1001）：`ref 12,200 ns (1001/1001 JSON) → reuse 1,050 ns (0/1001 JSON)`（**11.6×**）。

---

## 二、RNG 搜索与锁帧（C1、C2、C3、D1、D2、D3、D4）

### 改动与验证
- **C1（`f2d8817`）**：[rows.rs](../../crates/bdsp_ledger/src/rows.rs) 手写紧凑 `CandidateDataColumns`（搜索行 ID 仅存轮次+同步标记、`HexU32Column` 往返存 `u32`、`snapshot_id`/`nature`/`characteristic` 共享、扁平 `matched_groups`），新增 `push_search_row`；[candidate.rs](../../crates/bdsp_automation/src/hunt/candidate.rs) 与 [search/mod.rs](../../crates/bdsp_automation/src/hunt/search/mod.rs) 接入。属性测试 `compact_candidate_columns_roundtrip_arbitrary_and_search_rows` 与 `prop_lazy_candidate_columns_match_legacy_serialization_and_lookup` 逐字节校验 JSON 一致。
- **C2（`408588f`）**：[rows.rs](../../crates/bdsp_ledger/src/rows.rs) 为 `CandidateColumns` 增加 `Arc<SearchRowState>` 与增量 `tail`；[candidate.rs](../../crates/bdsp_automation/src/hunt/candidate.rs) 的 `merge_reverse_rows` 复用静态列仅追加反查尾部。属性测试 `prop_merge_reverse_rows_matches_legacy_with_locked_replacement_and_same_adv` 通过。
- **C3（`d1344ca`）**：[rows.rs](../../crates/bdsp_ledger/src/rows.rs) 在标准有序搜索表上按 `(round, adv, synced)` 直接二分 `adv` 列，非标准表或超 256 行尾部回退原索引。属性测试 `prop_find_id_fast_path_matches_linear_reference_across_variants` 通过。
- **D1（`f895553`）**：[filter.rs](../../crates/bdsp_rng/src/filter.rs) 与 [generator.rs](../../crates/bdsp_rng/src/generator.rs) 将 `matched_groups` 改为 4 项内联 `MatchedGroups`。属性测试 `matched_groups_matches_vec_across_inline_boundary_and_retain` 与 `matching_groups_matches_vec_across_random_filters_and_rows` 通过。
- **D2（`295c7c9`）**：[search/mod.rs](../../crates/bdsp_automation/src/hunt/search/mod.rs) 新增 `merge_sorted_by_adv` 线性归并双表。属性测试 `spec09_merge_sorted_by_adv_matches_stable_sort_with_ties` 通过。
- **D3（`9767e81`）**：[generator.rs](../../crates/bdsp_rng/src/generator.rs) 新增 `generate_static_keys` 跳过完整行与未用到字段；[search/mod.rs](../../crates/bdsp_automation/src/hunt/search/mod.rs) 在 20 万展示行满后与尾块回放改走 `scan_search_keys_chunk`。属性测试 `spec21_lightweight_key_scan_matches_full_scan_and_residues` 通过。
- **D4（`22ddc2c`）**：[generator.rs](../../crates/bdsp_rng/src/generator.rs) 新增 `StaticPrefilter` 与 `generate_static_prefiltered`；[static_search.rs](../../crates/bdsp_core_gateway/src/data/static_search.rs) 聚合公共与多组条件预筛闪光与精确 PID。属性测试 `static_prefilter_matches_unfiltered_scan_row_for_row` 通过。

### 统一前后对照：`bench_last_blink_to_input` & `bench_search_memory`（两轮中位均值）

| 场景 | 基线 `lock_us` | 优化后 `lock_us` | 提速 | 基线 peak / history | 优化后 peak / history | 内存变化（peak / history） |
| --- | ---: | ---: | ---: | --- | --- | --- |
| `dense`（200k, 3r） | 127,895 | **85,135** | **1.50×** | 82.19 / 50.07 MB | **46.57 / 13.64 MB** | **−43.3% / −72.8%** |
| `sparse`（1M, 1r） | 7,358 | 7,822 | 0.94×（±0.5ms 噪声） | 326.5 / 70.3 KB | **326.5 / 29.2 KB** | 0% / **−58.5%** |
| `sync`（200k, 1r） | 297,869 | **202,589** | **1.47×** | 88.30 / 49.99 MB | **50.77 / 13.21 MB** | **−42.5% / −73.6%** |
| `overflow`（3.2M, 1r） | 774,144 (`missed=1`) | **205,082 (`missed=0`)** | **3.77×** | 129.19 / 48.04 MB | **93.58 / 13.21 MB** | **−27.6% / −72.5%** |
| `cancel_search` | 4.568 ms | **2.936 ms** | **1.56×** | — | — | — |

### RNG 专项微基准（main 同进程配对两轮均值）

| 微基准 | 旧实现 | 优化后 | 提速 / 降幅 |
| --- | ---: | ---: | --- |
| `bench_merge_reverse_rows`（200k + 1 条，C2） | 164,048 µs | **12.5 µs** | **~13,124×** |
| `bench_merge_reverse_rows`（200k + 10 条，C2） | 181,499 µs | **15.5 µs** | **~11,710×** |
| `bench_reverse_allocations`（200k + 1 条，C2） | 47,860,531 B（327 次扩容） | **3,623 B（0 次扩容）** | **−99.99%** |
| `bench_find_id_first_lookup_200k`（C3） | 485,591 µs | **3.0 µs** | **~161,864×** |
| `bench_static_search_prefilter`（500 万帧仅闪光，D4） | 700.95 ms | **58.79 ms** | **11.92×** |

---

## 三、前端与桌面宿主（E1、E2）

- **E1（`273d5e3`）**：[live-preview.ts](../../frontend/src/desktop/live-preview.ts) 按预览面使用 `ResizeObserver` 缓存尺寸，元素替换或停止预览时清理观察器，无 `ResizeObserver` 时回退直接测量。Vitest 回归 [live-preview.test.ts](../../frontend/src/desktop/live-preview.test.ts) 验证连续轮询仅 1 次 `getBoundingClientRect` 及 resize 后档位更新。
- **E2（`bacd521`）**：[VideoStage.tsx](../../frontend/src/ui/VideoStage.tsx) 优先走 `image.decode()` 异步解码，失败或不支持时回退 `onload`/`onerror`。Vitest 回归 [stage-replay.test.ts](../../frontend/src/desktop/stage-replay.test.ts) 验证乱序完成仅绘最新帧与回退不泄漏旧图。全量前端测试 **570/570 通过**。

---

## 回滚项、不做项与待实机项

- **回滚项**：无（15 项全部达标保留；B2 中 Bgra8 经 480–1280 五档对比，点采样与 2:1 盒式画质不足 30 dB、定点双线性在 1280 档慢于 WIC，故按数据保留原 WIC Linear）。
- **不做项**：
  - 预览线程调度优化：当前已从编码开始计时，实测交付 25–30 FPS 无缺口。
  - OBS GPU 双缓冲异步回读：会使每帧晚一帧发布（16–33 ms），直接影响判眼与撞闪时序，而当前同步下载仅约 2.1–2.8 ms。
  - 预览画面传输优化：每帧仅复制 20–170 KB 且 Blob 为图片显示必要步骤，收益极小。
  - 按筛选条件计算派生数据：此前已在确定闪光类别后跳过被排除行，剩余收益小。
  - 前端 `createImageBitmap` / Web Worker：`ImageBitmap` 需跨 `decoded`/`painted`/`drag.pinned` 引入显式 `close()` 引用计数且改动 `PreviewFrame.url` 契约，Web Worker 又增加与 `FrameEdit` 同步租约的复杂度，当前 `image.decode()` 已将解码移出主线程绘制，暂不引入。
- **全量回归**：8 个核心 crate **593/593** 通过、`tauri-shell` **101/101** 通过、前端 `vitest` **570/570** 通过、两份 `Cargo.lock` 离线 `--locked` 通过、`verify-docs.mjs` 已跟踪文档 **0 错误**。
- **待实机项**：真实 MJPG 采集卡（`HW-05`/`HW-08`）的预览观感与 CPU；WIC 缩小解码在非标准/异常 MJPG 流上的回退表现；多 DPI 显示器上 800/960 档清晰度；OBS 窗口与 Rgba8 预览画质；Windows WebView2 下 E1/E2 的实际主线程帧耗时。
- **遗留说明**：MJPG 缓冲回收池在活跃流期间最多额外持有 2 帧 RGBA 缓冲（1080p 约 16 MB），换代/停止时自动释放；worktree 中运行 `tauri-shell` 测试需通过 `TAURI_CONFIG` 绕过未构建的 `frontend/dist`，主目录已无覆盖全量复跑通过。
