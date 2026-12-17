# V5b 新帧唤醒与判闪验证记录

日期为 2026-12-16。候选工作树基于 `be2a329e53be10d570756ccb658ea3ac13a3c00c`，验证时存在未提交改动。Windows x64 release 与 debug 测试均通过已放行的 `bdsp-win-check` 入口执行。

## 范围

- M0 修复下载后窗口状态复查，并保留 `WindowClosed`、`WindowMinimized` 原始错误。
- M1 合并发布、换代、硬故障、取消和首段动态期限唤醒，保留 10 ms 安全复查与独立跳帧计数。
- M2 以 `FrameHub::on_publish` 提供可选通用发布钩子。眼睛判闪使用固定 8 槽环，按帧序严格递增消费，旧实现和无钩子测试桩继续使用 `FrameCursor`。
- M3 在每轮首个控制器输入前和手动判闪校准期限创建前预热 DetRec。阶段内相同代、来源、区域和像素的未命中只推理一次。

## 回放与前后对照

眼睛回放覆盖 NV12、YUY2、MJPG（JPEG 解码入口）、BGRA 四种格式，30/60 FPS，停顿 0/20/50/100/200 ms，单闭眼 33/17 次。固定 8 槽环在全部 40 组组合中保持零重复。30 FPS 的 50/100/200 ms 停顿和 60 FPS 的 20/50/100 ms 停顿均完整召回，60 FPS、200 ms 组因 8 槽容量出现环溢出，召回与单槽参照相同且没有额外重复。单槽轮询在 50 ms 及以上停顿出现跳帧和漏判，环路径在容量足够的组合中保持完整召回。

| 项目 | 单槽轮询 | V5b 环或事件等待 |
| --- | ---: | ---: |
| 常规 250×128、30 FPS、NV12 端到端 p95 | 31.958 ms | 7.495 ms |
| 常规 250×128、60 FPS、NV12 端到端 p95 | 32.125 ms | 7.188 ms |
| 384×216、30 FPS、NV12 端到端 p95 | 83.037 ms | 69.694 ms |
| 384×216、60 FPS、NV12 端到端 p95 | 71.560 ms | 59.235 ms |
| 250×128 入环 p95 | 58.8 µs | 事件环固定容量 |
| 250×128 入环 p99 | 66.6 µs | 事件环固定容量 |
| 384×216 入环 p95 | 93.6 µs | 事件环固定容量 |

`cursor_wake` 的 250×128 NV12 组发布到游标 p95 为 0.016 ms，30 FPS 端到端 p95 为 7.495 ms。`source_poll` 同组发布到游标 p95 为 9.488 ms，端到端 p95 为 31.958 ms。真实采集卡、窗口下载和 GPU 调度仍需实机复测。

OCR release 对照中，DirectML 首次 DetRec 推理约 115.632 ms，预热后同进程热态 DetRec 中位约 17.937 ms（280×144）和 66.251 ms（1920×1080）。CPU 路径同样完成预热并保留 DirectML 失败转 CPU。

## 验证命令

```text
/home/xy/.config/herdr-core/bin/bdsp-win-check test video_hub bdsp_actions bdsp_automation bdsp_core_gateway
/home/xy/.config/herdr-core/bin/bdsp-win-check test vision_ops bdsp_core_gateway
/home/xy/.config/herdr-core/bin/bdsp-win-check bench bdsp_actions
/home/xy/.config/herdr-core/bin/bdsp-win-check fmt <本次改动的 Rust 文件>
node scripts/verify-docs.mjs
```

定向测试结果为 378/0/22、152/0/14、136/0/5。新增非虚拟时钟积压超时回归包含在 `spec18_23_blink`，断言超时后不发送 L。release 基准包含 12 个测试套件，5 个通过，0 个失败，判闪环矩阵和入环基准均通过。实机待确认项目为 HW-05、HW-08、HW-09、HW-12。

## 追踪

- X90 已登记在[缺陷登记](../DEFECT_REGISTER.md)并完成离线关闭。
- 行为契约追踪见[行为规格第 9 节](../BEHAVIOR_SPEC.md#9-落地追踪总表)。
- 性能历史与候选状态见[视频性能验证](VIDEO_PERF_VALIDATION.md)。

## 12-17 修复复验

- F1 预热错误映射改为保留运行取消、设备故障和最新轮次参数错误。F2 保留已按期限接纳的末帧，仅在发送保活前复核期限与视频状态。
- F5 比较 `advance_signal` 返回的当前毫秒与等待目标。F6 用 `peek_ms` 计算空读剩余预算，并用调用次数回归锁定读钟副作用。
- F7 保持眼睛环 FIFO，区域错误不清空更早有效项。F8 在缓存对话识别入口和实际识别前检查取消。F9 不改：构造阶段区域错误发生在任何采样之前，现有契约要求此路径不发任何事件，见 X93k。F10 透传 OCR 取消 token。
- F11 删除全仓无调用的钩子偏好和动作时钟虚拟开关，并合并只切换无效开关的重复积压超时测试。
- F3 与 F4 分别和 `be2a329e53be10d570756ccb658ea3ac13a3c00c` 对照。两项行为在基线已存在，当前自动化注入 sleeper 路径没有能独立构造的最小反例，因此按派单要求不改。

本轮定向结果为 `bdsp_automation` 137/0/5、合成网关模板回归 20/20、`vision_ops` 1/0/0、缓存取消回归 1/0/0、空读调用次数回归 1/0/0、判闪环 FIFO 回归 1/0/0。测试套件中的忽略项均为既有基准测试。
