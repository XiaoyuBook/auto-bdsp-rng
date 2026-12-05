# Auto BDSP RNG 纯 Rust 内核 + Tauri 桌面架构与迁移设计规范

- **修订日期** 2026-12-05
- **目标架构** Windows 桌面版采用无头 Rust 工作区 `crates/`、Tauri 宿主 `tauri-shell/` 与 React 界面 `frontend/`。
- **兼容目标** 玩家操作、按键时序、数值结果和停机条件以长期实机使用的 PySide6 版为基准。通用的设备、视觉和脚本能力可供后续游戏复用。
- 各项交付物、可并行工作和联调前置见[迁移开工与任务依赖表](#parallel-tasks)。

---

## 一、总体设计原则与核心定案

### 1.1 行为基准与取证入口

1. 将 `origin/archive/pyside6` 固定在提交 `4aeb2263325852aa3da7dda8929750821276238b`，同时记录该提交引用的 Project_Xs、PokeFinder 和仓内 EasyCon 版本。黄金语料附来源提交、输入、时钟和旧版可观察结果。[归档源码](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/4aeb2263325852aa3da7dda8929750821276238b)
2. 从玩家实际使用的入口取证。`main_window.py`、任务面板和设备适配层也参与决定搜索范围、何时按键和如何收尾。Rust 将这些规则放回对应领域模块。Electron 提供前端字段、现有素材与可复用的测试思路，出现差异时用归档入口和实机轨迹裁决。
3. 已确认的旧 bug 和主动修改的产品行为分别记录旧结果、变更理由、新预期及对应回归用例。用户自截御三家模板和可选的 TID 屏幕校验属于产品变更。

### 1.2 六项核心产品与技术拍板

1. **纯 Rust RNG 计算（移除 C++ PokeFinder 静态库构建链）**
   - 用安全 Rust 实现 `Xorshift128`、`Xoroshiro128+`、眨眼求解与静态、御三家、漫游和 ID 生成。`rayon` 分块搜索保留候选的 Adv 顺序。整数结果逐字段对拍，时序计算另测量化边界和最终触发帧。
2. **Windows 原生视频采集 + 纯 Rust 视觉算子（彻底移除 OpenCV）**
   - 移除 60MB+ `opencv_world` 动态库；使用微软官方 `windows` crate 直接驱动 `Media Foundation (msmf)`、`DirectShow (dshow)` 与 `Windows Graphics Capture + D3D11 (wgc)`（抓取 OBS 投影窗口）；使用纯 Rust 实现积分图 `TM_CCOEFF_NORMED` 模板匹配、`MJPEG` 编解码与 RGB/HSV 像素特征算子。
3. **进程内 `ort` 双路径轻量化 OCR**
   - 进程内通过 `ort` 常驻 PP-OCR Mobile `det + rec`，采用 CPU 或 DirectML，省去 180° 方向分类模型。更换模型时重跑真实游戏画面与 §4.5 的 `.IL` 阈值用例。
     - **单行 `rec-only`** 将已裁剪的六维数值、TID、单个词条或战斗按钮直接送入识别模型，记录端到端耗时。
     - **区域检测路径（`det + rec`）**：大块区域（出场对话框、整页能力/笔记面板、全屏缩放提示）先检测文本行再逐行识别。
4. **不内置任何眼睛模板 PNG**
   - 自定义流程和托管配方都由玩家在实时或定格画面中框选模板。首次进入御三家配置、或导入仅含 ROI 和阈值的旧配置时，引导完成截图后再启动。回放测试从记录的原始画面和框选坐标生成模板。
5. **统一两大顶层自动化工作流（`Hunt` 与 `Tid`），不设独立第三工作流**
   - 御三家全自动本质上属于自动定点的一种，区别仅在于测种/重开脚本与对话推进时序由软件托管固定。将其建模为 `Hunt` 工作流内的声明式配方 `HuntRecipe::Managed("bdsp-starter")`（与用户自由配脚本的 `HuntRecipe::Custom` 并列），为后续拓展阿尔宙斯、帝牙卢卡等全自动定点预留统一架构口。
6. **原生伊机控（EasyCon）能力覆盖范围**
   - **第一档（全量内置）**：串口枚举与握手、全 14 键 + 8 向十字键 + 360° 双摇杆、`0x91 AMIIBO` 槽位切换指令、停机强制归中、100x100 置顶状态浮窗 + 页内可点击手柄面板 + 原生全局键盘映射、全语法统一可暂停/热修改 `.ecs` 脚本引擎、手动操作实时录制。
   - **第二档** 提供 `.IL` 图像和文字标签的结构化读写、试算与脚本执行。旧包按 §4.5 的方法编号、返回分数和位置执行。新增算子行为由显式扩展模式启用。可视化标签制作器留待后续。
   - **第三档（明确不做）**：不做单片机 `.hex/.bin` 固件刷写与蓝牙板 Amiibo 文件烧录、不做电脑外接物理手柄（XInput）直通转发、不做像素画涂鸦打印与远程联机群控。

---

## 二、两条全局架构铁律

### 铁律 1：跨游戏通用基础 Crate 与 BDSP 领域 Crate 物理隔离

当前阶段只开发 BDSP 所需功能（不写超前空壳代码），但在 Cargo Workspace 中将 **与具体宝可梦世代无关的底座能力** 和 **BDSP 专属玩法逻辑** 物理拆分为不同 Crate：
- **通用底座 Crate** 内严禁出现 `seed0/seed1`、`munchlax`、`493 图鉴`、`BDSP 25 性格词表` 等任何 BDSP 专属类型或常量；
- 未来拓展火红叶绿（FRLG）、绿宝石（Emerald）或后续世代桌面工具时，通用底座 Crate 可零修改直接复用。

### 铁律 2：模块级独立行为锁 + 防移植失真双层测试体系

- 每个 Crate 仅通过纯数据结构（Plain Struct/Enum）或窄接口（Narrow Trait）与外部通信；修改任意单一 Crate 时，运行 `cargo test -p <crate>` 即可独立验证该模块契约，绝不牵连其他无关模块的测试失败。
- `core_scenarios` 在生产模块之间回放手柄输入、自动定点、TID 与脚本暂停热改。Windows 宿主单独验收真实浮窗、输入法、焦点和键盘钩子，两层复用同一组期望报文。

---

## 三、Cargo Workspace 分层与单向依赖拓扑

整个后端核心位于独立于 Tauri 的 `crates/` Workspace 下，`core` 内不依赖任何 Tauri 或窗口库，可独立编译为 CLI、测试套件或桌面服务：

```mermaid
flowchart TD
    subgraph UI_Layer["桌面展示与系统宿主层"]
        FE["frontend (React + useSyncExternalStore)"]
        SH["tauri-shell (窗口 / 协议 / 剪贴板 / 文件框 / DPAPI / WH_KEYBOARD_LL 钩子)"]
    end

    subgraph BDSP_Domain["BDSP 专属领域 Crates (仅含 BDSP 规则与状态)"]
        GW["bdsp_core_gateway (无状态快照聚合 + 终态通知桥接 + specta TS 契约导出)"]
        AUTO["bdsp_automation (HuntRunner 配方流 + TidRunner 状态机)"]
        ACT["bdsp_actions (眨眼采样保活 / 双页红字面板 OCR / 两阶段判闪 / 放大自愈 / 实时探针)"]
        LEDGER["bdsp_ledger (纯内存会话级同源账本 + 锁帧快照 + 终态事件流)"]
        CFG["bdsp_config_store (Project_Xs 配置 / 模板草稿池 / OCR 坐标 / DelaySample 分桶库)"]
        RNG["bdsp_rng (Xorshift / Xoroshiro / 眨眼时序还原 / 静态生成 / IV 反推 / Delay 算法)"]
    end

    subgraph Generic_Base["跨游戏通用基础 Crates (零 BDSP 概念，可直接复用于火红叶绿/绿宝石)"]
        ARB["arbiter (四维并发槽位 / Readiness 预检门禁 / DrainGate 安全停机排空)"]
        ECS["ecs_runtime (全语法统一 .ecs 编译与可暂停/热改解释器 + 录制器)"]
        ASSET["ecs_assets (.ecs/.txt 多编码无损读写 + 内存 ScriptBundle + .IL 读写)"]
        VIS["vision_ops (裁剪编解码 / 积分图 NCC / .IL 兼容评分与扩展算子 / 进程内 ort 双路径 OCR)"]
        VID["video_hub (MSMF / DShow / WGC OBS / Synthetic + FrameHub + PinnedFrames)"]
        CTRL["controller_port (EasyCon 串口协议 / 抢占式 Lease / 有界释放与归中回执)"]
        TBL["table_and_logs (列式分页大表 / 两阶段可取消导出 / 结构化环形日志总线)"]
        NTF["notifier (旁路终态通知 + QQ 机器人带图推送 + ToastSink/SecretCipher 窄接口)"]
    end

    FE -->|"IPC Commands + Events + bdsp-preview://"| SH
    SH --> GW
    SH -.->|"原生 VK_CODE 按键直通"| CTRL
    SH -.->|"读取预览 / 定格帧"| VID
    SH -.->|"注入 ToastSink / SecretCipher"| NTF

    GW --> AUTO
    GW --> ACT
    GW --> LEDGER
    GW --> CFG
    GW --> RNG
    GW --> ARB
    GW --> ECS
    GW --> ASSET
    GW --> VID
    GW --> CTRL
    GW --> TBL
    GW --> NTF

    AUTO --> ACT
    AUTO --> RNG
    AUTO --> CFG
    AUTO --> LEDGER
    AUTO --> ECS
    AUTO --> ARB

    ACT --> RNG
    ACT --> VIS
    ACT --> VID
    ACT --> CTRL
    ACT --> ECS

    ECS --> ASSET
    ECS --> VIS
    ECS --> CTRL
    LEDGER --> TBL
```

### 3.2 全量模块总表（共 16 个功能模块 + 1 个全链路场景测试套件）

为避免按讨论批次合并造成歧义，全工程实际物理拆分为 **2 个外层展示/宿主模块 + 8 个跨游戏通用基础 Crate + 6 个 BDSP 专属领域 Crate + 1 个端到端回归测试 Crate**，与早期初稿的映射关系如下：

| 序号 | 模块 / Crate 名称 | 所属分层 | 复用属性 | 核心主权（一句话定位） |
| :--- | :--- | :--- | :--- | :--- |
| **01** | `frontend/` | 外层展示 | 桌面 UI | 页面路由、画布坐标换算、未保存草稿、倒计时插值、页内手柄面板 |
| **02** | `tauri-shell/` | 外层宿主 | 通用宿主 | 三窗口管理、`bdsp-preview://` 协议、系统文件框/剪贴板/DPAPI、进程内唯一 `WH_KEYBOARD_LL` 键盘钩子 |
| **03** | `video_hub` | L0 硬件与采集 | **跨游戏通用** | `msmf / dshow / wgc / synthetic` 四路采集、零拷贝 `FrameHub`、带代数保护的 `PinnedFrames` |
| **04** | `controller_port` | L0 硬件与控制 | **跨游戏通用** | EasyCon 串口握手协议、高低两级抢占租约 `ControllerLease`、有界释放与归中回执 |
| **05** | `vision_ops` | L0 视觉与推理 | **跨游戏通用** | 裁剪编解码、HSV 掩码、积分图 `NCC`、`.IL` 兼容评分与扩展算子、进程内 `ort` 双路径 OCR |
| **06** | `bdsp_rng` | L0 纯数学计算 | BDSP 专属 | `Xorshift/Xoroshiro`、眨眼时序还原与小卡比兽计数器、静态/ID 生成、IV 反推、8 种 Delay 算法 |
| **07** | `ecs_assets` | L1 持久化仓库 | **跨游戏通用** | `.ecs/.txt` 多编码无损往返读写、`script-overrides` 叠层、内存 `ScriptBundle` 打包、`.IL` 读写 |
| **08** | `bdsp_config_store` | L1 持久化仓库 | BDSP 专属 | Project_Xs 配置、自截模板 `SHA-256` 与草稿池、OCR/流程配置、按 `(species, mode)` 分桶的 `DelaySample` 库 |
| **09** | `table_and_logs` | L1 数据与日志 | **跨游戏通用** | 统一列式内存分页大表 `ColumnarTable`、两阶段可取消 CSV/TSV 导出、结构化环形日志总线 `LogHub` |
| **10** | `arbiter` | L2 并发与生命周期 | **跨游戏通用** | 主自动槽、交互校准槽、后台非阻塞任务表、`Readiness` 启动预检框架、`DrainGate` 关窗安全排空 |
| **11** | `ecs_runtime` | L2 脚本执行引擎 | **跨游戏通用** | 全语法统一 `.ecs` AST 编译器与解释器、可中断 `WAIT` 暂停/恢复、运行中热修改（Live Edit）、手动录制器 |
| **12** | `bdsp_actions` | L2 单步业务动作 | BDSP 专属 | 眨眼采样 + `ZR` 逢十保活、双页红字/掉位防呆面板 OCR、两阶段对话计时、双帧确认放大自愈、实时探针 |
| **13** | `bdsp_automation` | L3 自动化工作流 | BDSP 专属 | `HuntRunner`（`Custom` 与 `bdsp-starter` 双线程时钟配方、两级参数冻结、`reverseGuard` 唯一闪保护）与 `TidRunner` |
| **14** | `bdsp_ledger` | L3 同源事实账本 | BDSP 专属 | 纯内存会话级实时进度/历史轮次、`StopReport` 结构化对比证据与现场锁帧快照的唯一事实源 |
| **15** | `notifier` | L3 旁路异步通知 | **跨游戏通用** | 接收终态通知事件，内置纯 HTTP QQ 机器人双目标带图推送，系统 Toast 与凭据加解密经窄 Trait 由宿主注入 |
| **16** | `bdsp_core_gateway` | L4 无状态门面 | BDSP 专属 | 聚合各模块水位线 `State Slices`、桥接 `bdsp_ledger -> notifier` 终态事件、`specta` 自动生成前端 TS 契约 |
| **T1** | `core_scenarios` | 顶层集成测试 | 测试套件 | 中间层零 Mock 的端到端固定业务剧本回放与全挂起点（Await-Point）故障/取消注入测试套件 |

---

## 四、十六个功能模块职责、硬边界与实战细节规格

### 4.1 `frontend/`（React 桌面工作台）

- 基于轻量级 `useSyncExternalStore` 订阅水位线状态切片；负责页面路由、预览画布缩放/平移与源像素坐标系的双向换算、未保存表单与框选草稿、基于 `etaMs` 的本地平滑倒计时插值、“正在停止”按钮锁定过渡态；
- 设备/脚本页内提供随时可用鼠标直接点击按键与推摇杆的面板控件；开启“键盘控制”时联动呼出 `#/pad` 置顶状态浮窗；编辑框或下拉菜单打开期间向宿主同步布尔值 `isTypingInInput`。

### 4.2 `tauri-shell/`（超薄系统宿主外壳）

- **三窗口生命周期**：主工作台窗口、`#/preview` 独立可置顶预览窗、`#/pad` 100x100 透明无边框不抢焦点（`NoActivate`）置顶 Joy-Con 状态浮窗（完整还原 `pyside6` `controller_overlay.py`：展示实时输出灯效、左键或 `Esc` 切换键盘控制/待机、右键拖拽/单击复位、中键或 `Ctrl+Esc` 关闭）；
- **外观偏好** `zoomFactor`、窗口尺寸位置、`previewAlwaysOnTop`、`monitorCollapsed`、`monitorWidth` 由 `tauri-shell/` 持久化。
- **薄系统桥接（`ShellBridge`）与宿主窄接口注入**：原生保存路径选择框 `pickSavePath`（导出大表前先选路径）、系统剪贴板文本写入、打开外部目录/链接、自更新安装器，并向 `notifier` 注入 Windows 原生 `ToastSink` 与 DPAPI `SecretCipher` 实现；
- **预览协议** `bdsp-preview://` 提供 `live`、`pinned/<frameId>` 和 `draft/<draftId>` 的二进制图像。首条真机链路验证 WebView2 能持续刷新、读者退出能停止编码、换源后旧帧失效。`Arc<RawFrame>` 的共享范围是进程内读者，WebView 展示另计编码与传输耗时。
- **唯一原生 `WH_KEYBOARD_LL` 键盘钩子（根治虚拟手柄双轨制与粘键 Bug）**：
  - 严禁使用网页 DOM `keydown` 控制手柄，严禁拉起外部 PowerShell/C# 子进程；在 `tauri-shell` 进程内直接读取硬件 `VK_CODE`（天然免疫中文输入法 `'Process'` 吞键问题），走唯一通道调用 `controller_port` 手动输入接口，并严格执行 `pyside6` 验证的三条硬约束：
  1. **按需挂载生命周期**：钩子仅在开启“键盘控制”（`#/pad` 置顶浮窗打开）期间挂载，关闭浮窗或退出键盘控制立即调用 `UnhookWindowsHookEx`，严禁应用启动常驻全局钩子；
  2. **双线程微秒级零阻塞隔离**：独立 Win32 消息泵线程回调内严禁执行 IPC、锁等待或串口 I/O，仅做 `VK_CODE` 边沿去重与无锁入队并立即返回（控制态吞键 `return 1` 防止空格等按键误触后台 OBS/播放器，放行态调 `CallNextHookEx`），由独立分发线程驱动 `controller_port`，杜绝触发 Windows `LowLevelHooksTimeout` 导致系统打字卡顿或被静默摘钩；
  3. **待机门禁与切态防粘键**：`Esc` 键随时切换「控制态（浮窗不透明度 `1.0`，拦截映射键）<-> 待机态（浮窗不透明度 `0.5`，全放行打字）」；当切入待机态、打开菜单或 `isTypingInInput == true` 瞬间，对当前已按住的映射键立即补发虚拟松开事件并转入透传集（`_passthrough_pressed_vks`），彻底根治切换打字后角色悬空粘键一直跑的问题。

---

### 4.3 `video_hub`（跨游戏通用视频采集与零拷贝帧共享）

- **四路采集后端（统一 `CaptureSource` Trait）**：
  - `msmf`（Media Foundation：读取采集卡稳定硬件 `SymbolicLink`，支持 `NV12 / YUY2 / MJPEG`）；
  - `dshow`（DirectShow 老采集卡兼容兜底）；
  - `wgc`（D3D11 + Windows Graphics Capture 捕获 OBS 投影窗口：完整保留中英日繁多语言投影标题匹配、最小化/关闭明确报错、窗口缩放缓冲重建、客户区精确裁剪）；
  - `synthetic`（内存彩条与本地序列帧回放源）。
- **一写多读无锁帧总线（`FrameHub`）**：
  - 帧到达瞬间打上单调时钟 `captured_at: Instant`、`frame_seq` 与连接代数 `video_generation`，封装为 `Arc<RawFrame>` 零拷贝共享给预览、眼睛探针、测种和 OCR；
  - 保留首帧超时与运行中 `1s` 无新帧的 `NO_FRAMES` 告警。停止时取消采集并限时等待释放，验收应覆盖读取卡住、拔线、关窗和重新打开同一设备。若驱动会阻塞宿主收尾，沿用归档版的隔离思路，将该采集后端置于可单独终止并重启的 Rust 子进程。[归档版采集进程](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/capture_broker_process.py#L381)
- **带代数保护的定格帧池（`PinnedFrames`）与按需预览节流**：
  - 定格画面框选时锁定引用返回 `frameId`；一旦重连或换源（`video_generation` 递增），旧定格帧立即失效报 `FRAME_EXPIRED`；
  - 仅在预览端活跃订阅时按目标帧率编码预览 JPEG，后台无人看画面时零编码开销。
- **硬边界**：与串口模块完全物理隔离；只读共享不设业务独占锁。

---

### 4.4 `controller_port`（跨游戏通用伊机控串口、抢占租约与强制归中）

- **独立极速串口扫描与原版 EasyCon 协议栈**：毫秒级枚举 COM 口、`115200 / 9600` 握手（`0xA5 / 0x81 -> 0x80`）、全按键 + HAT + 左右摇杆 `0..255`（含任意角度极坐标换算）报文编码、`0x91 AMIIBO` 槽位指令、以及 `connection_generation` 断线代数隔离（重连后旧任务立即收到 `CONTROLLER_LOST`）。
- **高低两级控制权仲裁**：
  - 低优先级 `ManualChannel` 接收已映射的手柄边沿及手动通道启用状态。进入待机或输入框时释放已按住的映射键，仅在无租约且启用时发送新输入。宿主负责读取焦点、映射系统按键并决定是否透传。
  - 高优先级独占 `ControllerLease`（自动流程、脚本或翻页动作申请瞬间立即清空手动按住状态并下发一次归中；持有期间静默拦截一切手动输入）。
- **有界释放与归中回执** 暂停、释放租约和停机走同一个显式收尾操作。先封住旧输入队列，再向当前连接发送全键松开、HAT 居中及双摇杆 `(128, 128)`。重复停止可等待同一结果。`Drop` 只触发兜底清理，调用方从显式操作取得回执。
  - 普通 EasyCon 报文以串口写完成为 `SerialWrite`。`0x91` Amiibo 的 `0xFF` 属于该命令。`DeviceAck` 只适用于协议明确支持、且与本次归中操作匹配的设备确认。掉线、写失败或到期记 `Failed`，连同连接代数写入停机报告。重连后丢弃旧代租约和排队动作。[归档版设备实现](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/easycon/native/device.py#L906)
- **状态广播与录制钩子**：向外发布实时 `ControllerOutput` 镜像，并提供只读 `ManualTap` 事件流供脚本录制器订阅。

---

### 4.5 `vision_ops`（跨游戏通用视觉算子与进程内 OCR 引擎）

纯内存图像输入 -> 结构化输出，零摄像头连接、零手柄操作、零 BDSP 词表：
1. **图像基础算子** 支持源像素裁剪、`RGBA8` 与 `Gray8` 转换、PNG/JPEG 编解码、RGB 转 HSV 及连通框提取。按帧格式读取各平面的实际行步长和偏移，覆盖 BGRA 行尾填充、YUY2 打包像素与 NV12 双平面。
2. **眨眼与通用模板匹配**：
   - `roi == prev_roi` 完全相同帧快速过滤（跳过采集卡重复输出帧）；
   - 积分图加速的零均值归一化互相关 `TM_CCOEFF_NORMED` 以 OpenCV 为数值参照，目标误差 `< 1e-5`。在既有阈值 `0.9 / 0.85` 两侧另验单眨、双眨和最终 Seed，覆盖重复帧与低纹理 ROI。
   - 模板有效纹理校验（灰度方差检查，拦截纯黑/纯白无效框选）。
3. **EasyCon `.IL` 兼容评分与扩展算子**
   - 归档枚举有 13 个图像方法值。旧包实际执行编号 `0–5` 的六种模板匹配，以及 `11`（XY 边缘）与 `12`（Laplacian）。合法模板使用 `6–9` 或 `13` 时沿用位置 `(-1, -1)`、得分 `0`。完整实现 `STRICT_MATCH`、`STRICT_MATCH_RANDOM`、`OPACITY_DIFF`、`SIMILAR_MATCH` 与 `EDGE_DETECT_CANNY` 后，通过显式扩展模式开放。
   - 文字标签 `TESSER_DETECT (107)` 的脚本值为 `trunc(归一化编辑相似度 × OCR 置信度 × 100)`。期望“皮卡丘”，读出“皮卡”、置信度 `0.75` 时得 `50`。接入 `ort` 后用同一批真实帧检查识别文本、脚本整数值及阈值两侧实际发出的按键，记录模型差异。[旧版方法映射](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/easycon/native/image_labels.py#L148) · [旧版文字评分用例](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/tests/automation/test_easycon_image_labels.py#L81)
4. **进程内双路径 `ort` OCR 推理池**
   - 保留单行 `rec-only` 和多行 `det + rec`，支持 `DigitsOnly { min_len, max_len }`、`DictionaryFuzzy { candidates }`、`FreeText`。
   - DirectML 的每个推理会话同时执行一个 `Run`，并行推理使用不同会话。用真实游戏画面分别测 CPU 与 DirectML，记录排队与推理耗时，同时验证御三家定拍线程能按时送出输入。[ONNX Runtime 的 DirectML 配置约束](https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html#configuration-options)

---

### 4.6 `bdsp_rng`（BDSP 纯数学计算引擎 — BDSP 专属）

100% 无状态纯函数，零 I/O、零像素、零锁：
1. **底层伪随机数核心**：`Xorshift128`（含 `SeedState32 <-> SeedPair64` 互转与步进克隆）与 `Xoroshiro128+`。
2. **Project_Xs 眨眼时序状态机与求解器**：
   - 承接 `(timestamp_sec, match_score)` 序列，完整保留 Project_Xs 判定规则：
     - **主角眨眼**：`0.01 < score < threshold` 记单眨（`0`），持续 `> 0.3s` 仍低于阈值升级为双眨（`1`），`> 0.7s` 冷却复位，间隔按 `/ 1.017` 量化；
     - **宝可梦/小卡比兽眨眼**：`0.4 < score < threshold` 记单眨，`> 0.7s` 冷却复位；
   - 支持 40/64 次眨眼初始 Seed 求解与 7/20 次 `reidentify`。自动定点普通校正先查 `expected_advances_hint` 附近，落空时用同一批观测回退到 `0..=1_000_000`，传给排他上界接口的值为 `1_000_001`。带一只宝可梦噪声的校正沿用归档版按窗口长度搜索的规则。[普通校正入口及两种窗口](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9482)
   - 内置 `MunchlaxAdvanceCounter`（每次眨眼间隔 `rangefloat(3.0, 12.0) + 0.285` 秒），支持克隆状态的非破坏性目标到达时刻预估 `estimate_target_at`（上限 `100,000` 帧防卡死）以及调度滞后诊断（`last_tick_lag / max_tick_lag`）。
3. **实时帧数纯数学推算**：`project_adv(anchor, now)`，使界面实时 Advances 显示与摄像头视觉线程彻底解耦。
4. **生成器、筛选与反推**：PokeFinder BDSP 静态/御三家/漫游/ID 生成器（`rayon` 并行分块并支持原子取消令牌）、493 物种种族值/性别比/特性表、多条件组 `TargetFilter[]`（组间 `OR`、组内 `AND`，完整保留六维能力值区间 `statMin/statMax` 与 `matchedGroups` 命中组标签）、六维能力+性格+个性反推个体值（IV Calculator），以及玫瑰公园同组传说宝可梦（三圣鸟/三圣兽/三神柱/拉帝兄妹）共享预设反查兜底。
5. **Delay 统计算法库**：完整实现 `fixed / last / mode / median / rolling / ema / trimmed / dense` 全部 8 种整数帧延迟策略与多候选处理策略。

---

### 4.7 `ecs_assets`（跨游戏通用脚本与搜图标签资产库）

与 `bdsp_config_store` 共用 **同目录临时文件 + `fsync` + 原子 `rename`** 安全写盘工具：
- `.txt / .rng / .ecs` 多编码（`GB18030 / UTF-8 / UTF-8 BOM / UTF-16LE / UTF-16BE`）与原换行符（`CRLF / LF`）无损往返读写；拦截路径穿越、符号链接与 Windows 保留设备名；
- 内置只读脚本目录 + 用户 `script-overrides` 覆盖层 + 一键还原；解析与回写脚本顶部 `_参数 = 值`；
- 纯内存组装 `ScriptBundle`（一次性打包主脚本、`lib/*.ecs`、`ImgLabel/*.IL`，废除磁盘 `mkdtemp` 临时目录拷贝），并提供 `.IL` 结构化读写接口。

---

### 4.8 `bdsp_config_store`（BDSP 业务配置与校准样本库 — BDSP 专属）

- 管理 Project_Xs 兼容配置 `config_*.json` + 用户自截眼睛模板（未点保存前存于内存 `TemplateDraft` 草稿池供预览，点保存后按内容 `SHA-256` 落盘，切换丢弃草稿不脏盘）；
- 管理 `regions-v1.json`（OCR 区域与 1080p 默认回退）、`static-presets.json`、`hunt.json`、`tid.json`、上次设备偏好及通知配置；
- **旧版 Delay 导入** Windows 适配层只读取得 `QSettings("auto-bdsp-rng", "AutoRngPanel")` 的 `delay_profiles_json`，由 `bdsp_config_store` 解析。旧记录按物种保存，保留策略及参数、每轮候选、排除标记、观测时间、轮号与 `next_round_number`。[旧版存储入口](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/auto_rng_panel.py#L3978) · [旧版序列化结构](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/delay_profiles.py#L45)
- **旧样本归属** 每个物种保存一份标记为“未分模式”的旧历史，作为该物种各模式的只读起点。各模式的新观测只追加到自己的 `(species_id, mode_key)` 桶，轮号从导入的下一轮接续。用同一份旧配置验证首次 Delay 相等、再次导入或中断重试均无重复、一个物种损坏时其余物种仍可用。清空运行历史独立于校准库。

---

### 4.9 `table_and_logs`（跨游戏通用列式分页大表、流式导出与日志总线）

- **统一列式大表引擎（`ColumnarTable`）**：合并旧版重复三套的表格逻辑，静态生成器结果、TID 结果、运行候选帧统一采用紧凑列式内存存储 + 索引数组毫秒级排序过滤 + 分页切片读取；
- **两阶段可取消导出**：配合 `shell.pickSavePath` 流式写出百万行 CSV/TSV 或生成剪贴板文本，统一接入 `arbiter` 的 `job.cancel`；
- **结构化环形日志总线（`LogHub`）**：保留 `pyside6` 的 `summary / context / raw_details` 分层诊断语义与本地会话日志落盘。

---

### 4.10 `arbiter`（跨游戏通用并发仲裁、预检框架与安全停机排空）

提纯 `pyside6` `automation_lifecycle.py`、`start_readiness.py` 与 `main_window.py` 的防撞规则，收拢为纯状态机：
1. **`AutomationRunSlot`（主自动化槽，最多 1 个活跃会话）** 按 `Preparing -> Running -> Stopping -> Idle` 流转。停止时锁定按钮，等本次释放操作的回执和待写数据收尾后回到 `Idle`，报告保留失败原因。
2. **`InteractiveToolSlot`（交互式硬件/校准短动作槽）**：承接手动测种/校正、闪光间隔校准、带翻页的全套 OCR 测试，与主自动化槽双向互斥；但不碰手柄的纯静态单框 OCR 试算与模板预览无锁并发。
3. **`BackgroundJobRegistry`（非阻塞后台计算/导出表）**：管理静态搜索、TID 搜索、大表导出（统一 `jobId` 与 `job.cancel`），零硬件锁占用。
4. **可插拔 `ReadinessChecker` 启动前检查门禁**：按任务与启动入口执行只读检查，返回结构化 `Ok / Blocked` 列表，全过才原子签发运行令牌。
5. **`DrainGate` 关窗与更新** 封门并广播取消，等待当前连接一次有截止时间的归中操作和待提交的配置、校准样本、日志写入。串口写完记 `SerialWrite`，拔线或超时记 `Failed` 并完成排空。会话内存历史随退出释放。

---

### 4.11 `ecs_runtime`（跨游戏通用统一 EasyScript 运行引擎）

- 废除 `main` 分支的 JS/C++ 双引擎分裂，回归 `pyside6` `easycon/native` 的**全语法统一 AST 编译器与解释器**；
- 全语法支持可中断 `WAIT` 毫秒倒计时、随时暂停（自动记录按住键并归中手柄）、恢复续按、暂停期间热修改代码（Live Edit）、以及订阅 `ManualTap` 实时合成录制 `.ecs` 脚本；
- 仅通过窄接口 `GamepadSink` 与 `LabelEvaluator` 访问外部能力（内置 `ALERT` 对接通知接口）。

---

### 4.12 `bdsp_actions`（BDSP 单步业务动作与实时探针 — BDSP 专属）

供界面手动按钮与后台自动流程同源复用：
1. **`capture_blinks`（眨眼采样与 `ZR` 保活）**：订阅帧流测 40/64/7/20 次眨眼并求解；严格保留实战规则——**仅当总次数为 `20 / 40 / 64` 时，每满 10 次眨眼异步短按一次 `ZR` 保持 Switch 亮屏**（7 次普通校正不触发，采集完成那一刻不额外触发，且保活发送失败绝不中断测种）。
2. **`read_pokemon_summary`（双页宝可梦面板识别）**：前置要求用户手动（或反查脚本末尾）停留在**训练家笔记页**起步，完整继承 `pyside6` `pokemon_info_ocr.py` 与反查链路防坑规则——第一步在当前**训练家笔记页**利用红字 HSV 像素特征定位“首行红字 = 性格、末行红字上一行 = 个性”（同时兼容独立单框裁剪配置）并执行简繁归一与 BDSP 25 性格 / 30 个性词表吸附 -> 第二步自动发送一次 `RIGHT` 等待翻页稳定切入右侧相邻的**能力页** -> 第三步提取六维能力值（含最多 3 次 `0% / +12% / +24%` ROI 扩框重试，以及 `max >= 50` 时个位数掉位如 `66 -> 6` 自动重读防呆）。
3. **`measure_dialog_interval`（两阶段出场对话计时）**：继承 `pyside6` `dialog_timing.py`，第一阶段监测 `出现了！`，第二阶段支持切换监测框与关键词（`去吧 / 上吧` 或御三家战斗框），手动校准按 `x 1.2` 输出建议判闪阈值。
4. **`recover_zoom_overlay`（Switch 放大模式双帧确认自愈）**：继承 `pyside6` `zoom_recovery.py`，**间隔 `0.1s` 连续两帧**检出 `缩放 / 锁定 / 重新调整` 才触发双按 `HOME` 恢复脚本，执行后再连验两帧确认退出，每一步前后均响应停止信号。
5. **`LiveProbes`（实时只读监看探针）**：预览眼睛匹配红/绿框探针（优先级：`手动预览 > 自动任务 > 空闲`）+ 实时 Advances 数学推算节拍器。

---

### 4.13 `bdsp_automation`（BDSP 自动化工作流双引擎 — BDSP 专属）

仅设两个权威状态机执行器：**`HuntRunner`（自动定点统一工作流）** 与 **`TidRunner`（自动刷 TID 工作流）**。

#### A. `HuntRunner`（统一承载自定义脚本定点与托管全自动配方）

1. **声明式配方驱动（`HuntRecipe`）**：
   - `HuntRecipe::Custom`：编排用户配置的测种、过帧、过场重测、撞闪、逃跑/重开 `.ecs` 脚本；
   - `HuntRecipe::Managed("bdsp-starter")`：完整移植 `pyside6` `starter_flow.py` 实战逻辑——内置固定测种/重开脚本，采用**独立 `DialogObserver` 观察协程（HSV 白底对话框提取 + 简繁锚点词 `怎么回事 / 想还+博士 / 搞什么 / 要选哪`）与主协程 Project_Xs 时钟严格解耦**的设计，确保 OCR 推理耗时绝不阻塞两次关键时钟定拍按 `A`；启动前校验固定 `200` 帧窗口下的 `delay` 合法上界，按 `387 / 390 / 393` 自动生成选球确认动作。
   - 两段倒计时任一归零时，已迟到超过 `150 ms` 就放弃本轮选球。回放同时覆盖准点按键和超时跳过。[御三家两段定拍的归档实现](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/starter_flow.py#L277)
2. **双层参数冻结契约（Two-Level Immutability）**：
   - **任务级冻结（`RunFrozen`）**：物种、配方/脚本、测种配置、启动入口（`从测种脚本开始 / 从捕获 Seed 开始 / 从校正开始`）在启动瞬间拍快照锁定，运行期间修改界面草稿绝不干扰当前运行；
   - **轮次级冻结（`RoundFrozen`）**：每轮开局读取最新 **`TargetFilter[]`（多组目标筛选条件）** 与 **`DelayStrategy`（延迟策略）**，锁定本轮目标搜索条件与整数 `Delay`；运行中用户在界面微调筛选条件或 Delay 策略，本轮保持稳定不跳变，安全地从**下一轮**生效。
3. **过帧、校正与容错闭环**：
   - 支持分段过帧、接近目标预留帧切入过场校正（`EXIT_RESEED`，最多尝试 2 次）、带预期帧提示 `expected_advances_hint` 的普通校正（`REIDENTIFY`）；
   - 校正连续失败时按策略重开新一轮，或切入 `recapture_seed` 补救重测种（受单次补救上限与全局连续测种失败 `5` 次熔断保护）；
   - 轮次切换自动调用 `recover_zoom_overlay` 自愈误触的 Switch 放大模式。
4. **反查唯一闪保护铁律（`reverseGuard`）**：
   - 撞帧后若出场间隔判定为“未闪”，自动执行双页能力面板 OCR 并反查实际命中帧：
     - 命中普通个体：将实测帧偏移记入 `(species_id, mode_key)` 对应的 `DelaySample` 样本库，执行逃跑/重开进入下一轮；
     - **若反查出的唯一候选帧实为闪光个体（说明出场计时偶发漏判）**：立即触发 `reverseGuard` 保护停机，**严禁执行重启或逃跑脚本**，完整保留屏幕闪光现场并触发高优通知。

#### B. `TidRunner`（自动刷训练家 ID 工作流）

1. 支持从开局重开测种脚本起步，或直接从捕获 64 次小卡比兽眨眼起步；
2. 驱动 `MunchlaxAdvanceCounter` 实时推进帧数并向界面广播预计命中剩余毫秒 `etaMs` 及滞后诊断指标；
3. 按 `triggerAdv = targetAdv − delay` 调度玩家配置的取名脚本。触发前按单调时钟复核当前 Adv，已错过则按轮次策略处理。准点时只启动一次脚本，确认键由脚本发出，随包 `取名.txt` 已以 `A DOWN` 起步。默认在脚本完成后停机，请玩家核对游戏内 TID。[归档版取名流程](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L1087)
4. **可选屏幕校验** `TidConfig` 的 OCR 开关默认关闭，旧配置缺字段时取同一默认值。开启后预检 `tid` 区域并要求脚本结束时已显示 TID。读取六位 `Display TID`（保留前导零），匹配则记已验证命中，明确读出不同值才按反查窗口和未命中策略处理。缺帧、超时或读数不可靠时保留现场停机并提示人工核对。

---

### 4.14 `bdsp_ledger`（BDSP 纯内存会话级同源运行账本 — BDSP 专属）

- 彻底根治旧版 4 处状态分裂：当前活跃运行的实时轮次/阶段/时间轴/最近反查面板，与历史记录页展示的每轮 Seed、生效筛选条件与 Delay、实测命中帧及最终 `StopReport`（含停机原因码、结构化期望/实测对比表 `evidence[].compare`、命中或触发 `reverseGuard` 时的**现场定格画面内存快照**，以及 `ControllerNeutral` 归中操作回执），**100% 出自同一个 `RunLedger` 单一事实源**；
- **纯内存会话级生命周期**：继承 `pyside6` `history_archive.py` 的纯内存存储与 `epoch` 非阻塞快照机制——进程存活期间供窗口重开与历史面板毫秒级查阅，查看或清空历史绝不阻塞自动任务；关闭软件后历史运行轮次自动释放，零本地数据库迁移负担（跨重启持久化仅限 `bdsp_config_store` 的 `DelaySample` 校准样本库与 `LogHub` 日志文件）；
- 在运行进入终态时向外发出标准化的终态事件（含现场锁帧 PNG 快照引用），使得 `bdsp_automation` 无需直接依赖通知模块。

---

### 4.15 `notifier`（跨游戏通用旁路通知服务）

- 零桌面宿主耦合、零 BDSP 领域概念：接收外部桥接传入的运行终态事件（`Completed / ReverseGuard / Failed / Stopped`），内置纯 HTTP 的 **QQ 官方机器人推送**（完整保留 `pyside6` `qq_service.py` 的单聊 `user_openid` + 群聊 `group_openid` 双目标勾选与内存缓存帧直编附图，不触发额外截屏）；
- **宿主窄接口反转（`ToastSink` / `SecretCipher`）**：Windows 原生系统 Toast 与 DPAPI `AppSecret` 加解密通过窄 Trait 定义在 `notifier` 边界上，桌面运行态由 `tauri-shell/` 注入真实实现，无头 CLI 与 `core_scenarios` 测试态注入内存桩，确保 `crates/` 100% 纯净无头可编译可测；
- 严格旁路隔离：任何网络抖动或鉴权错误仅记录告警日志，绝不影响自动任务停机状态。

---

### 4.16 `bdsp_core_gateway`（无状态水位线快照与契约门面 — BDSP 专属）

- 本身不存独立业务状态，聚合各模块的权威状态切片（`State Slices`，每个切片带单调递增水位线 `seq`）与追加流（`Log / Timeline / RecordedScriptLine / OverlayTick`），并在组装期将 `bdsp_ledger` 的终态事件流单向桥接给 `notifier`；
- 窗口重开时先订阅并暂存增量，再取 `core.snapshot()`。按各切片 `seq` 丢弃已包含的事件，应用较新的增量。追加流带可续读游标，缺口超出保留范围时重新同步。验收覆盖快照请求期间恰好停机与换源的窗口。
- 8 个跨游戏通用底座 Crate 的公开契约数据结构通过可选 Cargo `feature = ["specta"]` 条件派生 `specta::Type`，由 `bdsp_core_gateway` 在编译期零样板代码直出前端 `CoreContract` TypeScript 类型，从根源消灭前后端字段失配与重复 DTO 转换代码。

---

## 五、防移植失真四条硬性测试纪律与 `core_scenarios` 剧本表

验收分别覆盖归档入口、Rust 模块、无头业务回放和 Windows 宿主。各工作包交付时先运行对应层的用例。

### 5.1 四条硬性测试纪律

1. **从 PySide6 玩家入口提取差分语料**
   - 在 §1.1 固定提交上保存可重跑的提取器、对应脚本和测试数据。记录相对单调时间、原始帧或 ROI、配置、串口字节、终态和停机后是否继续发键。可脱敏的字段在导出时处理。
   - `bdsp_rng` 覆盖静态、御三家、漫游、ID、IV、八种 Delay 和 40/64/7/20 眨眼。普通校正加入提示窗落空后全范围找回、恰好命中第 1,000,000 帧的用例。
   - `ecs_runtime` 通过归档入口运行 `script/` 中的阿尔宙斯、冥王龙、御三家和取名脚本，对拍实际按键报文、等待时长与最终分支。
   - `ecs_assets` 和 `bdsp_config_store` 使用 GB18030 脚本、原始 `.IL`、Project_Xs 配置及脱敏的 `QSettings` 数据。使用旧配置从玩家入口算出首次 Delay，供迁移后复算。
2. **使用真实数据验证边界**
   - 对 BGRA 使用带行尾填充的原始帧，对 YUY2 和 NV12 使用真实打包或分平面字节，验证行对齐、裁剪位置及 RGB/BGR 色彩顺序。
   - 图像匹配用录制帧独立对拍。涉及 OCR 的验收加载真实 ONNX 模型与游戏截图，覆盖红字笔记页、`66 -> 6` 掉位、Switch 缩放提示和御三家白底对话框。
   - 文件系统与打包边界：所有读写与内置资源加载测试必须在**含中文及空格的路径**与**只读内置资源目录权限**下通过；
   - 前后端契约边界：废除手写 1800 行 `sample/backend.ts`，前端测试直接消费 `specta` 生成类型与 Rust `core` 录制的真实切片快照。
3. **快速输入与挂起点故障注入**
   - 在键盘钩子、串口仲裁、帧广播层注入毫秒级快速连按、多键交错按放、慢消费者并发读帧，锁死“按下必有松开、不吞边沿、不乱序覆盖”；
   - 在脚本、翻页 OCR、Hunt 与 TID 各个可取消的 I/O 或等待边界注入重复停止、串口掉线或视频断流。断言对应代数的回执、`Stopping -> Idle`、待写数据的结果，以及终态之后旧任务发出的串口字节数为零。
4. **无头回放和 Windows 宿主分层验收**
   - `core_scenarios` 组装生产 Crate，在边界注入有采集时间戳的帧序列、可控时钟、虚拟串口及通知接收端。A-core 直接喂规范化按键边沿，B/C/D 从正常业务入口启动。Windows 宿主另跑 A-win，用真实窗口和输入法验证 OS 行为，最终用真 EasyCon 检查输出。

### 5.2 回归剧本与执行环境

| 剧本分组 | 锁死的核心固定场景 | 关键断言指标 |
| :--- | :--- | :--- |
| **A-core · 无头手柄** | 输入按下/松开边沿、快速组合键、切换手动通道的启用状态、自动任务抢占、断线与换代 | 虚拟串口逐包比对 `SwitchReport`，旧代动作全部失效，归中写入与失败可区分 |
| **A-win · Windows 宿主** | 打开 `#/pad`，中文输入法下按键，切主窗、预览窗与文本框，用 `Esc` 切待机，关闭浮窗再重开 | 验证真实焦点、事件透传、松键、卸钩与重新挂载。将同一段输入产生的报文与 A-core 期望比对 |
| **B. 自动定点（`Hunt`）** | 1. 满足归档判闪条件时停机并触发通知，单测覆盖两阶段各自的 OCR 超时<br>2. 未闪 -> 笔记页红字 OCR + 按 `RIGHT` 翻能力页六维 OCR -> 反查实际帧 -> 写入 `DelaySample` 与中途修改筛选条件均在下一轮生效 -> 重开循环<br>3. **`reverseGuard` 反查唯一闪保护**（计时漏判但面板反查唯一命中闪光 -> 原地紧急停机锁帧保留现场，绝不发重启键）<br>4. 普通校正失败切 `recapture_seed` 补救与连续 5 次失败熔断<br>5. 轮次间双帧确认检出 Switch 放大框 -> 双 `HOME` 自愈续跑<br>6. **御三家托管配方 `Managed("bdsp-starter")`** 双线程时钟定拍多轮闭环 | 串口发出的脚本按键时序、`RunLedger` 轮次账本、`RoundFrozen` 跨轮生效值、`StopReport` 结构化对比证据/锁帧快照与 `ControllerNeutral` 回执完全一致 |
| **C · 自动 TID** | 64 次眨眼，按规则用 `ZR` 保活，捕获完成时跳过最后一次保活。错过触发帧时按轮次策略处理，准点时执行一次取名脚本。覆盖默认人工核对、可选 OCR 命中、明确不符和读不清 | 脚本首条 `A DOWN` 只出现一次，错过时无取名报文。默认路径无需 OCR 配置。读不清时保留现场，只有明确不符且配置允许才续跑 |
| **D · 独立 `.ecs` 脚本** | GB18030 脚本、`IMPORT` 和 `.IL` 图像/文字标签，`WAIT` 中暂停、热改、恢复并结束 | 比对按键字节、等待剩余量、释放回执。文字标签样例得 `50`，阈值两侧进入各自的旧版分支 |

---

## 六、实施里程碑

各阶段描述一次可验收的交付。可并行的实现按[第七章任务表](#parallel-tasks)开工，各模块按已交付的接口逐步接入。

### Phase 0 · 固定参照与开发入口

从归档入口提取离线语料（T01）、建立 `crates/` 工作区和 CI 及首版跨模块契约（T02）、录制 PySide6 实机基线（T03），三项可同时开工。将可重跑的提取器和语料保存在 `crates/test_corpus/`，按领域陆续交付。

### Phase 1 · 首条 Windows 真机链路

打通主角 40 次眨眼求 Seed、一路真实采集、眼睛匹配、EasyCon 归中、停止仲裁和最小 Tauri 预览。用定格原帧裁出本次模板，手动测种走之后自动化也会调用的 `bdsp_actions` 入口。M1 在一张采集卡和一块 EasyCon 上验收**预览 → 测种 → 停止或拔线 → 重连 → 再次启动**，另测读取卡住时关窗能在配置的期限内结束。

### Phase 2 · 扩展可独立交付的模块

按接口分别交付剩余 RNG、配置与 Delay 导入、脚本和资产、OCR 与 `.IL`、大表和日志、运行账本及通知。各自消费归档语料。采集卡兼容后端和 OBS 捕获可同时用录制缓冲开发，在 M1 通过后复用同一套设备验收办法。

### Phase 3 · 业务组装与无头回放

交付共享动作、Hunt 自定义流程、御三家托管配方、Tid 和 `bdsp_core_gateway`。M2 在无窗口环境运行 A-core、B、C、D 及挂起点故障注入，对照按键、候选、冻结参数、终态现场和归中回执。真实浮窗及输入法归入 A-win。

### Phase 4 · Windows 宿主与 React 接线

在首条预览链路上补齐三窗口、键盘钩子、剪贴板、文件框、DPAPI、Toast 与更新排空。A-win 在窗口/手柄接口就绪时即可提前验证。前端按 `specta` 生成的契约逐页接入，使用 Rust 录制切片验证窗口恢复、预览框选与可选 TID OCR。`synthetic` 开发入口覆盖原有预览场景后移除手写样例后端。

### Phase 5 · 分发验收与切换

M3 使用 Windows 分发包走查 MSMF、DirectShow、WGC、EasyCon、中文及空格路径、旧配置导入、关窗和更新。记录代表设备与遗留差异。M3 通过后再切换桌面入口、清理 Electron 和 C++ 补丁构建链，并更新[项目说明](../README.md)与[使用指南](USAGE.md)。

<a id="parallel-tasks"></a>

## 七、并行开发与任务依赖

**第一批直接分派 T01、T02、T03。** 三者分别占用归档版离线环境、Rust 工作区和真机。下一批优先让数学、视频、串口、图像匹配、仲裁和最小宿主各自开工，汇合到 M1。其余有归档样本和接口的工作也可同时推进。

表中的“何时可以开工”用于排人，“完整联调所需交付”用于判断何时能报完成。括号注明可提前交付的接口或子功能。例如取名脚本执行和 64 次捕获先就绪时，就可以调默认 TID 路径，屏幕 OCR 后接。M1、M2、M3 是联合验收。

```mermaid
flowchart LR
    first["T03 旧版实机记录、T09 最小宿主、T10 测种"] --> m1["M1 首条真机验收"]
    core["T16 标签、T17 脚本、T25 业务网关"] --> m2["M2 无头业务回放"]
    m1 --> drivers["T27 其他采集后端实测"]
    drivers --> m3["M3 Windows 分发包验收"]
    m2 --> m3
    desktop["T26 Windows 宿主、T28 前端接线"] --> m3
    m3 --> switchEntry["T29 切换入口与清理"]
```


### 7.1 可立即分派的三项工作

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T01** 归档入口与离线语料 · `crates/test_corpus/` | 立即 | 无 | 固定 §1.1 的源码与依赖。首批交付 40 次眨眼、取名脚本轨迹、`.IL` 得 50 和按物种保存的 Delay 样例。随后按领域补齐 §5.1 的语料。每份带提取命令、输入与期望结果。 |
| **T02** 工作区与接口 · `crates/`、CI、契约导出 | 立即 | 无 | CI 能编译、运行单个 Crate 并生成一份 TS 类型。交付帧格式/时间/代数、输入边沿、租约/回执、取消与时钟、终态事件、快照序号及脚本输入/标签回调的最小接口示例，类型由生产模块维护。 |
| **T03** PySide6 真机对照 · Windows 测试环境 | 立即，有采集卡和 EasyCon | 无 | 记录设备型号、采集格式、脚本/配置、帧的相对时间、按键顺序、停止与重连结果。保存可重放的 40 次眨眼原始观测，让新旧实现能在同一输入上比较 Seed。 |

### 7.2 首条真机链路的并行工作

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T04** 40 次眨眼与 Seed · `bdsp_rng` | T01 首份眨眼样本可用时 | T01、T02 | 交付 `Xorshift128`、Seed 表示和主角求解。相同观测的眨眼序列、Seed 与推进量逐项一致。 |
| **T05** 首个采集后端与 `FrameHub` · `video_hub` | T02 帧接口就绪时 | T02 | 交付 synthetic 与目标采集卡支持的一路原生后端，优先 MSMF。帧有单调时间和代数，定格帧换源失效，慢预览读者不会拖住采集。 |
| **T06** EasyCon 串口与租约 · `controller_port` | 取得 T01 协议样本和 T02 输入接口后 | T01、T02 | 握手、手柄报文、AMIIBO 和抢占按旧协议对拍。验证写成功、写失败、写超时、旧租约失效和松键顺序。 |
| **T07** 像素转换与眼睛匹配 · `vision_ops` | 取得 T01 帧样本和 T02 帧接口后 | T01、T02 | 测行步长、色彩通道、重复帧、NCC 阈值附近的判定。输出 ROI、分数和位置，供录制帧与真机共用。 |
| **T08** 运行槽与停止排空 · `arbiter` | T02 发布取消和回执接口后 | T01、T02 | 预检、互斥、取消与关窗可单测。重复停止只产生一次释放结果，拔线能从 `Stopping` 回 `Idle`，报告有失败原因。 |
| **T09** 最小 Windows 宿主 · `tauri-shell/` | T02 帧、状态与控制接口就绪时 | T02 | 用固定二进制帧验预览刷新、定格框选、启动/停止和关窗。提供可接入生产服务的命令入口。 |
| **T10** 手动 40 次测种入口 · `bdsp_actions` | T04、T05、T06、T07 的接口就绪时 | T04、T05、T06、T07、T08 | 从原帧和玩家裁出的模板求 Seed。40 次采样只在第 10、20、30 次发 `ZR`，记录停止及设备换代结果。 |
| **M1** 首条真机验收 | T03 可提前准备设备与操作记录 | T03、T09、T10 | 真机测种跑通，同时将同次录制交给两版重放，比对 Seed、推进量与按键。分别主动停止、拔串口、断视频、让读取阻塞并关窗。记录配置的截止时间、实际耗时与回执，重连后能再测一次且无旧代按键。 |

### 7.3 可与首条链路交叉开发的模块

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T11** 生成、IV 与 Delay 数学 · `bdsp_rng` | T01 有对应向量即可分项实现 | T01、T04（Seed 与步进接口） | 静态、御三家、漫游、ID、筛选组、IV 反推、八种 Delay 对拍。并行分块仍返回相同顺序的候选。可先交付 Delay 计算给 T13。 |
| **T12** 进阶眨眼与计数 · `bdsp_rng` | T01 有小卡比兽和校正样本时 | T01、T04（Seed 与步进接口） | 64 次小卡比兽、7/20 次校正、ETA 与迟到判定对拍。普通校正复用同一观测回退并包含第 1,000,000 帧，噪声校正按原窗口规则。 |
| **T13** 旧配置、模板与 Delay 导入 · `bdsp_config_store` | T01 的 QSettings 样例可读时先做解码 | T02、T11（Delay）、T14（原子写入） | 接入只读旧设置，导入前后首次 Delay 一致。重复导入、中断重试、单物种损坏分别验收。新观测按模式写入，御三家缺模板时引导自截。 |
| **T14** 脚本与标签资产 · `ecs_assets` | T01 的真实脚本和 `.IL` 样例可读时 | T01、T02 | 先交付可共享的原子写入函数。验证旧编码和换行无损往返，检查 `IMPORT`、覆盖层、`.IL` 及只读中文路径下的 `ScriptBundle`。 |
| **T15** OCR 模型与推理 · `vision_ops` | T01 有游戏截图时即可准备模型和裁剪样本 | T01、T07（像素输入） | 单行识别和检测加识别在真实截图上对拍。各自记录 CPU、DirectML 的准确读数、置信度和耗时，向调用方返回读不清的结果。 |
| **T16** `.IL` 评分与扩展算子 · `vision_ops` | T01 的图像标签和文字分支样例可独立开工 | T07、T14（标签读写）、T15（文字与置信度） | 按方法编号检查分数和坐标，验证旧方法的零分行为及 107 的置信度乘积。与 T17 在 D 剧本合验真实脚本按键。 |
| **T17** 脚本编译、解释与录制 · `ecs_runtime` | T01 有轨迹、T02 定下 `GamepadSink` 与 `LabelEvaluator` 后 | T06、T14 | 按键脚本、`WAIT` 暂停、恢复、热改、录制及 `ALERT` 接口可独立交付。标签回调可先用夹具验分支，D 剧本接入 T16 的生产实现。 |
| **T18** 分页表、导出与日志 · `table_and_logs` | T02 有分页和取消接口时 | T02、T08（后台作业取消） | 验证百万行分页、排序与导出。已取消的导出保留原目标文件，日志能关联到运行与轮次。 |
| **T19** 会话账本 · `bdsp_ledger` | T02 发布终态与快照字段后 | T18 | 活跃状态、历史、锁帧和停机报告来自同一轮。清历史与任务并发时，终态证据和 Delay 样本归属正确。 |
| **T20** 终态通知 · `notifier` | T02 定下终态输入与宿主接口后 | T01、T02 | 用测试接收端检查单聊/群聊目标、附图、凭据接口与错误记录。发送失败时自动任务仍正常结束。 |

### 7.4 工作流、桌面与合并顺序

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T21** 进阶业务动作 · `bdsp_actions` | 眨眼、OCR 与脚本各自接口可用时分项开工 | T10、T12、T15、T17（按键执行） | 交付 64/7/20 次采集、双页 OCR、对话计时、缩放恢复与探针。用回放检查保活、翻页次数、掉位重读及各步取消。 |
| **T22** Hunt 公共流程与自定义配方 · `bdsp_automation` | T02 有运行契约、T01 有定点轨迹时 | T08、T11、T13、T17、T19、T21 | 先交付配方入口与两级参数冻结，再打通自定义流程、校正回退和反查。唯一星闪或方闪保留现场并停机，后续重开/逃跑报文数为零。 |
| **T23** 御三家托管配方 · `bdsp_automation` | T22 约定配方入口后即可用录制画面开发 | T22（配方入口及冻结）、T21（对话观察与时钟动作） | 独立观察协程与定拍时钟完成多轮。两段关键按键相对归零时刻迟到超过 150 ms时放弃本轮，覆盖视窗未就绪和 OCR 慢的情况。 |
| **T24** 自动 TID · `bdsp_automation` | T01 有取名轨迹、T02 有时钟和运行契约时，可与 T22 同时开始 | T08、T11（ID）、T12、T13、T17、T19、T21（64 次采集，按需 OCR） | 准点只启动一次取名脚本，错过时不补按。分别验收默认人工核对和可选 OCR 的匹配、明确不符、读不清三种结果。 |
| **T25** 快照、事件与 TS 契约 · `bdsp_core_gateway` | T02 后按生产者逐个接入 | T19、T20、T22、T23、T24 | 切片及追加流能恢复窗口状态，快照交界处的停机可见、终态通知只投递一次。导出生产类型与录制切片给前端。 |
| **M2** 无头业务验收 · `core_scenarios` | T01、T02 就绪即可写场景驱动，各组分开回放 | T16、T17、T25 | A-core、B、C、D 均使用生产模块。逐项比对字节、时间、候选、冻结值、终态现场和释放结果，覆盖等待处的取消与故障。 |
| **T26** Windows 宿主与 A-win · `tauri-shell/` | T09 窗口与 T06 手动输入接口就绪即测焦点和钩子 | T06、T08、T09、T20（宿主接口） | 三窗口、预览、输入法/卸钩、文件框、剪贴板、DPAPI、Toast 与更新排空接线完成。A-win 用真实焦点和相同期望报文验收。 |
| **T27** 其余采集后端 · `video_hub` | T05 定下 `CaptureSource` 后可分文件实现 DShow、WGC 或其余未覆盖后端 | T05、M1（设备恢复验收方法） | 覆盖 MSMF、DShow、WGC 与 synthetic。真实采集卡和 OBS 投影分别验证换源、最小化/关闭、重新打开与中断恢复。 |
| **T28** React 页面接线 · `frontend/` | T02 有生成类型即可改适配器，T25 每交付一个真实切片即可接一页 | T25、T26 | 用真实快照验证主窗重载、定格框选、TID 选项和终态证据。`synthetic` 开发入口可运行原有场景，再清理样例后端。 |
| **M3** Windows 分发包与旧版兼容验收 | 已有可运行切片即可准备验收步骤和分发包 | M1、M2、T26、T27、T28 | 生成包含模型、运行时和只读资源的 Tauri 候选分发包，新装和导入旧设置各走一次。复验三条真实视频路径、EasyCon、中文路径、关窗/更新、QSettings 导入及代表性的 Hunt/御三家/TID 任务，保留可回到旧版的运行入口至验收通过。 |
| **T29** 切换入口与清理 · 分发脚本、`desktop/`、用户文档 | M3 通过后 | M3 | 切换默认启动与打包入口，清理已被替换的 Electron 胶水和 C++ 补丁链。按 README 在干净目录构建并完成一次启动和停止。 |

### 7.5 开发可以并行，以下操作按顺序执行

- **第一次真机联调**先让预览壳 T09 和生产测种入口 T10 各自可运行，再拿 T03 的设备与记录做 M1。发生阻塞时先查采集能否限时回收、串口回执是否属于本次连接，再增加其他采集后端。离线算法、脚本和配置线可继续交付。
- **脚本与 OCR** 可分别开发解释器 T17、推理 T15 和标签方法 T16。先用固定评分测解释器分支，待实际标签读取及评分接通，再验旧 `.ecs + .IL` 的最终报文。图像与硬件的回放均使用真实生产实现。
- **两个业务流程** 可同时开发 Hunt 和 Tid。御三家依赖 Hunt 的配方入口和冻结契约，入口交付后即可与自定义配方并行。先交付各流程的真实终态，再验网关恢复、通知与对应页面。
- **共享文件与设备** `bdsp_rng` 的生成器、眨眼求解器各用独立源文件，`vision_ops` 的像素、OCR、标签模块同理。对共享 DTO 的修改先合入其 Rust 定义，再生成 TS 并更新消费方。用同一张采集卡、同一串口或同一桌面的全局钩子做实测时错开时段，独立设备和无头回放可以同时运行。
- **切换发布** M1 的真机报告、M2 的无头结果和 A-win 的 Windows 证据都进入 M3。分发包验收通过后，T29 再切换入口和清理旧链路。
