# Auto BDSP RNG 主线精简与重构方案

2026-12-12 定案 · Windows x64 / Rust + Tauri + React · 评估基线 `8c0719d213bd58a6ec6010dcc68cc20e581d81fe`

本文保留初始评估、十项选择和历史实施计划。2026-12-13 第三轮以 `ea9dec8` 为审查起点。配置事务、Delay 回退与差分、托管配方、静态场景、真实 CPU OCR、预览交付和 Windows 包的结果见[第三轮验收记录](ROUND3_VALIDATION.md)。当前生产调用关系见[架构说明](../RUST_TAURI_ARCHITECTURE.md)，设备复测按[实机记录](../HARDWARE_VALIDATION.md)执行。下文原始体积与性能数据仅对应当时的调查对象。

## 1. 交付目标与判定依据

- 优先减小检出体积、减少重复实现，并保持现行玩家操作、数值、时序和停机保护。第 9 项明确允许取消本项目旧格式兼容。第 2 项把浏览器开发环境收敛到静态场景。
- 不以删除一半手写代码为验收条件。分别报告 Git 跟踪文件体积、生产代码、测试代码、发布包大小和运行性能。移动文件或移除测试不能算业务代码精简。
- 开工先读 [维护规则](../../AGENTS.md)、[行为规格](../BEHAVIOR_SPEC.md)、[实机反馈](../HARDWARE_VALIDATION.md) 和 [架构文档](../RUST_TAURI_ARCHITECTURE.md)。`archive/pyside6@4aeb226` 是实机参照，Electron 只提供离线对照。历史任务提示和旧审计结论不能覆盖现行规格。
- 保留玩家的 Project_Xs 配置及模板、EasyCon 脚本和 `.IL` 语义、PokeFinder 数学结果。保留所有当前正式功能。新物种托管、通用流程编排平台、一次性迁移工具和发布上线均不在本次范围。

### 已确认的十项决策

| 项 | 选择 | 交付物 | 主要风险 |
|---|---|---|---|
| 1 | C | EasyCon 完整归档，主线保留必要参考、资源和许可 | 中，测试读源码、授权说明和文档引用 |
| 2 | B | 浏览器静态场景，正式构建排除样例，真实流程交给合成设备 | 中，浏览器走查依赖旧模拟后端 |
| 3 | B | Rust 负责业务计算和最终校验，前端即时反馈 | 中，输入边界与特殊值 |
| 4 | B | 界面和自动化共用 Delay 策略选择与样本规则 | 高，物种隔离、草稿和轮次冻结 |
| 5 | B | 八种 Delay 估算只在 `bdsp_rng` 实现 | 高，精确权重、取整和窗口 |
| 6 | B | 整理虚拟手柄状态和释放步骤，保持多来源输入 | 高，需 Windows 与设备复测 |
| 7 | B+ | `HuntRunner` 支持托管配方，御三家为首个实例 | 高，测种、定拍、重试及防误操作 |
| 8 | B | 减少图像复制，验证缓冲区复用和批量识别是否有益 | 高，识别准确率及定拍 |
| 9 | C | 停止维护本项目旧数据格式和旧内部接口 | 高，升级兼容变化与存量数据保护 |
| 10 | C | 精简测试和工具，分离历史资料，保留可重放证据 | 中，选测遗漏、断链或丢失反例 |

### 体积与性能基线

| 口径 | 本次调查结果 | 用途 |
|---|---|---|
| `git ls-tree -rl HEAD` 的 blob 字节数之和 | 127.95 MiB，未展开子模块。EasyCon 为 93.70 MiB，其中 836 张 JPG 与两个 Tesseract 模型合计 78.17 MiB | 仅这两类资源移出主线就约占 61.1%。不会缩小已有 Git 历史，也不能据此推断程序提速 |
| `frontend/screenshots/` | 55 份文件，11.08 MiB | 扣除留在主线的必要证据后，按实际差值统计 |
| Rust 与前端主目录分类估算 | 业务约 59,751 行，测试约 33,609 行，浏览器样例另计 2,361 行 | 含空行和注释，分离内嵌测试、生成文件与工具。第 2、3 项有重叠，第 4、5 项也有重叠，不叠加承诺删减量 |
| Vite 入口 JS | 原始 599,553 字节，内存试构建 515,932 字节，约减 13.9% | 试验只禁用了样例后端实例，仍有样例模块进入依赖图。验收应检查全部产物和资源 |
| 1080p 合成预览 | 输入 30 / 60 FPS 时，协议交付 23.4 / 29.3 FPS，进程 CPU 为 10.1% / 11.2%，按单核 100% 计 | 单机单次参考，不代表采集卡、WebView 绘制或 OCR 实测。候选版需在同机与基线复测 |

**精简量预估。** 若上述 EasyCon 大文件与截图全部移出，按基线计可减少约 89.24 MiB（约 69.7%），实际净值还要扣除保留或新增的资源。代码方面，第 2、3 项合计可先按减少约 1,500～2,000 行样例逻辑评估，第 5 项约 150～250 行重复实现。两者都是初估，需扣除新场景和适配代码，不作为删行配额。其余各项以实测为准。

## 2. 实施顺序与分工

| 批次 | 工作 | 可并行边界和完成条件 |
|---|---|---|
| 0 | 记录基线，先做第 10 项的选测修复，核定第 9 项格式清单 | 负责人保存 Git 状态、配置样例、既有失败、测试目标和性能数据。先把当前可读可写格式与旧导入格式区分开 |
| 1 | 资源组做 1，前端组做 2 → 3，核心组做 5 → 4 | 核心组先用现有代码做差分。资源组负责 EasyCon 来源和测试引用，前端组消费固定夹具。先约定前后端字段，不并发改同一文件 |
| 2 | 第 9 项按配置、通知、内部接口分提交切换 | 第 4、5 项等价性验证完成后再移除旧读取路径。前端与 Rust 在同一变更内切换，保留当前格式样例和回退点 |
| 3 | 自动化组做 7，视觉组做 8 | `hunt.rs`、`starter.rs` 和任务预检由自动化组负责。视觉组先在 `vision_ops` 内测量，涉及共享动作接口时串行集成。分别回放后联合验证定拍 |
| 4 | 输入组做 6 | 单独验证宿主、控制器与任务接管。避免同时改动输入链路、采集调度和自动流程造成问题难以定位 |
| 5 | 完成 10 的归档与文档整理，整体验收 | 负责人从干净检出复验完整构建、基准语料、合成场景、包内容及实机清单，分开列出通过、失败和待验证 |

同一文件同一时段只安排一个写入者。涉及 `Cargo.lock`、生成契约、共享配置类型和规格追踪表时，由负责人协调合并，确保代码与配套文档在同一提交。单人执行时按批次串行即可。每批保留可独立验证和撤回的提交，归档、性能优化、兼容变更不要混成一次大删除。

## 3. 各项实施说明

### 1C · EasyCon 归档

- 先固定完整来源。建议以含有完整 `third_party/EasyCon` 的仓库提交建立本地归档分支，例如 `archive/easycon`。记录提交、子树对象、许可证与引用位置。基线子树为 `4100f76a528db4926004c11b695d4fb2333caa4b`。如已有归档，核对内容，禁止覆盖已有引用。用 `git rev-parse <归档提交>:third_party/EasyCon` 对比并验证可恢复，再精简主线。不重写历史，不推送。
- 逐项核对源码、动态路径、打包、测试和文档。保留需要的协议、键位及钩子参考片段、手柄图层、许可和来源。重点检查 [键位回归](../../frontend/src/lib/virtual-pad.test.ts) 直接读取的 `KeyMappingConfig.cs?raw`、[资源说明](../../frontend/src/assets/vpad/README.txt) 和实机文档中的源码链接。测试期望应来自固定上游，不能用待测实现生成自己的答案。
- 完整归档保留 EasyCon 自身构建需要的图片、模型、驱动等。主线从干净检出完成键位、手柄像素、串口和脚本回归，构建 ZIP 与 NSIS 时不依赖外部 EasyCon 检出。`third_party/Project_Xs_CHN` 和 `third_party/PokeFinder` 的工作区内容及指针不在清理范围。

### 2B、3B · 桌面入口、浏览器走查和计算归属

- 拆开 [App.tsx](../../frontend/src/App.tsx) 对 `SampleBackend` 的静态依赖，检查 `ui/Shell.tsx` 再导出、`sample/rng.ts` 模块初始化、`scripts/copy-assets.mjs` 和 `public/sample`。生产构建明确选择桌面入口，开发模式保留未连接、测种、等待、判闪、异常、TID 等固定场景和必要的 UI 交互。不要仅隐藏菜单或把样例移到生产懒加载块。
- 对每个样例调用者区分界面断言和业务断言。截图与布局使用静态数据。连续运行、计算、串口和异常恢复断言先迁到 Rust 回放或 Tauri `--synthetic`，再删模拟实现。对 `calcStats`、`characteristicOf`、阈值建议等逐一查明正式入口，保持离线查询和个体值工具可用。
- 前端保留必填、范围和即时提示，Rust 仍对保存、预检及执行入口做最终校验。用同一批边界样本检查两端。`SPEC-15` 覆盖 `0`、`0.25`、负数、非有限值、御三家锁定字段及 `timelineNpc = -1`。`SPEC-26` 校准示例为 4 秒得到 4.8 秒。
- 验收生产模块图、所有 JS 分块和静态资源清单，确认无开发专用模拟后端、模拟 RNG、场景数据或演示照片。分别运行浏览器截图走查、桌面合成回放与离线工具。以实测记录入口 JS、总 JS 和启动耗时。

### 5B → 4B · 统一 Delay 计算与调用规则

**先验证结果，再删除第二份算法。** 对照 [配置存储估算](../../crates/bdsp_config_store/src/delay_store.rs) 与 [数学引擎](../../crates/bdsp_rng/src/delay.rs)。以实际业务输入和历史基准生成可重放样本，记录旧结果。差异先定位到样本归一化、窗口、策略、数值宽度或兼容行为，禁止直接改预期以通过测试。

1. `bdsp_rng` 独立实现固定、最近一次、众数、中位数、滚动平均、指数移动平均、截尾平均、最密集区间。验证空样本、排除、每轮候选去重、单轮多候选权重、平权参考、4/5 轮分界、半帧向上取整、非法参数和 `u32/u64` 边界。保持精确分数和有效轮数、回退原因语义，检查窄化转换。
2. `bdsp_config_store` 负责配置、原子保存、样本和排除状态。按 [依赖检查](../../scripts/check-rust-architecture.ps1) 的现有方向，在同时依赖两者的 `bdsp_automation` 组合取样与计算。用现有上层测试做跨模块对照。不要让存储层直接依赖 RNG，也不需要新增 crate。
3. 合并 [Gateway](../../crates/bdsp_core_gateway/src/automation.rs) 的 `pick_delay / bucket / estimate` 和 [自动化](../../crates/bdsp_automation/src/hunt/provider.rs) 的 `delay_policy / delay_bucket / estimate_delay` 中相同规则。保留界面草稿、持久化和运行错误的不同处理。相同物种、模式、策略、样本和参考值应得出相同整数帧。新样本和修改按轮次冻结规则生效。
4. 每个物种独立。现行 `normal` 与 `starter` 分开记录新增样本。同物种不同自定义脚本仍共用普通模式。御三家优先专属策略，其次同物种明确保存的普通策略，再回退 66 帧。已存入当前格式的同物种只读基线与外部旧版导入入口分别处理，见第 9 项。为未来配方保留选择样本模式的位置，禁止按物种名硬编码新模式。

验收包含多物种交替写入、重启读取、排除或清空单一模式、预览未保存草稿、运行中切换物种和下一轮生效。删除临时对照实现后，仍保留固定反例、独立期望值和生成属性测试。只有确认无其他用途后才移除依赖。

### 9C · 旧格式退役和当前数据保护

本项选择 C，明确取消本项目旧格式和旧内部调用的长期兼容，不开发迁移工具。它优先于前面有关继续维护旧导入路径的设想。**不授权清空、覆盖或批量改写任何真实玩家目录。**

| 边界 | 处理办法 |
|---|---|
| 当前版本仍在写入、读取或通过 IPC 使用的内容 | 以基线真实保存结果和调用链界定。保存、重开后物种配置、Delay 样本与排除标记、档案及有效绑定仍可用。现行文件里已有的 `legacy_baselines` 属于存量数据，不凭字段名删除 |
| 只有本系统旧版使用的格式 | 核实后退役 QSettings 旧导入、旧单阈值和单独 `starterDelay` 的迁移、旧内部 IPC 等。区分同名的当前界面传输字段。检查 QQ 真实持久化字段和协议字段，不能删掉当前写出端仍依赖的名字 |
| 已取消功能 | 不恢复旧同步槽、录像脚本、TID 屏幕 OCR 或 Amiibo 执行路径。保留现行六槽行为、内建录像、取名后人工核对和旧 Amiibo 语句的中文定位诊断 |
| 外部格式与实机基准 | Project_Xs、EasyCon、PokeFinder 和原版行为验证继续保留，历史黄金样本可继续作为测试证据 |

- 逐字段写清旧来源、当前写入者、当前消费者、处理方式和玩家影响。先核对 `SPEC-09/16/20/24/30/32` 等，明确哪几条旧格式保证随 C 退役。仅修订已授权的兼容条款，保留现行行为和防护。将变更、源码、测试、升级说明和追踪状态放进同一提交。不能确定属于旧格式的内容先保留并说明疑点，继续其他项。
- 用临时目录的当前、旧、混合和损坏文件验证。建议对无法安全读取的旧文件清楚提示备份和重新配置，禁止静默用默认值覆盖原件或带着错误档案自动发键。记录哪些设置可能需重填、哪些历史样本无法再导入。已停用的内部协议先确认无调用者。历史 `bootstrap`、`demo.*` 与空宿主回退需核查 [宿主初始化](../../tauri-shell/src/lib.rs) 和窗口测试后再处理。

### 7B+ · 托管是运行方式，御三家是首个实例

保留两个执行器 `HuntRunner` 和 `TidRunner`。从 [现有 HuntRecipe](../../crates/bdsp_automation/src/hunt/frozen.rs)、[预检](../../crates/bdsp_automation/src/preflight.rs)、[御三家动作](../../crates/bdsp_automation/src/starter.rs) 及 [TID](../../crates/bdsp_automation/src/tid.rs) 开始。可用 `HuntRecipe::Custom` 与 `HuntRecipe::Managed(ManagedRecipe::Starter { species })` 表达。先把现有配置映射到内部配方，避免为内部重构无故改写当前配置。

- 主流程共用测种、候选表、校正、控制器预留、取消、故障处理、历史和停机保护。收拢分散的 `starter_auto` 分支。配方只决定有差异的预检、起点、可达性、动作、判定和恢复。物种特有判闪词仍适用于自定义脚本。将来其他定点可以加入托管，本次不交付新物种脚本或空配方。
- 共用轮次上限判断，保留每种任务何时进入下一轮的决定。`SPEC-LOOP` 下单次最多一轮，指定 N 次最多 N 轮，无限模式不得因整数回绕引发错误或暗增轮数上限。基线 `allows_next` 在 `u32::MAX` 的处理不同，先做边界反例，核对历史键、序列化和计数契约。顺延、普通原地重测、逃跑续搜和多段过帧均不加轮次。TID 取名完成即停，捕获或求解失败按 `SPEC-13` 处理，第 64 次闭眼按 `SPEC-23` 交接。
- `SPEC-08` 御三家从 `Adv=1` 起，准备余量严格大于 19.190 秒，两次定拍中任一次迟到超过 150 毫秒即放弃本轮。用可控时钟测两侧和相等值，慢 OCR 不得阻塞定拍。`SPEC-21` 搜索闭区间 `[0,N]`，20 万行只限展示。保留 150 万帧回放、原表顺延和同 Seed 续搜。
- 任务级锁定物种、玩家档案和配方等，筛选与 Delay 按轮冻结。对照 `SPEC-01～12、17～21、31、32` 的相关条款，覆盖同 Seed 熔断、判闪未知时停在现场、逃跑与反查二选一，以及 `reverseGuard` 触发时绝不重启或逃跑。比较回放的 Seed、候选、轮次、动作次序和停机原因。

### 8B · 视频采集与 OCR

- 保留四类采集源、原始帧时间戳和连接代数、跨窗口同帧编码复用及无人观看时休眠。定格、眼睛匹配和 OCR 使用原始分辨率。禁止通过降采样、缩短等待或跨帧套用旧结果换取跑分。
- 先测 [OCR 请求队列](../../crates/vision_ops/src/ocr.rs) 中 `image.clone()` 与 RGBA 转 RGB 的复制量。按实际所有权选择转移图像或复用缓冲区。保留请求顺序、容量、取消优先、CPU 回退和重连失效。六项数值批量推理只做对照试验，准确率、响应或定拍退步时放弃该优化。
- `SPEC-27` 手动和自动共用 [面板识别](../../crates/bdsp_actions/src/ocr_panels.rs)。保留等待 1 秒、右键 200 毫秒、再等 2 秒。笔记页保留全图兜底。能力页按原框、12%（至少 4 px）、24%（至少 8 px）重拍，间隔 0.5 秒，禁止全图取数。六项都读出但反查无候选也要重试。`SPEC-06` 断流立即停止普通游戏动作，按最后有效帧完成归中、保护和通知。
- 对同一段画面记录 OCR 排队与推理耗时、识别结果、CPU、峰值内存、预览帧率、眨眼时刻和定拍偏差。缺真实画面、模型或目标后端时标为待验证，不能用 Mock OCR 证明效益。

### 6B · Tauri 虚拟手柄

- 核对 [实机手柄记录](../HARDWARE_VALIDATION.md)、[键盘捕获](../../tauri-shell/src/host/keyboard_hook.rs)、[窗口命令](../../tauri-shell/src/host/host_commands.rs)、[网页拦截](../../tauri-shell/src/host/window_input.js) 和 [串口控制](../../crates/controller_port/src/controller.rs)。保留全局钩子与前台设备事件的去重路径。WebView 负责输入拦截和关闭请求，禁止额外发送控制报告。
- 集中映射来源、状态切换及可共用的释放步骤。保留录制状态、窗口代数、输入代数及各自生效顺序。主动开窗先接管输入，第一下快速按放分别交付。后续报告保留 30 毫秒间隔和 100 毫秒积压保护。`SPEC-LOCK` 任务接管后禁止手动操作，结束后须主动恢复。`SPEC-29/30` 保留录制排空、立即归中与首尾静默裁剪。
- 生成按下、重复、失焦、跨窗松开、旧 Esc、重开、拖动取消、抢占、慢写和断连序列。比较实际串口字节及时间，验证不吞首按、不重复、不补发旧动作。离线通过后再做物理键盘与 Switch 复测。

### 10C · 测试、脚本和文档

**先处理选测反例。** 在评估基线上，[选测脚本](../../scripts/test-affected.ps1) 对 `crates/bdsp_core_gateway/src/lib.rs` 的干运行请求 `b_hunt / c_tid / d_script`，而 Cargo 列出 `hunt / tid / script`。现有 [脚本自测](../../scripts/test-affected.Tests.ps1) 的 9 项断言均能通过。保留该路径为必测反例，枚举公共入口及场景组合，断言每个选出的 `--test` 目标均存在且应覆盖的场景不漏选。核对 `starter`、`blink`、`spec_lock`、`spec26_calibration` 的归属。记录修复前失败和修复后通过，接入原脚本自测。此项完成前直接运行真实 Cargo 目标或全量套件。

- 合并重复夹具与等价断言。大文件中的测试可移至同模块的独立测试文件，保持私有边界，避免为测试扩大公开接口。保留关键属性、历史最小反例、基准输入、离线端到端回放和实机证据。仅删除与第 9 项确实退役的格式专属测试，混有其他有效断言时先拆分。
- 核实 [语料清单](../../crates/test_corpus/MANIFEST.json)、[语料说明](../../crates/test_corpus/README.md)、CI、截图脚本、资源许可和所有动态引用。归档历史截图与仅用于旧版提取的一次性工具，记录来源提交、重现方式，更新旧链接。保留日常验证工具和必要语料。让新生成的截图、CSV、JSON 走查产物留在本地或 CI 产物里。
- 主线保留当前架构、接口、使用指南、构建发布、QQ 配置、行为规格及硬件记录。归档阶段性迁移指令，保留旧审计仍被引用的证据。避免只为改名移动文档。更新 README、前端说明、测试命令、CI 和资源路径。保留 Windows 打包与 Gitee 同步能力，不执行外发。

## 4. 验证和交付

### 每次变更

1. 先记录基线提交、工作区既有修改和相关 `SPEC`、`HW`、测试位置。Windows 使用 PowerShell，中文文件先核对并保留 UTF-8。按 [仓库规则](../../AGENTS.md) 配置 Rust 缓存，并行时隔离目标目录和临时目录，完成后只清理自己创建的临时目录。
2. 对等价重构先固定现有结果，修改前后用相同输入对照。每项 bug 修复都在同一变更中新增或扩展常规命令可执行的属性测试。从玩家可观察的行为写出不变量，保留原始或最小反例，生成边界输入或穷举小空间。以可控时钟、调度或模拟设备驱动真实逻辑。记录旧实现失败、新实现通过、重放命令和种子。测试不得放宽既有时序、可靠性或识别阈值。
3. 修改代码时写中文注释，公共接口标明参数单位、状态变化及失败结果，关键分支就地写清业务原因和 `SPEC` 编号。同步修改受影响的接口、架构、指南和规格追踪表。提交前检查差异、UTF-8、链接、生成契约、剩余调用及包内资源，避免夹带工作区原有改动。

### 可复验命令

以下命令在仓库根目录执行。基于 [CI](../../.github/workflows/rust-tauri-ci.yml)、[内核说明](../../crates/README.md) 和 [宿主说明](../../tauri-shell/README.md)。原生程序返回非零时先查明原因，不能用后续命令的退出码覆盖失败。

**准备干净检出。** 已有环境先核对依赖，避免覆盖正在修改的子模块和工作目录。

```powershell
git status --short --branch
git rev-parse HEAD
git submodule update --init --recursive third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
cargo fetch --locked --manifest-path crates/Cargo.toml
cargo fetch --locked --manifest-path tauri-shell/Cargo.toml --target x86_64-pc-windows-msvc
```

**复现选测偏差并执行离线回归。** 先比较干运行与 Cargo 实际目标。`-Full` 运行前端测试、生产构建、手柄像素检查、架构检查、Rust 全工作区及宿主测试。选测自测、语料自检、忽略的性能测试和交互式验收另跑。

```powershell
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'crates/bdsp_core_gateway/src/lib.rs'
$metadata = cargo metadata --locked --no-deps --format-version 1 --manifest-path crates/Cargo.toml | ConvertFrom-Json
$scenarios = $metadata.packages | Where-Object { $_.name -eq 'core_scenarios' }
$scenarios.targets | Where-Object { $_.kind -contains 'test' } | Select-Object -ExpandProperty name
.\scripts\test-affected.Tests.ps1
python -B crates/test_corpus/verify_corpus.py
cargo test --locked --manifest-path crates/Cargo.toml -p core_scenarios
.\scripts\test-affected.ps1 -Full
git diff --check
```

**按任务补充。** 浏览器走查在单独终端先运行 `npm.cmd --prefix frontend run dev`，再运行 `npm.cmd --prefix frontend run shots` 与 `npm.cmd --prefix frontend run verify:r2`。使用干净检出，避免覆盖个人截图。第 10 项若合并命令须更新入口及说明。跨模块契约有修改时按内核说明重新生成并核对 TypeScript 契约。

```powershell
cargo test --locked --manifest-path crates/Cargo.toml -p bdsp_rng -p bdsp_config_store -p bdsp_automation -p bdsp_core_gateway --all-features
cargo test --locked --manifest-path crates/Cargo.toml -p bdsp_actions --test spec27_ocr_panels
cargo test --locked --manifest-path tauri-shell/Cargo.toml --test preview_cadence -- --include-ignored --nocapture --test-threads=1
```

**单独进行本机验收。** 以下每条独立运行。先构建最新前端，合成设备使用独立测试目录，避免写入玩家日常数据。物理键盘命令需要操作者。Windows 打包需 MSVC 和联网校验资源，只构建不发布。

```powershell
$checkDir = Join-Path $env:TEMP ('bdsp-accept-' + [guid]::NewGuid())
cargo run --locked --manifest-path tauri-shell/Cargo.toml -- --synthetic --data-dir $checkDir
cargo test --locked --manifest-path tauri-shell/Cargo.toml --test physical_keyboard -- --ignored --exact physical_keys_in_external_edit --nocapture
.\scripts\package-tauri-windows.ps1
```

### 如何判断交付

- **功能**　按实际变更列出属性、测试文件、执行结果和未解决问题。核对当前格式保存后重启、场景回放、手柄和停止行为。检查干净检出的 ZIP、NSIS、脚本、模板配置、OCR 资源及许可。不要通过移除失败测试或用生成结果替换已知期望来通过验收。
- **性能**　同机、同构建选项、同输入和窗口条件下对照基线与候选，建议各重复至少三次并保留波动范围。1080p 两种输入各自达到[现有 20 FPS 协议门槛](../../tauri-shell/tests/preview_cadence.rs)只是最低条件，还需对比实际帧率、CPU、内存峰值、OCR 结果、耗时和定拍。出现可重复退化时隔离对应提交，修正或撤回该优化。仅体积下降不能证明性能提升。
- **实机**　使用[现有实机清单](../HARDWARE_VALIDATION.md#behavior-hardware-checklist)。重点对应 6 的 PAD、HW-05/13，7 的 HW-01～10，8 的 HW-05/06/08/12，以及 9 涉及的 HW-07/09/11。真实 QQ 消息仅在获授权后发送。缺 Switch、采集卡、伊机控、真实画面或客户端时，注明待验证、原因、设备、操作步骤和复验命令。记录候选提交、日期与玩家结论。
- **回退与交接**　每项验收后仅提交该项的相关文件，提交格式如 `refactor：统一定点延迟策略选择`。不自动推送，不覆盖原有改动。出现回归时按依赖逆序撤回本次相关提交，保留反例、归档引用及原始数据。交付列出各项提交哈希、测量前后差异、旧格式影响、已通过检查和待验证项。
