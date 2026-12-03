# 后端对接说明

前端只依赖一个接口（定义见 [`src/contract/types.ts`](./src/contract/types.ts)，**类型即规格**）：

```ts
interface Backend {
  request<K extends keyof Commands>(cmd: K, payload): Promise<result>; // 前端 → 后端：操作
  subscribe(listener: (e: BackendEvent) => void): () => void;          // 后端 → 前端：事件流
}
```

接入只需要实现这个接口，替换 [`src/App.tsx`](./src/App.tsx) 第 14 行的 `new SampleBackend()`（唯一接入点）。传输方式由后端决定，例如 WebSocket、pywebview/Qt WebChannel 桥或本地 HTTP+SSE。后端发送 `hello { sample: false }` 后，「样例数据」徽章和场景菜单会消失。`window.__backend` 和 `window.__store` 只用于验收脚本，正式构建时可以移除。

## 1. 基本原则

- **业务结果以后端事件为准。** 前端只做两件本地的事：倒计时插值和停止中的过渡显示。已停止、已取名、候选、Seed、Adv 都要以后端事件为准。
- **停止流程：** 前端发 `task.stop { runId }` 后，立即显示「正在停止」。后端可以先回 `run.stopping`；只有收到 `run.stopped { report }`，前端才显示「已停止」和停机报告。
- **多个窗口共享同一份状态：** 主窗口和独立预览窗口（`#/preview`）订阅同一个事件流。玩家切换页面时任务状态不受影响，因为状态由事件流驱动，与页面无关。

## 2. 任务、轮次和停机

| 标识 | 规则 |
| --- | --- |
| `runId` | 一次「开始」到停止为一个运行，由后端生成，例如 `R3M9A` |
| `round` | 运行内的轮次，从 1 开始 |
| `Candidate.id` | 在运行内唯一，建议使用 `${round}:${adv}` |

所有运行事件（`phase`、`progress`、`timeline`、`target.locked`、`naming.result`、`run.stopped`）以及**属于运行的日志条目**都要带 `runId` 和 `round`。

**停机报告 `StopReport`** 包含 `runId`、`round`、`phase`（停在哪个阶段）、`code`（原因类型）、`title`/`detail`（中文说明）、`evidence[]`、`candidateIds[]` 和 `suggestions[]`。

- `evidence[].compare = { measured, threshold, unit, higherMeans }`：前端据此画出对比条，例如「判闪间隔 4.71 秒，阈值 5 秒，超过阈值判为出闪」。
- `candidateIds`：与停机相关的候选。以反查保护为例，这里放唯一匹配的那个星闪或方闪个体。
- 前端用 `records.candidates { runId, round, offset, limit }` 取本轮候选快照，并按 id 定位高亮。用 `logs.query { runId, round }` 取**只属于本轮**的日志。后端需要保存每轮的候选快照，至少保留到对应记录被删除。
- 已定义的 `code`：`user`、`completed`、`shinyFound`、`reverseGuard`、`sameSeedNoCandidate`、`starterUnknown`、`starterShiny`、`deviceLost`、`scriptError`、`missedTrigger`。

## 3. 进度和时间

`progress` 事件（建议每 0.5–1 秒发送一次，阶段变化时立即发送）：

| 字段 | 含义 |
| --- | --- |
| `currentAdv` | 后端测得或推算的当前 RNG 推进数 |
| `targetAdv` | 本轮锁定候选的 Adv |
| `triggerAdv` | 触发帧，即运行撞闪或取名脚本的时刻。定点：`targetAdv − delay − _闪帧`；TID：`targetAdv − delay` |
| `etaMs` | 采样时刻 `at` 距触发帧的预计剩余毫秒，由后端按活帧模型计算 |
| `baseAdv` | 本轮起点 Adv（Adv 轴起点「开始等待」由前端记录为锁定目标后收到的第一个 `currentAdv`） |

前端在两次采样之间只按 `etaMs − (now − at)` 插值倒计时，**不推算 Adv**。

**delay 冻结：** `round.started.summary.frozen` 给出本轮冻结的 `delay`、策略和 `_闪帧`，本轮内不应变化。新样本、改策略或划除样本后，用 `delay.estimate { species, nextEstimate, reason }` 更新「下轮预计」。

## 4. 视频和坐标（框选精度依赖此约定）

- 每个 `frame` 都必须带 `sourceWidth`/`sourceHeight`，即采集卡输出的原始分辨率，例如 1920×1080。预览图可以缩小或压缩，**分辨率只影响清晰度，不参与坐标换算**。
- 所有 ROI、OCR 区域和模板区域都是**源画面整数像素**：原点在左上，`x+w ≤ sourceWidth`，`y+h ≤ sourceHeight`；矩形包含首尾像素，宽度为 w 个像素。
- 前端负责缩放、平移和窗口尺寸变化下的坐标换算，发给后端的始终是源像素坐标。验收已覆盖 1150×900 → 854×480 缩放后 ROI 源坐标不变，以及控制点拖动和方向键 1px 微调。

## 5. 启动前检查 preflight

`hunt.preflight` / `tid.preflight` 返回 `PreflightItem[]`；配置变化后也可以主动推送 `preflight` 事件。每一项需要说明：

- `required`：**按当前起点和循环方式**是否必需。例如从测种脚本开始需要测种脚本，从校正开始需要已有 Seed。
- `status`：`ok`、`missing` 或 `warn`。`why` 写给玩家看，说明为什么需要这一项。
- `fix`：补齐动作，例如 `pickScript { slot }`、`connectVideo`、`editSeedConfig`、`openOcr`、`enterSeed`。前端会据此显示「补齐」按钮，并就地打开对应的选择器或面板。

前端以必需且缺失的项判断能否启动；只缺 1 项时显示「还差 1 项：xxx」。

## 6. 需要后端新增的能力

现有资料里没有下面这些数据，但新界面需要它们：

| 能力 | 用途 | 需要提供 |
| --- | --- | --- |
| `config.previewRoi` + `overlay.matchScore/matchAt/threshold` | 玩家拖动 ROI 或阈值时立即看到分数，以及「实际匹配到哪里」的细框 | 不落盘地临时应用 ROI 和阈值；在 overlay 中持续回传最佳匹配分数和匹配位置（源像素坐标） |
| 结构化停机报告 | 停机后直接看到原因、证据对比和相关候选 | 第 2 节中的 `StopReport` |
| 日志带 `runId`/`round` | 「本轮日志」精确过滤 | 运行期间产生的日志打上标记 |
| `progress.triggerAdv/etaMs` | 任何页面的顶部信标和 Adv 轴都能区分当前 Adv、触发帧和目标 Adv | 第 3 节 |
| `timeline` 事件 | 本轮经过，含同轮重新搜索、校正、重测 | 每个关键节点发一条 |
| `target.locked { researched }` | 区分首次锁定和重新搜索后锁定 | 锁定或重新锁定时发送 |
| `delay.estimate` | 显示本轮冻结值和下轮预计 | 第 3 节 |
| `naming.result` | 取名脚本执行完毕后显示确认结果：目标 TID、触发 Adv、实际 Adv | 脚本执行完毕时发送 |
| `static.progress` + 分页 / 排序 / 前缀查找 / `static.export` | 百万帧离线生成时不卡界面；导出**完整**结果而不是当前页 | 后台任务 `jobId` 和服务端分页 |
| `script.recorded` | 录制时实时追加命令 | 每条命令推送一次 |
