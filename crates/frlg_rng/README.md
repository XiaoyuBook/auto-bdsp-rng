# 火红叶绿 RNG 纯计算库

本库只做火红／叶绿（第三世代，Switch 移植版）确定性的随机数计算与方案搜索，无工作区路径依赖，也不含设备、脚本或界面概念。方案由[运行工程库](../frlg_automation/README.md)生成 2.0 工程，网关的 `frlg.*` 命令见[网关说明](../bdsp_core_gateway/README.md#火红叶绿)，接入过程见[接入记录](../../docs/records/FRLG_INTEGRATION_PLAN.md)。

```powershell
Set-Location crates
cargo test -p frlg_rng --release
cargo clippy -p frlg_rng --all-targets --all-features -- -D warnings
```

调试构建也能通过，但两份黄金对拍要逐条重跑搜索，约 25 秒；Release 约 2 秒。

## 模块与调用约定

- `lcrng`：第三世代 PokeRNG（乘数 `0x41C64E6D`、增量 `0x6073`）的步进、回退、按 2 的幂跳表跳跃和两状态间距离。
- `ivs`：IV 数组顺序为 HP / 攻击 / 防御 / 特攻 / 特防 / 速度。`each_iv` 无总和时按字典序升序枚举；给定总和时前五项降序，末项由余数决定，与参考实现的遍历顺序一致。
- `reverse::recover_iv_seeds` 按 Method 1/2/4 由 IV 反推 Seed。返回值是“高 16 位等于第一段 IV 字”的状态，每个命中连同最高位翻转的状态一起返回。
- `search`：`search_static`、`search_wild`、`search_roamer` 与参考的 `tenlines.py` 一一对应，候选顺序、筛选和错误一致。旧版游走 Bug 只允许 Method 1 且必须带闪光筛选，否则返回 `SearchError`。取消回调在每个 IV 组合前检查。
- `seed_table`：解析 Switch 启动 Seed 表（`.bin`），NX 格式的时间偏移为 5737，去掉相邻重复和无效项；Switch 表条目多于时刻表或同名设置重复时报错。`SeedTable::bundled` 内置英文、日文两种语言的火红和叶绿表，`nx2` 与 `nx` 共用同一表。
- `initial_seed`：`frlg_seeds` 按目标状态找可达的启动 Seed 路线，含按键保持偏移和按键模式筛选。取消时返回 `InitialSeedError::Cancelled`，不像参考实现那样返回已得到的部分结果。
- `seed_mode`：启动设置与 2.0 脚本 `$Seed模式` 0–9 的换算；`initial_seed_results` 把路线换算成总帧数和 `时:分:秒.毫秒`（Switch 2 提前 750 毫秒）；`select_seed_mode` 为指定初始 Seed 选启动等待最短的可达模式，日文版只查模式 0。错误文字与参考实现相同。
- `data`：内置个体数据、英文物种与特性名、野生遭遇表和原版界面文本；`location_to_en` 接受中文或英文地点名。遭遇表同名地点以先出现的地图为准，变幻洞窟只取默认表，与原版 `c99cba4` 一致。
- `target`：按界面参数（`Static 1`、`All Wild Methods`、`Star/Square` 等原版字符串）逐个列出目标个体，`tier_plan` 给出按个体值总和分层的工作量。
- `planner`：`PlanRequest::validate` 与原版逐项同序同文，另加两项硬上限：搜索工作量不超过原版缺省的 2500 万，初始 Seed 候选数不超过 100；`search_best_plan` 从个体值总和最高的一层起选所需帧数最少的路线，指定 Seed 模式直接生成方案；每层去重用整数键，单层候选超过 100 万时按工作量超限停止；所选 Seed 模式在内置表里没有记录时（四份 Switch 表都没有模式 3），校验即拒绝；指定 Seed 的 `0x` 前缀只剥一层；`route_support` 判断路线能否启动；`PlanResult::to_json` 与原版 `to_dict()` 结构相同。
- `stats`：由能力值反推个体值范围，支持逐次观察各自的努力值；不可能的读数使该项为空（下限 32、上限 0）。性格编号超出 0–24 按无修正计算。

## 来源与许可

- 算法移植自 [Ten Lines](https://github.com/lincoln-lm/ten-lines)（GPL-3.0）的 Python 版本，取自 [frlg-auto-rng](https://github.com/axechaso/frlg-auto-rng/tree/c99cba4e3e8bd8b54cd2e3e18cc60402a10f9a72/rng) 的 `rng/` 目录，以及 [auto-poke-rng-archive](https://github.com/XiaoyuBook/auto-poke-rng-archive/tree/8bf1096139337c0c22f8225f33e451c9cd1f8b53/runtime/python/frlg_planner) 中冻结的同源实现。IV 反推规则同 PokéFinder 的 `LCRNGReverse`（GPL-3.0）。本仓库同为 GPL-3.0-or-later，未引入新的许可类别。`frlg-auto-rng` 的 `rng/` 以外没有单独的许可文件；本库除下一条列出的 `assets/` 两份文本数据外，没有使用 `rng/` 以外的代码，这两份数据的复用依据见接入计划，书面许可仍待上游确认。
- `resources/data/` 的个体数据、名称和遭遇表取自 frlg-auto-rng `rng/resources/`（Ten Lines，GPL-3.0），`game_text.json` 取自其 `assets/`，`ability_en_to_zh.json` 是其 `assets/game_text.py` 中 `ABILITY_EN_TO_ZH` 的 JSON 形式（复用依据见接入计划）。
- `resources/` 下四份启动 Seed 表与两个参考仓库中的文件逐字节相同：

| 文件 | SHA-256 |
| --- | --- |
| `fr_eng_nx.bin` | `5f7e5230670a018651c72a2e41d5ab37763245eba49ce92c29b33f9742da798e` |
| `lg_eng_nx.bin` | `a1e2050147f7f8e0b7b237235879af13d3e6684041e01b591f7e42b10244cfea` |
| `fr_jpn_nx.bin` | `d2ba1518112d0fb384e41db01f2b6587c12e19fdea36095d7860a009fc8bc764` |
| `lg_jpn_nx.bin` | `8c9e582dc7602891c48af34d4d3e943bd3e6629e83b5c010adaf9511695026bf` |

## 黄金对拍

`tests/compute_reference.rs` 把结果按参考实现的 JSON 格式序列化后比较 SHA-256，不留浮点容差。两份夹具都可以用原版 frlg-auto-rng 提交 `c99cba4e3e8b` 的代码原样重新生成，结果与归档版逐项相同。

- `fixtures/frlg-compute-reference.json` 来自 auto-poke-rng-archive 的同名夹具（最初由 frlg-auto-rng 提交 `5a5383ff2260` 生成），467 项全部核对：IV 反推、定点、野生、旧版游走、游走、觉醒力量、初始 Seed 索引、IV 档位计数、路线时间显示和指定 Seed 的模式选择。`fixtures/iv-samples-731.json` 是生成该夹具时用的 512 组随机 IV。
- `fixtures/initial-seed-routes-reference.json` 用 auto-poke-rng-archive 冻结的 Python `frlg_seeds` 生成，覆盖 4 张表 × 2 种格式，每张表 180 组目标、偏移、数量与按键筛选组合，再加最少跳步边界，共 1,464 项。
- `tests/planner_reference.rs`：`fixtures/planner-reference.json` 是原版 `planner.py` 对 103 个请求的完整输出（方案、校验错误、指定 Seed 边界、工作量上限），逐字段比较；`fixtures/iv-from-stats-reference.json` 是原版 `iv_calculator` 对 400 组随机观察的结果。归档版的方案只在野生普通路线说明文字和七岛遗迹地点名上不同。
