# FRLG 一键乱数双基线评审与返工清单

2026-12-19，评审范围为 `cecd1731..dadd37b9`，共 18 个提交、73 个文件。**建议暂缓无人值守运行**。当前首要风险是对战判闪漏检，其次是视频失效、故障停机和启动预检。

## 返工方式

1. 在 `frlg` 最新提交上复核 FR-01～FR-13，按 P0、P1、P2 处理。每项记录已修、已由其他提交解决、待确认或受阻，给出对应证据。优先完成正确性修复，再按实测结果优化性能。
2. 遵守 [AGENTS.md](../../AGENTS.md)、[编码规则](../CODING_RULES.md)、[行为规格](../BEHAVIOR_SPEC.md) 和[防御性模式](../defensive-patterns/README.md)。本次基线没有独立 FRLG 规格。遇到两版有意分叉、影响玩家的新增限制或改变排序、暂停、校准策略时，列出取舍并按项目规则确认，继续处理互不依赖的事项。
3. 每个缺陷先用最小反例证明修复前失败，再扩展属性测试或有限穷举，修复后纳入常规测试。同步缺陷登记、接口和使用说明。以下编号仅用于本次评审，后续状态写在登记簿或新验收记录，保留本文原始证据。
4. 不依赖评审机上的临时文件。没有外部包时用合成夹具覆盖核心逻辑，单列尚未执行的真实包检查。不要将第三方脚本和玩家数据直接提交到仓库。

## 对照版本

| 来源 | 核对范围 |
| --- | --- |
| [归档版 8bf1096](https://github.com/XiaoyuBook/auto-poke-rng-archive/tree/8bf1096139337c0c22f8225f33e451c9cd1f8b53) | C++ 源码和冻结夹具。默认 V2、policy 3、313 ADV/TV；另有旧控制器。本轮未重编 C++。 |
| [Python 5a5383f](https://github.com/axechaso/frlg-auto-rng/tree/5a5383ff226059cbf85f0b531c9de283f7b76c45) | 现有生成器夹具依据。对本轮使用的包给出指纹未登记警告，仍可生成。 |
| [Python c99cba4](https://github.com/axechaso/frlg-auto-rng/tree/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72) | 评审当时的上游 HEAD。要求 34 项脚本语料、1,158 个标签。本轮包只有 33 项，直接交给该生成器会被拒绝。 |
| [脚本包 0.0.3](https://github.com/XiaoyuBook/auto-poke-rng-scripts/tree/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files) | 来源 v0.9.4.1。正式与时间轴两个入口、30 个 ECS 库、一个表状态文件、1,154 个标签。分支采用 314 ADV/TV。 |

保持已选的 314 路径作为可比基线。归档版 V2、Blackout R 提前、BINGO 和闪光策略增强，以及最新母本的反查和判闪变化需单独评估。孵蛋、TID/SID、日版模式 10、EonTimer、故障截图及停帧监督未完整接入，不能仅因本次评审就视为全部纳入开发范围。

依据见 [包 SOURCE.md](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/SOURCE.md) · [原版 SCRIPT_SYNC_20261008.md](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/docs/SCRIPT_SYNC_20261008.md) · [原版 easycon118.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/easycon118.py) · [归档 frlg_project_template.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/frlg_project_template.cpp) · [归档 frlg_project_calibration.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/frlg_project_calibration.cpp) · [归档 frlg_project_policies.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/frlg_project_policies.cpp)。

## 逐项问题

### FR-01 · P0 · 普通与闪光模板都得到 0 分

**双参考差异 · 离线复现**。0.0.3 有 354 个方法 14 标签，全部被识别库引用。Rust 把 14 作为保留方法直接返回零分。两个参考都对透明通道做遮罩，用归一化平方差匹配。切换扩展模式也绕不过这个分支。

**复核样本**　真实 20 号库在闪光大嘴蝠、超梦、小火龙、妙蛙种子的模板回贴帧上均返回 OCR 名称确认 0、CheckCaptureShiny 0。超梦脚本会跳过遇闪停机，继续调用扔球流程。普通野生路径也会跳过目标和非目标停机。能力页另有独立判定，不能据此断言所有路线必丢闪。

**建议与验收**　在通用视觉层明确区分运行器版本的标签语义，保留旧脚本兼容性。缺遮罩、方法不支持应在首键前拒绝。逐个回贴全部 354 个标签，加入透明区扰动、普通与闪光互换、分数相同、非目标停止、录像及继续捕获的按键断言。

定位于 `match_image_label → VisionLabelEvaluator::score → SetCaptureShinyScores → CheckCaptureShiny`。[image_label.rs](../../crates/vision_ops/src/image_label.rs) · [script_bridge.rs](../../crates/bdsp_actions/src/script_bridge.rs) · [原版 label_matcher.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/easycon/label_matcher.py) · [归档 image_labels.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/image_labels.cpp) · [包 20_识图_抓捕对象名称识别.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/lib/20_识图_抓捕对象名称识别.ecs) · [包 16_获取_静态目标.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/lib/16_获取_静态目标.ecs) · [包 17_获取_野生目标.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/lib/17_获取_野生目标.ecs)

离线回放方法：从 IL 解码原图，按 TargetX、TargetY 回贴到黑底 1920×1080 帧。原版使用 OpenCV 4.12 和 `match_prepared_label`，Rust 使用真实标签、`VisionLabelEvaluator` 和第 20 号库，OCR 名称确认阈值传 95。以下分数按普通 / 闪光排列。

| 输入 | Python | Rust | Rust 判闪 |
| --- | --- | --- | --- |
| 普通大嘴蝠 | 100 / 68 | 0 / 0 | 0 |
| 闪光大嘴蝠 | 68 / 101 | 0 / 0 | 0 |
| 闪光小火龙 | 94 / 100 | 0 / 0 | 0 |
| 闪光妙蛙种子 | 61 / 101 | 0 / 0 | 0 |
| 闪光超梦 | 92 / 101 | 0 / 0 | 0 |

Python 的 354 个模板自匹配得到 100 或 101。101 来自浮点误差和向上取整，归档 C++ 另有钳位，勿硬编码为目标分数。Rust 实跑上表五个样本，全部方法 14 恒零的结论来自公共分支。复验须覆盖真正的脚本停止和继续路径，不能只测图像函数。

### FR-02 · P1 · 无视频可启动，断开后仍发键

**虚拟手柄 · 完整入口与最小脚本**。页面按连接状态禁用按钮，网关只检查手柄。脚本执行时检查控制器代数和取消信号，视频只在实际读标签或 OCR 时被动校验。

**复核样本**　仅接虚拟手柄，使用完整正式版、妙蛙种子、7422 / 25359，开启监督。网关接纳并输出 LCLICK。另用最小脚本等待 600 ms，其间 devices.disconnectVideo 成功，后续 X 按下和释放仍写入。

**建议与验收**　FRLG 首键前复核当前视频代、可用帧和控制器。视频失效主动中断，发送每个游戏键及恢复持键前再次检查。验证断开、换源、失效到重连，故障后只允许归中清理。避免给纯编辑器脚本强加视频要求。

定位于 `frlg_run`、`start_script_bundle`、`EditorGamepad::apply`、`disconnect_video`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [script.rs](../../crates/bdsp_core_gateway/src/script.rs) · [devices.rs](../../crates/bdsp_core_gateway/src/devices.rs) · [包 NS火叶全自动一键乱数2.0.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/NS火叶全自动一键乱数2.0.ecs)

### FR-03 · P1 · 同批指令可越过 FAIL，直接结束还会漏报

**虚拟手柄 · 最小脚本**。阶段输出回调只登记故障。外层每次最多执行 512 条指令，下一次 poll 前才检查。若本批先结束则直接进入正常完成分支。

**复核样本**　开启监督，发送有效 BEGIN 和同阶段 FAIL，紧跟 B 30。虚拟串口先记录 B，再记录保护告警。改成 PRINT 和 RETURN，后续输出出现，回到 idle，未写保护告警。正式脚本快捷登记失败后也紧跟 B。

**建议与验收**　令 FAIL 在输出点中断本批，收尾时优先结算已登记故障。生成不同指令间距和 WAIT、RETURN、发键、成功标记组合，断言零后续游戏键、恰好一次故障、不得保存成功记录。

定位于 `run_editor_script`、`StageSupervisor::observe`、`ScriptRuntime::poll`。[frlg.rs](../../crates/bdsp_core_gateway/src/frlg.rs) · [script.rs](../../crates/bdsp_core_gateway/src/script.rs) · [supervisor.rs](../../crates/frlg_automation/src/supervisor.rs) · [原版 easycon164a-label-supervision-v8.patch](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/tools/patches/easycon164a-label-supervision-v8.patch) · [包 NS火叶全自动一键乱数2.0.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/NS火叶全自动一键乱数2.0.ecs)

最小脚本片段，保持同一阶段 ID。第二组将最后一行换成 `PRINT AFTERFAIL` 和下一行 `RETURN`。

```text
PRINT "FRLG_STAGE|BEGIN|x|x|20000|file|desc|id|manual|OR;a.IL:>=:95|!"
PRINT "FRLG_STAGE|FAIL|x|fault|!"
B 30
```

### FR-04 · P1 · 默认下限放宽，自动方案会在唤醒后被拒绝

**双参考差异 · 真实 ECS 回放**。两份参考的界面都以 3,000 至 100,000 帧开始。当前页面和提示写 0 至 100,000。当前包用目标帧减 100 作为下界，并在五次唤醒之后拒绝负数。

**复核样本**　火红英文 Switch、超梦、TID 0、SID 368、其他默认。下限 0 选 06FF / 19 帧 / 模式 8。can_start 为真，虚拟时钟记录十次按下或释放后，入口报告最小帧 −81 并正常返回。下限 3,000 时 Rust 和 Python 均选 F478 / 32325 帧 / 模式 2。

**建议与验收**　对齐界面默认值，保留玩家自定义搜索。独立判断所选包能否执行，避免把界面默认值当作强制下限。实测 0、99 失败，100 已通过这一关。自动与指定模式都应在首键前提示具体原因。

定位于 `DEFAULT_REQUEST`、`route_support`、`启动前合法性与支持检测`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [原版 pyside_preview.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/pyside_preview.py) · [归档 frlgAutomation.ts](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/src/frlgAutomation.ts) · [planner.rs](../../crates/frlg_rng/src/planner.rs) · [包 NS火叶全自动一键乱数2.0.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/NS火叶全自动一键乱数2.0.ecs)

### FR-05 · P1 · 切换奇偶方案会沿用另一方案的帧修正

**最新 Python 差异 · 双向读写复现**。分支采用旧 schema 1。当前 Python 为 schema 2，将帧值按有效奇偶和神秘礼物状态隔离，Seed 值可共享。分支没有这两个帧维度，也没有神秘礼物开启时强制菜单方案的规则。

**复核样本**　正式版野生、火红一代机、模式 0、启动 0。方案 0 写 Seed −3、帧 +12，改方案 1 后 Rust 仍读 +12，Python 只读 Seed −3。Rust 读 Python 写出的 v2 文件报版本不支持并保留原件。

**建议与验收**　明确版本目标。保留旧 Seed，未知帧作用域不得自动沿用。按版本迁移并备份，验证方案 0↔1、礼物开关、入口及机型。归档版 V2 校准控制器与此处记录格式版本是两个概念。

定位于 `Context::for_run`、`Store::load`、`apply_runtime_text`、`resolve_frame_parity`。[precalibration.rs](../../crates/frlg_automation/src/precalibration.rs) · [原版 precalibration.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/precalibration.py) · [原版 frame_parity.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/frame_parity.py) · [原版 easycon118.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/easycon118.py)

### FR-06 · P1 · 页面保存可覆盖损坏原件，失败也无提示

**网关复现 · CFG.1–5**。页面在搜索、检查目录、启动时独立发起保存并吞掉异常。后端接收任意对象，未用原件校验或做字段合并，所有请求共用一个临时文件。

**复核样本**　先保存有效设置，模拟外部把文件改成损坏 JSON，再请求保存空对象。返回成功，原件变为 {}。同名临时文件的并发冲突是静态风险，未将其计作已复现。

**建议与验收**　区分草稿与已启动配置。统一按字段解析，写前再读原件，拒绝重复键、错误类型及损坏数据，保留未编辑字段。串行提交、独立临时文件、原子替换，界面明确显示失败。

定位于 `save`、`frlg_settings`、`save_frlg_settings`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [frlg.rs](../../crates/bdsp_core_gateway/src/frlg.rs) · [planner.rs](../../crates/frlg_rng/src/planner.rs) · [project.rs](../../crates/frlg_automation/src/project.rs)

### FR-07 · P1 · 720p 视频可通过页面检查，标签坐标越界

**Python 参考差异 · 离线复现**。参考 Python 匹配器把 16∶9 图像规范为 1920×1080。当前标签和 OCR 使用源像素。页面只看连接，脚本包检查只看文件数量。项目的首次实机清单采用 1080p。

**复核样本**　按原包坐标检查，1,154 个搜索框在 1080p 均可容纳，在 720p 有 1,103 个越界。送入 1280×720 布局时，大嘴蝠在 20 号库第 622 行报 LABEL_INVALID。这一用例只验证边界。

**建议与验收**　明确 FRLG 输入坐标契约。优先将标签和 OCR 统一到同一张规范帧，或明确只支持 1080p 并在发键前拒绝不适配的输入。验证运行时改分辨率。

定位于 `VisionLabelEvaluator::score`、`FrlgBuiltins::ocr_text`、`normalize_frame`。[原版 label_matcher.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/easycon/label_matcher.py) · [script_bridge.rs](../../crates/bdsp_actions/src/script_bridge.rs) · [image_label.rs](../../crates/vision_ops/src/image_label.rs) · [frlg.rs](../../crates/bdsp_core_gateway/src/frlg.rs) · [Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [package.rs](../../crates/frlg_automation/src/package.rs) · [HARDWARE_VALIDATION.md](../../docs/HARDWARE_VALIDATION.md) · [包 20_识图_抓捕对象名称识别.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/lib/20_识图_抓捕对象名称识别.ecs)

### FR-08 · P2 · HOME_BUFFER 低分自适应开关未写入工程

**双参考差异 · 逐行比对**。RunOptions 声明了 home_buffer_adaptive_threshold，用户参数、进阶参数和最终模板均未写入这个值。脚本沿用母本。

**复核样本**　同一 0.0.3 包，火红大嘴蝠 7422 / 25296，正式版与时间轴版各生成开、关两份。关闭时 Rust 与 5a5383f 的 main.ecs 统一换行后相同。开启时两份都只有一行差异，参考写 1，Rust 仍为 0。

**建议与验收**　在唯一赋值处显式写 0 或 1。两入口 × 母本 0/1 × 开关 0/1 对拍，缺失或重复时报错。

定位于 `RunOptions`、`configure_template`、`advanced_values`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [project.rs](../../crates/frlg_automation/src/project.rs) · [包 NS火叶全自动一键乱数2.0.ecs](https://github.com/XiaoyuBook/auto-poke-rng-scripts/blob/0b3686d5f9579bf0ab19c1e375bb640e805c7c0d/bundles/frlg-automation/files/NS火叶全自动一键乱数2.0.ecs) · [原版 easycon118.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/easycon118.py) · [归档 frlg_project_template.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/frlg_project_template.cpp)

### FR-09 · P2 · 自动搜索被改成手工指定，运行清单丢失目标

**网关及真实生成器复现**。页面把自动结果改为 directMode。网关重新做指定 Seed 规划，生成目标以输入下限占位并清空 PID。原版直接传入所选方案。

**复核样本**　妙蛙种子，TID 0、SID 38448、最小帧 3000。初始 Seed 7422 和 25359 帧都没变。目标状态 41FFBDDB 变为 7422，PID EE2F781E 变为空串，IV 总和 181 变为 0。这说明清单失真，未证明实际起点改变。

**建议与验收**　后端保留不可变 PlanResult，返回方案 ID 和请求版本。运行按 ID 加载并核对输入版本，手工指定只在玩家明确选择时走该分支。检查页面、清单和运行日志的目标一致。

定位于 `runRequest`、`frlg_run`、`direct_plan`、`write_project_with`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [frlg.rs](../../crates/bdsp_core_gateway/src/frlg.rs) · [planner.rs](../../crates/frlg_rng/src/planner.rs) · [project.rs](../../crates/frlg_automation/src/project.rs) · [原版 services.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/pyside_app/services.py)

### FR-10 · P2 · 叶绿自动模式能选出无法映射的启动设置

**上游共有 · Rust 与 Python 复现**。自动搜索先选距离最短的路线，序列化才要求能映射为 0–9。叶绿表中含 stereo_r_a_none，模式 3 需要 stereo_h_start_none。两个英文版本的模式 3 数据在当前包均为空。

**复核样本**　叶绿英文 Switch、超梦、TID 0、SID 257、0–100000 帧，自动得到 AF80 / 1249 后无法映射。指定模式 2 可得 9F12 / 46493。对 SID = 257 × i，i 为 0–255 的定向样本观察到 30 个无法映射。该比例不能推作玩家发生率。

**建议与验收**　若保持上游算法，给出准确提示和手动选模式入口。若决定优化，在首个候选截断前过滤不可执行设置，再比较可执行路线。保留原版排序基准，单独确认是否接受行为改变。

定位于 `search_best_plan`、`frlg_seeds`、`settings_seed_mode`、`PlanResult::to_json`。[initial_seed.rs](../../crates/frlg_rng/src/initial_seed.rs) · [seed_mode.rs](../../crates/frlg_rng/src/seed_mode.rs) · [planner.rs](../../crates/frlg_rng/src/planner.rs) · [原版 planner.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/automation/planner.py) · [归档 frlg_planner.cpp](https://github.com/XiaoyuBook/auto-poke-rng-archive/blob/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/src/frlg_planner.cpp)

### FR-11 · P2 · 切换目标后隐藏选项仍参与生成

**静态调用链 · 部分功能尚未接入**。野生打开道具乱数后切回定点，itemRngMode 仍随请求提交，生成器会拒绝。麻痹和点到为止被隐藏却继续写入脚本。原版对部分定点也提供捕获选项。队伍空位在页面固定 1，原版可选 1–5。

**复核样本**　日版御三家的规划可返回 can_start=true。默认选项会触发 ROM 标志不一致，传 true 又会触发模式 10 未接入。切换英文到日版还可能留下隐藏的非零 Seed 模式。

**建议与验收**　后端统一返回支持搜索、支持运行和原因，按 ROM 与目标动态展示有效选项。日版暂时只开放搜索。覆盖野生→定点→野生及英文→日文→英文的状态转换。

定位于 `setKind`、`setGame`、`user_values`、`write_project_with`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [project.rs](../../crates/frlg_automation/src/project.rs) · [planner.rs](../../crates/frlg_rng/src/planner.rs) · [原版 window.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/pyside_app/window.py)

### FR-12 · P2 · 闪光筛选漏掉“不限”，None 表示只要非闪

**Python 参考差异 · 静态调用链**。界面直接枚举结果分类，取值为 None、Star、Square、Star/Square。原版提供的 Any 没有进入选项。当前 None 显示英文，进入筛选器后对应 Some(0)。

**复核样本**　选择 None 将排除星闪与方闪。原版还有特性与土龙弟弟三节筛选，当前 Rust 已支持但界面没有完整入口。

**建议与验收**　分开定义筛选枚举与个体结果枚举，展示明确的中文含义。生成含三种结果的固定样本，断言 Any 包含全部，None 仅非闪。

定位于 `frlg_options`、`SHININESS`、`shiny_ok`。[Frlg.tsx](../../frontend/src/pages/Frlg.tsx) · [frlg.rs](../../crates/bdsp_core_gateway/src/frlg.rs) · [data.rs](../../crates/frlg_rng/src/data.rs) · [target.rs](../../crates/frlg_rng/src/target.rs) · [search.rs](../../crates/frlg_rng/src/search.rs) · [原版 game_text.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/assets/game_text.py) · [原版 window.py](https://github.com/axechaso/frlg-auto-rng/blob/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/pyside_app/window.py)

### FR-13 · P2 · 脚本暂停时阶段超时仍在计时

**虚拟手柄复现 · 恢复策略待确认**。脚本的相对等待在暂停时冻结，监督器仍依据宿主单调时钟检查。$$TIME 也是从启动算起，绝对时间轴与相对等待的暂停行为不同。

**复核样本**　启用监督，登记 800 ms 预算并 WAIT 3000，确认已收到 paused。未请求恢复，随后收到阶段超时，状态回到 idle。

**建议与验收**　明确哪些阶段可以暂停。可暂停阶段统一处理时钟，错过绝对时刻时安全终止并解释原因。用可控时钟覆盖暂停、恢复、取消、超时时刻相等和跨界。

定位于 `run_editor_script`、`StageSupervisor::check`、`ScriptRuntime::resume`。[script.rs](../../crates/bdsp_core_gateway/src/script.rs) · [runtime.rs](../../crates/ecs_runtime/src/runtime.rs) · [supervisor.rs](../../crates/frlg_automation/src/supervisor.rs)

## 架构与同类路径检查

- **运行能力与预检（R.3、R.5）**。保留 `frlg_rng` 纯计算和 `frlg_automation` 工程生成边界。让包检查、页面和网关共用同一份能力判定，包含版本、模板和库指纹、标签方法、帧坐标、Seed 表与必需参数。现在只数文件不能保证能运行。
- **方案与状态（R.1、R.2）**。搜索使用 revision，但目录检查、设置回填也应防迟到响应。覆盖检查目录 A 后改成 B、A 最后返回，保证不会沿用 A 的结果。搜索与运行共用可追溯快照。
- **会话（R.4、R.5，AUT.1～5）**。复用脚本槽和手柄租约，独立处理 FRLG 设备约束、停止原因和命中写回。验证接管后首键、运行中换源、重复帧与迟到结果、暂停恢复、冻结参数。区分编辑器和 FRLG 脚本，避免在错误页面恢复时传空文本。不要照搬 BDSP 专有的首拍阈值、逐轮重读或 HOME 按键策略。
- **落盘（CFG.1～5）**。写前复核、准入后提交、按名解析、保留无关字段、复用草稿校验。运行工程按毫秒命名且编译与准入前就清理旧目录，有并发重名及失败尝试挤掉历史的风险。建议独占创建、成功后清理并保护活动工程。
- **性能（待测）**。解释器读数组时克隆，索引取值又移动元素。OCR Busy 最多 40 次、每次休眠 25 ms，512 条指令预算无法约束单次阻塞。先测发布构建的查表、反查、OCR、按键偏差和停止延迟分位数，再评估共享数组、写时复制和可取消重试。
- **门禁与文档（R.6、R.7）**。当前[网关集成测试](../../crates/bdsp_core_gateway/tests/frlg.rs)在查到 SeedMS 后停止，未覆盖判闪。补齐回放链，按输入帧、分数、决策、按键、反查、命中标记、写盘逐段断言。覆盖目标闪、非目标闪、非闪、识别失败。外部包缺失时必须明确报告未测。

## 已通过的基线和复验

- 467 项计算夹具与归档 JSON 一致。1,464 项路线、400 组能力值、65 组参数检查通过。两份规划夹具按 ID 比较 103 项，81 项完全相同，22 项野生支持说明有差异，其中 4 项还差七岛遗迹房间名。未发现该组 PID、IV、Seed 或帧数差异。非法布尔值用例仅检查期望错误，应补边界反序列化测试。
- 内置表和包内 ECS 的火红 2,311、叶绿 2,438 个时点及各可用模式首次命中一致。两版共 1,736 个可启动野生目标组合均能对应到包内组合键。两个入口各引用 937 个标签，缺失 0。名称齐全仍可能不支持匹配方法，见 FR-01。
- Rust 四包共 281 通过、10 个基准忽略，Node 4 项、Vitest 659 项、TypeScript、架构和文档门禁通过。数字仅代表本次评审基线，不包含临时探针。

先把环境变量 `FRLG_SCRIPT_PACKAGE` 指向 0.0.3 包的 `files` 目录。下面是从仓库根目录执行的基线检查，返工时按改动范围追加视觉、设备及场景测试和构建。

```powershell
node scripts/verify-docs.mjs
./scripts/check-rust-architecture.ps1
Push-Location crates
cargo test --locked -p frlg_automation -p frlg_rng -p ecs_runtime -p bdsp_core_gateway --no-fail-fast
Pop-Location
Push-Location frontend
npm ci --ignore-scripts --no-audit --no-fund
./node_modules/.bin/tsc.cmd --noEmit
npm test
Pop-Location
```

本轮使用虚拟手柄、合成帧及可控时钟，未接实体设备，未验证安装包、真实 OCR、长跑收敛和按键精度。返工后按[实机记录](../HARDWARE_VALIDATION.md)的 FRLG-01 在有人看护下验收，记录构建、包指纹、机型、入口及操作；无法上机时明确列为待验证。
