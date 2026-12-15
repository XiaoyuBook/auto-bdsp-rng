# Auto BDSP RNG 纯 Rust 内核 + Tauri 桌面架构与迁移设计规范

- **修订日期** 2026-12-12
- **目标架构** Windows 桌面版采用无头 Rust 工作区 `crates/`、Tauri 宿主 `tauri-shell/` 与现有 React 界面 `frontend/`。配置存储、玩家档案和托管配方已经接入现行 Rust/Tauri 入口。
- **兼容目标** 玩家操作、按键时序、数值结果和停机条件以长期实机使用的 PySide6 版为基准；逐项确认后的玩家可见行为契约与变更定案统一以[行为规格基线](BEHAVIOR_SPEC.md)为准。通用的设备、视觉和脚本能力可供后续游戏复用。
- 各项交付物、可并行工作和联调前置见[迁移开工与任务依赖表](#parallel-tasks)。

---

## 一、总体设计原则与核心定案

### 1.1 行为基准与取证入口

1. 将 `origin/archive/pyside6` 固定在提交 `4aeb2263325852aa3da7dda8929750821276238b`，同时记录该提交引用的 Project_Xs、PokeFinder 和仓内 EasyCon 版本。黄金语料附来源提交、输入、时钟和旧版可观察结果。[归档源码](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/4aeb2263325852aa3da7dda8929750821276238b)
2. 从玩家实际使用的入口取证。`main_window.py`、任务面板和设备适配层共同决定观测、搜索窗口、按键和收尾。PySide6 是唯一经实机验证的历史基准。Electron/C++ 归档只提供代码和离线回放参考。行为有差异时注明来源、输入及采用理由；Tauri 在真实设备上单独验收。
3. 已确认的旧 bug 和主动修改的产品行为分别记录旧结果、变更理由、新预期及对应回归用例，统一维护在[行为规格基线](BEHAVIOR_SPEC.md)。用户自截御三家模板、出闪自动录像开关（`SPEC-20`）、视频硬故障退回桌面保护（`SPEC-06`）等属于已确认产品变更；早期规划的自动 TID 可选屏幕 OCR 校验与 Amiibo 功能已按 `SPEC-24`、`SPEC-30` 决定清理。

### 1.2 六项核心产品与技术拍板

1. **纯 Rust RNG 计算（移除 C++ PokeFinder 静态库构建链）**
   - 按 §1.3 选用现成的 Rust 算法或函数，在 `bdsp_rng` 中补齐 BDSP 的状态表示、步进和生成规则。结果覆盖 `Xorshift128`、`Xoroshiro128+`、眨眼求解、静态、御三家、漫游和 ID 生成。`rayon` 分块搜索保留候选的 Adv 顺序。整数结果逐字段对拍，时序计算另测量化边界和最终触发帧。
2. **Windows 原生视频采集与 Rust 视觉处理**
   - 采集卡支持 `Media Foundation (msmf)` 和 `DirectShow (dshow)`，OBS 投影窗口走 `Windows Graphics Capture + D3D11 (wgc)`。优先复用能覆盖这些后端的 Rust 实现，缺少的平台能力经 `windows` crate 接入。模板匹配、MJPEG 编解码与 RGB/HSV 转换按 §1.3 选用 Rust 库。Windows 分发包沿用移除旧 `opencv_world` 动态库的目标。
3. **进程内 `ort` 双路径轻量化 OCR**
   - 进程内通过 `ort` 常驻 PP-OCR Mobile `det + rec`，采用 CPU 或 DirectML，省去 180° 方向分类模型。更换模型时重跑真实游戏画面与 §4.5 的 `.IL` 阈值用例。
     - **单行 `rec-only`** 将已裁剪的六维数值、TID、单个词条或战斗按钮直接送入识别模型，记录端到端耗时。
     - **区域检测路径（`det + rec`）**：大块区域（出场对话框、整页能力/笔记面板、全屏缩放提示）先检测文本行再逐行识别。
4. **不内置任何眼睛模板 PNG**
   - 自定义流程和托管配方都由玩家在实时或定格画面中框选模板。首次进入御三家配置、或导入仅含 ROI 和阈值的旧配置时，引导完成截图后再启动。回放测试从记录的原始画面和框选坐标生成模板。
5. **统一两大顶层自动化工作流（`Hunt` 与 `Tid`），不设独立第三工作流**
   - 御三家全自动本质上属于自动定点的一种，区别仅在于测种/重开脚本与对话推进时序由软件托管固定。`HuntRecipe::Managed(ManagedRecipe::Starter { species })` 与 `HuntRecipe::Custom` 并列，物种注册及托管能力集中在 `bdsp_automation::starter::ManagedRecipe`，公共运行器不再按物种散落分支。
6. **原生伊机控（EasyCon）能力覆盖范围**
   - **第一档（全量内置）**：串口枚举与握手、全 14 键 + 8 向十字键 + 360° 双摇杆、停机强制归中、100×100 逻辑像素置顶状态浮窗 + 手柄图示改键 + 原生全局键盘控制、全语法统一可暂停/热修改 `.ecs` 脚本引擎、手动操作实时录制。
   - **第二档** 提供 `.IL` 图像和文字标签的结构化读写、试算与脚本执行。旧包按 §4.5 的方法编号、返回分数和位置执行。新增算子行为由显式扩展模式启用。可视化标签制作器留待后续。
   - **第三档（明确不做）**：不做任何 Amiibo 槽位指令与功能（见 `SPEC-30`，脚本遇 `AMIIBO` 显式报错）、不做单片机 `.hex/.bin` 固件刷写、不做电脑外接物理手柄（XInput）直通转发、不做像素画涂鸦打印与远程联机群控。

### 1.3 从外部 Rust 生态选用现成实现

实现通用能力前，按需要的功能到 GitHub、crates.io、docs.rs 及其他上游项目检索 Rust 实现，读具体 API、源码和测试。查找范围包括可直接依赖的 crate，也包括许可允许单独复用的模块或函数。优先采用维护情况、许可和 Windows x64 构建条件合适、能通过本项目行为用例的实现。

已有实现覆盖全部需求时直接调用，只差一条 BDSP 规则时在该规则所属模块补上。检索后仍没有合适实现，才用 Rust 编写缺少的部分。涉及新依赖或自研关键算法，在对应提交里简记上游链接、采用的版本或提交、验证用例。决定自研时写出候选具体缺少哪项能力或在哪个用例上不符。复用源码时保留所需的版权与许可声明。

例如，预览 JPEG 可先验证 `image` 的 `JpegEncoder`，CSV/TSV 导出可先验证 `csv::WriterBuilder` 的流式写入和分隔符配置。用实际帧、现有导出样本检查结果，再决定是否采用。模块的公开契约由本项目维护。[image 编码接口](https://docs.rs/image/0.25.10/image/codecs/jpeg/struct.JpegEncoder.html) · [csv 写入接口](https://docs.rs/csv/1.4.0/csv/struct.WriterBuilder.html)

---

## 二、两条全局架构铁律

### 铁律 1：跨游戏通用基础 Crate 与 BDSP 领域 Crate 物理隔离

当前阶段只开发 BDSP 所需功能（不写超前空壳代码），但在 Cargo Workspace 中将 **与具体宝可梦世代无关的底座能力** 和 **BDSP 专属玩法逻辑** 物理拆分为不同 Crate：
- **通用底座 Crate** 内严禁出现 `seed0/seed1`、`munchlax`、`493 图鉴`、`BDSP 25 性格词表` 等任何 BDSP 专属类型或常量；
- 未来拓展火红叶绿（FRLG）、绿宝石（Emerald）或后续世代桌面工具时，通用底座 Crate 可零修改直接复用。

### 铁律 2：模块级独立行为锁 + 防移植失真双层测试体系

- 每个 Crate 通过数据类型或窄接口协作。内部实现变更默认在 `crates/` 下运行 `cargo test -p <crate>`。公开契约包含输入输出、时间单位、报文顺序、失败、副作用和重试结果，即使类型签名相同，改动这些行为也要验证对应调用方。
- `core_scenarios` 在生产模块之间回放手柄输入、自动定点、TID 与脚本暂停热改。Windows 宿主单独验收真实浮窗、输入法、焦点和键盘钩子，两层复用同一组期望报文。
- 本地使用 [`test-affected.ps1`](../scripts/test-affected.ps1)，按公开契约关联到消费模块和 §5.2 的具体场景。例如改手柄排队顺序，加跑 A-core 的慢写双按 `HOME` 与接管用例。改 Windows 钩子，再加 A-win。脚本运行时、自动化和网关的公共契约变更加跑 `advance_parameters`。上述三处以及标签资产、视觉算子和脚本动作的公开契约变化还会选中 `ocr_readiness`，覆盖自动任务启动与手动脚本的文字识别依赖。选测自检按 Cargo 元数据逐个检查场景文件和命令。改取名首次发键时机，加跑 C 的准点与迟到用例。前端、宿主、网关或共享资源改动加测 Vitest 和宿主集成。生成宿主编译需要的 React `dist` 后，执行浮窗像素检查 `verify-pad-pixels.mjs`。Windows CI 与发布候选运行同一脚本的 `-Full`，涵盖架构检查、完整 Rust 工作区和 Tauri 宿主离线测试。为降低 Windows 并行链接时的内存峰值，选测和全量的宿主编译默认用 `-j 2`。显式设置 `CARGO_BUILD_JOBS` 时直接交给 Cargo 读取。[开发与选测命令](../crates/README.md)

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
        VIS["vision_ops (裁剪编解码 / NCC 模板匹配 / .IL 兼容评分与扩展算子 / 进程内 ort 双路径 OCR)"]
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
    GW --> VIS
    GW --> CTRL
    GW --> TBL
    GW --> NTF

    AUTO --> ACT
    AUTO --> RNG
    AUTO --> CFG
    AUTO --> LEDGER
    AUTO --> ECS
    AUTO --> ARB

    ACT -->|"观测时刻与匹配分数"| RNG
    ACT -->|"原帧与眼睛模板"| VIS
    ACT -->|"订阅指定来源的帧"| VID
    ACT --> CTRL
    ACT --> ECS

    ECS --> ASSET
    ECS -.->|"LabelEvaluator"| VIS
    ECS -.->|"GamepadSink"| CTRL
    LEDGER --> TBL
```

脚本运行时定义 `GamepadSink` 和 `LabelEvaluator` 两个窄接口。图中从 `ecs_runtime` 出发的虚线表示运行时调用。组装时将手柄写入接到 `controller_port`，将标签求值接到帧源和 `vision_ops`。`vision_ops` 只处理传入的图像。

### 3.2 全量模块总表（共 16 个功能模块 + 1 个全链路场景测试套件）

为避免按讨论批次合并造成歧义，全工程实际物理拆分为 **2 个外层展示/宿主模块 + 8 个跨游戏通用基础 Crate + 6 个 BDSP 专属领域 Crate + 1 个端到端回归测试 Crate**，与早期初稿的映射关系如下：

| 序号 | 模块 / Crate 名称 | 所属分层 | 复用属性 | 核心主权（一句话定位） |
| :--- | :--- | :--- | :--- | :--- |
| **01** | `frontend/` | 外层展示 | 桌面 UI | 页面路由、画布坐标换算、未保存草稿、倒计时插值、手柄状态浮窗和图示改键 |
| **02** | `tauri-shell/` | 外层宿主 | 通用宿主 | 三窗口管理、`bdsp-preview://` 协议、系统文件框/剪贴板/DPAPI、进程内唯一 `WH_KEYBOARD_LL` 键盘钩子 |
| **03** | `video_hub` | L0 硬件与采集 | **跨游戏通用** | `msmf / dshow / wgc / synthetic` 四路采集、零拷贝 `FrameHub`、带代数保护的 `PinnedFrames` |
| **04** | `controller_port` | L0 硬件与控制 | **跨游戏通用** | EasyCon 串口握手协议、高低两级抢占租约 `ControllerLease`、有界释放与归中回执 |
| **05** | `vision_ops` | L0 视觉与推理 | **跨游戏通用** | 裁剪编解码、HSV 掩码、`NCC` 模板匹配、`.IL` 兼容评分与扩展算子、进程内 `ort` 双路径 OCR |
| **06** | `bdsp_rng` | L0 纯数学计算 | BDSP 专属 | `Xorshift/Xoroshiro`、眨眼时序还原与小卡比兽计数器、静态/ID 生成、IV 反推、8 种 Delay 算法 |
| **07** | `ecs_assets` | L1 持久化仓库 | **跨游戏通用** | `.ecs/.txt` 多编码无损往返读写、`script-overrides` 叠层、内存 `ScriptBundle` 打包、`.IL` 读写 |
| **08** | `bdsp_config_store` | L1 持久化仓库 | BDSP 专属 | Project_Xs 配置、自截模板 `SHA-256` 与草稿池、OCR/流程配置、按 `(species, mode)` 分桶的 `DelaySample` 库 |
| **09** | `table_and_logs` | L1 数据与日志 | **跨游戏通用** | 统一列式内存分页大表 `ColumnarTable`、两阶段可取消 CSV/TSV 导出、结构化环形日志总线 `LogHub` |
| **10** | `arbiter` | L2 并发与生命周期 | **跨游戏通用** | 主自动槽、交互校准槽、后台非阻塞任务表、`Readiness` 启动预检框架、`DrainGate` 关窗安全排空 |
| **11** | `ecs_runtime` | L2 脚本执行引擎 | **跨游戏通用** | 全语法统一 `.ecs` AST 编译器与解释器、可中断 `WAIT` 暂停/恢复、运行中热修改（Live Edit）、手动录制器 |
| **12** | `bdsp_actions` | L2 单步业务动作 | BDSP 专属 | 按入口采集眨眼并保活、双页面板 OCR、两阶段对话计时、双帧确认放大自愈、实时探针 |
| **13** | `bdsp_automation` | L3 自动化工作流 | BDSP 专属 | `HuntRunner`（`Custom` 与 `bdsp-starter` 双线程时钟配方、两级参数冻结、`reverseGuard` 唯一闪保护）与 `TidRunner` |
| **14** | `bdsp_ledger` | L3 同源事实账本 | BDSP 专属 | 纯内存会话级实时进度/历史轮次、`StopReport` 结构化对比证据与现场锁帧快照的唯一事实源 |
| **15** | `notifier` | L3 旁路异步通知 | **跨游戏通用** | 接收终态通知事件，QQ 官方机器人 WSS 绑定与 HTTPS 带图推送，系统 Toast 与凭据加解密经窄 Trait 由宿主注入 |
| **16** | `bdsp_core_gateway` | L4 无状态门面 | BDSP 专属 | 聚合各模块水位线 `State Slices`、桥接 `bdsp_ledger -> notifier` 终态事件、`specta` 自动生成前端 TS 契约 |
| **T1** | `core_scenarios` | 顶层集成测试 | 测试套件 | 中间层零 Mock 的端到端固定业务剧本回放与全挂起点（Await-Point）故障/取消注入测试套件 |

---

## 四、十六个功能模块职责、硬边界与实战细节规格

### 4.1 `frontend/`（React 桌面工作台）

- 眼睛和搜图画布的聚焦请求以源像素和每侧留白比例传给 `VideoStage`。首次收到非零尺寸时处理最新请求，后续尺寸变化保留玩家视角。布局提交时同步更新尺寸与视图，避免按旧中心再次平移。
- 基于轻量级 `useSyncExternalStore` 订阅水位线状态切片；负责页面路由、预览画布缩放/平移与源像素坐标系的双向换算、未保存表单与框选草稿、从 `etaMs` 扣除同机采样到收件的延迟后按页面单调时钟插值（只影响显示，不影响后端发键）、“正在停止”按钮锁定过渡态。等待停机确认时保留同一任务的开跑事件和当前轮进度。仅当前停止请求失败时恢复按钮与最新阶段。任一停机回执或会话换代都会使旧请求失效，避免重复使用的运行编号误解锁新任务。
- 设备/脚本页内提供随时可用鼠标直接点击按键与推摇杆的面板控件；开启“键盘控制”时联动呼出 `#/pad` 置顶状态浮窗；键盘在控制态跨焦点和输入法持续接管映射键。主窗普通页面、输入框、菜单与预览和外部应用使用同一键位。需要用映射键打字、搜索或改键时，玩家先将浮窗切到待机；
- `#/pad` 订阅设备连接、`controller.keyboard`、`controller.output` 和运行状态。React 按 100×100 坐标叠绘 EasyCon 原版底图、肩键 PNG 和 SVG 状态图层。按钮按下填绿、十字斜向点亮两个方向，双摇杆 `0..255` 轴值决定帽面坐标（`128` 为中位）。偏移露出绿色底盘，摇杆按下单独把帽面变绿。运行灯随脚本或任务状态变化。待机时外壳降低饱和度并变暗，两种状态的外壳均保持不透明。
- 「伊机控 → 按键映射」沿用 PySide6 底图与热点坐标，支持点击位置绑定、按 `Esc` 清除所选映射。`controller.getKeymap` 和 `controller.saveKeymap` 沿用 `{ mapping: { 小写键名: 大写动作 } }`，四个十字斜向动作是 `UP_LEFT`、`UP_RIGHT`、`DOWN_LEFT`、`DOWN_RIGHT`。Tauri 默认 `L/K/I/J` 对应 `A/B/X/Y`，`WASD` 控制左摇杆，方向键控制右摇杆，`C` 对应 `HOME`，十字八向未绑定。「恢复默认」使用 Tauri 默认表。
- 宽屏右侧常驻可拖拽调宽的监看栏（普通页为 16:9 画面 + 实时日志；OCR 区域与搜图标签页因主区承载大画布，右侧合并为单顶栏实时日志 + 主画布占用提示条，保留原侧栏宽度偏好、拖拽调宽与独立预览入口，仅将主区保底宽度从 `560px` 提升至 `680px`）；
- Tauri 主窗的顶栏空白处与品牌区的拖动和双击最大化统一走 `windowDragStart` -> `window.*` 宿主命令，避免 WebView2 缩放与倍率切换时重算非客户区拖动区域引入高延迟。

### 4.2 `tauri-shell/`（超薄系统宿主外壳）

- **三窗口生命周期**。主工作台、`#/preview` 可置顶预览和 `#/pad` 透明置顶手柄。浮窗在显示前将原生 HWND 设为 `WS_POPUP`，移除 `WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME`，保留 `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` 并以 `SW_SHOWNOACTIVATE` 显示。`DWMWA_NCRENDERING_POLICY` 采用系统默认 `DWMNCRP_USEWINDOWSTYLE`，避免非客户区重绘退回系统标题栏，仅关闭 DWM 圆角和描边。`SWP_FRAMECHANGED` 让 Win32 与 WebView2 重算客户区，每边为 `round(100 × DPI / 96)` 物理像素（125% 对应 125×125）。
- **浮窗鼠标手势**。左键释放只调用 `controller.toggleKeyboard`。右键从首个非零整数位移开始拖动，`pad.move {dx, dy, dragId}` 使用相对本次起点累计的屏幕逻辑像素，宿主按 DPI 换算。零位移的右键单击调用 `pad.resetPosition`。首开和复位将浮窗左缘放在主屏工作区水平中线，垂直居中并限制在工作区内。重开按会话内缓存的位置选择显示器并限制在该屏工作区内，原屏不可用时回主屏。失焦和指针取消清理待发位移，中键释放调用 `controller.closeGamepad`。
- **外观偏好** `zoomFactor`、窗口尺寸位置、`previewAlwaysOnTop`、`monitorCollapsed`、`monitorWidth` 由 `tauri-shell/` 持久化。
- **薄系统桥接（`ShellBridge`）与宿主窄接口注入**：原生保存路径选择框 `pickSavePath`（导出大表前先选路径）、系统剪贴板文本写入、打开外部目录/链接、自更新安装器，并向 `notifier` 注入 Windows 原生 `ToastSink` 与 DPAPI `SecretCipher` 实现；
- **预览协议** `bdsp-preview://` 提供 `live/<generation>?after=<frameSeq>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 和 `draft/<draftId>`。实时预览的 `after` 可选，传上次收到的序号且源帧未更新时返回 204。按键取图和定格使用原始分辨率。已保存搜图标签的 PNG 随标签响应返回，避免占用视频预览请求名额。首条真机链路验证 WebView2 能持续刷新、读者退出能停止编码、换源后旧帧失效。`Arc<RawFrame>` 的共享范围是进程内读者，WebView 展示另计编码与传输耗时。
- 正式宿主在构建网关前独占数据目录内的 `.bdsp-host.lock`，直到进程退出。这样同一个目录只有一套配置和样本仓库，两个进程不能用旧快照覆盖对方的事务。排空失败保留句柄，进程异常退出由系统释放。
- 主窗在正常关闭时原子保存正常窗口位置、尺寸及 DPI。显示器变化时按当前工作区恢复。手柄映射沿用数据目录文件 `controller-keymap.json`。宿主校验动作和键位后原子保存，将新映射同步到已安装的钩子。
- `live` 在交付 JPEG 时保留本代最近 12 张原帧。`X-Frame-Key` 是编辑接口使用的十进制帧号。`X-Frame-Seq` 用于显示排序。换源后，两种标识都须与新代匹配。
- **Windows 手柄键盘输入**：
  - 宿主在 `tauri-shell` 进程内接收 `WH_KEYBOARD_LL`。本应用处于前台时，Wry 运行时还会从 Windows Raw Input 提供键盘设备事件。两条来源共享按键生命周期与手动通道。主窗、独立预览与浮窗中的 WebView 用带版本的键位快照同步拦截默认文本输入。主窗和浮窗收到活动 `Esc` 时还可请求关闭当前手柄，宿主在窗口线程核对会话、输入代数和控制状态。网页事件不产生手柄报告。以 `3ef82ce` 归档中的 EasyCon 标准版的键盘模式为基准，控制态下在普通桌面切换前台程序仍应接收按下、松开和 `Esc`。控制态按 EasyCon 的注册虚拟键码和首按结果处理后续重复消息。Windows 投递的普通软件映射按键走同一路径，带 `LLKHF_LOWER_IL_INJECTED` 的输入始终透传。活动 `Esc` 的按下请求关闭，松开交给前台。[原版消息处理](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/3ef82ce63d2ad33ab1339d25311cb8d73ed88252/third_party/EasyCon/src/EasyCon.WinInput/LowLevelKeyboard.cs)、[标准版 Esc 绑定](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/3ef82ce63d2ad33ab1339d25311cb8d73ed88252/third_party/EasyCon/src/EasyCon2/App/EasyConForm.cs)
  1. **控制、待机、关闭**。玩家从菜单、命令面板或工具页主动打开手柄时，主窗直接发送主动开窗命令。宿主启用已连接且空闲的控制器，然后创建并显示浮窗，启用失败向用户返回原因。控制态在当前 Windows 桌面对映射键全局接管，未映射键交给前台程序。切换主窗、预览或第三方应用继续控制。浮窗左键切换待机与启用，活动态按 `Esc` 关闭，待机时普通 `Esc` 放行。菜单、中键和 `Ctrl+Esc` 共用关闭路径，释放输入、停录一次并卸钩。录制自动显示浮窗只影响可见性。[原生键盘绑定](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/3ef82ce63d2ad33ab1339d25311cb8d73ed88252/third_party/EasyCon/src/EasyCon.WinInput/KeyBinder.cs)
  2. **双线程微秒级零阻塞隔离**：独立 Win32 消息泵线程回调内严禁执行 IPC、锁等待或串口 I/O，仅做 `VK_CODE` 边沿去重与无锁入队并立即返回（控制态吞键 `return 1` 防止空格等按键误触后台 OBS/播放器，放行态调 `CallNextHookEx`），由独立分发线程驱动 `controller_port`，降低回调超过 Windows `LowLevelHooksTimeout` 的风险。
  3. **松键与交接**。控制态按住方向切到另一个窗口，松键仍到达同一通道。进入待机、关闭或设备断连时清理已按住的键，任务接管优先，结束后由玩家显式重新启用。宿主先登记窗口代数与首帧水位，再启用输入，使开窗边界的短按及分发阶段能归入同一窗口。启用后的首个非中立键盘报告独立排队，首按的快速松开另发一帧。后续键盘报告沿用 EasyCon 的 30 ms 最小间隔，各控件每个周期取最后一次变化。[原生发送循环](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/3ef82ce63d2ad33ab1339d25311cb8d73ed88252/third_party/EasyCon/src/EasyCon.Device/NintendoSwitchPriv.cs)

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
  - 可见画布以 30 FPS 为上限读取最新帧，同一窗口最多一条在途请求。实时 JPEG 最长边 1280 像素，框选坐标、识别和定格使用原始帧。窗口之间共享一份编码，最后一个读者退出后编码线程休眠。
- **硬边界**：与串口模块完全物理隔离；只读共享不设业务独占锁。

---

### 4.4 `controller_port`（跨游戏通用伊机控串口、抢占租约与强制归中）

- **独立极速串口扫描与原版 EasyCon 协议栈**：毫秒级枚举 COM 口、`115200 / 9600` 握手（`0xA5 / 0x81 -> 0x80`）、全按键 + HAT + 左右摇杆 `0..255`（含任意角度极坐标换算）报文编码、以及 `connection_generation` 断线代数隔离（重连后旧任务立即收到 `CONTROLLER_LOST`；按 `SPEC-30` 不包含 Amiibo 指令）。
- **高低两级控制权仲裁**：
  - 低优先级 `ManualChannel` 接收已映射的手柄边沿及手动通道启用状态。进入待机、关闭或设备断连时释放已按住的映射键，仅在无动作租约且无自动任务预留（`!input_locked()`）且启用时发送新输入。键盘事件从物理观察到提交串口写共用 100 ms 等待预算。串口队首过期时清空旧批次并归中，已开始的写先结算。键盘输入超时后，原控制态仍接收后续新按键和后台 `Esc`。页内显式输入超时会进入待机。宿主负责读取焦点、映射系统按键并决定是否透传。
  - 高优先级独占 `ControllerLease` 与任务级预留 `AutomationReservation`（`SPEC-LOCK`）：自动流程在获准启动时申请 `AutomationReservation` 并持有至正常结束、取消或故障归中收尾完成，跨越准备、搜索、倒计时与脚本间隙全程拦截手动启用和输入；单步脚本、保活或停机保护通过该预留申请 `ControllerLease` 发键，申请瞬间立即清空手动按住状态并下发一次归中。
- **归中与租约**。归中先封住此前排队的输入，再向当前连接发送全键松开、HAT 居中和双摇杆 `(128, 128)`。脚本暂停成功时输出中立，原会话继续持有租约。恢复后仍用这份租约。脚本结束、报错或停止时执行有截止时间的释放，重复停止等待同一回执。`Drop` 只负责兜底。[暂停时的所有权断言](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/scripts-service.test.cjs#L130)
  - 普通 EasyCon 报文以串口写完成为 `SerialWrite`。`DeviceAck` 只适用于协议明确支持、且与本次归中操作匹配的设备确认。掉线、写失败或到期记 `Failed`，连同连接代数写入停机报告。重连后丢弃旧代租约和排队动作。[归档版设备实现](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/easycon/native/device.py#L906)
- **状态广播与录制钩子**：向外发布实时 `ControllerOutput` 镜像，并提供只读 `ManualTap` 事件流供脚本录制器订阅。

---

### 4.5 `vision_ops`（跨游戏通用视觉算子与进程内 OCR 引擎）

纯内存图像输入 -> 结构化输出，零摄像头连接、零手柄操作、零 BDSP 词表：
1. **图像基础算子** 支持源像素裁剪、`RGBA8` 与 `Gray8` 转换、PNG/JPEG 编解码、RGB 转 HSV 及连通框提取。按帧格式读取各平面的实际行步长和偏移，覆盖 BGRA 行尾填充、YUY2 打包像素与 NV12 双平面。
2. **眨眼与通用模板匹配**：
   - `roi == prev_roi` 完全相同帧快速过滤（跳过采集卡重复输出帧）；
   - 零均值归一化互相关按归档 OpenCV `TM_CCOEFF_NORMED` 的定义对拍，分数目标误差 `< 1e-5`。用录制帧检验候选 Rust 实现，覆盖重复帧、低纹理 ROI，以及 `0.9 / 0.85` 阈值两侧的单眨、双眨和最终 Seed。
   - 模板有效纹理校验（灰度方差检查，拦截纯黑/纯白无效框选）。
3. **EasyCon `.IL` 兼容评分与扩展算子**
   - 归档枚举有 13 个图像方法值。旧包实际执行编号 `0–5` 的六种模板匹配，以及 `11`（XY 边缘）与 `12`（Laplacian）。合法模板使用 `6–9` 或 `13` 时沿用位置 `(-1, -1)`、得分 `0`。完整实现 `STRICT_MATCH`、`STRICT_MATCH_RANDOM`、`OPACITY_DIFF`、`SIMILAR_MATCH` 与 `EDGE_DETECT_CANNY` 后，通过显式扩展模式开放。
   - 文字标签 `TESSER_DETECT (107)` 的脚本值为 `trunc(归一化编辑相似度 × OCR 置信度 × 100)`。期望“皮卡丘”，读出“皮卡”、置信度 `0.75` 时得 `50`。接入 `ort` 后用同一批真实帧检查识别文本、脚本整数值及阈值两侧实际发出的按键，记录模型差异。[旧版方法映射](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/easycon/native/image_labels.py#L148) · [旧版文字评分用例](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/tests/automation/test_easycon_image_labels.py#L81)
4. **进程内双路径 `ort` OCR 推理池**
   - 保留单行 `rec-only` 和多行 `det + rec`，支持 `DigitsOnly { min_len, max_len }`、`DictionaryFuzzy { candidates }`、`FreeText`。
   - DirectML 的每个推理会话同时执行一个 `Run`，并行推理使用不同会话。用真实游戏画面分别测 CPU 与 DirectML，记录排队与推理耗时，同时验证御三家定拍线程能按时送出输入。[ONNX Runtime 的 DirectML 配置约束](https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html#configuration-options)

---

### 4.6 `bdsp_rng`（BDSP 纯数学计算引擎 — BDSP 专属）

求解与推进使用调用方传入的观测、状态和单调时间。相同输入可在没有视频源和手柄的机器上复算。
1. **底层伪随机数核心**：`Xorshift128`（含 `SeedState32 <-> SeedPair64` 互转与步进克隆）与 `Xoroshiro128+`。
2. **Project_Xs 眨眼时序状态机与求解器**：
   - 承接 `(timestamp_sec, match_score)` 序列，完整保留 Project_Xs 判定规则：
     - **主角眨眼**：`0.01 < score < threshold` 记单眨（`0`），持续 `> 0.3s` 仍低于阈值升级为双眨（`1`），`> 0.7s` 冷却复位，间隔按 `/ 1.017` 量化；
     - **宝可梦/小卡比兽眨眼**：`0.4 < score < threshold` 记单眨，`> 0.7s` 冷却复位；
   - `FrameCursor` 只接收同一代、序号递增的新帧。眼部像素完全相同时跳过 NCC 及重复叠加事件，已确认的睁眼分数仍按新帧时间结束冷却，避免下一次独立闭眼被并入上一眨。重复闭眼不重放分数，主角末次窗口照常结束，小卡比兽第 64 眨仍在闭眼时交接。
   - 支持 40/64 次眨眼初始 Seed 求解与 7/20 次 `reidentify`。自动定点普通校正先查 `expected_advances_hint` 附近，落空时用同一批观测回退到 `0..=1_000_000`，传给排他上界接口的值为 `1_000_001`。带一只宝可梦噪声的校正沿用归档版按窗口长度搜索的规则。[普通校正入口及两种窗口](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9482)
   - 内置 `MunchlaxAdvanceCounter`（每次眨眼间隔 `rangefloat(3.0, 12.0) + 0.285` 秒），支持克隆状态的非破坏性目标到达时刻预估 `estimate_target_at`（上限 `100,000` 帧防卡死）以及调度滞后诊断（`last_tick_lag / max_tick_lag`）。
3. **实时 Adv 推算**。`project_adv(anchor, now)` 以已定位的 RNG 状态、Adv 和测量时刻为起点，按当前模式推算 `now` 的推进次数。视频帧号只定位原图。手动测种成功以新 Seed、`Adv = 0` 为基准，手动校正保留传入的 Seed 并返回匹配 Adv。实时展示读取跟踪结果，求解完成的时间不能替代测量时刻。[手动校正回归](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/capture-service.test.cjs#L185)
4. **生成器、筛选与反推**：PokeFinder BDSP 静态/御三家/漫游/ID 生成器（`rayon` 并行分块并支持原子取消令牌）、493 物种种族值/性别比/特性表、多条件组 `TargetFilter[]`（组间 `OR`、组内 `AND`，完整保留六维能力值区间 `statMin/statMax` 与 `matchedGroups` 命中组标签，自动预检、搜索和独立表共用 `species::filter_characteristic_ids`，非空编号优先于旧名称）、六维能力+性格+个性反推个体值（IV Calculator），以及玫瑰公园同组传说宝可梦（三圣鸟/三圣兽/三神柱/拉帝兄妹）共享预设反查兜底。
   - 非游走定点在保底个体值位置重复时继续消耗本行的 Xorshift，下一行仍从下一 Adv 独立开始。归档 `RNGList` 对一行只缓存 32 个值，读完后会重读旧值。上游 `RNGList.hpp` 用断言检测容量不足。极端情况下整圈只有两个不同位置，重读无法生成 3V。保留连续取数，用[网关回归](../crates/core_scenarios/tests/hunt.rs)记录跨越该边界的结果与筛选差异，实机数值待确认。
5. **Delay 统计算法库**：完整实现 `fixed / last / mode / median / rolling / ema / trimmed / dense` 全部 8 种整数帧延迟策略与多候选处理策略。

---

### 4.7 `ecs_assets`（跨游戏通用脚本与搜图标签资产库）

与 `bdsp_config_store` 共用 **同目录临时文件 + `fsync` + 原子 `rename`** 安全写盘工具：
- `.txt / .rng / .ecs` 多编码（`GB18030 / UTF-8 / UTF-8 BOM / UTF-16LE / UTF-16BE`）与原换行符（`CRLF / LF`）无损往返读写；拦截路径穿越、符号链接与 Windows 保留设备名；
- 内置只读脚本目录 + 用户 `script-overrides` 覆盖层 + 一键还原；解析与回写脚本顶部 `_参数 = 值`；
- 纯内存组装 `ScriptBundle`（一次性打包主脚本、`lib/*.ecs`、`ImgLabel/*.IL`，废除磁盘 `mkdtemp` 临时目录拷贝），并提供 `.IL` 结构化读写接口。标签编辑与打包读取同一覆盖层。内置标签删除时写 `.IL.deleted` 标记，改名先写新标签，再移除旧标签。已启动脚本继续使用其内存快照。损坏的 `.IL` 不会阻断打包，而是记入 `label_errors`，仅在脚本（或其 `IMPORT`）实际引用该标签时于编译期报错（`SPEC-30`）。

---

### 4.8 `bdsp_config_store`（BDSP 业务配置与校准样本库 — BDSP 专属）

- 管理 Project_Xs 兼容配置 `config_*.json` + 用户自截眼睛模板（未点保存前存于内存 `TemplateDraft` 草稿池供预览，点保存后按内容 `SHA-256` 落盘，切换丢弃草稿不脏盘）；
- 普通与托管的 `decode_target` 接受非空条件组列表，预检与每轮冻结逐组校验，`matchedGroups` 按原顺序保留全部命中索引。独立定点表使用 `u32` 掩码，保持 32 组上限。`hunt.json` 的目标条件以原始对象往返，读取和提交时逐组检查数组类型、长度、数值范围、选项和上下界。`validate_stat_bounds` 供配置、自动定点预检和独立定点表共用。配置库和 RNG 共用 [25 个性格与 30 个个性词条](../crates/filter_names.rs)，按非空编号优先的规则校验个性及八个旧译名。自动目标按原文保留合法名称和扩展字段。独立表在生成、保存和回读预设时均按 `StaticFilter::new` 验证公共条件及各附加组。`read_presets` 按名称检查歧义。网关对外返回现有字段，写回时保留未操作预设的原始 JSON 对象。词表改动由 `test-affected.ps1` 同时选择两个模块的契约测试。损坏原件时拒绝整档及单项更新。
- 管理 `regions-v1.json`（OCR 区域与 1080p 默认回退）、`static-presets.json`、`hunt.json`、`tid.json`、上次设备偏好及通知配置。读 `hunt.json` 时在补默认值前校验已有 `profile` 与 `correction` 的完整性，单项 Delay 编辑也经过此入口。`JsonObject` 限定按名称读取的目标、轮次与 OCR 配置，防止 Serde 接受按位置排列的数组。起点和策略按字符串枚举读取。未知同步模式或校正失败策略不能静默进入另一条路径。历史 `displayTid` 区域先剔除，再核对生效区域和矩形。自动 TID 的保存、预检和启动在同一编辑锁内调用 `ConfigStore::tid_from_request`，已有文件时先检查磁盘顶层对象和重复字段，再核对请求必填字段。旧对象缺省字段、历史 OCR 开关及首次建档继续兼容。`PendingTid` 先规范化目标与脚本，按同一份候选冻结并提交。三种自动任务共用 `launch_automation`，接管和线程创建成功后校验取消、关闭和设备代数，再由 `PendingHunt` 或 `PendingTid` 按同一读取规则复核原件、原子提交，随后发布准备事件并交接控制器。该复核保护接管期间损坏的文件，数据目录仍须单实例写入。失败关闭线程闸门并释放预留。同代视频硬故障沿用 SPEC-06 的运行中停机保护。
- **Delay 样本库兼容** Tauri 仅读写当前数据目录的 `automation/delay-samples-v1.json`，不再自动读取旧版 QSettings 注册表，也不再提供 `delay_profiles_json` 离线导入接口。当前文件中的 `legacy_baselines` 仍按物种保留，包含策略及参数、每轮候选、排除标记、观测时间、轮号与 `next_round_number`。不符合当前持久化格式的已有文件按 `SPEC-9C` 拒绝读取并保留原件，提示玩家备份后重新配置。[旧版存储入口（仅作归档对照）](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/auto_rng_panel.py#L3978) · [旧版序列化结构（仅作归档对照）](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/delay_profiles.py#L45)
- `CoreGateway` 在解码前按命令检查具名对象。Delay 更新须逐项校验，错误批次不会产生修订号或广播。Seed、OCR、标签与独立表只检查相应对象和选项，保留 Project_Xs 磁盘坐标、体型和能力值数组。预设文件读取也逐项检查，避免编辑其它条目时误改原件。
- `atomic::read_with_keys` 在同一次读取的字节中逐层核对项目 JSON 的字段名，再按各自的类型解码。按解码后的名称比较，检查数组中的对象，不另建整棵样本树。旧录像槽和已取消的 TID 识别字段只在原位置跳过。配置、样本、预设、偏好及通知遇到重名时停止写回，通知错误不回显原文。`DelayStore::refresh` 仍按文件状态决定是否重读。外部 Project_Xs 格式沿用原读法。
- **旧样本归属** 当前文件中每个物种的 `legacy_baselines` 标记为“未分模式”的旧历史，作为该物种各模式的只读起点。各模式的新观测只追加到自己的 `(species_id, mode_key)` 桶，轮号从文件记录的 `next_round_number` 接续。重新打开或重试不会重复写入，单个物种损坏时仍按文件校验规则拒绝并保留原件。清空运行历史独立于校准库。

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
- `integer_initializer_with_inputs` 对顶层定长 `FOR` 中只按计数器分支写常量的情况，按比较边界划分等价区间。每段第一轮承接上段的条件变量。第二轮起写入结果稳定，再检查一次可发现第二轮才首次写入的只读参数在第三轮重复。反向查找时沿循环回边追踪相关条件、跳转和赋值右侧读取的变量。若三轮已覆盖整个循环，且只需处理赋值和 `CONTINUE`，直接核对各轮的实际分支。长区间只在源值不变或每轮必定写入常量时推断一次复制的结果，第四轮用于检查第三轮才首次执行的重复声明。只压缩静态分析，不限制游戏中过帧段数或脚本的实际执行次数。读上一轮的常量开关时可直接判断或与整数比较。赋值或首个 `IF` 条件含唯一函数调用时，沿语法树核对 `AND` / `OR` 遇到的短路条件。调用可以改变后续判断，不能按新值重新选择当前分支。未知返回值和可能跳过的 `ELIF` 不作必经假设。
- `WHILE` 回跳至条件之前，`FOR` 回跳至次数表达式之后。`while_exit_value` 只在循环体不改写相关量、没有不确定的提前退出时，根据条件内函数的等量增减和直接返回值求首次比较失败的整数。包含反向比较与等号。区分 `BREAK` 与 `CONTINUE`，只调用一次或独立写入整数常量仍验证条件类型。可能回绕、调用嵌在其他调用的实参里或间接调用次数未知时，不按首次写入证明过帧、队首切换或瞬移参数必达（`SPEC-05`、`SPEC-09`）。
- `FrozenScript::compile_for_slot` 按实际用途冻结自定义和托管脚本。只有 `shiny` 读取固定 `_闪帧`，用于定点的触发时刻与执行副本。测种、过帧、过场、反查、逃跑及 TID 取名按普通 ECS 参数处理，不改变取名时钟。
- `ScriptProgram::validate_automation_types_with_replacements` 在冻结时检查编译结果。预检把入口参数与必然整段替换的参数分开传递。过帧量一定整段替换，瞬移槽先求原式再覆盖，闪帧仅在动态缩短时替换。按入口、导入库、形参、分支与计数器的作用域检查动作时长、`FOR` 操作数、函数实参及局部变量的类型。`WHILE` 与外层共享作用域。检查沿编译结果的跳转地址核对可达赋值和有返回值函数的出口，不执行用户调用或循环。计数器在循环体内只读，普通只读参数不能在同一作用域重复写入。必经分支新建的值留在当前调用帧。下标、长度与切片复用入口的纯运算，有限计次内的单一整数自赋值可按不动点或两步周期确定末值。数组共享拼接节点，下标随注入或函数改变时只用可证明的元素类型。函数数组形参不会转换元素。检查时按调用位置传入实参，保留确定的标量和实际返回的数组元素。跳过已被注入替换的表达式对后续变量的影响。多条路径只合并各出口最后写入的共同类型。计数器参与取表时，下标范围随表达式操作数、同一块内的复制、只读函数实参和确定的返回值传递。按变量重写和调用影响清除旧值。对已知步长与常量比较的分支按比较边界分段，沿编译地址检查 `BREAK` 和 `CONTINUE`，不按循环次数展开。用步长与实际访问的拼接段求交，同型表直接使用元素类型。整数运算按解释器的 32 位回绕求值。不能证明等差关系的运算只使用能确认的起点、邻项和末项，不填充中间值。切片省略边界与摇杆极角的兼容规则各自生效。递归调用只看签名，嵌套调用按来源位置对去重。运行期才知道的值仍交由解释器校验。入口开关按启用的能力单独判断，脚本编辑器使用原编译与覆盖路径（`SPEC-05`、`SPEC-09`、`SPEC-30`）。
- `WAIT` 运行时显示递减的剩余毫秒。暂停时冻结剩余时间、程序位置和应恢复的输入，按 §4.4 归中并保留租约。继续时恢复已按键，走完剩余等待，按暂停后编辑的脚本接着执行。自动任务由 `ScriptProgram::integer_initializer` 在编译后检查入口声明和依赖，复用 ECS 表达式及纯运算。已知整数下标、分母与常量集合按值校验。`integer_initializer_with_inputs` 按可能注入的变量复核声明可达性。`FrozenScript` 冻结过场与切换的四种组合，预检、轮间修改体型条件后的搜索和执行前校验共用 `missing_advance_input`，锁定时不再解析脚本。使用编译后的地址和跳转处理分支、短路及 `BREAK` / `CONTINUE`，纯表达式和形参转换复用解释器。计数循环区分空、一次和多次。`write_passes` 以只读计数器或每轮必经、无回绕的单个等差变量与整数常量的比较边界分段。常量可为字面量，或循环外已知且在循环内不变的整数。比较另一侧受计数器遮蔽、调用、跳转、循环内改写或执行副本注入影响时，不用旧值推算，按编译后的跳转目标判断只有一轮写入的情形。反向追踪到循环末尾时补齐分支写入依赖，保留分段省略的增减对末值的影响。仅追踪声明及其依赖的写入，保留影响这些语句的跳转，排除其它统计变量和控制它们的独立分支。常真循环可由本层 `BREAK` 证明只写一次。多轮同值赋值可以引用循环外不变的常量。编译器按调用点追踪会改写声明条件的函数，区分形参、所在文件的单 `$` 与共享 `$$`。未调用函数、字面短路和已被替换的旧右值不产生写入。单次调用即使嵌在 `NOT` 等表达式中，也按实际短路路径决定其影响。若调用改写同一表达式先前已读取的变量，不能把新值代回此前的操作数来证明声明必达。若重复循环中所有跨轮依赖都由必经调用写入独立常量，分析首轮与稳定后的分支。其余复杂条件保留未知值，不按循环次数展开，也不执行自定义函数。自动执行正常结束后，`assigned_in_entry` 复用热改记录的语句地址复核本次必需的入口赋值，缺失则在队首状态变更前报脚本错误。这个检查无法证明自定义脚本中的游戏操作符合玩家意图。循环携带的未知值仍需在运行时验证。反复拼接时用共享节点保留数组元素顺序及切片偏移，字符串按字符计长，避免按重复次数成倍复制。设备分值、动态下标和函数返回值只能按已知类型判断。编辑器的 `parameters()` 仍只检查顶部可编辑区。单 `$` 按定义处区分入口和共享库环境。编译、初值依赖、循环、函数参数与暂停热改都沿用此区分，`_` 和 `$$` 沿用主线兼容规则。自动过帧在执行前改写入口 `_目标帧数` 的右值指令，避免默认表达式里的函数产生额外输入。普通 `run_with_parameters` 仍先求值并校验类型。过场后补帧与换队首会在执行副本的入口文件内改写 `$地下过帧` 和 `$精灵切换开关` 的十进制赋值，涵盖重复赋值、分支及函数。Rust 支持的一元正号也随十进制数字处理，保留后续计算、复合赋值和导入库（`SPEC-05`、`SPEC-09`）。动态撞闪在预备首键前替换主文件各处 `_闪帧` 赋值的右值指令，保留冻结程序、导入库、跳转和源码位置（`SPEC-31`）。录制器从 `ManualTap` 生成 `.ecs`。方向键优先按键名再读动作。按原版四个方向位合成方向帽，暂停快照和物理报文都只保留未松开的方向位。录制与自动任务预留按会话、控制器顺序交接。即使没有动作租约，预留期间也禁止开始或恢复录制；接管已归中时只结算记录。暂停或停止录制时先排空已写入串口的边沿，补写仍按住控件的释放并向 Switch 归中。首尾闲置从导出中裁剪。旧 `AMIIBO` 语句在编译时报不支持（`SPEC-29`、`SPEC-30`）。
- 按键经 `GamepadSink` 写入。手动脚本真正执行到搜图或 OCR 表达式时才经 `LabelEvaluator` 获取当前画面。暂停后新增的视觉语句在 `IF FALSE` 中时，视频请求和读帧都为 0。进入该分支却缺帧时，在表达式所在行报错并释放输入。自动任务沿用启动预检，`ALERT` 接通知接口。[热改视觉分支回归](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/scripts-service.test.cjs#L291)

---

### 4.12 `bdsp_actions`（BDSP 单步业务动作与实时探针 — BDSP 专属）

供界面手动按钮与后台自动流程同源复用：
1. **`capture_blinks`** 从 `video_hub` 收取指定来源、带单调时间戳的原帧，把 ROI 和眼睛模板交给 `vision_ops` 评分，再用 `bdsp_rng` 的同一套时序判定与求解器测种（40/64 次）或校正（7/20 次）。
   - **首眨由入口决定。** 手动测种和配置页试测从第一个有效眨眼开始计数。自动定点的测种脚本起步、直接捕获及自动校正，还有自动 TID 捕获，都跳过采样开始后 `1.0 s` 内（含边界）出现的首眨。其余观测进入同一求解器。用首眨在 `0.5 s` 的同一帧序列回放配置试测和两个定点启动入口，比较送入求解器的观测序列。[归档入口对照](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/tests/test_seed_entry_consistency.py#L152) · [首眨判定](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/blink_detection/project_xs.py#L735)
   - **保活按 `L`，持续 `100 ms`。** 以已计入的眨眼数为准，7 次不按，20 次在第 10 次按，40 次在第 10、20、30 次按，64 次在第 10 至 60 次每隔 10 次按。重复进度只按一次，达到总数或停止后都不补按。手动测种需要有效画面和模板，手柄可选，保活写入失败只记录告警。自动任务单独执行其设备预检。定点和 TID 在保活租约申请或归中写入失败时将原控制器错误写入当轮日志与警告时间线。申请前后门禁识别的取消、视频故障或换代仍按原原因停机（`SPEC-18`）。Electron 的 `L / 50 ms` 留作版本差异，迁移采用归档按键时长。[PySide6 按键断言](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/tests/test_easycon_panel.py#L1064) · [归档触发次数](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/tests/test_ui.py#L2282) · [Electron 用例](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/capture-service.test.cjs#L319)
2. **`read_pokemon_summary`（双页宝可梦面板识别）**：前置要求用户手动（或反查脚本末尾）停留在**训练家笔记页**起步，完整继承 `pyside6` `pokemon_info_ocr.py` 与反查链路防坑规则（细则见 `SPEC-27`）——第一步等待 `1.0 s` 后在**训练家笔记页**利用红字 HSV 像素特征定位“首行红字 = 性格、末行红字上一行 = 个性”（同时兼容独立单框裁剪配置）并执行简繁归一与 BDSP 25 性格 / 30 个性词表吸附，固定个性框失配时自动执行**全图 OCR 兜底** -> 第二步自动发送 `RIGHT 200 ms` 并等待 `2.0 s` 待翻页完全稳定切入右侧相邻的**能力页** -> 第三步提取六维能力值（含最多 3 次 `0% / +12% / +24%` ROI 扩框重试，以及 `max >= 50` 时个位数掉位如 `66 -> 6` 自动重读防呆；自动反查中该三级扩框包在反查外层，查无候选也间隔 `0.5 s` 扩框重拍；手动「测试全部」同源复用并支持部分框选）。
3. **`measure_dialog_interval`（两阶段出场对话计时）**：继承 `pyside6` `dialog_timing.py`，第一阶段监测 `出现了！`，第二阶段支持切换监测框与关键词（`去吧 / 上吧` 或御三家战斗框），手动校准按 `x 1.2` 输出建议判闪阈值。
4. **`recover_zoom_overlay`（Switch 放大模式双帧确认自愈）**：继承 `pyside6` `zoom_recovery.py`，**间隔 `0.1s` 连续两帧**检出 `缩放 / 锁定 / 重新调整` 才触发双按 `HOME` 恢复脚本，执行后再连验两帧确认退出，每一步前后均响应停止信号。
5. **`LiveProbes`（实时只读监看探针）**：预览眼睛匹配红/绿框探针（优先级：`手动预览 > 自动任务 > 空闲`）+ 实时 Advances 数学推算节拍器。

---

### 4.13 `bdsp_automation`（BDSP 自动化工作流双引擎 — BDSP 专属）

仅设两个权威状态机执行器：**`HuntRunner`（自动定点统一工作流）** 与 **`TidRunner`（自动刷 TID 工作流）**。

自动任务预检按启用的脚本槽检查冻结程序的 `label_references()`，包含主程序和 `IMPORT` 中的条件分支。只有引用方法 107 的标签才对该槽要求 OCR 引擎。现场起步时，测种槽缺少引擎只告警，网关在运行副本移除该槽，两个执行器按缺少重开脚本处理。磁盘配置保留原选择。此检查不读取视频帧，也不用于识别取名结果（`SPEC-01/10/13/24/30`）。

#### A. `HuntRunner`（统一承载自定义脚本定点与托管全自动配方）

1. **声明式配方驱动（`HuntRecipe`）**：
   - `HuntRecipe::Custom`：编排用户配置的测种、过帧、过场重测、撞闪、逃跑/重开 `.ecs` 脚本；
   - `HuntRecipe::resolve` 从当前开关与图鉴号解析 `Custom` 或 `Managed(ManagedRecipe::Starter { species })`。未注册物种不能开启托管。`ManagedRecipe::spec` 绑定 Seed 文件及种类、内置脚本槽与源码、OCR 需求、任务类型、样本桶、准备时间、动作阶段和测种交接参数。Gateway 的 `hunt_preflight_route` 只改运行副本中的同步与逃跑选项，按声明冻结资源。`hunt_checker` 和 `HuntRunFrozen::new` 分别校验入口、模板、脚本与 Delay。直接捕获允许当前画面起步，后续重开仍需要测种脚本（`SPEC-10`）。
   - `StoreRoundConfigProvider` 选择显式策略并按模式借用样本。`HuntRunner` 共用测种、候选、校正、租约和轮次循环。`ManagedRecipe::anchor` 接管交接相位，`trigger` 核算可达性，`run` 通过 `StarterRecipe` 驱动选球与两拍，`recovery` 区分错过时机与未知停机。`Judgment::for_species` 同时服务托管和自定义脚本，选取简繁关键词、第二段战斗按钮框与停机码。独立 `DialogObserver` 在动作线程外做 HSV 和 OCR 观察，两个归零点不等待慢识别。
   - 增加另一种托管定点时，在 `bdsp_automation` 增加真实动作模块、物种注册及资源声明，提供对应的起点、时钟、可达性、动作、判定及恢复规则。按需要补充 Seed 种类、模板与 OCR 区域、`data/` 脚本和打包映射。当前 `starterAuto`、`starterDelaysBySpecies`、`starter` 桶和 `TaskKind::Starter` 专指御三家，新模式若需要独立存储或展示，需同步扩展 `bdsp_config_store`、账本、Gateway/React 契约和选择入口。增加真实预检、按键和失败回放，沿用公共 `HuntRunner` 和独立 `TidRunner`。当前只注册 387、390、393。
   - 两段倒计时任一归零时，已迟到超过 `150 ms` 就放弃本轮选球。回放同时覆盖准点按键和超时跳过。[御三家两段定拍的归档实现](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/starter_flow.py#L277)
   - NPC=1 时从 `Adv=1` 交接，每眨推进 2 帧。实际可用时间必须严格大于 `19.190 s`（`SPEC-08`）。
   - `ConfigStore::prepare_hunt` 校验当前文件和原始草稿，按物种与模式合并显式更新。原始草稿先由 `HuntConfig::from_request` 在补默认值之前核对结构：已有文件时缺少契约必填字段即拒绝，后续新增的可选字段沿用已保存值。`DraftDelays` 区分带 `delayUpdates` 的现行调用（草稿 Delay 表只是回显）和两种旧调用的首次填写。应用校准使用 `PendingHunt::apply_calibration`，在同一编辑锁内读取托管模式、只改对应阈值并提交，不回传旧表单。网关的 `starter_update_issue` 供预检、保存和启动共用，预检经 `HuntPreflight::delay_update_issue` 标记 Delay 检查项。保存完成估算与回执构造后才 `PendingHunt::commit`。启动还要通过准入、首轮冻结、接管和工作线程创建，提交失败时关闭工作线程闸门并释放许可。反查在 `DelayStore::append_checked` 的候选快照上构造回执，校验失败不推进样本轮号。
2. **双层参数冻结契约（Two-Level Immutability）**：
   - `SPEC-08` 托管起点 `Adv=1` 只标记相位。切入 Timeline 时消耗入口及关菜单两次 RNG，Adv 只增加正式过场的 41 帧。1.018 秒固定拍按整数微秒累计，准备余量须严格大于 19.190 秒，归零恰好迟到 150 毫秒仍可执行，随机 NPC 队列保留原始秒精度。
   - **任务级冻结（`RunFrozen`）**：物种、玩家存档档案（`BD`/`SP`/`BDSP` 与 16 位 `TID`/`SID`，旧配置默认 `BDSP / 12345 / 54321`，见 `SPEC-32`）、配方/脚本、测种与过场配置、启动入口（`从测种脚本开始 / 从捕获 Seed 开始 / 从校正开始`）在启动瞬间拍快照锁定，运行期间修改界面草稿绝不干扰当前运行；
   - **轮次级冻结（`RoundFrozen`）** 每轮开局读取最新的多组目标筛选条件、Delay 策略和对应模式的判闪阈值。首轮采用启动时冻结的配置，后续改动从下一轮生效。前端在首轮摘要前按当前任务模式和物种暂存最新 Delay 估算，收到摘要后只保留目标物种中修订号高于本轮冻结值的估算。每轮复核托管和逃跑续搜所需的阈值，检查失败即停机，避免带着无效阈值开始下一轮操作。
3. **过帧、校正与容错闭环**：
   - 预留为正且剩余帧数大于预留时，先过帧到预留边界，再校正。剩余帧数等于或小于预留时运行过场脚本，从首次校正起按冻结的过场配置选择 7 眨线性时钟或 20 眨 Timeline（[已修复，待实机复测](HARDWARE_VALIDATION.md#hunt-n02-config)）。定点候选表按 Seed 的 `[0, 搜索上限]` 生成。校正只更新推进与时钟。每次筛选按排序后的绝对触发帧使用一个 `TimelineClock` 向前模拟，合并同拍事件，长距离按段检查设备和取消。发布前按最新单调时刻更新过期前缀、刚进入 Timeline 等待窗口的跳帧和托管准备余量。等待进度另用一个时钟逐拍前进。临近目标且 `6 <= remaining < _闪帧` 时按原版动态缩短副本 `_闪帧` 并立即撞闪。解释器准备后在原测量锚点复核，虚拟一帧仅在成功后交给战后校正，迟到不重开 Timeline（`SPEC-31`），展示行数上限为 20 万（`SPEC-02`、`SPEC-03`、`SPEC-21`、`SPEC-31`）。
   - 校正弹窗沿用归档 Qt 的整数范围并保留已读入的扩展值。普通校正次数、重测次数与连续五次测种失败停机分别判断。普通校正失败可原地补救测种。40 眨重建线性时钟后，开启 1 PK NPC 且校正次数大于 0 时，等待前须再经 20 眨校正进入 Timeline。过场校正连败两次直接按轮次策略重开。普通定点仅当 `maxWait >= range` 时允许不选过帧脚本，已选脚本须通过存在性、编译及 `_目标帧数` 预检。空槽还需按本轮实际触发上界检查过场预留，不能换队首的行保留在原表但不参与锁定或可达统计。仅当时钟、范围与续搜边界均允许的行全被换队首条件排除，才在空轮详情提示补选脚本。过场后为切换队首而补跑也须遵守重测阈值。过场后补过帧令 `$地下过帧=0`（`SPEC-05`、`SPEC-10`）。
   - 仅首次脚本起步和每次重跑测种脚本前调用 `recover_zoom_overlay`。直接捕获或校正保留玩家画面（`SPEC-01`）。
   - 开启同步后继续沿用原版六个标准脚本槽：无体型筛选时仅查当前队首表，配置身高或体重筛选时查另一张表并仅对同步表应用同步性格覆盖；需要换队首时复用 `advance` 副本注入 `$精灵切换开关=1`（成功后才翻转队首），仅对 `481`/`488` 按实际队首注入 `shiny` 副本的 `_瞬移精灵槽位`（`1`/`2`）；历史 `sync_switch`/`sync_shiny` 字段仅安全加载忽略（`SPEC-09`）。
4. **反查唯一闪保护铁律（`reverseGuard`）与逃跑优先顺序（见 `SPEC-19`、`SPEC-20`）**：
   - 判闪与撞闪或选球并发，游走按脚本进战信号启动，普通定点的首段宽限从撞闪脚本结束起算，第二段从识别到首段起算，各 30 秒（[已修复，待实机复测](HARDWARE_VALIDATION.md#hunt-first-dialog-timeout)）。截止毫秒按推理完成时刻复核，间隔和手动校准都按画面采集时刻量测。明确未闪或未知时仅停止本次自定义撞闪解释器，归中成功后再处理结论。疑似出闪保留脚本正常收尾。判闪未知时停在现场；关闭判闪且无反查结论时轮次历史记 `unknown`（「未判定／待人工核对」），仅明确未闪才记 `notShiny`。确认出闪后，定点和御三家托管按 `autoRecordOnShiny`（默认开启）执行内建 `Capture 5000`，录像失败记告警。旧脚本槽 `record` 只作忽略处理（`SPEC-11`、`SPEC-12`、`SPEC-20`）。
   - 若出场间隔判定为“未闪”，且已开启续搜、配置逃跑脚本、原表还有更晚候选，则先逃跑并重置过场状态，再普通校正。用新时钟在原表选择下一可达条目，耗尽时按轮次策略结束且跳过该场反查（`SPEC-04`、`SPEC-19`）。若未走逃跑分支且配置了反查槽，在当前战斗捕捉后读取双页能力面板并反查实际命中帧。
     - 命中普通个体：将实测帧偏移记入 `(species_id, mode_key)` 对应的 `DelaySample` 样本库，按轮次策略结束或进入下一轮；
     - **若反查出的唯一候选帧实为闪光个体（说明出场计时偶发漏判）**：立即触发 `reverseGuard` 保护停机，**严禁执行重启或逃跑脚本**，完整保留屏幕闪光现场并触发高优通知。

#### B. `TidRunner`（自动刷训练家 ID 工作流）

1. 支持从开局重开测种脚本起步，或直接从捕获 64 次小卡比兽眨眼起步；
2. 第 64 次闭眼完成测种，以其测量时刻为 `Adv=0`。桌面 `VideoClock` 和视频时间戳共用进程单调时钟原点，采集帧保留毫秒时间戳，取名首键、定点及托管复核读取实际微秒。用末眨时刻驱动 `MunchlaxAdvanceCounter`，向界面广播预计命中剩余毫秒 `etaMs` 与滞后诊断指标（`SPEC-14`、`SPEC-23`）。
3. `TidRunner` 按 `triggerAdv = targetAdv − delay` 调度取名。在启动脚本前以及首条手柄输入完成准备、即将写出时，按同一单调时钟复核实际 Adv。搜索、定时器、脚本准备或首个输入准备结束时已过帧，均记 `missedTrigger`，取名报文为 0，再按轮次策略处理。准点时脚本只启动一次，确认键由脚本发出，随包 `取名.txt` 以 `A DOWN` 起步。默认脚本结束后停机，请玩家核对游戏内 TID。[归档取名入口](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L1087) · [四种迟到回归](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/tid-service.test.cjs#L185)
4. **人工核对（`SPEC-24`）**：取名脚本完成后直接结束，由玩家查看训练家卡片。自动 TID 工作流不为取名结果读帧或运行 OCR，旧 `ocrEnabled` 配置和旧 `displayTid` 区域均忽略。

**两条工作流的断流保护（`SPEC-06`、`SPEC-LOCK`）**。视频后端硬故障在纯倒计时中也会阻断游戏按键。仅对当前运行绑定且仍在线的控制器执行归中。定点和托管的内建录像在长按被中断时先尝试松开截图键，同步交还已归中的动作租约，再传播失败。这样 `finish_run` 能在原任务预留内接管保护，不必与异步析构争抢。御三家接管后若无法创建对话观察线程，`StarterRecipe` 同样先交还中立租约，保留观察器的错误。随后检查本代末张有效缓存帧，确认放大时双 HOME 退出缩放，再单 HOME 返回桌面。非放大或无法确认时单 HOME。宿主通过 `run_admitted` 执行，网关处理返回的 `Err`。未建轮时用 `abort_with_report`，已建轮时用 `finish_run`，共用一次断流保护。第 0 轮没有轮次账本，直接把包含 HOME 警告、归中回执和断流原因的报告投递给通知与事件桥。独立调用 `run` 仍由运行器自行排空。

---

### 4.14 `bdsp_ledger`（BDSP 纯内存会话级同源运行账本 — BDSP 专属）

- 彻底根治旧版 4 处状态分裂：当前活跃运行的实时轮次/阶段/时间轴/最近反查面板，与历史记录页展示的每轮 Seed、生效筛选条件与 Delay、实测命中帧及最终 `StopReport`（含停机原因码、结构化期望/实测对比表 `evidence[].compare`、命中或触发 `reverseGuard` 时的**现场定格画面内存快照**，以及 `ControllerNeutral` 归中操作回执），**100% 出自同一个 `RunLedger` 单一事实源**；
- **纯内存会话级生命周期**：继承 `pyside6` `history_archive.py` 的纯内存存储与 `epoch` 非阻塞快照机制——进程存活期间供窗口重开与历史面板毫秒级查阅，查看或清空历史绝不阻塞自动任务；关闭软件后历史运行轮次自动释放，零本地数据库迁移负担（跨重启持久化仅限 `bdsp_config_store` 的 `DelaySample` 校准样本库与 `LogHub` 日志文件）；
- `SPEC-19` 的反查结果追加到当前搜索快照，不替换同 Adv 的锁定行。`Candidate.id` 区分轮次与来源，`CandidateRef` 使用快照和行号。网关分页、复制和导出都从当前轮账本读取已追加证据的表，先前快照继续使用搜索发布时冻结的表。原搜索的候选数、可达数不因反查增长。
- 业务请求在宿主和 `CoreGateway::request` 两处检查顶层对象，直连网关保留空值代表无参数的旧约定。`records.clear` 在反序列化前拒绝未知范围键和显式空字段，防止错误请求变为整会话操作。清空历史按 `runId + round` 删除已结束轮次和对应的 TID 行表。清理结果和最近启动的运行编号在同一次账本提交中读取。重连快照与页面均按实删轮次裁剪行表和时间轴，迟到的更新不能把已删轮次加入历史。活跃轮与按 `tableId` 查询的手动表继续可用。删除后，对旧轮的查询、复制、新导出都返回 0 行。已进入 `saving` 的导出用持有的数据完成原子写入。[跨轮清理与导出回归](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/c2f8a8faed46a3b3faf2b60ba91b19dbf9f46d2e/desktop/tests/tid-service.test.cjs#L235)
- 在运行进入终态时向外发出标准化的终态事件（含现场锁帧 PNG 快照引用），使得 `bdsp_automation` 无需直接依赖通知模块。

---

### 4.15 `notifier`（跨游戏通用旁路通知服务）

- 接收运行终态事件（`Completed / ReverseGuard / Failed / Stopped`），通过 QQ 官方机器人 HTTPS 向启用的私聊、主群及附加群投递。从事件缓存帧编码附图，无可用帧时使用应用 Logo。
- 网关用验证后的凭据启动官方机器人 WSS，监听就绪才显示 6 位码，每 60 秒更新。匹配消息自动保存接收方，取消和断线结束旧监听。兼容旧 `user_openid` / `group_openid` 并写回新版驼峰字段（`SPEC-16`）。
- **宿主窄接口反转（`ToastSink` / `SecretCipher`）**：Windows 原生系统 Toast 与 DPAPI `AppSecret` 加解密通过窄 Trait 定义在 `notifier` 边界上，桌面运行态由 `tauri-shell/` 注入真实实现，无头 CLI 与 `core_scenarios` 测试态注入内存桩，确保 `crates/` 100% 纯净无头可编译可测；
- 严格旁路隔离：任何网络抖动或鉴权错误仅记录告警日志，绝不影响自动任务停机状态。

---

### 4.16 `bdsp_core_gateway`（无状态水位线快照与契约门面 — BDSP 专属）

- 本身不存独立业务状态，聚合各模块的权威状态切片（`State Slices`，每个切片带单调递增水位线 `seq`）与追加流（`Log / Timeline / RecordedScriptLine / OverlayTick`），并在组装期将 `bdsp_ledger` 的终态事件流单向桥接给 `notifier`；
- 定点页在当前宿主的内存中保留 `huntDraft` 与保存基线。重挂时重读配置，脚本、档案、校正逐项合并，目标和已有 Seed 分别整体合并。Delay 按物种与模式比对策略，刷新估算不构成编辑。若物种、托管开关和启动点合并后会组成玩家未选过的托管配方或从校正进入托管，冲突项沿用最新保存的配方。其余独立编辑保留，切换宿主清空草稿。
- Seed 配置试测按已保存参数运行，拒绝未保存草稿。编辑卡按作用域和原配置 ID 接收回执。临时隐藏卡片时撤销预览并保留模板草稿，若试测尚未受理，在首次进度或受理回执到达时请求停止。终态使旧回执失效，网关在同一把锁下检查停止来源。试测、手动和自动测种成功统一更新「最近成功 Seed」切片，由事件与快照交给界面（`SPEC-15`）。手动采集和试测共用一个进度或终态快照，自动轮次的进度另存。保活告警按次发布（`SPEC-18`）。
- 窗口重开时先订阅并暂存增量，再取 `core.snapshot()`。按各切片 `seq` 丢弃已包含的事件，应用较新的增量。追加流带可续读游标，缺口超出保留范围时重新同步。验收覆盖快照请求期间恰好停机与换源的窗口。
- Tauri 主窗和浮窗按宿主采样序号 `controller.keyboard.state.revision` 合并键盘快照与广播，连续切换时首份快照即可完成初始化。兼容旧宿主时，键盘状态冲突最多补读一次快照。
- 8 个跨游戏通用底座 Crate 的公开契约数据结构通过可选 Cargo `feature = ["specta"]` 条件派生 `specta::Type`，由 `bdsp_core_gateway` 在编译期零样板代码直出前端 `CoreContract` TypeScript 类型，从根源消灭前后端字段失配与重复 DTO 转换代码。

---

## 五、防移植失真四条硬性测试纪律与 `core_scenarios` 剧本表

验收分别覆盖归档入口、Rust 模块、无头业务回放和 Windows 宿主。可在仓库根目录执行以下命令。实机场景和复测归档见[行为规格基线第 8 节](BEHAVIOR_SPEC.md#behavior-hardware-plan)。

```powershell
cargo test --locked --manifest-path crates/Cargo.toml --workspace
cargo test --locked -j 2 --manifest-path tauri-shell/Cargo.toml
npm.cmd --prefix frontend test
npm.cmd --prefix frontend run build
```

### 5.1 四条硬性测试纪律

1. **从 PySide6 玩家入口提取差分语料**
   - 以玩家入口为单位保存可重跑的提取器和语言无关的回放数据。每例记录来源版本、入口与初始状态、配置、按顺序发生的输入、相对单调时间与单位、帧/设备应答、预期事件、按序副作用和终态。分别注明 PySide6 实机记录、归档代码输出和产品约定的来源。用同一输入回放 Rust，记录与预期的差异。
   - `bdsp_rng` 覆盖静态、御三家、漫游、ID、IV、八种 Delay 和 40/64/7/20 眨眼。普通校正加入提示窗落空后全范围找回、恰好命中第 1,000,000 帧的用例。
   - `ecs_runtime` 通过归档入口运行 `script/` 中的阿尔宙斯、冥王龙、御三家和取名脚本，对拍实际按键报文、等待时长与最终分支。
   - `ecs_assets` 和 `bdsp_config_store` 使用 GB18030 脚本、原始 `.IL`、Project_Xs 配置及脱敏的历史 JSON 语料。QSettings 与旧版单阈值配置仅保留在 `crates/test_corpus/` 作为拒绝读取的回放反例，不再作为运行时导入来源。
2. **使用真实数据验证边界**
   - 对 BGRA 使用带行尾填充的原始帧，对 YUY2 和 NV12 使用真实打包或分平面字节，验证行对齐、裁剪位置及 RGB/BGR 色彩顺序。
   - 图像匹配用录制帧独立对拍。涉及 OCR 的验收加载真实 ONNX 模型与游戏截图，覆盖红字笔记页、`66 -> 6` 掉位、Switch 缩放提示和御三家白底对话框。
   - 文件系统与打包边界：所有读写与内置资源加载测试必须在**含中文及空格的路径**与**只读内置资源目录权限**下通过；
   - 前后端契约边界：废除手写 1800 行 `sample/backend.ts`，前端测试直接消费 `specta` 生成类型与 Rust `core` 录制的真实切片快照。
3. **快速输入与挂起点故障注入**
   - 在键盘钩子、串口仲裁、帧广播层注入毫秒级快速连按、多键交错按放、慢消费者并发读帧，锁死“按下必有松开、不吞边沿、不乱序覆盖”；
   - 在脚本、翻页 OCR、Hunt 与 TID 各个可取消的 I/O 或等待边界注入重复停止、串口掉线或视频断流。断言对应代数的回执、`Stopping -> Idle`、待写数据的结果，以及终态之后旧任务发出的串口字节数为零。
4. **无头回放和 Windows 宿主分层验收**
   - `core_scenarios` 组装生产 Crate，在边界注入带采集时间戳的帧序列、可控时钟、虚拟串口及测试通知接收端。A-core 直接输入规范化按键边沿，B/C/D 从正常业务入口启动。A-win 的窗口、输入法与焦点部分在真实 Windows 宿主配虚拟串口验证。实体 EasyCon 输出留到跨机验收。

### 5.2 回归剧本与执行环境

[定点组合回放](../crates/bdsp_automation/tests/spec_hunt_flow.rs)从预检、轮次冻结到 `HuntRunner` 和模拟串口，覆盖起点、过场、过帧、7/20 眨、宝可梦 NPC、两段补偿、闪帧、同步及轮次共十维。48 个合法流程逐一检查按键、撞闪时刻、归中和终态，并核对 258 对取值。20 眨等待用归档 Python 计时器的 12 组固定时刻。生产网关的磁盘读写、跨表换队首、动态缩短、补救和故障另由 `core_scenarios` 验证。可执行 `cargo test --manifest-path crates/Cargo.toml --locked --offline -p bdsp_automation -p bdsp_rng --test spec_hunt_flow --test spec03_25_blink`。

B 组大窗口回放从 `hunt.start` 进入定点，覆盖关闭同步的 150 万与 500 万帧、`noSync` 单表 150 万帧和 `sync` 双表各 75 万帧。候选列在最终锁定前准备好。首键前错过时复用同一锚点的筛选结果，移除过期行或已错过的整帧。先判触发时刻和换队首能力，再按来源、PID、EC 去重。仅冲突行保留后继序号，原锁恢复可达时优先保留。超过轻量键预算的尾块按需回放，展示外的锁定只补目标帧。校正、换队首、逃跑、重测和换轮后按新条件复筛。回放在模拟串口收到 A 按下报告时采样单调钟，断言实际推进等于脚本触发推进。可从仓库根目录执行 `cargo test --manifest-path crates/Cargo.toml --locked -p core_scenarios --test hunt dense_window -- --nocapture --test-threads=1`。实体 EasyCon 时序仍按 HW-03 验收。

重构前核对[实机反馈与回归记录](HARDWARE_VALIDATION.md)中对应功能的玩家操作和通过条件。修复后在原条目补上自动回归依据，收到玩家实测结果后追加复测结论。

| 剧本分组 | 锁死的核心固定场景 | 关键断言指标 |
| :--- | :--- | :--- |
| **A-core · 无头手柄** | 挂起串口写入，分别提交显式页内双按 `HOME`、同一键盘发送周期内的极短点击和跨周期点击，再在写入期间触发任务接管 | 页内调用保留每个边沿；虚拟键盘每个发送间隔采用各控件最后状态。接管后归中，旧队列不再发键。任务结束后显式启用才恢复 |
| **A-win · Windows 宿主** | 打开手柄后切到外部编辑器，测试映射键、未映射键、跨窗口释放、待机和关闭 | 默认控制态 `L` 发 A，`P` 进入编辑器；待机与关闭后两者均可打字。活动态 `Esc` 关闭。输入积压后归中，不补发旧按键 |
| **B. 自动定点（`Hunt`）** | 1. 满足归档判闪条件时停机并触发通知，单测覆盖两阶段各自的 OCR 超时<br>2. 未闪 -> 笔记页红字 OCR + 按 `RIGHT` 翻能力页六维 OCR -> 反查实际帧 -> 写入 `DelaySample` 与中途修改筛选条件均在下一轮生效 -> 重开循环<br>3. **`reverseGuard` 反查唯一闪保护**（计时漏判但面板反查唯一命中闪光 -> 原地紧急停机锁帧保留现场，绝不发重启键）<br>4. 普通校正失败切 `recapture_seed` 补救与连续 5 次失败熔断<br>5. 轮次间双帧确认检出 Switch 放大框 -> 双 `HOME` 自愈续跑<br>6. **御三家托管配方 `ManagedRecipe::Starter { species }`** 双线程时钟定拍多轮闭环 | 串口发出的脚本按键时序、`RunLedger` 轮次账本、`RoundFrozen` 跨轮生效值、`StopReport` 结构化对比证据/锁帧快照与 `ControllerNeutral` 回执完全一致 |
| **C · 自动 TID** | 64 次眨眼按 §4.12 保活。超过 200 万行时按 Adv 升序扫描，填满首块且已找到最早可达目标后结束分块搜索，保留发布前的设备与取消检查。用可控时钟分别让搜索、定时器、脚本准备或首次输入准备跨过触发 Adv。另测准点取名、主动停止与人工核对 | 准点启动一次，随包脚本首条 `A DOWN` 出现一次。各类迟到的取名报文均为 0。完成后交给玩家人工核对 |
| **D · 独立 `.ecs` 脚本** | GB18030 脚本、`IMPORT`、`.IL` 和 `WAIT` 暂停热改。未执行部分加入视觉语句，分别跳过分支、有帧执行、缺帧执行 | 暂停期间输出中立、租约仍在、剩余毫秒冻结。恢复时续按并只执行新后缀。跳过分支时视频请求为 0，执行缺帧分支时在对应行报错并释放。文字标签样例得 `50`，核对阈值两侧的按键 |

---

## 六、实施里程碑

各阶段描述一次可验收的交付。可并行的实现按[第七章任务表](#parallel-tasks)开工，各模块按已交付的接口逐步接入。

### Phase 0 · 固定参照与开发入口

夜间从归档入口提取离线语料（T01），建立 `crates/` 工作区、按改动选测的 CI 与首版接口（T02）。可重跑的提取器和语料保存在 `crates/test_corpus/`。T03 的 PySide6 实机录制由用户次日在另一台 Windows 电脑上执行，开发线程准备操作步骤和观测记录方法。

### Phase 1 · 首条 Windows 真机链路

实现主角 40 次眨眼求 Seed、首个采集后端、眼睛匹配、EasyCon 归中、停止仲裁和最小 Tauri 预览。夜间从现有 React 界面走生产 `bdsp_actions` 入口，用定格原帧裁出模板。用录制帧验只有视频的测种，再接虚拟串口核对保活、停止和连接换代。次日 M1 在实机上完成**预览 → 测种 → 停止或拔线 → 重连 → 再次启动**，另测采集读取卡住时关窗能在约定期限内结束。

### Phase 2 · 扩展可独立交付的模块

按接口分别交付剩余 RNG、配置与 Delay 样本持久化、脚本和资产、OCR 与 `.IL`、大表和日志、运行账本及通知。各自消费归档语料。采集卡兼容后端和 OBS 捕获可同时用录制缓冲开发，在 M1 通过后复用同一套设备验收办法。

### Phase 3 · 业务组装与无头回放

交付共享动作、Hunt 自定义流程、御三家托管配方、Tid 和 `bdsp_core_gateway`。M2 在无窗口环境运行 A-core、B、C、D 及挂起点故障注入，对照按键、候选、冻结参数、终态现场和归中回执。真实浮窗及输入法归入 A-win。

### Phase 4 · Windows 宿主与 React 接线

在首条预览链路上补齐三窗口、键盘钩子、剪贴板、文件框、DPAPI、Toast 与更新排空。A-win 在窗口/手柄接口就绪时即可提前验证。前端按 `specta` 生成的契约逐页接入，使用 Rust 录制切片验证窗口恢复、预览框选与自动 TID 人工核对。`synthetic` 开发入口覆盖原有预览场景后移除手写样例后端。

### Phase 5 · 分发与实机验收

Windows x64 候选包由 `scripts/package-tauri-windows.ps1` 生成，交付便携 ZIP 和 NSIS 安装包。两种包使用同一份资源映射，随包部署锁定的 PP-OCRv6 small 模型、字典、CPU 版 ONNX Runtime 和 Windows 加载依赖。[构建与资源说明](../tauri-shell/README.md#windows-x64-发布打包)

迁移直接在 `main` 开发。夜间从干净检出构建 Windows x64 候选包，用回放源和虚拟串口启动包内应用，验证实际玩家入口。交付候选提交号、PowerShell 构建及启动命令、模型与资源获取方式、回放入口和包位置。跨机实机操作单给出设备条件、步骤、预期现象和日志位置。用户次日用同一提交做 M3，补验 MSMF、DirectShow、WGC、实体 EasyCon 和真实任务。包内离线验收覆盖的中文及空格路径、当前配置格式拒绝旧文件、关窗和更新结果随提交保留。
**验收口径。** 只有 PySide6 版经过实机验证，归档在 `archive/pyside6`。在同一组设备和配置上，用 PySide6 的画面、Seed、Adv、按键顺序与停机结果对照 Tauri。Tauri 新增的行为按各自的预期结果验收。每条实机记录附 Tauri 提交、设备型号、输入与实际结果。合成设备和归档用例记录为离线回放。

**旧版取回。** 主线只构建 Tauri。Electron 与专用 C++ 构建链完整保存在 `archive/electron-cpp`（`35b8388`）。查阅旧版可在另一个目录运行 `git clone -b archive/electron-cpp https://github.com/XiaoyuBook/auto-bdsp-rng.git auto-bdsp-rng-electron`，按该分支的 `desktop/README.md` 构建。玩家使用已验证的版本见[正式版与指南](../README.md)。M3 的结论随实机记录提供，正式发布单独安排。

<a id="parallel-tasks"></a>

## 七、并行开发与任务依赖

主线程安排开发 agent 同时开始 T01、T02，并另外创建调研 agent，提前为下一批工作包准备 Rust 选型。先调研采集与像素处理、串口与输入，随后按开发进度准备 RNG、OCR、脚本或导出所需的库。调研 agent 按 §1.3 查外部上游，逐项向主线程交付首选实现的链接、版本、所用 API、许可、Windows 构建条件以及代表性样本的结果。主线程把结论和仍需验证的问题交给对应模块负责人，其余工作照常推进。[完整夜间开发提示词](records/RUST_TAURI_OVERNIGHT_PROMPT.md)

每个模块或共享接口指定一名写入负责人。主线程统一整合 `main` 的改动、提交和推送。今晚的验收范围是软件构建、无头回放和无外设 Windows 宿主测试。实体设备与正式通知服务留给次日验证。T03、M1、T27 的实设备部分和 M3 的跨机结论在取得对应证据前记为待验。

表中的“何时可以开工”用于排人，“完整联调所需交付”用于判断何时能报完成。括号注明可提前交付的接口或子功能。例如取名脚本执行和 64 次捕获先就绪时，就可以调自动 TID 捕获与取名路径。M1、M2、M3 是联合验收。

```mermaid
flowchart LR
    first["T03 PySide6 实机记录、T09 最小宿主、T10 测种"] --> m1["M1 首条真机验收"]
    core["T16 标签、T17 脚本、T25 业务网关"] --> m2["M2 无头业务回放"]
    m1 --> drivers["T27 其他采集后端实测"]
    drivers --> m3["M3 Windows 分发包验收"]
    m2 --> m3
    desktop["T26 Windows 宿主、T28 前端接线"] --> m3
    m3 --> report["Tauri 候选版实机结果"]
```


### 7.1 首批离线工作与次日实机基线

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T01** 归档入口与离线语料 · `crates/test_corpus/` | 立即 | 无 | 首批交付 40 次测种、同一首眨在配置试测和定点两个入口的观测差异、取名轨迹、`.IL` 得 50、按物种保存的 Delay 样例。每份含输入、提取和回放命令及确定的期望。按 §5.1 继续交付其余领域样本 |
| **T02** 工作区、接口与 CI · `crates/`、契约导出 | 立即 | 无 | CI 能独立编译并测试指定 Crate，网关能导出一份 TS 类型。交付帧格式/时间/代数、输入边沿、租约/回执、取消与时钟、终态、快照序号、脚本输入和标签回调的最小接口，由生产模块维护。按第二章用一次内部改动和一次公开输入顺序改动验证选测结果 |
| **T03** PySide6 真机对照 · Windows 测试环境 | 次日，由用户连接 Switch、采集卡和 EasyCon | 无 | 按夜间交付的操作单记录设备型号、采集格式、脚本/配置、带相对时间的帧、按键顺序、停止和重连结果。保留完整 40 次眨眼输入及归档 Seed、Adv |

### 7.2 首条真机链路的并行工作

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T04** 40 次眨眼与 Seed · `bdsp_rng` | T01 首份眨眼样本可用时 | T01、T02 | 交付 `Xorshift128`、Seed 表示和主角求解。相同观测的眨眼序列、Seed 与推进量逐项一致。 |
| **T05** 首个采集后端与 `FrameHub` · `video_hub` | T02 帧接口就绪时 | T02 | 交付 synthetic 与目标采集卡支持的一路原生后端，优先 MSMF。帧有单调时间和代数，定格帧换源失效，慢预览读者不会拖住采集。 |
| **T06** EasyCon 串口与租约 · `controller_port` | 取得 T01 协议样本和 T02 输入接口后 | T01、T02 | 握手、手柄报文和抢占按旧协议对拍。验证写成功、写失败、写超时、旧租约失效和松键顺序。 |
| **T07** 像素转换与眼睛匹配 · `vision_ops` | 取得 T01 帧样本和 T02 帧接口后 | T01、T02 | 测行步长、色彩通道、重复帧、NCC 阈值附近的判定。输出 ROI、分数和位置，供录制帧与真机共用。 |
| **T08** 运行槽与停止排空 · `arbiter` | T02 发布取消和回执接口后 | T01、T02 | 预检、互斥、取消与关窗可单测。重复停止只产生一次释放结果，拔线能从 `Stopping` 回 `Idle`，报告有失败原因。 |
| **T09** 最小 Windows 宿主 · `tauri-shell/` | T02 帧、状态与控制接口就绪时 | T02 | 用固定二进制帧验预览刷新、定格框选、启动/停止和关窗。提供可接入生产服务的命令入口。 |
| **T10** 手动 40 次测种入口 · `bdsp_actions` | T04、T05、T06、T07 的接口就绪时 | T04、T05、T06、T07、T08 | 从原帧和玩家裁出的模板求 Seed。无手柄时能完成，接入手柄后核对第 10、20、30 次的 `L` 按下/松开和每次 `100 ms` 时长。回放 §4.12 的首眨入口差异，核对停止及换代后的报文 |
| **M1** 首条真机验收 | 次日，用 T03 的实机记录和 `main` 候选提交 | T03、T09、T10 | 真机测种跑通，同时将同次录制交给 PySide6 和 Tauri 重放，比对 Seed、推进量与按键。分别主动停止、拔串口、断视频、让读取阻塞并关窗。记录配置的截止时间、实际耗时与回执，重连后能再测一次且无旧代按键。 |

### 7.3 可与首条链路交叉开发的模块

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T11** 生成、IV 与 Delay 数学 · `bdsp_rng` | T01 有对应向量即可分项实现 | T01、T04（Seed 与步进接口） | 静态、御三家、漫游、ID、筛选组、IV 反推、八种 Delay 对拍。并行分块仍返回相同顺序的候选。可先交付 Delay 计算给 T13。 |
| **T12** 进阶眨眼与计数 · `bdsp_rng` | T01 有小卡比兽和校正样本时 | T01、T04（Seed 与步进接口） | 64 次小卡比兽、7/20 次校正、ETA 与迟到判定对拍。普通校正复用同一观测回退并包含第 1,000,000 帧，噪声校正按原窗口规则。 |
| **T13** 当前配置、模板与 Delay 持久化 · `bdsp_config_store` | T01 的历史样例可用于拒绝读取回放 | T02、T11（Delay）、T14（原子写入） | 当前格式关闭后重开、`legacy_baselines` 与轮号续接、排除标记和单物种数据完整保留。旧单阈值、缺字段、空对象、类型错误和 QSettings 语料均拒绝读取，原文件逐字节不变并提示备份重配。御三家缺模板时引导自截。 |
| **T14** 脚本与标签资产 · `ecs_assets` | T01 的真实脚本和 `.IL` 样例可读时 | T01、T02 | 先交付可共享的原子写入函数。验证旧编码和换行无损往返，检查 `IMPORT`、覆盖层、`.IL` 及只读中文路径下的 `ScriptBundle`。 |
| **T15** OCR 模型与推理 · `vision_ops` | T01 有游戏截图时即可准备模型和裁剪样本 | T01、T07（像素输入） | 单行识别和检测加识别在真实截图上对拍。各自记录 CPU、DirectML 的准确读数、置信度和耗时，向调用方返回读不清的结果。 |
| **T16** `.IL` 评分与扩展算子 · `vision_ops` | T01 的图像标签和文字分支样例可独立开工 | T07、T14（标签读写）、T15（文字与置信度） | 按方法编号检查分数和坐标，验证旧方法的零分行为及 107 的置信度乘积。与 T17 在 D 剧本合验真实脚本按键。 |
| **T17** 脚本编译、解释与录制 · `ecs_runtime` | T01 有轨迹、T02 定下 `GamepadSink` 与 `LabelEvaluator` 后 | T06、T14 | 按键、`WAIT` 暂停与续跑、热改、录制及 `ALERT` 可独立交付。核对暂停持有租约、停止释放和未执行视觉分支的零视频请求。D 剧本接入 T16 的生产标签实现 |
| **T18** 分页表、导出与日志 · `table_and_logs` | T02 有分页和取消接口时 | T02、T08（后台作业取消） | 验证百万行分页、排序与导出。已取消的导出保留原目标文件，日志能关联到运行与轮次。 |
| **T19** 会话账本 · `bdsp_ledger` | T02 发布终态与快照字段后 | T18 | 活跃状态、历史、锁帧和停机报告来自同一轮。清历史与任务并发时，终态证据和 Delay 样本归属正确。 |
| **T20** 终态通知 · `notifier` | T02 定下终态输入与宿主接口后 | T01、T02 | 用测试接收端检查单聊/群聊目标、附图、凭据接口与错误记录。发送失败时自动任务仍正常结束。 |

### 7.4 工作流、桌面与合并顺序

| 工作包与主要改动位置 | 何时可以开工 | 完整联调所需交付 | 验收结果 |
| --- | --- | --- | --- |
| **T21** 进阶业务动作 · `bdsp_actions` | 眨眼、OCR 与脚本各自接口可用时分项开工 | T10、T12、T15、T17（按键执行） | 交付 64/7/20 次采集、双页 OCR、对话计时、缩放恢复与探针。用回放检查保活、翻页次数、掉位重读及各步取消。 |
| **T22** Hunt 公共流程与自定义配方 · `bdsp_automation` | T02 有运行契约、T01 有定点轨迹时 | T08、T11、T13、T17、T19、T21 | 先交付配方入口与两级参数冻结，再打通自定义流程、校正回退和反查。唯一星闪或方闪保留现场并停机，后续重开/逃跑报文数为零。 |
| **T23** 御三家托管配方 · `bdsp_automation` | T22 约定配方入口后即可用录制画面开发 | T22（配方入口及冻结）、T21（对话观察与时钟动作） | 独立观察协程与定拍时钟完成多轮。两段关键按键相对归零时刻迟到超过 150 ms时放弃本轮，覆盖视窗未就绪和 OCR 慢的情况。 |
| **T24** 自动 TID · `bdsp_automation` | T01 有取名轨迹、T02 有时钟和运行契约时，可与 T22 同时开始 | T08、T11（ID）、T12、T13、T17、T19、T21（64 次采集） | 核对脚本启动和首次发键两个时刻，按 C 剧本验准点、四种迟到及主动停止。取名结束后人工核对 |
| **T25** 快照、事件与 TS 契约 · `bdsp_core_gateway` | T02 后按生产者逐个接入 | T19、T20、T22、T23、T24 | 切片及追加流能恢复窗口状态，快照交界处的停机可见、终态通知只投递一次。导出生产类型与录制切片给前端。 |
| **M2** 无头业务验收 · `core_scenarios` | T01、T02 就绪即可写场景驱动，各组分开回放 | T16、T17、T25 | A-core、B、C、D 均使用生产模块。逐项比对字节、时间、候选、冻结值、终态现场和释放结果，覆盖等待处的取消与故障。 |
| **T26** Windows 宿主与 A-win · `tauri-shell/` | T09 窗口与 T06 手动输入接口就绪即测焦点和钩子 | T06、T08、T09、T20（宿主接口） | 三窗口、预览、输入法/卸钩、文件框、剪贴板、DPAPI、Toast 与更新排空接线完成。A-win 用真实焦点和相同期望报文验收。 |
| **T27** 其余采集后端 · `video_hub` | T05 定下 `CaptureSource` 后即可开发 DShow、WGC 或其余未覆盖后端 | 离线接线依赖 T05，实设备验收复用 M1 的恢复步骤 | 覆盖 MSMF、DShow、WGC 与 synthetic。夜间验证录制缓冲与窗口生命周期，次日用真实采集卡和 OBS 投影验证换源、最小化/关闭、重新打开与中断恢复 |
| **T28** React 页面接线 · `frontend/` | T02 有生成类型即可改适配器，T25 每交付一个真实切片即可接一页 | T25、T26 | 用真实快照验证主窗重载、定格框选、TID 选项和终态证据。`synthetic` 开发入口可运行原有场景，再清理样例后端。 |
| **M3** Windows 分发包与旧版兼容验收 | 已有可运行切片即可准备验收步骤和分发包 | M1、M2、T26、T27、T28 | 生成包含模型、运行时和只读资源的 Tauri 候选分发包，分别验证全新数据目录与已有 Delay 样本的数据目录。复验三条真实视频路径、EasyCon、中文路径、关窗/更新、Delay 样本及轮号续接和代表性的 Hunt/御三家/TID 任务，以 PySide6 实机记录为对照。 |
| **T29** 切换主线入口与归档 | 已切换到 Tauri | 可从远端取回的 `archive/electron-cpp` | 主线维护 Tauri 启动与打包入口、共享脚本和游戏数据。M3 独立验证候选包在真实设备上的行为 |

### 7.5 开发可以并行，以下操作按顺序执行

- **第一次真机联调**先让预览壳 T09 和生产测种入口 T10 各自可运行，再拿 T03 的设备与记录做 M1。发生阻塞时先查采集能否限时回收、串口回执是否属于本次连接。跑通停止和重连后，用这组步骤验证其他采集后端。各后端的离线接线、算法、脚本和配置可并行交付。
- **脚本与 OCR** 可分别开发解释器 T17、推理 T15 和标签方法 T16。先用固定评分测解释器分支，待实际标签读取及评分接通，再验旧 `.ecs + .IL` 的最终报文。图像与硬件的回放均使用真实生产实现。
- **两个业务流程** 可同时开发 Hunt 和 Tid。御三家依赖 Hunt 的配方入口和冻结契约，入口交付后即可与自定义配方并行。先交付各流程的真实终态，再验网关恢复、通知与对应页面。
- **共享文件与设备** `bdsp_rng` 的生成器、眨眼求解器各用独立源文件，`vision_ops` 的像素、OCR、标签模块同理。对共享 DTO 的修改先合入其 Rust 定义，再生成 TS 并更新消费方。用同一张采集卡、同一串口或同一桌面的全局钩子做实测时错开时段，独立设备和无头回放可以同时运行。
- **代码、注释与文档**。实现负责人在同一提交同步受影响的文档和中文注释。新增能力写明真实入口、行为和限制。主线程在候选提交上按文档运行命令、核对结果，将回放已验和次日待验的项目落到对应步骤。
- **跨机验收**。另一台电脑从 `origin/main` 取得夜间交付的提交，构建或测试同源验证包。M1 的真机报告、M2 的无头结果和 A-win 的 Windows 证据进入 M3。
