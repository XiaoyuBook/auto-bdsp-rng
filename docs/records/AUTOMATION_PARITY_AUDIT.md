# 自动定点与自动 TID 行为对照（2026-12-08）

基准为 `archive/pyside6@4aeb226`，检查对象为 `main@0137bcb` 的生产入口。玩家已确认 HUNT-01 会导致首轮直接捕获不可用。以下从同一画面和配置出发，对照两版会读取什么、按什么键、何时停机。判闪时序另做了离线回放。[玩家实机记录](../HARDWARE_VALIDATION.md#自动定点--首轮直接捕获-seedhunt-01)

## 从测种画面到锁定目标

1. **放大检查出现在不同的阶段（HUNT-01）。** 原版自动定点首轮直接捕获保留放大。主线在分辨三个启动入口前就检查放大提示，两帧确认后双按 HOME。继续下一轮时两版都会在测种脚本前检查。另一个容易漏掉的时机是御三家锁定目标后：原版在对话接管前再检查一次，主线直接启动对话识别。内置测种脚本本身以双 HOME 结束，因此从脚本起步也要核对接管时的画面。[原版首轮](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L589)、[原版轮间](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L911)、[原版御三家接管](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L10443)、[`play`](../../crates/bdsp_automation/src/hunt/round.rs#L298)、[主线对话接管](../../crates/bdsp_automation/src/starter.rs#L111)、[脚本末尾](../../data/bdsp-starter/seed.ecs#L94)
2. **御三家测种成功后，两版保留的目标帧奇偶性相反。** 原版把新测得的 Seed 交给御三家搜索时设 `Adv = 1`。主线沿用普通主角测种的 `Adv = 0`。以 NPC = 1、准备时间充足、目标 Adv = 401 为例，博士对话的启动帧是 401 − 200 = 201。原版的 (201 − 1) 能被 2 整除，主线的 (201 − 0) 不能，该候选会在进入对话前被筛掉。主线御三家时钟测试恰好使用 401，但测试直接传入起点 1，跳过了实际测种到搜索的交接。[原版测种交接](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9573)、[原版可达筛选](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L783)、[主线测种起点](../../crates/bdsp_actions/src/blink.rs#L283)、[`capture_with_guard`](../../crates/bdsp_automation/src/hunt/capture.rs#L71)、[`search_trigger`](../../crates/bdsp_automation/src/hunt/search/reachability.rs#L260)、[时钟测试起点](../../crates/bdsp_automation/src/starter.rs#L820)
3. **启用同步策略并筛选体型时，主线只查一种首位状态。** 原版分别查同步与非同步两张表，合并可达候选，并记录是否需要切换首位。主线按启动配置固定一种首位状态。若唯一符合条件的候选在另一张表里，原版可以锁定，主线会漏掉。[原版双表](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L746)、[原版选择首位](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L853)、[`HuntRunFrozen::new`](../../crates/bdsp_automation/src/hunt/frozen.rs#L111)、[`prepare_search`](../../crates/bdsp_automation/src/hunt/search/mod.rs#L153)
4. **同一 Seed 反复搜不到可达目标时，停机条件更窄。** 设置无限循环，连续三轮得到同一 Seed，每轮都有符合筛选的原始候选，但所有触发帧都不可达。原版按「没有可达候选」累计，第三轮停止。主线用原始候选数是否为零计数，这种情况下会继续重开。[原版筛选后计数](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L818)、[原版停机](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L2035)、[`HuntGuard::searched`](../../crates/bdsp_automation/src/hunt/round.rs#L234)

## 校正、撞闪和判定结果

5. **过场后两次校正失败，下一步取决于版本。** 给过场配置单独的眼睛模板，将普通校正失败策略设为「补救重测」。原版在过场校正两次都失败后结束本轮，按循环设置决定是否再跑测种脚本。主线进入普通补救分支，仍在过场后的画面，却用初始测种模板重新抓 40 眨。两处眼睛位置不同时，这一步会对错区域。[原版过场失败](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L1147)、[`hunt`](../../crates/bdsp_automation/src/hunt/round.rs#L343)、[`reseed`](../../crates/bdsp_automation/src/hunt/capture.rs#L269)、[`capture_with_guard`](../../crates/bdsp_automation/src/hunt/capture.rs#L71)
6. **20 眨的自动校正少了一次 L 保活。** 普通 40 眨捕获两版都在第 10、20、30 眨保活，末眨不按。带一只宝可梦 NPC 的 20 眨校正中，原版同样给采集挂保活回调，第 10 眨请求按 L 100 ms。主线校正给采集传空的手柄租约，因而不发这次 L。7 眨校正达不到保活门槛。[原版自动校正](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9594)、[保活回调](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9234)、[`relocate`](../../crates/bdsp_automation/src/hunt/capture.rs#L206)、[主线保活条件](../../crates/bdsp_actions/src/blink.rs#L211)
7. **判闪 OCR 的启动时间和超时窗口都变了。** 普通目标的原版在撞闪脚本运行期间就监看对话，游走目标由脚本的进战识别信号开启监看。主线等撞闪脚本返回后才打开读帧游标。原版允许首文本在脚本结束后 30 秒内出现，识别到首文本后再给第二段 30 秒。主线每段 25 秒。普通目标超时会继续执行配置的后续动作，在循环中可能重开。下面的两组反例分别隔离了启动时机和超时长度。[原版启动及游走信号](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9938)、[原版超时](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L10092)、[`hit`](../../crates/bdsp_automation/src/hunt/timing.rs#L135)、[`with_judgment`](../../crates/bdsp_automation/src/hunt/judgment.rs#L24)、[`measure_shiny`](../../crates/bdsp_automation/src/hunt/judgment.rs#L185)、[`judge_shiny`](../../crates/bdsp_automation/src/hunt/judgment.rs#L110)
8. **自定义御三家脚本会用错判闪文本，超时后也可能重开。** 选择草苗龟、小火焰猴或波加曼，关闭「御三家全自动」，使用自定义撞闪脚本并启用判闪。原版按物种读「去吧/上吧 → 战斗/戰鬥」，判定未知就停机待确认。主线按全自动开关选规则，会等普通精灵的「出现了！ → 去吧/上吧」。超时后可能进入反查、逃跑或下一轮，具体取决于配置。[原版关键词](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/ui/main_window.py#L9903)、[原版停机保护](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L1573)、[`judge_shiny`](../../crates/bdsp_automation/src/hunt/judgment.rs#L110)、[`measure_shiny`](../../crates/bdsp_automation/src/hunt/judgment.rs#L185)
9. **非闪后同时启用反查和逃跑续搜，两版的第一步相反。** 有更晚可达候选时，原版优先运行逃跑脚本。主线先运行反查脚本并翻页，再决定是否逃跑，反查唯一命中闪光时会停机。这能保留疑似闪光，但若原有逃跑脚本要求从战斗界面开始，脚本接手时可能已经在能力页。需按所用脚本确认现场。[原版优先级](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L1638)、[`hunt`](../../crates/bdsp_automation/src/hunt/round.rs#L343)、[`reverse`](../../crates/bdsp_automation/src/hunt/reverse.rs#L22)
10. **判到闪光但录像脚本留空时，主线不会发默认录像键。** 原版发 `Capture 5000` 请求 Switch 保存录像。主线仅在配置了录像脚本时执行它，随后尝试保留当前帧并停机。两版都停机，Switch 相册里的结果不同。[原版默认录像](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/runner.py#L1609)、[`judge_shiny`](../../crates/bdsp_automation/src/hunt/judgment.rs#L110)

### 同一段对话在两版计时器上的离线回放

使用单调测试时钟，给两版的生产计时函数提供相同的 OCR 文本事件，各持续 0.5 秒。按各自普通撞闪入口的调用顺序启动计时器，使用对应生产超时。这里回放的是已识别文本与脚本结束事件，采集卡、OCR 模型和串口均未参与。

| 脚本结束 | 「出现了！」出现 | 「去吧」出现 | PySide6 | 主线 |
| ---: | ---: | ---: | --- | --- |
| 8 s | 2 s | 6 s | 间隔 4 s | 等首文本超时 |
| 1 s | 3 s | 30 s | 间隔 27 s | 等第二段超时 |
| 1 s | 2 s | 6 s | 间隔 4 s | 间隔 4 s |

原版调用 `measure_keyword_interval`，主线调用 `measure_dialog_interval`，复用主线测试中的虚拟时钟及帧源。第一行只改变读帧开始的时间，第二行的两个文本都在脚本结束后。第三行是两版均可识别的对照。[原版计时器](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_rng/dialog_timing.py#L80)、[主线计时器](../../crates/bdsp_actions/src/timing.rs#L426)、[主线回放帧源](../../crates/bdsp_actions/tests/zoom_timing.rs#L27)

## 自动 TID 的两个入口与捕获失败

- **首轮直接捕获**在两版均保留小卡比兽的放大画面，采集 64 眨。若选**从测种脚本开始**，原版首轮跳过放大检查，主线则在脚本前调用放大检查。后续循环两版均在脚本前检查。[原版入口](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L621)、[原版首轮条件](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L958)、[主线选入口](../../crates/bdsp_automation/src/tid.rs#L177)、[主线执行脚本](../../crates/bdsp_automation/src/tid.rs#L232)
- **测种求解失败后**，原版转入新一轮的测种脚本。主线在当前画面按照 `capture_retries` 再抓 64 眨，机会耗尽后以 `CaptureExhausted` 停机。重试时是否重启游戏直接影响用的是哪个 Seed。[原版失败处理](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L981)、[原版下一轮](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/4aeb2263325852aa3da7dda8929750821276238b/src/auto_bdsp_rng/automation/auto_tid_rng.py#L941)、[主线重试](../../crates/bdsp_automation/src/tid.rs#L352)、[主线停止](../../crates/bdsp_automation/src/tid.rs#L400)

## 继续审查可直接使用的提示词

> 在 `D:\project\auto-bdsp-rng` 做 PySide6 → Rust/Tauri 玩家可见行为审计。仅检查和报告，保留现有改动。以 `archive/pyside6@4aeb226` 为基准，记录你检查的主线提交，先读 `docs/AUTOMATION_PARITY_AUDIT.md` 与 `docs/HARDWARE_VALIDATION.md`。已确认的问题沿用原编号。
>
> 从实际界面输入一路追到后端、脚本和 Switch 应收到的动作。先补自动定点和御三家的过帧、最终触发、过场后推进时钟、取消与设备掉线，再查自动 TID 的取名及反查。随后逐个覆盖手动测种/校正、Seed 配置试测、脚本执行、设备输入和查询工具。对单次与循环、首次启动与下一轮、成功与失败分别走一遍。对照按键与松开、画面和模板、读帧起点、超时、下一动作、停机时保留的画面。特别检查某个阶段单测使用的初始值，是否真由上一个阶段产生。
>
> 按实际影响排序。每项写明玩家设置、最小反例、原版实际动作、主线实际动作、双方源码或测试位置，以及是否已有产品决定允许该差异。能离线回放的，用相同输入比较两边，保留关键数值。报告分别标注代码已确认、离线已复现、玩家实机结果和待核实项，交付已覆盖与尚未覆盖的入口。实机验证另行安排，不运行连接真实设备的脚本。
