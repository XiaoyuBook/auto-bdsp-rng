# Auto BDSP RNG 纯 Rust 内核 + Tauri 桌面架构与迁移设计规范

- **定稿日期**：2026-12-05
- **适用范围**：将项目从现有过渡态 Electron（`desktop/` + C++ `poke-runtime.exe` 补丁层）与归档分支 `archive/pyside6` 迁移至 **Headless Rust `core/` Workspace + 超薄 Tauri `shell/` + React `frontend/`**。
- **核心目标**：零路径依赖重构软件分层，100% 继承 `archive/pyside6` 长期实战验证的领域行为与防呆细节，建立跨宝可梦世代可复用的通用硬件/视觉/脚本底座，并用双层自动化测试彻底锁死各模块契约与固定业务剧本。

---

## 一、总体设计原则与核心定案

### 1.1 代码参考基线准则（骨架从零干净设计，血肉对齐 `archive/pyside6`）

1. **业务行为权威基准**：`origin/archive/pyside6` 是经过长期实机跑闪、刷御三家、刷 TID 验证的稳定可用版本。凡涉及算法数值、眨眼判定、防黑屏保活、双页 OCR 防误判、Switch 放大自愈、御三家双线程时钟、停机安全排空等业务规则，**一律以 `archive/pyside6` 的实战语义为准**。
2. **架构骨架零路径依赖**：
   - **不照搬 `archive/pyside6` 的代码组织**：彻底消除其 `main_window.py` 数千行大泥球、散落的十几个布尔锁以及界面与业务线程互绑的历史包袱；
   - **不盲信 `main` 分支（`desktop/`）的过渡实现**：`main` 分支尚未经过正式实机检验，重构时直接废除其中的绕路设计（如 JS/C++ 双脚本引擎分裂、前台网页 `keydown` + 后台 PowerShell 动态编译 C# 的双轨虚拟手柄、400ms Base64 PNG 跨进程广播、43 个散碎命令式状态补丁事件、手写 1800 行 `sample/backend.ts` 假后端等），仅参考 `frontend/` 所需展示的数据字段。

### 1.2 六项核心产品与技术拍板

1. **纯 Rust RNG 计算（移除 C++ PokeFinder 静态库构建链）**
   - BDSP 所需的全部 `Xorshift128`、`Xoroshiro128+`、眨眼还原求解器与静态/御三家/漫游生成器本质约 720 行纯整数位运算 + 静态物种 JSON。直接用安全 Rust + `rayon` 多核并行实现，通过黄金向量与 `pyside6` 100% 逐字段对拍。
2. **Windows 原生视频采集 + 纯 Rust 视觉算子（彻底移除 OpenCV）**
   - 移除 60MB+ `opencv_world` 动态库；使用微软官方 `windows` crate 直接驱动 `Media Foundation (msmf)`、`DirectShow (dshow)` 与 `Windows Graphics Capture + D3D11 (wgc)`（抓取 OBS 投影窗口）；使用纯 Rust 实现积分图 `TM_CCOEFF_NORMED` 模板匹配、`MJPEG` 编解码与 RGB/HSV 像素特征算子。
3. **进程内 `ort` 双路径轻量化 OCR**
   - 移除无用的 180° 方向分类模型（`cls`），进程内通过 `ort`（ONNX Runtime，支持 DirectML / CPU AVX2）常驻轻量化 PP-OCR Mobile `det + rec` 模型（后续可随时无感替换升级自训或新版识别模型）：
     - **单行直通路径（`rec-only`）**：已裁剪单行小框（六维数值、TID 数字、单个词条、战斗按钮）跳过 `det` 直接推理，毫秒级返回；
     - **区域检测路径（`det + rec`）**：大块区域（出场对话框、整页能力/笔记面板、全屏缩放提示）先检测文本行再逐行识别。
4. **不内置任何眼睛模板 PNG**
   - 无论自定义流程还是托管全自动配方（如御三家），仓库与安装包均不再内置任何模板 PNG；统一由用户在实时或定格画面中框选保存，彻底移除旧版内置模板拷贝与只读模板锁逻辑。
5. **统一两大顶层自动化工作流（`Hunt` 与 `Tid`），不设独立第三工作流**
   - 御三家全自动本质上属于自动定点的一种，区别仅在于测种/重开脚本与对话推进时序由软件托管固定。将其建模为 `Hunt` 工作流内的声明式配方 `HuntRecipe::Managed("bdsp-starter")`（与用户自由配脚本的 `HuntRecipe::Custom` 并列），为后续拓展阿尔宙斯、帝牙卢卡等全自动定点预留统一架构口。
6. **原生伊机控（EasyCon）能力覆盖范围**
   - **第一档（全量内置）**：串口枚举与握手、全 14 键 + 8 向十字键 + 360° 双摇杆、`0x91 AMIIBO` 槽位切换指令、停机强制归中、100x100 置顶状态浮窗 + 页内可点击手柄面板 + 原生全局键盘映射、全语法统一可暂停/热修改 `.ecs` 脚本引擎、手动操作实时录制。
   - **第二档（底层能力先行，UI 留白）**：底层一次性实现 `.IL` 全部 12 种搜图算子、`.IL` 文字标签转 `ort` OCR 相似度求值、以及 `.IL` 文件的结构化读写与试算接口（确保任何外部 `.ecs + .IL` 脚本包直接兼容运行）；现阶段暂不开发可视化 `.IL` 标签制作器 UI，后续设计好 UI 后直接挂载现成接口。
   - **第三档（明确不做）**：不做单片机 `.hex/.bin` 固件刷写与蓝牙板 Amiibo 文件烧录、不做电脑外接物理手柄（XInput）直通转发、不做像素画涂鸦打印与远程联机群控。

---

## 二、两条全局架构铁律

### 铁律 1：跨游戏通用基础 Crate 与 BDSP 领域 Crate 物理隔离

当前阶段只开发 BDSP 所需功能（不写超前空壳代码），但在 Cargo Workspace 中将 **与具体宝可梦世代无关的底座能力** 和 **BDSP 专属玩法逻辑** 物理拆分为不同 Crate：
- **通用底座 Crate** 内严禁出现 `seed0/seed1`、`munchlax`、`493 图鉴`、`BDSP 25 性格词表` 等任何 BDSP 专属类型或常量；
- 未来拓展火红叶绿（FRLG）、绿宝石（Emerald）或后续世代桌面工具时，通用底座 Crate 可零修改直接复用。

### 铁律 2：模块级独立行为锁 + 防移植失真双层测试体系

- 每个 Crate 仅通过纯数据结构（Plain Struct/Enum）或窄接口（Narrow Trait）与外部通信；修改任意单一 Crate 时，运行 `cargo test -p <crate>` 即可独立验证该模块契约，绝不牵连其他无关模块的测试失败。
- 同时在顶层设立中间层零 Mock 的 `core_scenarios` 固定业务剧本回放套件，锁死虚拟手柄、自动定点（含御三家与反查唯一闪保护）、自动 TID、脚本暂停热改等核心端到端流程，杜绝“零件单测全绿、组装链路断掉”的移植事故。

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
        VIS["vision_ops (裁剪编解码 / 积分图 NCC / .IL 12 算子 / 进程内 ort 双路径 OCR)"]
        VID["video_hub (MSMF / DShow / WGC OBS / Synthetic + FrameHub + PinnedFrames)"]
        CTRL["controller_port (EasyCon 串口协议 / 抢占式 Lease / RAII 强制归中回执)"]
        TBL["table_and_logs (列式分页大表 / 两阶段可取消导出 / 结构化环形日志总线)"]
        NTF["notifier (旁路终态通知 + QQ 机器人带图推送 + ToastSink/SecretCipher 窄接口)"]
    end

    FE -->|"IPC Commands + Events + bdsp-preview://"| SH
    SH --> GW
    SH -.->|"原生 VK_CODE 按键直通"| CTRL
    SH -.->|"零拷贝读取预览流 / 定格帧"| VID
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
| **04** | `controller_port` | L0 硬件与控制 | **跨游戏通用** | EasyCon 串口握手协议、高低两级抢占租约 `ControllerLease`、RAII 停机强制归中回执 |
| **05** | `vision_ops` | L0 视觉与推理 | **跨游戏通用** | 裁剪编解码、HSV 掩码、积分图 `NCC`、`.IL` 全量 12 算子、进程内 `ort` 双路径 OCR |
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
- **纯外观偏好本地化**：`zoomFactor`、窗口尺寸位置、`previewAlwaysOnTop`、`monitorCollapsed`、`monitorWidth` 全部留在外壳层持久化，不进入 `core/`；
- **薄系统桥接（`ShellBridge`）与宿主窄接口注入**：原生保存路径选择框 `pickSavePath`（导出大表前先选路径）、系统剪贴板文本写入、打开外部目录/链接、自更新安装器，并向 `notifier` 注入 Windows 原生 `ToastSink` 与 DPAPI `SecretCipher` 实现；
- **零 Base64 预览协议（`bdsp-preview://`）**：直接映射 `live` 实时流、`pinned/<frameId>` 定格帧与 `draft/<draftId>` 模板草稿二进制图片字节，彻底消灭 IPC JSON Base64 大图传输；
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
  - 保留首帧超时与运行中 `1s` 无新帧触发 `NO_FRAMES` 断流告警。
- **带代数保护的定格帧池（`PinnedFrames`）与按需预览节流**：
  - 定格画面框选时锁定引用返回 `frameId`；一旦重连或换源（`video_generation` 递增），旧定格帧立即失效报 `FRAME_EXPIRED`；
  - 仅在预览端活跃订阅时按目标帧率编码预览 JPEG，后台无人看画面时零编码开销。
- **硬边界**：与串口模块完全物理隔离；只读共享不设业务独占锁。

---

### 4.4 `controller_port`（跨游戏通用伊机控串口、抢占租约与强制归中）

- **独立极速串口扫描与原版 EasyCon 协议栈**：毫秒级枚举 COM 口、`115200 / 9600` 握手（`0xA5 / 0x81 -> 0x80`）、全按键 + HAT + 左右摇杆 `0..255`（含任意角度极坐标换算）报文编码、`0x91 AMIIBO` 槽位指令、以及 `connection_generation` 断线代数隔离（重连后旧任务立即收到 `CONTROLLER_LOST`）。
- **高低两级控制权仲裁**：
  - 低优先级 `ManualChannel`（仅无租约时放行虚拟手柄与键盘操作）；
  - 高优先级独占 `ControllerLease`（自动流程、脚本或翻页动作申请瞬间立即清空手动按住状态并下发一次归中；持有期间静默拦截一切手动输入）。
- **RAII 停机强制归中与物理回执（`ControllerNeutral`）**：
  - `ControllerLease` 释放、暂停或异常 Drop 时，强制向串口发送 `全键松开 + 双摇杆 (128, 128)`，并产出三态物理回执：`DeviceAck`（收到 `0xFF` 确认）、`SerialWrite`（已写串口无回包）、`Failed`（掉线或超时失败，写入停机报告告警）。
- **状态广播与录制钩子**：向外发布实时 `ControllerOutput` 镜像，并提供只读 `ManualTap` 事件流供脚本录制器订阅。

---

### 4.5 `vision_ops`（跨游戏通用视觉算子与进程内 OCR 引擎）

纯内存图像输入 -> 结构化输出，零摄像头连接、零手柄操作、零 BDSP 词表：
1. **图像基础算子**：源像素安全边界裁剪、`RGBA8 <-> Gray8` 转换、内存 PNG/JPEG 编解码、兼容硬件非紧凑行步长（`row_pitch >= width * 4`）的像素读取、以及纯 Rust RGB 转 HSV 颜色掩码与连通框提取（供红字检测、白底对话框定位复用）。
2. **眨眼与通用模板匹配**：
   - `roi == prev_roi` 完全相同帧快速过滤（跳过采集卡重复输出帧）；
   - 积分图加速的零均值归一化互相关 `TM_CCOEFF_NORMED`（与 OpenCV 数学定义严格等价，分数误差 `< 1e-5`，100% 兼容既有 `0.9 / 0.85` 阈值）；
   - 模板有效纹理校验（灰度方差检查，拦截纯黑/纯白无效框选）。
3. **EasyCon `.IL` 全量 12 种搜图算子 + 文字标签算子**：
   - 纯 Rust 实现 `SQ_DIFF`、`SQ_DIFF_NORMED`、`C_CORR`、`C_CORR_NORMED`、`C_COEFF`、`C_COEFF_NORMED`、`STRICT_MATCH`、`STRICT_MATCH_RANDOM`、`OPACITY_DIFF`、`SIMILAR_MATCH`、`EDGE_DETECT_XY`、`EDGE_DETECT_LAPLACIAN`、`EDGE_DETECT_CANNY`；
   - `TESSER_DETECT (107)` 直接桥接内置 `ort` OCR + Levenshtein 字符串相似度（返回 `0..100` 截断整数，与原版 C# 语义一致，免装 Tesseract）。
4. **进程内双路径 `ort` OCR 推理池**：
   - 支持 `rec-only`（单行裁剪框直通）与 `det + rec`（多行文本块检测识别）；
   - 提供三种与具体游戏无关的解码约束：`DigitsOnly { min_len, max_len }`、`DictionaryFuzzy { candidates }`、`FreeText`；`ort::Session` 并发安全，不设阻塞全局锁。

---

### 4.6 `bdsp_rng`（BDSP 纯数学计算引擎 — BDSP 专属）

100% 无状态纯函数，零 I/O、零像素、零锁：
1. **底层伪随机数核心**：`Xorshift128`（含 `SeedState32 <-> SeedPair64` 互转与步进克隆）与 `Xoroshiro128+`。
2. **Project_Xs 眨眼时序状态机与求解器**：
   - 承接 `(timestamp_sec, match_score)` 序列，完整保留 Project_Xs 判定规则：
     - **主角眨眼**：`0.01 < score < threshold` 记单眨（`0`），持续 `> 0.3s` 仍低于阈值升级为双眨（`1`），`> 0.7s` 冷却复位，间隔按 `/ 1.017` 量化；
     - **宝可梦/小卡比兽眨眼**：`0.4 < score < threshold` 记单眨，`> 0.7s` 冷却复位；
   - 支持 40/64 次眨眼初始 Seed 求解，以及带 `expected_advances_hint` 窗口约束的 7/20 次 `reidentify` 位置校正；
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
- **独立生命周期的 `DelaySample` 校准样本库**：按 `(species_id, mode_key)` 分桶持久化，完整保留 `pyside6` `delay_profiles.py` 的 **单宝可梦损坏隔离容错解码** 与 `next_round_number` 单调自增校验，并与历史运行记录彻底解耦（清空历史记录绝不误删校准样本）。

---

### 4.9 `table_and_logs`（跨游戏通用列式分页大表、流式导出与日志总线）

- **统一列式大表引擎（`ColumnarTable`）**：合并旧版重复三套的表格逻辑，静态生成器结果、TID 结果、运行候选帧统一采用紧凑列式内存存储 + 索引数组毫秒级排序过滤 + 分页切片读取；
- **两阶段可取消导出**：配合 `shell.pickSavePath` 流式写出百万行 CSV/TSV 或生成剪贴板文本，统一接入 `arbiter` 的 `job.cancel`；
- **结构化环形日志总线（`LogHub`）**：保留 `pyside6` 的 `summary / context / raw_details` 分层诊断语义与本地会话日志落盘。

---

### 4.10 `arbiter`（跨游戏通用并发仲裁、预检框架与安全停机排空）

提纯 `pyside6` `automation_lifecycle.py`、`start_readiness.py` 与 `main_window.py` 的防撞规则，收拢为纯状态机：
1. **`AutomationRunSlot`（主自动化槽，最多 1 个活跃会话）**：严格遵循 `Preparing -> Running -> Stopping -> Idle` 四态流转；点停止立即切入 `Stopping` 锁死按钮，必须等工作任务完成手柄归中与落盘清理后才回 `Idle`。
2. **`InteractiveToolSlot`（交互式硬件/校准短动作槽）**：承接手动测种/校正、闪光间隔校准、带翻页的全套 OCR 测试，与主自动化槽双向互斥；但不碰手柄的纯静态单框 OCR 试算与模板预览无锁并发。
3. **`BackgroundJobRegistry`（非阻塞后台计算/导出表）**：管理静态搜索、TID 搜索、大表导出（统一 `jobId` 与 `job.cancel`），零硬件锁占用。
4. **可插拔 `ReadinessChecker` 启动前检查门禁**：按任务与启动入口执行只读检查，返回结构化 `Ok / Blocked` 列表，全过才原子签发运行令牌。
5. **`DrainGate` 关窗与更新安全排空门禁**：关闭程序或安装更新时立即封门、广播取消，**严格等待伊机控物理归中完成 + 挂起配置/历史写盘落袋后**才放行退出。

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
3. 目标池最近命中帧若已错过或不足确认提前量，自动重开下一轮；到达触发窗口则在精确单调时刻执行确认按键进入取名页；
4. 调用 `DigitsOnly` OCR 识别屏幕 `Display TID` 数字：与目标池命中值核对一致后停机产出成功报告并触发终态通知；不一致则记录实测值（含附近窗口反查实际帧偏移）并按配置继续下一轮或停机（同步在 `CoreContract::TidConfig` 与前端表单中补齐屏幕 TID OCR 启用开关、`tid` 识别框 `Readiness` 预检、反查窗口及未命中续跑策略字段）。

---

### 4.14 `bdsp_ledger`（BDSP 纯内存会话级同源运行账本 — BDSP 专属）

- 彻底根治旧版 4 处状态分裂：当前活跃运行的实时轮次/阶段/时间轴/最近反查面板，与历史记录页展示的每轮 Seed、生效筛选条件与 Delay、实测命中帧及最终 `StopReport`（含停机原因码、结构化期望/实测对比表 `evidence[].compare`、命中或触发 `reverseGuard` 时的**现场定格画面内存快照**，以及 `ControllerNeutral` 物理归中回执），**100% 出自同一个 `RunLedger` 单一事实源**；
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
- 窗口重开或重载只需调用一次 `core.snapshot()` 即可从当前权威切片无损恢复界面（彻底废除旧版重放几十条历史事件拼状态的脆弱机制）；
- 8 个跨游戏通用底座 Crate 的公开契约数据结构通过可选 Cargo `feature = ["specta"]` 条件派生 `specta::Type`，由 `bdsp_core_gateway` 在编译期零样板代码直出前端 `CoreContract` TypeScript 类型，从根源消灭前后端字段失配与重复 DTO 转换代码。

---

## 五、防移植失真四条硬性测试纪律与 `core_scenarios` 剧本表

为杜绝类似“单测全绿、实机虚拟手柄或视觉链路报废”的移植事故，全仓库所有模块验收必须同时满足以下四条硬纪律：

### 5.1 四条硬性测试纪律

1. **纪律 1：从 `archive/pyside6` 自动导出“跨语言差分对拍语料库”**
   - 编码前先运行 `archive/pyside6` 稳定版脚本批量导出真实输入输出 JSON/二进制档案，要求 Rust 实现 100% 逐字段对齐：
     - `bdsp_rng`：覆盖静态/御三家/漫游/ID 生成、40/64/7/20 眨眼还原、小卡比兽步进预估、493 物种面板反推 IV、全部 8 种 Delay 策略的数百组黄金向量；
     - `ecs_runtime`：直接运行仓库 `script/` 下真实脚本（阿尔宙斯、冥王龙、御三家等），对拍每一拍产出的按键报文与等待时长序列；
     - `ecs_assets` / `bdsp_config_store`：用真实 `GB18030` 老脚本与旧版 `config_*.json` / `delay_profiles` 验证无损往返读写。
2. **纪律 2：严禁 Mock 关键物理与操作系统边界**
   - 图像采集与色彩边界：专门构造 `RowPitch != width * 4`（模拟 D3D11/MSMF 硬件行对齐填充）以及 `NV12 / YUY2 / BGRA` 真实字节缓冲，验证画面不斜切、红蓝通道（`RGB` vs `BGR`）不颠倒；
   - 视觉与模型边界：`vision_ops` 与 `bdsp_actions` 单测必须直接加载真实 `ort` ONNX 模型推理真实游戏截图（含红字笔记页、`66 -> 6` 掉位边界图、Switch 缩放提示图、白底御三家对话框图），严禁用假字符串函数替代 OCR 推理；
   - 文件系统与打包边界：所有读写与内置资源加载测试必须在**含中文及空格的路径**与**只读内置资源目录权限**下通过；
   - 前后端契约边界：废除手写 1800 行 `sample/backend.ts`，前端测试直接消费 `specta` 生成类型与 Rust `core` 录制的真实切片快照。
3. **纪律 3：高频连击脉冲与“全挂起点（Await-Point）”故障注入遍历**
   - 在键盘钩子、串口仲裁、帧广播层注入毫秒级快速连按、多键交错按放、慢消费者并发读帧，锁死“按下必有松开、不吞边沿、不乱序覆盖”；
   - 对脚本运行、单步双页 OCR、自动定点与自动 TID 做**逐个异步挂起点故障注入**：第 `k` 次运行精准在第 `k` 个 `await` 处注入“用户狂点停止 / 串口掉线 / 视频断流”，断言每一次都能完成归中回执、干净落盘并回到 `Idle`，绝不留僵尸协程或锁死按钮。
4. **纪律 4：`core_scenarios` 全链路无头组装回放（内部模块间零 Mock）**
   - 顶层回归测试将全部真实生产 Crate 组装在一起，仅替换最外层两个物理硬件孔（一端喂入录制的真实游戏 PNG 帧序列与虚拟时钟，另一端收集虚拟串口最终收到的原始字节流）。

### 5.2 `core_scenarios` 必测固定业务剧本清单

| 剧本分组 | 锁死的核心固定场景 | 关键断言指标 |
| :--- | :--- | :--- |
| **A. 虚拟手柄全链路** | 开启键盘控制呼出浮窗 -> 快速连按单键/组合键 -> 中文输入法环境 `VK_CODE` 输入 -> `Esc` 切换待机与进出文本输入框自动松键屏蔽/恢复 -> 自动任务启动抢占归中并屏蔽手动 -> 关闭浮窗卸载钩子 | 虚拟串口收到的原始 `SwitchReport` 字节序列逐包精确匹配，零吞键、零悬空未松开按键 |
| **B. 自动定点（`Hunt`）** | 1. 出场超时命中闪光停机并触发通知<br>2. 未闪 -> 笔记页红字 OCR + 按 `RIGHT` 翻能力页六维 OCR -> 反查实际帧 -> 写入 `DelaySample` 与中途修改筛选条件均在下一轮生效 -> 重开循环<br>3. **`reverseGuard` 反查唯一闪保护**（计时漏判但面板反查唯一命中闪光 -> 原地紧急停机锁帧保留现场，绝不发重启键）<br>4. 普通校正失败切 `recapture_seed` 补救与连续 5 次失败熔断<br>5. 轮次间双帧确认检出 Switch 放大框 -> 双 `HOME` 自愈续跑<br>6. **御三家托管配方 `Managed("bdsp-starter")`** 双线程时钟定拍多轮闭环 | 串口发出的脚本按键时序、`RunLedger` 轮次账本、`RoundFrozen` 跨轮生效值、`StopReport` 结构化对比证据/锁帧快照与 `ControllerNeutral` 回执完全一致 |
| **C. 自动刷 TID（`Tid`）** | 64 次眨眼起算（含每 10 次 `ZR` 亮屏保活且第 64 次不额外按）-> 帧距离不足自动重开 -> 精确时刻按 `A` 进取名页 -> `DigitsOnly` OCR 核对屏幕 TID 一致停机 / 不符续跑 | `ZR` 保活触发时机精确、目标帧按键无漂移、OCR 校验报告与通知投递准确 |
| **D. 独立 `.ecs` 脚本** | 加载含 `GB18030` 中文注释、`IMPORT` 子库及 `.IL` 搜图/识字标签的脚本 -> `WAIT` 途中暂停（验证立即归中） -> 热改代码行 -> 恢复续跑至结束 | 暂停剩余毫秒精确、暂停期间串口归中、热改 AST 生效、结束归中回执完整 |

---

## 六、分阶段实施路线图（供主会话落地执行）

为确保迁移全程可控、每一步均可独立编译验收，按自底向上 **6 个阶段（Phase 0 ~ Phase 5）** 推进：

### Phase 0：黄金对拍语料提取与 Cargo Workspace 脚手架
- 编写一次性提取脚本，从 `origin/archive/pyside6` 导出 `bdsp_rng`、`.ecs` 真实脚本执行轨迹、旧版配置文件样本等黄金对拍语料库固化至 `crates/test_corpus/`；
- 初始化 `crates/` Cargo Workspace，打通 `bdsp_core_gateway` 的 `specta` TypeScript 契约自动生成脚本与 CI `cargo test --workspace` 流水线。

### Phase 1：纯计算、资产存储与通用表/日志底座
- 实现并锁死 **`bdsp_rng`**（通过全部 PokeFinder / Project_Xs / IV / Delay 差分语料对拍）；
- 实现并锁死 **`ecs_assets`**（多编码往返、内存 `ScriptBundle`、`.IL` 读写 API）、**`bdsp_config_store`**（Project_Xs 配置、模板草稿池、`DelaySample` 分桶与单条目损坏隔离）与 **`table_and_logs`**（列式分页表、可取消流式导出、`LogHub`）。

### Phase 2：硬件端口、通用视觉/OCR、统一脚本引擎与并发仲裁
- 实现并锁死 **`video_hub`**（`msmf / dshow / wgc / synthetic` + `FrameHub` + `PinnedFrames`，含非对齐 `RowPitch` 与色彩通道测试）；
- 实现并锁死 **`vision_ops`**（积分图 `NCC`、`.IL` 12 种算子、真 `ort` Mobile `det + rec` 双路径 OCR）；
- 实现并锁死 **`controller_port`**（EasyCon 串口协议逐字节对拍、`ManualChannel` vs 抢占式 `ControllerLease`、RAII `ControllerNeutral` 回执）；
- 实现并锁死 **`ecs_runtime`**（全语法统一可暂停/热改解释器 + 录制器，通过真实玩家脚本轨迹对拍）与 **`arbiter`**（四维并发槽位、`Readiness` 框架、`DrainGate` 挂起点中断测试）。

### Phase 3：BDSP 业务动作、双自动化工作流、账本通知与全链路剧本验收
- 实现并锁死 **`bdsp_actions`**（眨眼采样 + `ZR` 逢十保活、双页红字/掉位防呆面板 OCR、两阶段对话计时、双帧确认放大自愈、实时探针）；
- 实现并锁死 **`bdsp_automation`**（`HuntRunner` 自定义与 `bdsp-starter` 配方流、双层参数冻结、`reverseGuard` 唯一闪保护；`TidRunner` 小卡比兽计数器与取名校验）、**`bdsp_ledger`**、**`notifier`**（系统通知 + QQ 机器人带图推送）与 **`bdsp_core_gateway`**；
- **里程碑闸门**：在不启动任何 GUI 窗口的情况下，100% 跑通 **`core_scenarios` 四大端到端固定业务剧本**与全挂起点取消注入测试。

### Phase 4：Tauri `shell/` 宿主接入与 `frontend/` 状态切片切换
- 搭建超薄 **`tauri-shell/`**：实现主窗 / `#/preview` / `#/pad` 三窗口管理、`bdsp-preview://` 二进制图像流协议、`ShellBridge` 系统调用与 `ToastSink / SecretCipher` 宿主注入，以及按需挂载的双线程 **`WH_KEYBOARD_LL` 原生 `VK_CODE` 虚拟手柄键盘管线**（跑通剧本组 A 虚拟手柄闭环测试）；
- 将 **`frontend/`** 切换至 `specta` 生成的 `CoreContract` 与水位线 `State Slices`（`core.snapshot()` 一键恢复），补齐页内鼠标可点手柄面板与 `TidConfig` 屏幕 TID OCR 校验配置项，移除 1800 行手写 `frontend/src/sample/backend.ts`（开发预览直接连无头 `core` 的 `synthetic` + 虚拟串口模式）。

### Phase 5：实机联调验收与历史包袱清理
- 完成 Windows 真机联调验收（USB 采集卡 `msmf/dshow`、OBS 投影窗口 `wgc`、伊机控单片机真机串口、中文用户名安装路径、关闭窗口排空与自更新流程）；
- 验收全部通过后，清理废弃的 Electron `desktop/` 胶水层与 C++ `runtime-patches/` 补丁构建链，更新项目 [README.md](file:///d:/codex_project/auto_bdsp_rng/README.md) 与 [USAGE.md](file:///d:/codex_project/auto_bdsp_rng/docs/USAGE.md)。
