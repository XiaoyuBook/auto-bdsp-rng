# 火红叶绿接入计划

2026-12-18 起草。本仓库此时只接入了晶灿钻石／明亮珍珠（BDSP）。本文对照 BDSP 的接入方式，规划火红／叶绿（FRLG，Switch 移植版）如何接进同一个桌面程序，并记录第一步 `frlg_rng` 的实现范围。计划执行完毕后冻结，后续进展另写记录。

12-19 本仓库由 auto-bdsp-rng 改名为 auto-poke-rng，原先的 C++ 版 auto-poke-rng 归档为 auto-poke-rng-archive。下文的 auto-poke-rng-archive 指那个归档的参考仓库。

## 参考来源

| 来源 | 内容 | 许可与用法 |
| --- | --- | --- |
| [auto-poke-rng-archive](https://github.com/XiaoyuBook/auto-poke-rng-archive/tree/8bf1096139337c0c22f8225f33e451c9cd1f8b53) | Electron + C++20 运行时，FRLG 已完整实现：搜索与 planner、校准、BINGO、投票、主反查、孵蛋反查、OCR 名称、音频实验、预校准、生成 ECS 工程；另有冻结的 Python 参考 `runtime/python/frlg_planner` 和大量黄金夹具 | 运行时 GPL-3。以它的冻结 Python 和夹具为“行为答案”，按 Rust 重写，不链接 C++ |
| [frlg-auto-rng](https://github.com/axechaso/frlg-auto-rng/tree/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72) | PySide6 原版，EasyCon 1.18／2.0 脚本、`rng/` 中的 Ten Lines 移植 | `rng/` 明确为 GPL-3。仓库仍没有许可文件，但用户（XiaoyuBook）是该仓库的协作者，12-19 确认其余代码和脚本可以放心复用；GitHub 显示该账号对仓库有推送权限。复用时逐文件写明来源，外部 EasyCon 程序本身不在此列 |

两个参考中的 FRLG 算法同源；auto-poke-rng-archive 已对旧 Python 做过逐函数差分，所以优先以它的冻结参考和夹具对拍。

## BDSP 现在怎么接的

- 通用底座 8 个 crate（视频、手柄、视觉、脚本资源、脚本运行时、并发槽位、表格日志、通知）不含任何游戏概念。架构检查脚本用词表禁止 BDSP 和 FRLG 词汇进入这些 crate。
- BDSP 专属 6 个 crate：`bdsp_rng`（纯计算）→ `bdsp_config_store`（配置与样本库）→ `bdsp_actions`（判眼、OCR 面板、判闪等动作）→ `bdsp_automation`（定点、TID、御三家流程）→ `bdsp_ledger`（会话账本）→ `bdsp_core_gateway`（聚合成快照与命令，导出 TypeScript 契约）。
- `tauri-shell` 只连网关；`frontend` 的页面（定点、TID、IV 工具、标签编辑、记录等）通过 IPC 调网关。
- `core_scenarios` 在模块之间回放整条流程；`test-affected.ps1` 按改动选测。

## 火红叶绿的接法

沿用同一模式：新增与 `bdsp_*` 平行的 `frlg_*` 领域 crate，通用底座不改或只补通用能力。

| 阶段 | 模块 | 内容 | 对拍依据 |
| --- | --- | --- | --- |
| 1（已完成） | `frlg_rng` | LCRNG、IV 反推、定点／野生／游走搜索、启动 Seed 表、初始 Seed 路线、Seed 模式换算与指定 Seed 选模式 | 计算夹具 467 项、路线夹具 1,464 项，已全部一致 |
| 2（已完成） | `frlg_rng` 的 `data`、`target`、`planner`、`stats` | 目标档位完整搜索、平手排序、路线选优、指定 Seed 方案、路线支持判断、按能力值算 IV、遭遇表 | 原版 103 个方案请求、400 组能力值观察，全部一致 |
| 3（已完成，并入 `frlg_automation`） | `frlg_automation::precalibration` | 命中后更新的预校准记录与写入；存档和运行设置由界面保存在 `frlg/settings.json` | 四组开启预校准的工程与原版生成器逐字节一致 |
| 4（不需要） | — | 原版的 OCR、识图和闪光判定都在 2.0 ECS 里，运行时补 `OCR` 内建函数即可 | — |
| 5（已完成） | `frlg_automation` | 生成 2.0 工程、按伊机控 1.6.4a 规则加载、阶段标记监督；流程直接跑原版 ECS，不迁移成 EXTERN | 65 组用户参数、三组整份 `main.ecs` 与原版生成器一致；真实脚本包在网关里跑到 Seed 表查找 |
| 6（已完成） | 网关与界面 | 网关加 `frlg.*` 命令，运行沿用脚本槽；前端游戏切换开放火红·叶绿，新增一键乱数页 | 网关集成测试、前端测试；实机待验收 |

`ecs_runtime` 已支持 `EXTERN FUNC` 交给宿主绑定，FRLG 脚本的计算和查表回调可以按 Rust 实现后注册，不需要 Python。

## 本次实现

- 新增 `crates/frlg_rng` 与 `crates/frlg_automation`，都是 `#![forbid(unsafe_code)]`。说明和来源见[计算库说明](../../crates/frlg_rng/README.md)。
- 工作区成员增为 17 个；`check-rust-architecture.ps1` 把两者列为领域 crate，只允许网关依赖，并把 `frlg`、`ten lines` 加入通用底座禁用词。
- `core_scenarios` 没有引用它们，现有 BDSP 流程不受影响；网关的脚本槽改为接受附加能力，编辑器脚本行为不变。

## 脚本与代码的分工

- 原版：流程和大部分判断（按键、识图、校准、投票、共同区、可信门槛）都在 ECS 里，扩展脚本约 3,600 行；`easycon118.py`（约 6,100 行）用 40 多个文本补丁函数改写脚本；重计算通过 EXTERN 调脚本包的 Python 库。
- 归档版：EXTERN 回调全部改为 C++ 原生，不再启动 Python；V2 校准的决策移到原生，生成时把 ECS 中的校准函数整段换成 EXTERN 调用；按键、等待、识图和外层流程仍是冻结的原版 ECS，生成器改写为 C++ 但仍是文本补丁。原版 314 控制器仍是 ECS。
- 本仓库最初计划把计算和决策写成 Rust 再经 EXTERN 回调。12-19 核对后改为直接运行原版 2.0 ECS：原版 `5a5383f` 物化后的脚本包（0.0.3）已含全部补丁，生成器只改入口顶部的参数；`lib/` 由伊机控 1.6.4a 全部自动加载，全局量互不干扰。`ecs_runtime` 补齐五种新语法和 `OCR` 内建函数后，整包可编译运行。314 控制器因此完全按原版 ECS 执行，V2 校准留待后续。

## 12-19 落地情况

- `frlg_automation`：用户参数、进阶参数、模板改写、工程目录、脚本包加载、阶段监督、预校准，见[模块说明](../../crates/frlg_automation/README.md)。
- 网关：`frlg.options`、`frlg.settings`、`frlg.saveSettings`、`frlg.package`、`frlg.plan`、`frlg.cancelPlan`、`frlg.eligibility`、`frlg.run`，见[网关说明](../../crates/bdsp_core_gateway/README.md#火红叶绿)。运行在脚本槽，停止、运行态和日志与编辑器脚本相同，但按毫秒定 Seed，不能暂停（`scripts.pause` 返回 `NOT_PAUSABLE`）；字节码按每次 512 条调度，等待仍立即返回。
- 界面：游戏切换器开放火红·叶绿，导航只有一键乱数和共用的脚本页。
- 未接入：孵蛋流程、TID/SID 流程、日版御三家临时模式 10、归档版 V2 校准与 BINGO 版本 2；原版故障保护的截图与采集停帧检测。
- 运行风险：解释器速度与伊机控不同，纯计算段的耗时没有实测；原版用 Tesseract 读 `frlg_battle`、`FRLG_EN_ALL`，这里用应用的 PP-OCR，脚本的完全匹配可能因空格或标点落空，此时回退到原版自带的标签识别。

## 已定决定

- 12-19：校准先移植原版控制器（每圈 TV 按 314 ADV），跑通后再加归档版的抗波动 V2（313 ADV，policy 3）。V2 的设计记录只有日志回放验证，用户反馈归档版实际运行已正常出闪。
- 归档版相对原版的其余改动（候选细分、非目标闪光开关、BINGO 版本 2、按地点限定 OCR 名称、Switch 2 Blackout R 提前按键）逐项评估后再决定是否带入；原版 10-01 之后新增的 TID/SID、EonTimer 计时和 2.0 脚本直接以 frlg-auto-rng 为准。
- 12-19：每个移植模块既要和归档版对拍，也要和原版 frlg-auto-rng 对齐。归档版夹具没覆盖的，用原版代码直接生成；两者有意不同的地方逐项记下。用户反馈归档版（默认使用 V2 校准）实际运行已正常出闪，原版对齐作为保险。
- 原版与归档版的有意差别（阶段 2）：遭遇表同名地点归档版合并槽位、原版先到先得；变幻洞窟原版只取默认表；七岛遗迹原版按房间命名；能力值反推时原版把不可能读数视为无解、并支持逐次努力值，归档版忽略不可能读数；野生普通路线的支持说明文字不同。本仓库以原版为准。
- 阶段 1 已双向核对：用原版最新提交 `c99cba4e3e8b` 的代码重新生成两份夹具，计算 467 项、路线 1,464 项与归档版夹具逐项相同。

## 风险与待定

- `frlg-auto-rng` 除 `rng/` 外的复用依据是用户作为协作者的确认，而不是许可文件。复用的脚本、界面逻辑在提交说明和模块 README 中写明来源；若原作者日后补上许可文件，以该文件为准。
- 原版依赖 EasyCon 1.18／2.0 的扩展语法，需要逐项确认 `ecs_runtime` 能编译这些脚本；auto-poke-rng-archive 的 409 份冻结语料可直接拿来测。
- 校准、主反查、BINGO 等模块在 C++ 中合计数千行，按阶段移植、逐项对拍，工作量最大。
- 遭遇音频判定需要新增音频采集，这是通用能力，应放进通用底座而不是 `frlg_*`；原版中它只写日志，可以放到最后。
- 所有自动流程都还没有实机验证，接入后要按[实机记录](../HARDWARE_VALIDATION.md)补测。
- 需要确认先做哪条流程（野生、定点、御三家、孵蛋），以及是否只支持 Switch 版。
