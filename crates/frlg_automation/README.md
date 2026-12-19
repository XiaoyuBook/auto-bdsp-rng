# 火红叶绿 2.0 运行工程

本库把[自动方案](../frlg_rng/README.md)变成可运行的 2.0 工程，并提供运行时需要的脚本包读取和阶段监督。流程本身是原版 frlg-auto-rng 的 2.0 ECS 脚本包，由用户安装，本仓库不附带。网关的使用方式见[网关说明](../bdsp_core_gateway/README.md#火红叶绿)。

```powershell
Set-Location crates
cargo test -p frlg_automation
$env:FRLG_SCRIPT_PACKAGE = '<auto-poke-rng-scripts 检出目录>\bundles\frlg-automation\files'
cargo test -p frlg_automation --test package_reference
```

## 模块

- `shiny_policy`：归档版 auto-poke-rng `8bf1096` 的 `add_summary_shiny_actions` 与 `configure_shiny_policy`。能力页首次确认出闪时记录证据并套用闪光策略；野生路线另改写 17、18、20 号库，让精灵图、时差检测与能力页三处证据共用 20 号库的同一份判断：非目标闪光在关闭“非目标闪光时停止”时继续抓捕并用大师球位，否则按原开关停机或继续；时差判闪也录像，选球只算一次（0.0.3 原样会先 DOWN 再 UP 回到大师球）。改写后的库为 LF、无 BOM，与归档版逐字节相同；`plan.json` 的 `runtime_overrides.non_target_shiny` 记录策略名、适用路线（`wild` 或 `static_capture`）和改写文件的 SHA-256。需要捕捉准备的定点目标（超梦等）同样经 18 号库投球，`configure_capture` 把 18、20 号库换成与野生相同的抓捕补丁，时差判闪也录像、选球只算一次（归档版只改野生路线，这是本应用补上的）；其余定点与孵蛋只加能力页处理，库保持原样。
- `project`：`user_values`、`advanced_values` 与原版 `plan_to_user_values`、进阶参数同序同文；`configure_template` 只改写入口顶部的用户参数、几项进阶参数和 HOME_BUFFER 稳定低分自适应开关，并按脚本自己的“目标帧 − N”下界拒绝无法执行的方案；`configured_main` 给出与原版生成器逐字节相同的入口；`project_texts` 在其后加上目标出闪证据（开启预校准时）、能力页出闪处理与闪光策略，只在内存里给出入口与改写过的库（网关据此在包检与运行资格里编译补丁后的工程）；`write_project` 用同一结果写出 `main.ecs`、复制 `lib/` 与 `ImgLabel/`，并写入 `plan.json`。`RunOptions` 的缺省值与原版 `EasyCon118Options` 相同，`RunOptions::validate` 是与方案无关的范围检查，生成与保存设置共用。`run_support` 按目标给出能否运行与有效选项，`RunOptions::applicable` 清掉无效项。
- `package`：`inspect_package` 检查入口、库和标签是否齐全（只数真正的文件，目录读取失败如实报告）；`script_corpus` 按原版 `inspect_script_corpus` 计算主脚本与库的指纹，边读边算，单个文件超过 16 MiB 即拒绝；`load_bundle` 按伊机控 1.6.4a 的规则组装脚本包，`lib/*.ecs` 按不区分大小写的文件名顺序全部加载，`IMPORT` 已载入的不重复追加，编码检测与主脚本相同（UTF-8 或 GB18030）。检查、指纹、生成时复制与加载都不跟随链接：入口、`lib/`、`ImgLabel/` 中出现符号链接或目录联接点即拒绝（与 `ecs_assets` 的资产防护同一判断），包外文件不能绕过 33 文件与指纹校验被复制或执行。
- `precalibration`：命中后更新的预校准。记录文件为原版 `c99cba4` 的 schema 2：Seed 值按上下文共享，帧值按有效帧奇偶方案与神秘礼物分作用域存放。schema 1 文件可读，其中作用域未知的帧值不再沿用；首次写入时先逐字节备份为 `*.schema1-*.bak` 再升级。`write_project_with` 在开启时把已存值和带作用域的 V=2 命中标记写进入口。野生与定点、非道具模式时，确认配置目标出闪后提前结束也输出原版 `c99cba4` 格式的证据（`EVIDENCE=TARGET_SHINY`、`TARGET_DEX`、`ROUND`、`SHINY_STAGE`、`SHINY_END=1`）：战斗判闪停止处沿用 `c99cba4` 的锚点，能力页改在 `处理能力页出闪` 末尾（`c99cba4` 的能力页锚点在 0.0.3 中不存在）；0.0.3 没有 `读取获取结果识图失败`，这项检查省略。保存时证据的目标与帧开关须与生成时冻结的一致。读写共用 `json::reject_duplicate_keys`：重复字段拒绝且原件不变；更新只改本上下文的记录，其他记录与扩展字段保留（原版 Python 取最后一个重复项、写回时丢弃扩展字段）。孵蛋与日版御三家临时模式 10 尚未接入，开启日版御三家会直接报错。
- `supervisor`：解析 `FRLG_STAGE|…|!` 标记。开启时，阶段超出预算未结束或推进、或脚本报告失败，返回停止原因，与原版“标签故障保护”一致；每条输出先按输出时刻结算当前阶段的期限再处理标记，迟到的标记不能清除已超时的阶段；同一行里登记 `FAIL` 后其余标记不再处理，`BEGIN` 沿用已超出预算的同组起点时当即登记超时，换组时未结束的旧组起点被丢弃；原版的故障截图与采集停帧检测不在本库内。

## 对拍

- 合成脚本包（`testkit` 特性，`write_synthetic_package`）：本仓库自写的两个入口、31 个库与两个标签，只含生成器与本应用补丁需要的参数行和锚点，不含原版脚本文本。未设置 `FRLG_SCRIPT_PACKAGE` 时，本库与网关用它跑参数写入、全部补丁、补丁后编译、标签检查、包检的逐项破坏、准备期停止或换源与下界拒绝；对拍原版行为的用例（下面几项与网关的标签对拍、判闪回放、`目标SeedMS` 输出）仍需真实脚本包。
- `tests/project_reference.rs`：65 组方案的用户参数与原版 `5a5383f` 逐项相同。
- `tests/package_reference.rs`：设置 `FRLG_SCRIPT_PACKAGE` 后，三组方案生成的 `main.ecs` 与原版生成器的 SHA-256 相同；两个入口分别开关 HOME_BUFFER 稳定低分自适应，四份结果与原版相同；脚本指纹与原版 `inspect_script_corpus` 相同。另有五组开启预校准（野生、Switch 2 时间轴、启动方案 1 的正式版定点、没有记录、帧奇偶方案 0）与原版 `5a5383f` 读同一份记录后的输出相同，只是命中标记换成 `c99cba4` 的 V=2 标记头。原版 `5a5383f` 物化后的脚本包（0.0.3）已含原版补丁，所以只改写参数即可与原版生成结果逐字节一致。
- `tests/package_reference.rs` 另有五组完整工程（野生正式版、野生时间轴、定点时间轴、定点超梦、狩猎区道具模式）的入口与 17、18、20 号库，与归档版 `8bf1096` 在原版输出上套用两段补丁的结果逐文件相同；定点超梦的 18、20 号库与野生补丁相同，入口与 17 号库与归档版相同。按键级回放见网关的 `tests/frlg_shiny_replay.rs`：真实 `甜甜香气`、`扔球抓捕` 与能力页分支，按目标与否、两个开关和录像组合断言最终按键与返回值，并留下 0.0.3 原样的反例；定点超梦单独回放时差判闪的录像与选球。
- 精灵图同分：嘎啦嘎啦普通与闪光模板对彼此的帧都得 100 分（原版 Python 约 99.02 / 100.00，取整后同分）。两套参考都用严格大于判闪，这里保持不变，不改为大于等于；同分判为普通，精灵图漏判的闪光由时差检测与能力页“出闪”标签复核。网关的 `installed_shiny_check_records_and_stops_on_a_non_target_shiny` 保留这一样本。
- `tests/precalibration_interop.rs`：读原版 `c99cba4` 写出的 schema 2 文件，各上下文与作用域读出的值与原版相同；写回后原版也能读出同样的值（本地用原版模块核对过）。

## 来源与许可

参数规则移植自 [frlg-auto-rng](https://github.com/axechaso/frlg-auto-rng) 的 `automation/easycon118.py` 与监督补丁 `tools/patches/easycon164a-label-supervision*.patch`，复用依据见[接入计划](../../docs/records/FRLG_INTEGRATION_PLAN.md)。目标出闪证据的格式与条件来自同一仓库 `c99cba4` 的 `_apply_regular_precalibration_runtime_text`。野生闪光策略与能力页出闪处理移植自本应用归档版 [auto-poke-rng-archive](https://github.com/XiaoyuBook/auto-poke-rng-archive) `8bf1096` 的 `runtime/python/frlg_shiny_policy.py` 与 `frlg_execution.py`（应用自写，清单标为 `application_authored`）。本库只含参数规则和这几处按已审计锚点插入的判断，不含原版脚本文本。
