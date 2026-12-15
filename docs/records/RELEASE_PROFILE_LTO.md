# Release 链接期优化评估

结论：不启用。`crates/Cargo.toml` 和 `tauri-shell/Cargo.toml` 的 `[profile.release]` 保持 Cargo 默认值，即不开跨 crate LTO，`codegen-units` 为 16。

## 方法

开发机为 Windows x64。对照组基于 `7aec2b35`，使用默认 release 配置。实验组基于 `31eda458`，在工作区清单中临时加入 `lto = "fat"` 和 `codegen-units = 1`。两次提交之间只改动了原始帧缓冲，`vision_ops` 和 `bdsp_rng` 的源码相同。两组运行同一条命令：

```powershell
cargo test --release --manifest-path crates/Cargo.toml --locked --all-features -p vision_ops -p bdsp_rng -- --ignored --nocapture --test-threads=1 bench
```

## 结果

下表列出生产实现的中位数，取自同一台机器上的单次运行。

| 基准 | 默认 | fat LTO | 变化 |
| --- | ---: | ---: | ---: |
| NCC 250×128 / 156×63 | 4.165 ms | 4.083 ms | −2.0% |
| NCC 384×216 / 156×63 | 23.482 ms | 23.128 ms | −1.5% |
| 灰度积分图 250×128 | 28.5 µs | 23.2 µs | −18.6% |
| NV12 裁剪转灰度 250×128 | 58.4 µs | 52.8 µs | −9.6% |
| 20 眨噪声校正，晚命中 | 24.554 ms | 24.428 ms | −0.5% |
| 20 眨噪声校正，落空 | 27.309 ms | 27.220 ms | −0.3% |
| 静态预筛 1,000 万帧 | 32.637 ms | 31.319 ms | −4.0% |
| 静态生成 1,000 万帧 | 7.545 ms | 7.813 ms | +3.6% |
| TID 100 万帧 | 5.783 ms | 9.248 ms | +59.9% |
| 常规模式提示窗落空后回退 | 3.554 ms | 1.679 ms | −52.8% |

## 判断

- 判眼耗时主要来自 NCC。NCC 只快了约 2%，每帧节省不到 0.1 ms。积分图和裁剪的提升比例较大，但单次耗时只有几十微秒，对每帧总耗时的影响很小。
- RNG 搜索项有快有慢，变化方向不一致。TID 依赖 Rayon 并行，两次运行的最大值都在 15 ms 以上，因此它的中位数变化不能算作 LTO 的影响。常规模式回退一项变快，但它测的是提示窗落空、一直搜到闭区间末端的情形，不属于常规路径。
- 只编译这两个 crate 的 release 测试就需要 1 分 57 秒。正式安装包还要链接 Tauri 和 WebView2 依赖，启用 fat LTO 会延长每次打包，收益抵不过这项成本。
- 本轮的提速来自算法和数据路径的修改，详见[视频链路验证](VIDEO_PERF_VALIDATION.md)和[定点与 TID 验收](CORE_PERF_OPTIMIZATION.md)。如果以后要重新评估，先用上面的命令重跑对照组，再改配置。
