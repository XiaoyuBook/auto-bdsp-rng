# 后端对接说明

前端只依赖一个接口（定义见 [`src/contract/types.ts`](./src/contract/types.ts)，**类型即规格**）：

```ts
interface Backend {
  request<K extends keyof Commands>(cmd: K, payload): Promise<result>; // 前端 → 后端：操作
  subscribe(listener: (e: BackendEvent) => void): () => void;          // 后端 → 前端：事件流
}
```

[`src/App.tsx`](./src/App.tsx) 在 Tauri v2 中通过 `window.__TAURI_INTERNALS__` 发送命令，并通过 Tauri 事件接口订阅更新。Vite 开发服务器在普通浏览器中加载样例后端。`hello { sample: false }` 隐藏样例徽章和场景菜单，`hello.runtimeError` 可报告运行时启动失败。验收脚本的 `window.__backend` 和 `window.__store` 只在浏览器样例中提供。构建与验收命令见 [前端说明](./README.md#启动)。

桌面入口支持离线定点查询、个体值计算、视频和伊机控、脚本、手动测种与校正、Seed 配置、OCR、自动定点、御三家、自动 TID 与轮次记录。离线数值查询无需连接设备。自动流程启动前会检查与起点和任务相关的视频、伊机控、脚本和 OCR 区域。定点配置与定点查询使用当前玩家存档的版本（`BD`/`SP`）与 16 位 TID/SID，配置缺档案时取 `BD / 12345 / 54321`。自动 TID 在取名后由玩家核对结果。

- 桌面将条件组应用于原生定点行，保留命中的所有组。自动定点最多展示 20 万条，展示外的候选仍参与锁定。`search.snapshot` 的 `rawCount` 为完整窗口命中的原始行数，`reachableCount` 为发布前按最新时钟、已错过帧及换队首能力筛选后的可达数。启用同步时按来源、PID 和 EC 去重。同批顺延更新行状态与锁定，沿用原 `snapshotId`。每轮冻结 delay，唯一反查匹配为星闪或方闪时结束整个任务。反查保护保留当前游戏画面，并将该候选附在停机记录上。
- 自动 TID 使用原生 64 次眨眼测种，按六位 Display TID 匹配最早的 Adv。取名在 `targetAdv − delay` 触发，错过后记录原因并执行所选循环策略。搜索范围最高 1,000,000,000 帧。取名后结果为 `done`，保留现场供玩家人工核对（SPEC-22、SPEC-24）。
- 窗口重载会恢复当前任务和最近轮次。记录与日志缓存在桌面会话内，可按运行和轮次查询并导出日志。
- `logs.settings {}` 返回 `autoSave` 和日志目录。首次运行或缺少 `logs.json` 时 `autoSave` 默认为 `true`，会话日志按 JSONL 保存全部 `debug`、`info`、`warn`、`error` 等级及 context。玩家显式保存 `false` 后保持关闭，设置文件损坏或读取失败时保持关闭并返回 `error`，不会覆盖原文件。

- `static.generate` 返回 `jobId`，扫描范围包含首尾，因此 `extraAdv = 0` 仍扫描一帧。Offset 只作用于 RNG 起点。公共 `filter` 使用 AND，额外 `groups` 非空时还需命中至少一组。
- `static.progress` 在终态发出 `done`，可用 `error` 或 `cancelled` 区分失败和主动取消。`static.page` 对完成任务进行全量排序、分页与前缀定位。结果上限为 500 万条，超过上限会返回失败终态。
- `static.export` 通过系统保存框导出该任务按 Adv 排序的全部结果。取消返回 `{ cancelled: true }`。导出写入完成后才替换目标文件。

## Tauri 宿主适配

- `request(command, payload)` 映射为 `host_request { command, payload }`。独立预览使用 `preview.open {}`。浮窗走原有 `controller.*Gamepad`、`pad.move` / `pad.resetPosition`，位置变化以相对拖动起点的屏幕像素为单位。
- 先注册 `backend-event` 并缓冲，再调用 `host_snapshot`。快照 `{ sessionEpoch, watermarks, cursors, snapshot }` 的 `snapshot` 可为按因果顺序排列的 `BackendEvent[]` 或 `{ events: BackendEvent[] }`，早期版本也可在顶层给 `events`。7 个切片分别为 `devices`、`controller`、`activity`、`capture`、`script`、`run`、`prefs`。`sessionEpoch` 换代时清除旧读模型并重放快照。
- 网关增量 `{ sessionEpoch, slice?, sliceSeq?, stream?, cursor?, gap?, event }` 按同代同切片的 `BigInt` 水位去重。`log`、`timeline`、`recorded` 独立走追加游标，`stream` 缺省时由 `event.type` 推断。日志游标发生 `LogGap` 时携带 `gap` 和 `log.reset { entries }` 替换日志窗口，也可把第一个新条目作为 `log` 并随后续传。原生宿主的键盘状态和浮窗关闭可直发 `BackendEvent`。
- 首批五切片结构 [`core-contract.ts`](./src/contract/generated/core-contract.ts) 仍可读取基础视频、控制器输出和脚本状态。该格式的 Rust 生成方式见 [契约生成与校验](../crates/README.md#重新生成-typescript-契约)。
- Tauri 主窗页面、控件焦点和弹窗都沿用玩家选定的键盘模式。旧主窗命令 `controller.setTypingInInput` 兼容原载荷，不切换模式。`host_input { command: 'cancel', payload: {} }` 用于指针取消和异常丢失指针捕获。`host_input { command: 'padKeydown', payload: { shortcut } }` 仅供主窗和浮窗报告两种验收按键的到达，宿主在手柄会话中累计计数。Tauri 游戏键由原生钩子发送。
- 视频路径为 `http://bdsp-preview.localhost/live/<generation>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 和 `draft/<draftId>`。模板和画面可使用宿主显式给出的地址。实时画布和原图的对应规则见第 4 节。
- Seed 配置只锁定 `locked` 列出的字段。Tauri 御三家允许玩家截取模板。`needsTemplateCapture` 表示尚缺模板，UI 提示截取睁眼画面并保存。
- 主窗为无边框窗口，顶栏自绘最小化、最大化和关闭。`window.minimize`、`window.toggleMaximize`、`window.startDragging`、`window.close`、`window.state` 均为 `{}` → `{ maximized }`，只允许主窗调用，独立预览和手柄浮窗返回 `WINDOW_FORBIDDEN`。`window.close` 与系统关闭按钮一致，仍走排空退出。排空失败后，主窗再次请求关闭可确认归中失败或重试刷盘，硬件请求继续关闭。排空或安装正在进行时仍拒绝重入。浏览器样例不显示这些按钮，也不发送这些请求。


## 1. 基本原则

- **业务结果以后端事件为准。** 前端只做两件本地的事：倒计时插值和停止中的过渡显示。已停止、已取名、候选、Seed、Adv 都要以后端事件为准。
- **停止流程：** 前端发 `task.stop { runId }` 后，立即显示「正在停止」。等待确认时继续接收同一任务的启动事件和本轮进度，停止按钮保持锁定。若请求失败，按最新事件恢复「取消准备」或「停止」并显示错误。收到 `run.stopping`、`run.releasing`、`run.stopped` 或更换任务、会话后，旧请求的失败回执无效。只有 `run.stopped { report }` 才能显示「已停止」和停机报告。
- **多个窗口共享同一份状态：** 主窗口和独立预览窗口（`#/preview`）订阅同一个事件流。玩家切换页面时任务状态不受影响，因为状态由事件流驱动，与页面无关。

## 2. 任务、轮次和停机

| 标识 | 规则 |
| --- | --- |
| `runId` | 一次「开始」到停止为一个运行，由后端生成，例如 `R3M9A` |
| `round` | 运行内的轮次，从 1 开始 |
| `Candidate.id` | 在运行内唯一。普通候选为 `${round}:${adv}`，同步表加 `:sync`，反查证据为 `${round}:reverse:${index}:${adv}`，`index` 从 0 起 |
| `Candidate.rowId` | 快照内行号，与 `snapshotId` 一起使用。普通和同步行沿用候选 ID，反查行为 `reverse:${index}:${adv}`。旧数据未提供行号时使用候选 ID |

所有运行事件（`phase`、`progress`、`timeline`、`target.locked`、`naming.result`、`run.stopped`）以及**属于运行的日志条目**都要带 `runId` 和 `round`。

**停机报告 `StopReport`** 包含 `runId`、`round`、`phase`（停在哪个阶段）、`code`（原因类型）、`title`/`detail`（中文说明）、`evidence[]`、`candidateIds[]` 和 `suggestions[]`。

- `evidence[].compare = { measured, threshold, unit, higherMeans }`：前端据此画出对比条，例如「判闪间隔 4.71 秒，阈值 5 秒，超过阈值判为出闪」。
- `deviceLost` 在任意页面打开停机提示，准备阶段第 0 轮也适用。提示展示 `detail` 原文中的故障和 HOME 清理信息，以及 `controllerNeutral` 回执（SPEC-06）。第 0 轮和出闪录像期间的同代视频硬故障同样提供 `inputsStopped` 和保护回执。录像中断时先松开截图键，完成保护后报告实际输入停止状态。仅写出串口时为 `unconfirmed`，保护归中失败时为 `failed`，重连及通知保留同一停机原因。
- `candidateIds`：与停机相关的候选。以反查保护为例，这里放唯一匹配的那个星闪或方闪个体。
- 前端用 `records.candidates { runId, round, offset, limit }` 取本轮候选快照，并按 id 定位高亮。用 `logs.query { runId, round }` 取**只属于本轮**的日志。后端需要保存每轮的候选快照，至少保留到对应记录被删除。
- `records.reverseEvidence` 和停机报告的 `candidateRefs` 指向同一快照中的反查行。`records.candidates`、`records.copy` 和 `records.export` 按 `snapshotId` 与 `rowId` 定位，无快照的旧调用仍可用 `candidateId`。后两者的整份快照、轮次和会话范围均包含反查行。`rawCount` 仍记录搜索结果数量，分页 `total` 含后续追加的证据。反查标签 `unique` 单独表示唯一匹配，`matched` 表示多重匹配，兼容两者并存。
- 已定义的 `code`：`user`、`completed`、`shinyFound`、`reverseGuard`、`sameSeedNoCandidate`、`starterUnknown`、`starterShiny`、`deviceLost`、`scriptError`、`missedTrigger`。
- 御三家对话观察线程创建失败按 `starterUnknown` 保留原错误，选球前停止。交还中立动作租约后，任务预留仍覆盖停机收尾。若同时发生视频硬故障，按 `deviceLost` 报告保护结果。

## 3. 进度和时间

`progress` 事件（建议每 0.5–1 秒发送一次，阶段变化时立即发送）：

| 字段 | 含义 |
| --- | --- |
| `currentAdv` | 后端测得或推算的当前 RNG 推进数 |
| `targetAdv` | 本轮锁定候选的 Adv |
| `triggerAdv` | 触发帧，即运行撞闪或取名脚本的时刻。定点：`targetAdv − delay − _闪帧`；TID：`targetAdv − delay` |
| `etaMs` | 采样时刻 `at` 距触发帧的预计剩余毫秒，由后端按活帧模型计算 |
| `baseAdv` | 本轮起点 Adv（Adv 轴起点「开始等待」由前端记录为锁定目标后收到的第一个 `currentAdv`） |

前端在两次采样之间只按 `etaMs − (now − at)` 插值倒计时，**不推算 Adv**。快照与增量都先用同机 Unix 毫秒时间扣除采样至收件的耗时，负耗时按 0 计。收件后用页面单调时钟继续倒数，剩余时间最小为 0。自动 TID 运行页按 `at + etaMs` 显示本次采样的预计到达时刻，归零后不随当前时间顺延。

Adv 轴按开始等待、触发、目标三处读数定位。若两段都非空，较短的一段可放大到轨道的 18%，图例注明放大区间。同帧的触发点与对应端点合并，零帧的脚本等待或 Delay 不绘制条带。定点的 Delay 表示按键到遭遇的延迟，TID 的 Delay 表示取名脚本相对号码所在帧提前启动的帧数。绘图不影响原始 Adv 与倒计时。

**Delay 冻结**　轮次摘要和 Delay 估算事件可带会话内单调递增的修订号，分别为 frozen.delayRevision 和 delayRevision。当前轮实际 Delay 始终用冻结值；「下轮预计」可显示比冻结更新的同物种、同模式估算，即使估算先到、轮次摘要后到也不能丢。首轮摘要前按当前任务的模式和物种暂存估算，`run.preparing` 进入同一任务的 `run.started` 时保留，首轮按 `frozen.species` 取值后清空。冻结已纳入的版本以及低于同桶已接收版本的迟到事件均不得覆盖或进入重连缓存。旧版无修订号事件保留按轮次清除的行为；重连先回放轮次，再回放比冻结新的估算。普通策略变更仍会通知尚未设置专属策略的托管桶。

## 4. 视频和坐标（框选精度依赖此约定）

- 每个 `frame` 都必须带 `sourceWidth`/`sourceHeight`，即采集卡输出的原始分辨率，例如 1920×1080。预览图可以缩小或压缩，**分辨率只影响清晰度，不参与坐标换算**。
- 所有 ROI、OCR 区域和模板区域都是**源画面整数像素**：原点在左上，`x+w ≤ sourceWidth`，`y+h ≤ sourceHeight`；矩形包含首尾像素，宽度为 w 个像素。
- 前端负责缩放、平移和窗口尺寸变化下的坐标换算，发给后端的始终是源像素坐标。眼睛画布和搜图标签等到画布尺寸有效再聚焦最后一次请求。缩放后调整窗口保留视口中心的源像素，靠边时限制平移。验收已覆盖 1150×900 → 854×480 缩放后 ROI 源坐标不变，以及控制点拖动和方向键 1px 微调。
- `GET /live/<generation>` 返回 200 JPEG 时通过 CORS 暴露 `X-Stream-Gen`（`sourceId`）、`X-Frame-Key`（`frameId`）、`X-Frame-Seq`（独立的显示序号）及 `X-Source-Width`、`X-Source-Height`（该原图的像素宽高）。WGC 同代尺寸可变，坐标以响应头为准。代数、帧号、序号和会话标识以十进制字符串传递，业务请求兼容安全整数帧号。
- 每窗至多一个在途请求。首帧省略 `after`，此后传上次接纳的序号，源帧未更新返回 204。非编辑监看与独立预览可附带可选查询参数 `maxEdge`（仅接受 `480`、`640`、`800`、`960`、`1280` 五档，缺省按 `1280`，其余值或重复项返回 `400 INVALID_PREVIEW_PARAM`），后端按当前在线订阅的最大档位共享编码；编辑页省略该参数以保持 1280 清晰度。慢解码时继续轮询，跳过的新图保留原游标。换源取消旧请求。`503 NO_FRAMES` 或 `503 PREVIEW_BUSY` 时退避，`409 FRAME_EXPIRED` 时停用该订阅。
- OCR 和搜图标签进入实时画布时由主窗调用 `devices.beginFrameEdit { sourceId } → { sessionId }`，同窗允许两个会话并行。第三个会话建立时淘汰最旧会话，因此三个会话同时有在途命令时最旧命令会返回 `FRAME_EXPIRED`。编辑 GET 必须同时带 `sessionId`、严格递增的 `requestId` 和 `keep`，如 `?after=14&sessionId=2&requestId=5&keep=10,11`。`keep=` 表示空清单，帧号间用半角逗号。宿主从调用窗口和协议上下文取窗口标识。过期会话或重复、逆序请求返回 409，缺项或格式错误返回 404。
- 每次请求按画布实际绘制成功的帧、唯一可绘候选、手势和未完成业务引用的帧去重。200 和 204 都按 `keep` 取交集，200 再加入送出的原图。按下、方向键或按钮同步引用画布显示帧，业务按 `{ frameId, sourceId }` 精确读取，失效报 `FRAME_EXPIRED`。`ocr.setRegion` 按原帧尺寸保存，测试全部及校准仅首帧用画布身份。离页等待该会话已发命令落定后调用 `devices.endFrameEdit { sessionId }`，新会话无需等待旧会话结束即可开始。普通监看和独立预览只传游标。
- 眼睛画布调用 `devices.captureSnapshot { sourceId? } → PreviewFrame`，省略来源时取当前代。成功重拍替换单槽并返回网关单调的 `snapshotId`，`pinned` 提供原尺寸 PNG。前端以 `devices.releaseSnapshot { snapshotId, frameId?, sourceId? }` 释放匹配的快照，迟到或重复释放无效，旧客户端可继续用完整 `{ frameId, sourceId }` 身份。直连调用兼容 `{}` 释放当前槽，身份缺项返回 `INVALID_PAYLOAD`。退出画布、切换草稿、重置、直接保存成功、关窗及来源失效均归还快照。同代原图尺寸变化以抓拍响应的宽高为准。保存失败保留当前草稿与有效快照。
- `devices.list` 刷新发现结果，`device.status` 发布同结构的状态变化。主窗负责发出设备命令，独立预览订阅同一会话的画面和叠加状态。`devices.reconnectVideo` 和 `devices.reconnectEasyCon` 可重新建立最近的连接。

## 5. 启动前检查 preflight

`hunt.preflight` / `tid.preflight` 返回带 `items: PreflightItem[]` 的对象，并回显请求编号、配置修订及设备代次。每一项需要说明：

- `required`：**按当前起点和循环方式**是否必需。例如从测种脚本开始需要测种脚本，从校正开始需要已有 Seed。
- `status`：`ok`、`missing` 或 `warn`。`why` 写给玩家看，说明为什么需要这一项。
- `fix`：补齐动作，例如 `pickScript { slot }`、`connectVideo`、`editSeedConfig`、`openOcr`、`enterSeed`。前端会据此显示「补齐」按钮，并就地打开对应的选择器或面板。

前端以必需且缺失的项判断能否启动；只缺 1 项时显示「还差 1 项：xxx」。

开发样例根据设备连接、模板、脚本选择和目标池生成补齐动作，并用 `status: "warn"` 的非必需项提示「样例仅演示操作，实际检查以桌面端为准」。带请求编号的检查在响应和事件中回显请求编号、配置修订及传入的设备代次。脚本失效等网关错误通过测试夹具回放。下列配置校验、编译、启动准入和持久化约定适用于桌面端。详见[样例场景](./README.md#样例场景)。

## 5a. 自动定点目标：一种宝可梦 + 多组条件

`hunt` 配置里的目标是 `HuntTarget { species, groups: TargetFilter[] }`：一次任务只针对一种宝可梦，`groups` 至少 1 组。

- **组内 AND，组间 OR**：组内所有已填写的字段必须同时满足，未填写的字段表示不限；候选只要满足任意一组就算命中。
- 字段：`shiny`（`any/none/star/square/either`）、`ability`（`any` 或整数 0–2）、`gender`（`any/male/female/genderless`）、`natures[]`、`characteristics[]`（个性）、`ivMin/ivMax`（个体值 IV，0–31）、`statMin/statMax`（实际能力值，1–999，`null` 表示该项不限）、`height`/`weight`（0–255，闭区间）。六项数组的顺序固定为 HP / 攻击 / 防御 / 特攻 / 特防 / 速度。
- SPEC-9C 的文件保护覆盖定点、TID、OCR 区域、Delay 样本、预设、设备偏好及通知配置。原件同一对象中出现重复的有效字段时拒绝写回并提示备份，包含嵌套脚本槽、条件组、物种和模式。原位置已退役的字段仍按 SPEC-20、SPEC-24 忽略。
- 自动定点和托管的 `target.groups` 至少一组，`matchedGroups` 保留所有命中组的零基索引。独立 `static.generate` 和 `static.savePreset` 的 `groups` 最多 32 组。保存时去除名称首尾空白，保留 1–80 个字符，同名原位替换。磁盘列表重名、名称无效或组数越界时拒绝读写。修改或删除一个方案时，其他项的原始字段保留，响应仍只返回已定义字段。
- 定点配置逐组校验上述数组的类型、长度、整数区间、上下界和选项。能力值、IV 和体型可以整项缺省或为 `null`。错误草稿在保存、预检、启动时返回 `CONFIG_INVALID`，原配置不变。磁盘配置损坏时提示先备份，单项 Delay 更新也不会改写文件。独立定点生成、保存预设时同时检查公共条件与每个附加组。
- `characteristicIds` 非空时只按 PokeFinder 原始编号 0–29 筛选，`characteristics` 是兼容文字，不能扩大命中集合。编号为空或未提供时，按名称匹配，兼容前端既有八个旧译名。自动定点和托管匹配性格及个性时忽略首尾空白，独立表性格按原文比对，个性同自动定点。生效编号或名称无效时，读取或提交自动配置、生成独立表和读写预设均拒绝。已有预设中的公共条件或任一附加组损坏时，保存或删除其他方案也会保留原件。
- 实际能力值按目标等级、努力值 0 和性格修正计算（与「个体值计算」一致）。前端用同一公式显示提示，但**是否命中以后端判断为准**。
- `Candidate.matchedGroups`：候选命中的组序号（从 0 开始）。运行页和记录页据此标出「命中第 n 组」。
- `round.started.summary.frozen.target`（`RoundFrozen.target`）：本轮开始时冻结的目标。运行中修改条件只影响下一轮。
- TID 目标池仍是多个 Display TID，不受影响。
- `hunt.preflight` 与 `tid.preflight` 各项在 `status: "missing"` 时直接显示 `detail`，没有详情时显示 `why`，例如眼睛模板与识别区两边的像素数。`ok` 项不显示备用的失败原因。
- 请求顶层为对象。`records.clear` 只接受 `{}`、`{ runId }`、`{ runId, round }`。未知键、显式 `null` 字段、缺运行编号的单轮请求均拒绝，不产生清理事件。轮次记录页使用 `records.clear {}` 清理会话内所有已结束的轮次。`records.cleared` 以 `runId` 和 `throughRound` 标明当前运行已删除到哪一轮，精确清理事件只携带 `runId` 和 `round`。收到事件时按删除范围裁剪历史、时间轴和自动 TID 行表，停机前后都保留取名结果和报告。
- `tid.table.generate` 省略 `measuredAt` 时仅返回锚点起的相对 `elapsedMs`。只有提供实测时间（毫秒）才填 `arrivalAt`，显式 0 有效。CSV 与筛选分页遵循相同规则。
- `tid.rows` 的 `offset` 是表内行偏移。含第 0 帧不超过 200 万行时保留全表。超过时只保留首块 8192 行和块外锁定行，`matches` 只列出表内命中，未锁定前仍按升序查到含末帧的上限。读取运行目标时按 `runId`、`round` 和 `lockedAdv` 核对行，偏移不等于 Adv 时用 `targetAdv` 查 `foundIndex` 再补读。缺行时隐藏号码。
- Seed 配置、`advanced`、源像素矩形、搜图标签、独立定点查询及其档案、筛选组与预设项均为具名对象。`mode`、`kind` 及筛选枚举按接口值提交，不能用带同名键的对象代替。错误形状返回 `INVALID_PAYLOAD`。磁盘中的 Project_Xs `view` 和 `crop` 继续按原数组读取。
- 自动定点、托管和 TID 的 `start` 必须是字符串，`loop` 必须是含 `kind` 的对象。位置数组无效。定点 `target` 为对象，`syncMode` 为 `off`、`sync` 或 `noSync`，`correction.onFail` 为 `nextRound` 或 `reseed`。Delay 策略与多候选策略以字符串表示，旧策略别名仍可读取。
- `tid.saveConfig`、`tid.preflight`、`tid.start` 接受对象 `config`。已有 `tid.json` 时先按读取规则校验原件，顶层必须是对象，位置数组和重复的目标字段都无效。损坏时拒绝缓存草稿并提示备份后重配。可读的旧版文件仍兼容。已有文件时提交必须带齐 `targets`、`seedConfigId`、`range`、`delay`、`start`、`loop`、`scripts`。缺字段或类型错误返回 `CONFIG_INVALID`，原文件不变。首次建档沿用缺省值。显式传 `targets: []` 或 `scripts: {}` 可以保存，启动仍需通过业务预检（SPEC-22、SPEC-24）。页面启动只发 `tid.start`。接管、创建工作线程、核对取消及设备代数后才原子保存规范化草稿，返回 `{ runId }`。受理前失败保留原文件，受理后停止任务不回滚已保存的配置。自动定点、托管和 TID 均在实际提交前再次确认磁盘配置可读，接管时文件损坏则不发布准备事件。
- `saves.get {}` 返回 BDSP 共享的玩家存档 `TrainerSaves { active, saves }`，文件不存在时返回默认的「存档 1 / BD / 12345 / 54321」。每个存档含可选 `layout { rod, bike, masterBall }`，方向取值为 `up`、`right`、`down`、`left`，`masterBall` 为 1–30 的整数，省略项沿用脚本默认值。`saves.save { saves }` 整表替换并返回规范化结果（名称和 ID 去首尾空白），每个存档都必须提供 `layout` 对象（可以是 `{}`）：1–20 个存档，ID 唯一且 1–40 字符，名称 1–20 字，版本为 `BD` 或 `SP`，`active` 须在列表中。存档内容不合规返回 `CONFIG_INVALID`，消息含「原配置未修改」，文件不变；载荷为数组、文字或数字时与其他命令一样返回 `INVALID_PAYLOAD`。同一时间只提交一次，前一次返回前编辑框保持只读。前端把当前存档复制进 `HuntConfig.profile` 再预检、保存和启动，`static.generate` 的 `query.profile` 也取当前存档（SPEC-32）。
- `hunt.getConfig` 和 `hunt.saveConfig` 返回规范化的 `HuntConfig`。磁盘中的 `correction` 允许整体缺省，存在时必须带齐 `maxAdv`、`attempts`、`onFail`、`reseedAttempts`，否则拒绝读写，含单项 Delay 提交。普通 `shinyThresholdSec` 允许为 `0`，托管读 `starterShinyThresholdSec`。已有文件缺少现行托管字段或含退役 `starterDelay` 时拒绝读写，提示备份后重配（SPEC-9C）。
- `hunt.saveConfig`、`hunt.preflight`、`hunt.start` 的 `config` 必须是对象。已有 `hunt.json` 时还必须带齐 `HuntConfig` 的必填字段（`target`、`seedConfigId`、`range`、`maxWait`、`start`、`loop`、`delay`、`scripts`、`starterAuto`、`shinyThresholdSec`、`escapeContinue`、`correction`、`transitionReserve`）。空对象、`null`、错误类型或缺字段的草稿返回 `CONFIG_INVALID`，消息含「已拒绝本次提交，原配置未修改」，两个文件和内存均不变。已有配置时，已提供的 profile 和 correction 必须带齐其内部字段；旧客户端可省略 `profile`、`autoRecordOnShiny`、`starterShinyThresholdSec`、`reverseWindow`、`syncMode`、`syncNature`，此时沿用已保存值。首次创建时缺省字段取默认值（SPEC-32、SPEC-9C）。
- `correction.maxAdv` 以帧为单位，编辑范围为 0 到 1,000,000，`attempts` 和 `reseedAttempts` 分别为普通校正和重测次数，按原版可填 1 到 2,147,483,647。打开已有配置时输入框兼容原有的更高上限和零次数，失焦保留该值。过场校正固定两次，连续五次测种失败停机和普通校正失败后每轮仅补救一次分别由运行器控制（SPEC-03、05、10）。
- `hunt.preflight` 与 `hunt.start` 共用 [SPEC-05/09/31 自动参数契约](../docs/BEHAVIOR_SPEC.md)。已选 `advance` 的 `_目标帧数` 和启用 `sync` / `noSync` 的 481、488 撞闪槽 `_瞬移精灵槽位`，各自在入口主流程最外层恰有一次固定十进制 `i32` 直接赋值。允许前置局部变量、前导零和带空白的正负号。嵌套声明、额外写入和导入库同名写入均拒绝。
- 同步且至少一组身高或体重收窄时，已选 `advance` 须在入口最外层至少声明一次 `$精灵切换开关`。有过场脚本且 `transitionReserve > 0` 时校验可选的 `$地下过帧`，允许仅在入口函数内出现。启用的开关在入口每一处都须直接赋固定整数。每段执行副本整条替换实际推进量，换队首时开关设为 `1`，过场后地下开关设为 `0`。游走按同步手是否在首位注入 `1` 或 `2`。未启用的参数按普通 ECS 处理。
- 文件、编译、资源、声明或可确定的 ECS 类型问题使必需槽返回 `status: missing`。冻结错误见 `detail`，模式相关的声明问题见 `why`。有来源的错误含文件和从 1 起的物理行号。`hunt.start` 以 `PREFLIGHT_BLOCKED` 返回同一槽位及原因，控制器零报文。脚本原文仍可保存和读取。循环次数和边界、动作时长、只读与计数器写入、函数实参和返回路径、数组实际访问项与局部变量类型均按通用检查处理。普通计算错误可能到执行时才以 `scriptError` 停机，例如两次合法开关赋值之间的 `IF 1/0`。结束时复核本次必需的入口赋值，只有换队首副本成功完成才翻转队首。
- 仅 `scripts.shiny` 检查入口文件所有 `_闪帧` 直接赋值，范围 `0..=1000000`，首处决定 `scriptWaitFrames`。缺省由流程等待，显式零走已声明的校准边界。仅 `FINAL_ADJUST` 将入口包括函数在内的每处右值改为剩余帧数减一。其他槽照常计算同名表达式，取名触发帧只扣 Delay。
- `autoRecordOnShiny` 缺省开启，后端长按 Capture 5000 ms。现行脚本为 `seed`、`advance`、`transition`、`shiny`、`escape`、`reverse`。普通定点未选 `advance` 且 `maxWait < range` 时预检返回 `required: true`、`status: missing`，达到上限时允许普通原地等待。启用过场且 `range - 实际 Delay - scriptWaitFrames > transitionReserve` 时仍要求过帧脚本。空槽无法换队首时保留两表原始行数，只统计和锁定可由当前队首执行的行。只有另一表可达时，空轮停机 `detail` 提示补选换队首的过帧脚本，停机码和熔断规则不变。下轮新增体型筛选时复用冻结的切换能力。历史同步槽及录像路径不执行（SPEC-09、SPEC-20）。
- 配置页向 `hunt.preflight`、`hunt.saveConfig` 传 `{ config, delayUpdates }`。每条更新为 `{ species, starter, delay }`，同一物种和模式只能出现一次。旧版判闪校准传 `delayUpdates: []` 的完整表单仍按本规则处理。只要带 `delayUpdates`（含空列表），后端只认列表中的显式更新，草稿里的 `delay`、`delaySpecies`、`delaysBySpecies`、`starterDelaysBySpecies` 只是回显，不会初始化或覆盖任何槽（SPEC-09）。同时传入合法的旧 `starterDelayUpdates` 表时忽略其内容。未传 `delayUpdates` 的旧调用仍可首次填入当前物种的普通空槽，两种更新表都未传时还可在托管模式下首次填入专属空槽。显式 null 不是省略，两个更新列表均拒绝类型不符的值。运行页单项 `hunt.saveConfig { delayUpdate }` 不得混用全量载荷。单项与列表内各项都是 `{ species, starter, delay }` 对象，位置数组导致整次请求返回 `CONFIG_INVALID`，不落盘、不广播估算。
- `delaysBySpecies` 和 `starterDelaysBySpecies` 只存显式策略。普通缺省 100 帧，托管依次使用专属、同物种普通、66 帧。显式普通 100 也会参与回退，此时托管无法启动。`delay` 回显普通值，界面从预检 `items` 中 `id=delay` 的 `delay.nextEstimate` 读取实际估算。提交专属策略按托管样本重算，必须在 0–77 帧内。`hunt.preflight`、`hunt.saveConfig`、`hunt.start` 对本次提交的全部显式托管更新（包括非当前目标的物种）使用同一校验，不信任客户端的 `nextEstimate`：预检把 `id=delay` 标为缺失并在 `why` 中写明图鉴号，保存和启动返回同一消息且不写盘。普通策略（含显式 100）照常保存，只在托管启动时由 Delay 检查项拦截。只在下一轮刷新冻结值。
- `hunt.delaySamples { species, starter, offset, limit, delay? }` 按最新轮优先分页，`delay` 可传弹窗草稿。`hunt.setDelaySampleExcluded { species, starter, round, excluded }` 仅编辑当前桶，旧调用省略 `starter` 时按唯一匹配桶或已保存模式选择。`hunt.clearDelaySamples { species }` 清除该物种所有模式的新历史，保留只读 `legacy_baselines`。
- `records.clear` 不清除 Delay 样本。浏览器样例按物种和模式保存样本，两个模式有相同样本号时仍按模式划除。已清除的样本不能再编辑。样例回显完整草稿、运行页单项更新和校准写回的结果，固定策略显示输入的基础帧数，动态策略显示已有估算。
- 启动按钮只发 `hunt.start { config, delayUpdates? }`，成功返回 `{ runId, config }`，页面用确认的配置刷新草稿。失败保留草稿，不预先调用 `hunt.saveConfig`。
- 保存先验证原文件、合并草稿、计算估算与回执，最后一次原子替换。启动在完成预检、冻结和控制器接管后提交，提交失败不会放行工作线程。已写盘的样本不会因刷新事件失败而返回保存失败。
- 判闪校准 `ocr.calibrateShiny` 返回 `{ intervalMs, suggestedThresholdSec, mode }`，建议值为实测秒数 × 1.2，点击应用时只发送 `hunt.saveConfig { calibrationThresholdSec }`，传原精度秒数，范围为 0 至 300。不能与完整配置或 Delay 更新混用。网关以同一事务中的已保存托管开关决定字段，返回合并后的完整配置，失败保留原件。`ocr.testAll` 仅返回保存过的区域，只有测试能力页时才需要手柄翻页（SPEC-26、SPEC-27）。
- `notify.startQqBinding`、`notify.getQqBinding`、`notify.cancelQqBinding` 返回绑定状态及验证码代次 `generation`、剩余秒数 `remainingSeconds`。面板打开或确认绑定后读取 `notify.getQqSettings`，仅显示绑定状态和附加群数量，不显示 OpenID 或密钥（SPEC-16）。

## 5b. Seed 配置的新增、编辑和眼睛画布

| 操作 | 约定 |
| --- | --- |
| `config.listSeed` | 返回完整列表。手动测种、定点、TID 选择器共用这一份 |
| `SeedConfig` 新字段 | `onePkNpc`（1 PK NPC 校正）、`templateUrl`（已保存模板的原始像素缩略图）、`templateSize`、`locked[]`（不可编辑的字段：`template`/`npc`/`advanced`/`onePkNpc`）、`lockedReason`（显示给玩家的锁定原因）。锁定字段**也要返回实际值**，前端以只读方式展示 |
| `config.saveSeed { config, mode, templateDraftId?, copyTemplateFrom? }` | `create`：`config.id` 是新文件名，已存在时报错，前端会提示玩家改名；`update`：覆盖同名文件。后端忽略 `locked` 中的字段。模板优先级：`templateDraftId` ＞ `copyTemplateFrom`（新建时复制起点配置的模板）＞ 原有模板。返回保存后的配置，前端会自动选中它 |
| `config.captureTemplate { configId, rect, frameId, sourceId }` | 从对应来源的原始帧截取 `rect`（源像素），返回 `TemplateDraft { draftId, frameId, sourceId, rect, url }`。提交 `config.saveSeed` 后才更新保存的配置。帧已过期时，提示「换最新帧」 |
| `config.previewRoi` | `{ configId, roi, threshold, templateDraftId? }`：编辑期临时套用草稿（不落盘），之后 overlay 按草稿出分；`{ clear: true }`：结束编辑或取消，恢复当前生效配置。暂时收起编辑卡用 `{ clear: true, keepDrafts: true }`，仅撤下预览，保留待保存的模板 |
| overlay | `matchScore`（**没有有效分数时省略**，不要发 0。前端会显示「待匹配」）、`threshold`（实际使用的阈值）、`matchAt`、`matchRoi`、`matchConfigId`、`matchPreview`（是否来自草稿）、`matchReason`（没有分数的原因，例如「ROI 比模板小」）。分数确实为 0 时照常发送 0 |

御三家专用配置返回 `locked: ['npc','advanced','onePkNpc']`，可标定眼睛模板、ROI 和匹配阈值。固定时序参数在采集时临时套用，不写回文件。

监看栏的宽度、收起状态保存在浏览器 localStorage，不依赖后端。

## 5c. 脚本、手动捕获与 OCR

- `scripts.run` 需要连接伊机控并取得脚本专用控制权。编辑器启动时编译脚本及引用的资源，实际执行到搜图或 OCR 表达式时才读取画面。跳过该分支不会读帧。执行时缺帧会在对应行报错并释放控制权。自动任务按启用槽静态检查主脚本及 `IMPORT` 引用的标签，含条件分支。引用方法 107 且无 OCR 引擎时，在对应槽的 `why` 中给出标签名。必需槽报 `missing` 并拒绝启动。现场起步的 `seed` 或 `tidSeed` 报 `warn`，只从运行副本移除重开脚本。未引用的标签不影响预检。这与取名后的人工核对相互独立。
- 桌面编辑器使用同一套 Rust 解释器。含搜图、OCR 或扩展语法的脚本也通过 `script.state` 报告 `canPause: true`。前端按回执显示暂停入口。暂停后手柄归中，脚本保留租约、执行位置、调用栈、循环进度和剩余等待。停止时先结算已交给串口的写入，再按实际状态归中。恢复过程中收到停止时，`scripts.resume` 返回 `ok: false`，不再发下一键。编辑后无法恢复当前位置时，`scripts.resume` 返回原因并保持暂停。
- 录制由 `scripts.record` 管理。后端独占检查 `input_locked()` 覆盖自动任务预留期间没有动作租约的间隙，禁止开始或恢复录制，既有录制仍可暂停或结束。`script.recorded` 推送实际发送的手动输入与等待。
- 日志条目的 `level` 为 `debug`、`info`、`warn` 或 `error`。实时日志可按等级筛选，落盘保留全部等级。自动流程的跳帧和环溢出诊断、虚拟手柄观察类事件使用 `debug`，流程告警、输入丢弃和视频故障使用 `warn`，其余普通运行信息使用 `info`。
- `capture.start` 使用已保存的识别配置。Seed 捕获需观测 40 次，小卡比兽测种需 64 次。`capture.correct` 使用输入 Seed 校正当前 Adv，手动范围固定为 0～1,000,000 帧，通常需观测 7 次，1 PK NPC 模式需 20 次。通过 `capture.progress` 报告进度，通过 `capture.result` 报告结果或停止原因。每次手动采集或试测都独立推送零进度和终态，保活失败逐次告警。重连时只恢复当前进度或最后一次终态，最近成功 Seed 和手动走表锚点独立保留。
- `capture.stop { test }` 只停止同类采集，`true` 为试测，`false` 为手动，旧调用 `{}` 停止当前采集。配置编辑器需先保存，再发送 `test: true` 的 `capture.start` 或 `capture.correct`。`capture.state` 和 `capture.lastSuccessfulSeed` 提供 `{ seed0, seed1, source }` 供过场试测及手动校正回填。`accepted` 继续表示手动走表锚点。`capture.warning` 上报保活告警（SPEC-15、SPEC-18、SPEC-25）。
- `ocr.regions` 返回现有区域，未设置且没有默认位置的区域以零尺寸表示。`ocr.setRegion` 与 `ocr.test` 应传入画布显示的 `frameId` 和 `sourceId`。OCR 结果来自对应的原始像素裁剪，视频源变更时要刷新区域和测试结果。`regions-v1.json`、区域及矩形都要求命名字段。除退役的 `displayTid` 外，版本、结构或坐标错误会阻止覆盖原件。

## 5d. 搜图标签（.IL）

「搜图标签」页编辑 `script/ImgLabel/<名称>.IL`，脚本用 `$n = @名称` 读取匹配度。所有矩形为源像素，`range` 对应 `RangeX/Y/Width/Height`，`target` 对应 `TargetX/Y/Width/Height`，`method` 对应 `searchMethod`。107 为文字识别，`text` 写入 `ImgBase64`；其余方法的模板 PNG 写入 `ImgBase64`。

| 请求 | 约定 |
| --- | --- |
| `labels.list {}` | 返回 `ImageLabel[]`，按名称排序。模板方法给出 `templateUrl`（Tauri 返回源像素 1:1 PNG data URL，不占用视频预览并发名额）和 `templateSize`。`usedBy` 为可选字段，Tauri 目前省略。无法解析的文件跳过并记日志 |
| `labels.captureTemplate { rect, frameId, sourceId }` | 从画布引用的原始帧裁出模板并返回 `TemplateDraft`。不修改已保存标签。帧过期时报 `FRAME_EXPIRED` |
| `labels.test { label, templateDraftId?, frameId, sourceId }` | 用编辑中的参数在该帧上试匹配，不落盘。草稿优先，其次使用 `label.name` 已保存的模板。返回 `{ score?, at?, text?, elapsedMs?, reason? }`，`score` 与脚本 `@名称` 得到的值一致（方法 2 和 4 向零取整，其他图像方法用 `script_value()`，107 用 `score_text_label`），非归一化方法可能超出 0~100。帧过期时报 `FRAME_EXPIRED`。`at` 为源像素绝对坐标，即 `range` 左上角加上匹配位置，未命中时省略。无法计算时省略 `score` 并给出 `reason` |
| `labels.save { label, mode, previousName?, templateDraftId? }` | `create` 遇同名文件报错。`update` 覆盖 `previousName`（缺省为 `label.name`），两者不同表示改名，新名已存在时报错。非 107 方法须有模板。保留文件中前端未知的字段。返回保存后的标签 |
| `labels.delete { name }` | 删除文件，不存在时报错。脚本引用由前端按 `usedBy` 提示 |

`labels.*` 仅主窗可用。标签名只能包含 Unicode 字母、数字和下划线，长度为 1–40 个 UTF-16 代码单元。目标区域须在搜索范围内。模板大于搜索范围时，测试返回 `reason`，保存报错。生产环境使用兼容模式，方法 6–9、13 和保留编号 14 返回 0 且省略 `at`。前端规则见 [`lib/labels.ts`](./src/lib/labels.ts)，后端保存时仍需重新校验。

Tauri 将编辑写入 `<数据目录>/script-overrides/ImgLabel/`。删除或改名内置标签会在覆盖层记录 `.IL.deleted` 标记。已经启动的脚本使用其打包快照，后续运行读取更新后的标签。

## 5e. 火红叶绿一键乱数（`frlg.*`）

火红叶绿页搜方案，再用玩家安装的原版 2.0 ECS 脚本包生成工程，在脚本槽运行。逐字段的校验与检查步骤见[网关说明](../crates/bdsp_core_gateway/README.md#火红叶绿)，类型见 `types.ts` 的 `Frlg*`。

| 请求 | 约定 |
| --- | --- |
| `frlg.options {}` | 版本、性格、闪光筛选、各物种特性与中文名、定点与野生目标、需要捕捉准备的定点目标 |
| `frlg.settings {}` / `frlg.saveSettings { settings }` | 读写 `frlg/settings.json`。保存只改出现的字段，`request`、`options` 按子字段合并后整体校验。界面提交的未知字段拒绝；原件有误返回 `CONFIG_INVALID`，请求有误返回 `INVALID_PAYLOAD`，原件都不变。前端按调用顺序逐个保存，保存的是玩家完整的运行选项（不裁剪当前方案隐藏的项） |
| `frlg.package { packageDir }` | 检查脚本包并按本应用的补丁在内存里生成、编译样例工程，返回 `FrlgPackageInfo`；不可用时 `problem` 给出原因，未登记的脚本指纹只给 `warnings` |
| `frlg.plan { request }` / `frlg.cancelPlan {}` | 返回原版结构的方案，另附 `planId`、`seedMode` 与 `runSupport`。新的搜索会取消旧的。错误码 `INVALID_REQUEST`、`INVALID_PAYLOAD`、`SEED_MODE_UNSUPPORTED`、`NO_MATCHING_TARGET`、`NO_REACHABLE_PLAN`、`WORK_LIMIT`、`CANCELLED` |
| `frlg.eligibility { packageDir, entry, request, planId?, options }` | 与 `frlg.run` 首键前相同的判定，不写盘：`{ canRun, code?, reason }`。返回之前前端不放行启动 |
| `frlg.run { …同上, supervision }` | 生成工程并在脚本槽运行，返回 `{ project, plan, seedMode }`。带 `planId` 时沿用该方案（请求不同 `PLAN_STALE`，编号失效 `PLAN_EXPIRED`）；不带时只接受 `directMode`。其他错误码：`PACKAGE_INVALID`、`ROUTE_UNSUPPORTED`、`PRECALIBRATION_INVALID`、`PROJECT_FAILED`、`VIDEO_UNAVAILABLE`、`CONTROLLER_LOST`、`SCRIPT_BUSY`、`STOPPED` |

- **准备期**：请求受理到交给工作线程之间，`app.activity` 有一项 `{ kind: 'script', stage: 'preparing', label: '火红叶绿准备中', cancellable: true }`，控制器显示被编辑器占用。前端在这段时间和本窗口刚发出 `frlg.run` 时锁住游戏切换。`scripts.stop`、宿主紧停、伊机控断开或换代、关窗排空都会取消本次运行，不写串口。
- **运行态**：与编辑器脚本共用 `script.state` 和 `scripts.stop`，但不能暂停：`canPause` 为 `false`，`scripts.pause` 返回 `NOT_PAUSABLE`。视频须为当前代的 1920×1080 画面，断开、换源或改分辨率时停止。阶段故障与视频问题以 `status: 'error'` 收尾，错误码 `FRLG_STAGE_FAULT` 或视频原因。
- **日志**：运行中的阶段输出、预校准结果与视频停止原因使用日志来源 `frlg`（界面显示「火叶」），`logs.query` 的 `sources` 可按它筛选。
- 玩家存档（`saves.*`）与眼睛识别只属于珍钻复刻，火红叶绿页不显示，切到火红叶绿时关闭存档窗。

## 6. 其余后端能力说明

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
