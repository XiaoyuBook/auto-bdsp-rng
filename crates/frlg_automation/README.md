# 火红叶绿 2.0 运行工程

本库把[自动方案](../frlg_rng/README.md)变成可运行的 2.0 工程，并提供运行时需要的脚本包读取和阶段监督。流程本身是原版 frlg-auto-rng 的 2.0 ECS 脚本包，由用户安装，本仓库不附带。网关的使用方式见[网关说明](../bdsp_core_gateway/README.md#火红叶绿)。

```powershell
Set-Location crates
cargo test -p frlg_automation
$env:FRLG_SCRIPT_PACKAGE = 'D:\auto-poke-rng-scripts\bundles\frlg-automation\files'
cargo test -p frlg_automation --test package_reference
```

## 模块

- `project`：`user_values`、`advanced_values` 与原版 `plan_to_user_values`、进阶参数同序同文；`configure_template` 只改写入口顶部的用户参数和几项进阶参数；`write_project` 写出 `main.ecs`、复制 `lib/` 与 `ImgLabel/`，并写入 `plan.json`。`RunOptions` 的缺省值与原版 `EasyCon118Options` 相同。
- `package`：`inspect_package` 检查入口、库和标签是否齐全；`load_bundle` 按伊机控 1.6.4a 的规则组装脚本包，`lib/*.ecs` 按不区分大小写的文件名顺序全部加载。
- `supervisor`：解析 `FRLG_STAGE|…|!` 标记。开启时，阶段超出预算未结束或推进、或脚本报告失败，返回停止原因，与原版“标签故障保护”一致；原版的故障截图与采集停帧检测不在本库内。

## 对拍

- `tests/project_reference.rs`：65 组方案的用户参数与原版 `5a5383f` 逐项相同。
- `tests/package_reference.rs`：设置 `FRLG_SCRIPT_PACKAGE` 后，三组方案生成的 `main.ecs` 与原版生成器的 SHA-256 相同。原版 `5a5383f` 物化后的脚本包（0.0.3）已含原版补丁，所以只改写参数即可与原版生成结果逐字节一致。

## 来源与许可

参数规则移植自 [frlg-auto-rng](https://github.com/axechaso/frlg-auto-rng) 的 `automation/easycon118.py` 与监督补丁 `tools/patches/easycon164a-label-supervision*.patch`，复用依据见[接入计划](../../docs/records/FRLG_INTEGRATION_PLAN.md)。本库只含参数规则，不含原版脚本文本。
