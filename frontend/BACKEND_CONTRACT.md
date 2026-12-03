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

## 5a. 自动定点目标：一种宝可梦 + 多组条件

`hunt` 配置里的目标是 `HuntTarget { species, groups: TargetFilter[] }`：一次任务只针对一种宝可梦，`groups` 至少 1 组。

- **组内 AND，组间 OR**：组内所有已填写的字段必须同时满足，未填写的字段表示不限；候选只要满足任意一组就算命中。
- 字段：`shiny`（`any/star/square/either`）、`natures[]`、`characteristics[]`（个性）、`ivMin/ivMax`（个体值 IV，0–31）、`statMin/statMax`（实际能力值，1–999，`null` 表示该项不限）、`height`/`weight`（0–255，闭区间）。六项数组的顺序固定为 HP / 攻击 / 防御 / 特攻 / 特防 / 速度。
- 实际能力值按目标等级、努力值 0 和性格修正计算（与「个体值计算」一致）。前端用同一公式显示提示，但**是否命中以后端判断为准**。
- `Candidate.matchedGroups`：候选命中的组序号（从 0 开始）。运行页和记录页据此标出「命中第 n 组」。
- `round.started.summary.frozen.target`（`RoundFrozen.target`）：本轮开始时冻结的目标。运行中修改条件只影响下一轮。
- TID 目标池仍是多个 Display TID，不受影响。

## 5b. Seed 配置的新增、编辑和眼睛画布

| 操作 | 约定 |
| --- | --- |
| `config.listSeed` | 返回完整列表。手动测种、定点、TID 选择器共用这一份 |
| `SeedConfig` 新字段 | `onePkNpc`（1 PK NPC 校正）、`templateUrl`（已保存模板的原始像素缩略图）、`templateSize`、`locked[]`（不可编辑的字段：`template`/`npc`/`advanced`/`onePkNpc`）、`lockedReason`（显示给玩家的锁定原因）。锁定字段**也要返回实际值**，前端以只读方式展示 |
| `config.saveSeed { config, mode, templateDraftId?, copyTemplateFrom? }` | `create`：`config.id` 是新文件名，已存在时报错，前端会提示玩家改名；`update`：覆盖同名文件。后端忽略 `locked` 中的字段。模板优先级：`templateDraftId` ＞ `copyTemplateFrom`（新建时复制起点配置的模板）＞ 原有模板。返回保存后的配置，前端会自动选中它 |
| `config.captureTemplate { configId, rect, frameId }` | 从 `frameId` 那一帧的**原始画面**截取 `rect`（源像素），返回 `TemplateDraft { draftId, frameId, rect, url }`，不改动任何已保存配置。前端在玩家进入画布时定格当前帧，截取时引用它，所以后端需要**短时间保留最近若干帧**（建议至少 30 秒或 60 帧）；帧已过期时返回错误，前端会提示「换最新帧」 |
| `config.previewRoi` | `{ configId, roi, threshold, templateDraftId? }`：编辑期临时套用草稿（不落盘），之后 overlay 按草稿出分；`{ clear: true }`：结束编辑或取消，恢复当前生效配置 |
| overlay | `matchScore`（**没有有效分数时省略**，不要发 0。前端会显示「待匹配」）、`threshold`（实际使用的阈值）、`matchAt`、`matchRoi`、`matchConfigId`、`matchPreview`（是否来自草稿）、`matchReason`（没有分数的原因，例如「ROI 比模板小」）。分数确实为 0 时照常发送 0 |

御三家专用配置建议设置 `locked: ['template','npc','advanced','onePkNpc']`，只开放 ROI 和阈值。固定时序参数在采集时临时套用，不写回文件。

监看栏的宽度、收起状态保存在浏览器 localStorage，不依赖后端。

## 6. 需要后端新增的能力

现有资料里没有下面这些数据，但新界面需要它们：

| 能力 | 用途 | 需要提供 |
| --- | --- | --- |
| `config.previewRoi` + overlay 匹配字段 | 玩家在配置草稿或眼睛画布中调整 ROI、阈值或模板时，立即看到分数和「实际匹配到哪里」的细框 | 见 5b 节：不落盘地临时套用草稿，持续回传分数、匹配位置（源像素）和无分数原因 |
| `config.captureTemplate` + 帧缓存 | 模板取自玩家框选那一帧的原始像素 | 见 5b 节 |
| `config.saveSeed` 的 create/update、`locked`/`lockedReason` | 新增配置、按类型锁定字段并说明原因 | 见 5b 节 |
| `Candidate.matchedGroups`、`RoundFrozen.target` | 标出候选命中了哪组条件，以及本轮冻结的目标 | 见 5a 节 |
| 结构化停机报告 | 停机后直接看到原因、证据对比和相关候选 | 第 2 节中的 `StopReport` |
| 日志带 `runId`/`round` | 「本轮日志」精确过滤 | 运行期间产生的日志打上标记 |
| `progress.triggerAdv/etaMs` | 任何页面的顶部信标和 Adv 轴都能区分当前 Adv、触发帧和目标 Adv | 第 3 节 |
| `timeline` 事件 | 本轮经过，含同轮重新搜索、校正、重测 | 每个关键节点发一条 |
| `target.locked { researched }` | 区分首次锁定和重新搜索后锁定 | 锁定或重新锁定时发送 |
| `delay.estimate` | 显示本轮冻结值和下轮预计 | 第 3 节 |
| `naming.result` | 取名脚本执行完毕后显示确认结果：目标 TID、触发 Adv、实际 Adv | 脚本执行完毕时发送 |
| `static.progress` + 分页 / 排序 / 前缀查找 / `static.export` | 百万帧离线生成时不卡界面；导出**完整**结果而不是当前页 | 后台任务 `jobId` 和服务端分页 |
| `script.recorded` | 录制时实时追加命令 | 每条命令推送一次 |
