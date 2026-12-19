# 火红叶绿 2.0 运行工程

本库把[自动方案](../frlg_rng/README.md)变成可运行的 2.0 工程，并提供运行时需要的脚本包读取和阶段监督。流程本身是原版 frlg-auto-rng 的 2.0 ECS 脚本包，由用户安装，本仓库不附带。网关的使用方式见[网关说明](../bdsp_core_gateway/README.md#火红叶绿)。

```powershell
Set-Location crates
cargo test -p frlg_automation
$env:FRLG_SCRIPT_PACKAGE = 'D:\auto-poke-rng-scripts\bundles\frlg-automation\files'
cargo test -p frlg_automation --test package_reference
```

## 模块

- `project`：`user_values`、`advanced_values` 与原版 `plan_to_user_values`、进阶参数同序同文；`configure_template` 只改写入口顶部的用户参数、几项进阶参数和 HOME_BUFFER 稳定低分自适应开关，并按脚本自己的“目标帧 − N”下界拒绝无法执行的方案；`write_project` 写出 `main.ecs`、复制 `lib/` 与 `ImgLabel/`，并写入 `plan.json`。`RunOptions` 的缺省值与原版 `EasyCon118Options` 相同。`run_support` 按目标给出能否运行与有效选项，`RunOptions::applicable` 清掉无效项。
- `package`：`inspect_package` 检查入口、库和标签是否齐全；`script_corpus` 按原版 `inspect_script_corpus` 计算主脚本与库的指纹；`load_bundle` 按伊机控 1.6.4a 的规则组装脚本包，`lib/*.ecs` 按不区分大小写的文件名顺序全部加载。
- `precalibration`：命中后更新的预校准。记录文件为原版 `c99cba4` 的 schema 2：Seed 值按上下文共享，帧值按有效帧奇偶方案与神秘礼物分作用域存放。schema 1 文件可读，其中作用域未知的帧值不再沿用；首次写入时先逐字节备份为 `*.schema1-*.bak` 再升级。`write_project_with` 在开启时把已存值和带作用域的 V=2 命中标记写进入口。孵蛋与日版御三家临时模式 10 尚未接入，开启日版御三家会直接报错。
- `supervisor`：解析 `FRLG_STAGE|…|!` 标记。开启时，阶段超出预算未结束或推进、或脚本报告失败，返回停止原因，与原版“标签故障保护”一致；原版的故障截图与采集停帧检测不在本库内。

## 对拍

- `tests/project_reference.rs`：65 组方案的用户参数与原版 `5a5383f` 逐项相同。
- `tests/package_reference.rs`：设置 `FRLG_SCRIPT_PACKAGE` 后，三组方案生成的 `main.ecs` 与原版生成器的 SHA-256 相同；两个入口分别开关 HOME_BUFFER 稳定低分自适应，四份结果与原版相同；脚本指纹与原版 `inspect_script_corpus` 相同。另有五组开启预校准（野生、Switch 2 时间轴、启动方案 1 的正式版定点、没有记录、帧奇偶方案 0）与原版 `5a5383f` 读同一份记录后的输出相同，只是命中标记换成 `c99cba4` 的 V=2 标记头。原版 `5a5383f` 物化后的脚本包（0.0.3）已含原版补丁，所以只改写参数即可与原版生成结果逐字节一致。
- `tests/precalibration_interop.rs`：读原版 `c99cba4` 写出的 schema 2 文件，各上下文与作用域读出的值与原版相同；写回后原版也能读出同样的值（本地用原版模块核对过）。

## 来源与许可

参数规则移植自 [frlg-auto-rng](https://github.com/axechaso/frlg-auto-rng) 的 `automation/easycon118.py` 与监督补丁 `tools/patches/easycon164a-label-supervision*.patch`，复用依据见[接入计划](../../docs/records/FRLG_INTEGRATION_PLAN.md)。本库只含参数规则，不含原版脚本文本。
