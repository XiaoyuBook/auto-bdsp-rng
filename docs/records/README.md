# 历史记录

这里保存已结束的验收、审计、实施计划和开发提示词，供追溯当时的依据和结论。这些文件不是现行依据：玩家行为以[行为规格](../BEHAVIOR_SPEC.md)为准，缺陷状态以[缺陷登记](../DEFECT_REGISTER.md)为准，实机复测安排以[实机记录](../HARDWARE_VALIDATION.md)为准。

一份记录对应的工作结束后即冻结，之后只允许修复失效链接。新一轮验收新建一份记录，不改旧文。

| 记录 | 内容 |
| --- | --- |
| [AUTOMATION_PARITY_AUDIT.md](AUTOMATION_PARITY_AUDIT.md) | 12-08 自动定点与自动 TID 对照原版的行为审计 |
| [REFACTOR_PLAN.md](REFACTOR_PLAN.md) | 12-12 主线精简与重构方案及十项决定 |
| [ROUND3_VALIDATION.md](ROUND3_VALIDATION.md) | 12-13 第三轮独立验收 |
| [ROUND4_VALIDATION.md](ROUND4_VALIDATION.md) | 12-14 第四轮专项修复与验收 |
| [STABILITY_VALIDATION.md](STABILITY_VALIDATION.md) | 12-15 稳定性专项离线验收 |
| [CORE_PERF_BASELINE.md](CORE_PERF_BASELINE.md) | 12-16 定点、TID 与轮间写盘性能基线 |
| [CORE_PERF_OPTIMIZATION.md](CORE_PERF_OPTIMIZATION.md) | 12-16 定点、TID、样本追加与会话日志性能验收 |
| [HOST_PERF_BASELINE.md](HOST_PERF_BASELINE.md) | 12-16 Windows 宿主性能基线 |
| [HOST_PERF_RESULTS.md](HOST_PERF_RESULTS.md) | 12-16 Windows 宿主性能补测与优化 |
| [VIDEO_PERF_BASELINE.md](VIDEO_PERF_BASELINE.md) | 12-16 视频采集、预览与判眼性能基线 |
| [VIDEO_PERF_VALIDATION.md](VIDEO_PERF_VALIDATION.md) | 12-16 视频链路性能验证 |
| [VIDEO_FRAME_SHARING.md](VIDEO_FRAME_SHARING.md) | 12-16 原始帧缓冲共享验证 |
| [FRAME_RETENTION.md](FRAME_RETENTION.md) | 12-16 原始帧保留、画布引用与独立预览生命周期验收 |
| [V5B_VALIDATION.md](V5B_VALIDATION.md) | 12-16 V5b 新帧唤醒、判闪环与 OCR 预热验证 |
| [RELEASE_PROFILE_LTO.md](RELEASE_PROFILE_LTO.md) | 12-16 Release 链接期优化评估，结论为不启用 |
| [NCC_FFT_PERF.md](NCC_FFT_PERF.md) | 12-17 NCC 精确 FFT 点积与模板频谱缓存 |
| [PERF_ROUND2_1217.md](PERF_ROUND2_1217.md) | 12-17 第二轮性能优化（MJPG 直接解码、实数打包 FFT、密集候选分块建列） |
| [PERF_ROUND3_1217.md](PERF_ROUND3_1217.md) | 12-17 第三轮性能优化（20 眨并行、预览按档位编码、MJPG 按需解码） |
| [PERF_ROUND4_1217.md](PERF_ROUND4_1217.md) | 12-17 第四轮性能优化（帧元数据接口、WIC 缩小解码与复用、候选列延迟格式化、轻量扫描与预筛、前端缓存与异步解码） |
| [FRLG_INTEGRATION_PLAN.md](FRLG_INTEGRATION_PLAN.md) | 12-18 火红叶绿接入计划与第一步纯计算库 |
| [FRLG_PARITY_REVIEW.md](FRLG_PARITY_REVIEW.md) | 12-19 火红叶绿双基线评审、13 项返工清单与离线复验 |
| [RUST_TAURI_OVERNIGHT_PROMPT.md](RUST_TAURI_OVERNIGHT_PROMPT.md) | Tauri 迁移早期的夜间开发指令 |
