# 玩家可见行为规格基线（BEHAVIOR_SPEC）

- **生效日期**：2026-12-08
- **适用范围**：`main` 分支 Rust + Tauri 桌面端（`crates/`、`tauri-shell/`、`frontend/`）全部玩家可见流程与工具
- **上游参考**：实机行为基准为 `archive/pyside6@4aeb226`；眨眼求解与时间线算法基准为仓内 `third_party/Project_Xs_CHN`；虚拟手柄底层协议与钩子基准为仓内 `third_party/EasyCon`
- **文档定位**：本文档是**经逐项拍板确认的权威玩家行为契约**。当历史架构文档、旧测试或旧迁移代码与本文档冲突时，以本文档为准；后续重构或新增功能不得破坏本文档已锁定的任何一条规格。
- **火红叶绿**：条款待 FRLG-01 实机验收后再定，暂以[网关说明](../crates/bdsp_core_gateway/README.md#火红叶绿)为准。
- **相关文档**：[架构与迁移设计规范](RUST_TAURI_ARCHITECTURE.md) · [实机反馈与回归记录](HARDWARE_VALIDATION.md) · [QQ 机器人配置指南](QQ_BOT_SETUP.md)

---

## 0. 全局铁律与双重保险规范

### 0.1 双重保险原则（文档 + 源码注释 + 属性测试）

为彻底防止多轮重构、多人或跨会话开发时因“看不出代码意图”而误改、误删或反转关键行为，**所有依据本文档落地或修改的代码必须同时满足三项要求**：

1. **规格对齐**：动工前先核对对应 `SPEC-xx` 条款，不得凭经验猜测或私自加减隐藏限制。
2. **源码中文注释（必写）**：在关键分支、时钟起点、边界不等式、重试/扩框外层循环、状态重置、兜底保护、兼容性忽略分支处，**必须用简明中文写明“为什么这样写（真实游戏/实机原因）+ 不得破坏的行为”并标注条款编号**，例如：
   - `// SPEC-02: 剩余帧数 > 过场预留时先过帧再校正；<= 预留时才进过场脚本，避免地下高速过帧过头`
   - `// SPEC-19: 未闪且原表仍有更晚候选时先逃跑再校正，保留战斗现场供逃跑脚本使用`
   - `// SPEC-23: 小卡比兽无双眨眼，收齐第 64 次闭眼间隔后立即结束采样并求解，不得继续等下一帧睁眼`
   - `// SPEC-27: 能力页 0%/+12%/+24% 三级扩框必须包在反查外层，6 项读出但查无候选也需间隔 0.5 s 扩框重拍`
3. **属性与回归测试（必配）**：每修复一项缺陷，先用最小反例验证属性测试在修复前失败，再用边界值/枚举/序列生成测试验证修复后通过，并将测试纳入常规测试命令。每项落地后同步更新本文档第 9 节追踪表状态。

### 0.2 `SPEC-LOCK`：自动流程控制器独占约束

- 自动定点、御三家托管和自动 TID 的启动请求通过预检后，先预留控制器并收回虚拟手柄的控制权，再申请运行槽。若此时运行槽返回 `RUN_BUSY`，启动流程释放预留，虚拟手柄保持待机，由玩家主动重新启用。
- 获准启动的任务**全程持有任务级控制器预留（`automation_reserved` / `input_locked`）**，覆盖准备、搜索、倒计时及脚本间隙，直到正常结束、取消或故障停机收尾完成。
- 预留期间，启动前已启用的浮窗会被接管，运行中重开浮窗、从待机恢复控制或直接提交键盘输入均被拦截；自动流程自身的保活（如第 10 眨 `L 100 ms`）与停机保护（如视频硬故障归中并退 `HOME`）通过该预留正常申请动作租约发键。收尾释放预留后，手柄保持待机/关闭，需由玩家主动重新启用。

### 0.3 `SPEC-LOOP`：轮次策略定义（`once` / `count` / `infinite`）

- 轮次策略定义的是**总轮次数上限**（即从测种起步的完整尝试轮数）：
  - **单次（`once`）**：最多执行 1 轮，本轮结束即停机。
  - **指定次数（`count = N`）**：最多执行 `N` 轮；第 `N` 轮结束后不再开第 `N + 1` 轮。
  - **无限循环（`infinite`）**：不限总轮次，持续运行直至命中目标、触发熔断/停机保护、发生不可恢复故障或玩家手动停止。
- **同轮 vs 下一轮的边界**：
  - 自动定点内「同一颗 Seed 错过首个触发帧顺延下一候选（`SPEC-07`）」、「未闪后逃跑续搜同 Seed 下一候选（`SPEC-04` / `SPEC-19`）」、「同一目标的多段分段过帧（`SPEC-05`）」、「普通校正失败后的原地补救重测（`SPEC-10`）」均属于**当前轮次内部动作**，不递增轮次计数。
  - 重跑测种脚本重启游戏（含自动定点本轮无候选/未闪无逃跑/过场校正连败 2 次，以及自动 TID 捕获失败、求解失败、无候选、错过触发）才计入进入**下一轮**。
  - 自动 TID 完成取名脚本后固定结束运行并交由玩家人工核对，不会自动重开下一轮。

---

## 1. 自动定点（Custom Hunt）核心行为

### `SPEC-01` 轮前缩放检查的触发时机
- **审计编号**：`#1 (HUNT-01)`、`TID-已有#1`
- **适用范围**：自动定点、御三家托管、自动 TID
- **权威行为**：
  1. **直接捕获（`from_capture`，含御三家已放大起点对话）** 与 **从已有 Seed 校正（`from_correction`）**：**禁止**执行轮前缩放检查，保持玩家当前画面直接进入捕获或校正。
  2. **从测种脚本开始（`from_seed_script`）** 以及 **第 2 轮及以后每次重跑测种脚本前**：**执行**缩放检查；若连续两帧（间隔 `0.1 s`）检出放大模式提示，先双按 `HOME` 退出放大并复验，再运行测种脚本。
- **实机原因**：直接捕获往往处于玩家主动手动放大的眼睛画面（例如御三家起点），轮前强退缩放会直接毁掉框选与采样现场；而重跑测种脚本重启游戏前自愈误触缩放可避免后续脚本全部跑偏。

### `SPEC-02` 过场预留帧数与过场/过帧切换方向
- **审计编号**：`HUNT-N01`
- **权威行为**：
  1. 当 `过场预留帧数 > 0` 且当前尚未过场时：
     - 若 **`剩余帧数 > 过场预留帧数`**：先运行过帧脚本，本次过帧目标推进量为 **`剩余帧数 - 过场预留帧数`**；过帧完成后执行正常校正，再重新检查剩余帧数是否已落入过场预留以内。
     - 若 **`剩余帧数 <= 过场预留帧数`**（无论是刚测完种就小于等于预留，还是过帧后降入预留）：直接运行过场脚本，随后执行过场校正（`SPEC-03`）；若过场后仍超过最大等待窗口，则按 `SPEC-05` 继续补过帧或重开。
  2. 当 `过场预留帧数 == 0` 时：不触发过场预留策略，走普通过帧路径。
  3. 前端提示文案须准确描述上述语义，禁止写反。
- **实机原因**：地下洞窟等高速过帧场景常将预留设为 `100,000` 帧左右、而最大等待仅 `300–500` 帧；必须在远处先用高速过帧逼近预留边界，进入预留以内再切过场出洞，防止高速过帧直接冲过目标。

### `SPEC-03` 过场校正、Timeline 时钟贯通与噪声校正窗口回退
- **审计编号**：`HUNT-N02`、第 25 项补充（自动流程）
- **权威行为**：
  1. **模式生命周期**：同一轮内分为「正常校正（测种配置）」与「过场校正（过场配置）」；一旦执行过场脚本，本轮后续所有校正均沿用过场配置，直到下一轮重跑测种脚本或执行逃跑脚本回到起点（`SPEC-04`）才切回正常配置。
  2. **选择过场校正配置与双槽隔离。** 过场校正配置采用显式选择；未选时显示「请选择过场配置」，即使仅有一份过场预设也允许玩家主动点选。只有同时启用过场脚本且过场预留大于 0 时才要求有效过场配置。从普通测种、过场校正或预检「去补齐」入口编辑并保存某一方配置时，只回写对应字段，不得串改另一方配置。自动定点选中未勾「1 PK NPC 校正」的过场配置时，提示玩家场景中有宝可梦干扰时应启用 20 眨校正；玩家可以保留当前配置并启动。启动时冻结配置 ID、勾选状态及全部时序参数。
  3. **首次及后续过场校正。** 从过场脚本结束后的第一次校正起，每次都按冻结的配置采样和计算。勾选「1 PK NPC 校正」时采 20 眨，成功后走 `Timeline`。未勾选时采 7 眨，成功后走线性时钟。首次过场校正的搜索范围为 `0..=1,000,000`。
  4. **撞闪等待沿用校正时钟。** 校正切入 `Timeline` 后，`hit()` 按本次启动时冻结的过场配置推算触发时刻。主角每 `1.017 s` 推进一次，每只宝可梦按 `rangefloat(3, 12) + 0.285 s` 推进。「宝可梦 NPC 数」填 0 就只计算主角与固定 NPC，填多少只就模拟多少只。白屏等待及两段推进补偿均使用配置值。
  5. **噪声校正与普通校正搜索窗口回退**：
     - 自动流程 20 眨噪声校正（`OnePokemonNpc`）先在 `[hint - 10_000, hint + 20_000)` 提示窗口搜索，**落空后必须回退扩大至完整上限范围（`0..=max(limit, 1_000_000)`）重搜一次**，不得搜不到直接报错。
     - 普通 7 眨校正在设定上限超过 `1_000_000` 时，不得被硬编码的 `1_000_000` 截断。
- **实机原因**：刚过场时过场本身消耗大量且不确定的帧数，提示窗口容易偏离且周围常带野生宝可梦随机推进；若未走 20 眨 + Timeline + 全量回退，过场校正极易失配或撞闪大幅偏帧。

### `SPEC-04` 过场后逃跑续搜的状态重置
- **审计编号**：`HUNT-N06`
- **权威行为**：
  - 执行完逃跑脚本后，**必须立即重置回正常模式**：清除「已过场 / 已过帧」标志，恢复线性时钟与正常测种配置再执行正常校正。
  - 校正后若同 Seed 仍有候选，按正常流程重新过帧（必要时可再次进入过场）并撞闪，无需通过 SL 重跑测种脚本。
- **实机原因**：逃跑脚本（如阿尔宙斯首只未闪免 SL 续搜）的终点与测种脚本终点一致，角色已回到正常校正起点画面，沿用过场配置与过场标志会直接导致模板和时钟全部错位。

### `SPEC-05` 多段分段过帧与过场后补过帧边界
- **审计编号**：`HUNT-N03`
- **权威行为**：
  1. 每次过帧并校正后，只要目标仍未落入最大等待窗口且未错过，继续锁定目标执行下一段过帧脚本，**不设人为最大段数上限**。
  2. 过场预留为正且选了过场脚本时，`$地下过帧` 可缺省，也可只在过帧入口函数内出现，但入口所有写入都须直接赋固定整数。过场后每个补帧副本将其全部设为 `0`。
  3. 过场之后若剩余需过帧量超过重测阈值，按原版直接进入下一轮重开。
  4. **过帧槽脚本校验**。普通定点默认必选过帧脚本。仅当 `最大等待 >= 搜索上限` 时允许留空原地等待。未达到上限时，预检应提示选择脚本或将最大等待调至搜索上限。过场前逼近预留边界和同步换队首仍按 `SPEC-02`、`SPEC-09` 使用过帧脚本。御三家托管沿用内置流程。只要选了过帧脚本，入口主流程最外层必须有且仅有一条 `_目标帧数 = 100` 这样的固定整数赋值。分支、循环、函数内的声明须前移，原按键可留在原处。重复写入、未执行分支中额外写入和导入库同名写入均阻止启动。每段注入实际推进帧数。
  5. **自动参数通则**。本条与 `SPEC-09`、`SPEC-31` 只对相应槽位和已启用模式校验特殊参数。按完整名称匹配直接 `=` 赋值。固定整数限 ASCII 十进制 `-2147483648` 至 `2147483647`，允许前导零、单个正负号及符号后的空白。`_闪帧` 另有限定范围。主流程最外层按入口文件的语法层级判定，允许前置导入、局部变量、函数等合法语句。注释、读取、形参和循环计数器均不提供声明。每次注入在首键准备复核前只替换执行副本中入口所有同名直接赋值的整个右值。导入库的单 `$` 独立，普通参数覆盖仍先求原式。
  6. **错误时机**。启动前检查文件、原文编译、标签与 OCR、必需声明及可确定的 ECS 类型错误。拒绝时指出槽位和原因，有来源的声明错误给出文件、物理行号、参数名和修法，控制器零报文。普通计算可能到执行时才报错。例如过帧脚本前两行分别为 `_目标帧数=10`、`$精灵切换开关=0`，在第 3 行 `IF 1/0` 内再次写 `$精灵切换开关=0`，之后 `A _目标帧数`。换队首预检通过，网关回放已发测种 ZL 和三次保活 L，执行第 3 行时除零，以 `ScriptError` 停机并归中，未发 A、未翻转队首。
  7. **存档布局参数**。自动流程冻结脚本和编辑器运行脚本时，读取当前玩家存档的布局，把入口中 `_钓竿方向`、`_单车方向`（上右下左依次为 `1`–`4`）和 `_大师球位置`（从 `1` 数）的直接赋值替换为存档值，运行期间不再读取。存档未设置的项不替换，沿用脚本原值。存档读取失败时，只有声明了这些参数的脚本拒绝启动。
- **实机原因**：过帧脚本单次实际推进帧数存在波动，真实流程依赖多段逼近以防一次过头；限制为“最多过帧一次”会导致远目标永远无法进入等待窗口。

### `SPEC-06` 视频采集硬故障保护与精准报错
- **审计编号**：`HUNT-N04`、`TID-N06`
- **适用范围**：自动定点、御三家托管、自动 TID 全阶段（含纯倒计时等待阶段）
- **权威行为**：
  1. **立即拦截**：视频后端一旦进入硬故障（设备丢失/拔线/后端错误），自动化门禁必须立刻中止流程，**严禁在等待结束后继续向 Switch 发送撞闪、取名或其他任何游戏内按键**。
  2. **停机保护动作（手柄仍在线时）**：
     - 先释放所有已按键归中；
     - 读取内存中已缓存的「断流前最后一张有效帧」（平时零额外开销）：若 OCR 判定当时处于放大模式，先双按 `HOME` 退出放大，再单按 `HOME` 返回 Switch 桌面；否则（或无有效帧/未启用 OCR 时降级）直接单按 `HOME` 返回 Switch 桌面。
  3. **精准报错与通知**：区分并透出真实故障原因（设备丢失/拔线、采集后端具体报错、连续 N 秒无新帧超时、主动断开），不再统一伪装成“连续 5s 未取到帧”；终止时**弹窗提示 + 发送通知**。
- **实机原因**：OBS 崩溃或采集卡掉线后若继续盲打按键，可能误进菜单、误逃跑或覆盖存档；断流瞬间退回 Switch 桌面可最大限度保护现场，且准确原因便于玩家快速排障。

### `SPEC-07` 自动定点错过首个触发帧后的同 Seed 续搜
- **审计编号**：`HUNT-N05`
- **权威行为**：
  - 同一颗 Seed 搜索出多个候选时，若在准备触发前因轻微耗时抖动错过了当前锁定候选的触发帧，将该候选标记为已错过，**留在同一颗 Seed 顺延选取同一搜索批次的下一个可达候选**（按规则等待或继续过帧）。完整窗口只生成一次，准备好展示数据后按最新单调时钟和实际脚本触发帧锁定，当前帧等于触发帧仍可执行。
  - 仅当当前 Seed 已无任何可达候选时，才按单次停机或循环重开测种脚本处理。
- **实机原因**：同一颗 Seed 内经常存在多个目标帧，错过第一个后立即放弃整颗 Seed 会白白浪费一次测种。

### `SPEC-09` 自动定点六槽同步机制、队首切换与体型双表搜索
- **审计编号**：`#3`、2026-12-09 实机前审查 #3
- **权威行为**：
  1. **原版六槽复用**：普通定点始终使用测种、过帧、撞闪、过场、反查、逃跑六个脚本槽，开启同步（`sync` / `noSync`）不再要求额外填写独立同步脚本槽。历史上保存过的 `sync_switch`、`sync_shiny` 字段可安全加载并往返保存，但在预检与运行时均忽略。
  2. **队首切换复用过帧执行副本**。启用同步且有收窄的体型条件时，已选过帧脚本须在入口主流程最外层至少写一次 `$精灵切换开关 = 0` 这类固定整数，入口后续及分支、循环、函数内的同名写入也须直接赋固定整数。仅换队首的那一段把所有这些右值设为 `1`。正常结束时复核本次必需的目标帧数、换队首开关或瞬移槽入口赋值。换队首副本成功完成才翻转一次队首，漏执行、报错、取消或设备丢失均保留原状态。每次执行从冻结原件复制。
  3. **撞闪复用与红圣菇／美梦神瞬移槽注入**。仅对 `481` 红圣菇与 `488` 美梦神且开启同步时，撞闪脚本的 `_瞬移精灵槽位` 须满足 `SPEC-05` 中 `_目标帧数` 的最外层唯一固定整数规则。同步手在首位时注入 `1`，否则注入 `2`。其他物种或关闭同步时照常执行原式。
  4. **按体型筛选决定是否查另一张表**：无身高或体重筛选（包括覆盖全范围 `0–255` 的未收窄区间）时，仅搜索当前队首对应的表；仅当至少一组条件真正收窄了身高或体重（下限 `> 0` 或上限 `< 255`）时才同时搜索另一张表，并仅对同步表应用同步性格覆盖、按候选来源去重并安排必要的队首切换；前端条件编辑与配置规范化在回到全范围 `0–255` 时自动清除对应字段。
  5. **按物种及模式隔离 Delay 估算**。首轮摘要到达前，同一任务按物种保留当前模式的最新估算。摘要到达后，「下轮预计」仅使用目标物种中比冻结修订号更新的估算。切换任务清空暂存，本轮实际 Delay 始终使用冻结值。
  6. **换轮复核**。过帧槽留空或下轮新增体型条件而冻结脚本无法切换时，保留原表统计，只锁定当前队首可执行的候选。仅另一表有可达候选时提示补选支持换队首的过帧脚本。
- **实机原因**。两张表对应不同的实际队首。沿用六槽可复用随包脚本，只有交换成功后才能按新队首选择瞬移手。

### `SPEC-10` 校正连续失败后的下一动作
- **审计编号**：`#5`
- **权威行为**：
  1. **普通校正（过场前正常画面）**：连续失败达到设定次数且失败策略为「补救重测 Seed」时，不进入下一轮 SL，直接原地重新 40 眨测种（受单次补救与全局连续测种失败 5 次熔断保护）。补救测种成功只建立线性时钟。若普通配置启用「1 PK NPC 校正」且校正次数大于 0，即使重测得到同一颗 Seed，进入等待前也须重新完成 20 眨校正。
  2. **过场校正（过场后画面）**：连续失败 2 次后，**禁止**原地用初始测种模板补救重测，必须直接按轮次策略进入下一轮重跑测种脚本（若已达轮次上限或未配置测种脚本则停机）。
- **实机原因**：过场后画面已变化且可能存在宝可梦干扰，原地 40 眨必然反复失败，必须重开新一轮。

### `SPEC-11` 判闪计时并发监看与 30 秒超时
- **审计编号**：`#7`
- **权威行为**：
  1. 自动定点（普通撞闪）与御三家托管（最后选球）在执行撞闪/选球脚本的同时**并发启动**判闪监看（游走宝可梦按脚本进战信号启动），脚本执行完前就开始监听首段出场文字。
  2. 判闪两段对话的等待上限均为 **`30 s`**。普通定点从撞闪脚本启动时就识别画面。脚本结束时若仍未识别首段文字，从脚本结束起再等 30 秒。无论首段出现在脚本结束前还是结束后，都从首次识别到首段文字的时刻起给第二段 30 秒。
- **实机原因**：撞闪脚本尾段常包含固定等待，若串行等脚本彻底结束再启动判闪，极易错过「出现了！」首段文字；原版实机验证两阶段超时均为 30 秒。

### `SPEC-12` 自定义脚本御三家判闪关键词、未知停机保护与未判定历史记录
- **审计编号**：`#8`、2026-12-09 实机前审查 #6
- **权威行为**：
  - 只要当前目标物种为御三家（草苗龟 / 小火焰猴 / 波加曼），**无论是否开启「御三家全自动托管」**，均按物种使用御三家判闪关键词（第一阶段「去吧 / 上吧」→ 第二阶段「战斗 / 戰鬥」）。
  - 判闪结果为「未知」时，**强制停机保护**，禁止自动重开以免漏闪。
  - **执行完成与判闪结论分离**：仅当取得明确的未闪证据（出场间隔低于阈值或反查确认普通个体）时，轮次历史才记为 `notShiny`（「未出闪」）。主动关闭自动判闪（`shinyThresholdSec == 0` 且无反查结论）或开启判闪但识别失败时，轮次历史统一记为 `unknown`（「未判定／待人工核对」），同时继续遵守既定轮次策略与未知停机保护。

### `SPEC-17` 自动定点连续 3 轮同 Seed 无可达候选熔断
- **审计编号**：`#4`
- **权威行为**：
  - 自动定点循环中，若连续 3 轮测得同一个 Seed 且**实际可达候选数为 0**（即使原始过滤前候选数 `> 0`，只要全部已错过/不可达均计为无可达候选），第 3 轮立即触发熔断停机并提示。
- **实机原因**：避免框错眼睛或重开脚本卡死在同一画面导致整晚无效空转。

### `SPEC-18` 眨眼观测第 10 眨 `L 100 ms` 保活与失败告警透出
- **审计编号**：`#6`、`SEED-N02`
- **权威行为**：
  1. 以已计入的眨眼数为准：7 眨不按；20 眨在第 10 眨按一次 `L 100 ms`；40 眨在第 10/20/30 眨按；64 眨在第 10/20/30/40/50/60 眨按。重复进度只按一次，达到总数或停止后不补按。
  2. 自动定点的普通与过场 **20 眨校正**必须复用当前自动流程持有的独占控制器发送第 10 眨 `L 100 ms` 保活（禁止传入空控制器跳过）。
  3. 手动测种、配置试测与自动流程中，任何一次保活写入失败或控制器占锁失败，网关必须把告警正常上报并写入日志，严禁静默吞掉。

### `SPEC-19` 反查与逃跑续搜顺序及按槽位启用（方案 C）
- **审计编号**：`#9`
- **权威行为**：
  1. 确认未闪后，若开启「逃跑续搜」、已配置逃跑脚本，且原候选表中还有 Adv 严格大于本次撞中目标的条目，则先执行逃跑脚本，按 `SPEC-04` 复位并执行普通校正。是否逃跑以原表是否还有晚候选为准。下一次锁定以校正后的时钟、实际触发帧及 Adv 大于本次撞中目标为准。
  2. 逃跑后若剩余条目全部不可达，按轮次设置正常结束本轮。该场战斗已结束，跳过反查。本轮已有可达目标，不计入 `SPEC-17` 连续无可达候选熔断。
  3. 未开启逃跑续搜、未配置逃跑脚本或本次已撞中原表最后一帧候选时，若配置了反查槽，则留在该场执行反查脚本、能力页 OCR、延迟样本记录与**反查唯一闪保护停机（`reverseGuard`）**。每场战斗只走逃跑或反查其中一条路径。反查通过脚本槽启用。
- **实机原因**：捕捉并打开能力页会破坏逃跑脚本需要的战斗现场。回到正常画面后的校正可以确认下一次撞闪是否来得及，战斗中的旧时钟只能估计。

### `SPEC-20` 统一「出闪自动录像」开关与内建 `Capture 5000`
- **审计编号**：`#10`（新规格）
- **权威行为**：
  1. 移除界面与配置中冗余的「录像脚本」文件槽位，在自动定点与御三家托管中统一提供一个布尔开关：**「出闪自动录像」**（默认开启，可由玩家关闭）。
  2. 开关开启且命中闪光时，直接执行内建录像动作 **`Capture 5000`**（长按 Switch 截图键 5 秒保存 30 秒录像）；开关关闭时不发送录像按键。
  3. 配置以 `autoRecordOnShiny` 保存开关。加载历史配置时安全忽略旧录像脚本槽 `record`。录像仅在判闪确认出闪时触发。录像失败时记录告警，仍停在出闪现场。
- **实机原因**：彻底消除自定义与御三家托管各自维护脚本槽或“界面隐藏槽位但后台隐式读取”的割裂问题。

### `SPEC-21` 自动定点绝对搜索上限与候选表复用
- **审计编号**：`HUNT-N07`
- **权威行为**：
  1. 测种后按配置上限 `N` 在 **`[0, N]`** 闭区间生成候选表。从已有 Seed 校正起步且尚无表时使用同一闭区间。Seed 和搜索条件相同时复用候选表数据，重开后的轮次状态独立重置。
  2. 普通、过场及逃跑后的校正只更新当前 Adv 和走表时钟。原锁定触发帧仍可达时保留，否则从原表顺延。搜索上限始终是 `N`。
  3. 20 万行只限制展示。完整闭区间的候选均参与选帧与判断是否仍有晚候选，包括索引溢出块及同步双表。界面在「搜索与校正」中标为「搜索上限」，说明注明从 Seed 第 0 帧起算、含两端；收起时摘要显示该上限。

### `SPEC-31` 临近目标时动态缩短撞闪脚本 `_闪帧`（`FINAL_ADJUST`）
- **审计编号**：2026-12-09 实机前审查 #9（对齐 `archive/pyside6@4aeb226`）
- **权威行为**：
  1. 仅撞闪槽按 `SPEC-05` 的固定整数规则读取入口文件中的 `_闪帧`。允许缺省、分支或函数内声明。首处赋值决定 `declared_flash`，每处都须直接赋 `0..=1000000` 的固定整数。其他槽中的同名变量按普通 ECS 处理。`trigger = target - delay - declared_flash`，缺省按零扣减。按剩余帧数 `remaining = trigger - current` 决定触发方式。
     - 当 `declared_flash = Some(F)` 且 `F > 0`、`6 <= remaining < F` 时，触发 `FINAL_ADJUST`。仅此时将撞闪执行副本入口所有 `_闪帧` 赋值的右值设为 `remaining - 1`。按原测量锚点复核准备时间，立即执行，成功后在内存中把当前 `Adv` 推进 1 帧，不作物理等待。
     - 已声明 `_闪帧` 且 `remaining == 0`，或需要缩短正固定值但只剩 `0 < remaining < F` 且 `remaining < 6` 时，判定当前候选已错过（`Missed`），交由 `SPEC-07` 顺延。这一步发生在搜索锁定之后，本轮已有可达候选，不累计 `SPEC-17` 的连续空轮次数。
     - 当 `remaining > F > 0` 时正常等待至 `trigger` 再以原值启动。当 `remaining == F > 0` 或 `declared_flash = Some(0)` 且 `remaining > 0` 时直接进入最终校验并启动，正固定等待值下复核时钟仍要求留足准备余量。
     - 当撞闪脚本未声明 `_闪帧`（`None`）时按普通等待执行，允许 `remaining == 0` 时准点触发。
- **实机原因**：对随包 `达克莱伊.txt`（`_闪帧 = 60`）等含大段脚内等待的撞闪脚本，临近目标时动态缩短执行副本的 `_闪帧` 可避免不必要地等过或错过近身候选，完整复刻原版 `runner.py` 决策。

### `SPEC-32` 自动定点采用玩家存档的游戏版本与 TID／SID
- **审计编号**：2026-12-09 实机前审查 #10（对齐原版存档参数语义）
- **权威行为**：
  1. BDSP 共享玩家存档列表 `trainer-saves.json`：1–20 个存档，各含名称（1–20 字）、版本 `BD`／`SP` 和 16 位 `TID`／`SID`，其一为当前存档；默认「存档 1：`BD / 12345 / 54321`」。侧栏「存档」中新增、编辑、切换、删除并立即保存；无效列表拒绝写入，损坏文件拒绝读取并提示备份。
  2. 定点配置的 `profile` 是当前存档的副本，切换存档不产生未保存修改；缺省为 `BD / 12345 / 54321`。已存文件中的旧值 `BDSP` 按 `BD` 读取、不改写；其他非法值及请求中的 `BDSP` 拒绝。未带 `profile` 的请求沿用已保存档案。定点查询同样使用当前存档。
  3. 拒绝越界、小数或非有限 TID／SID。版本独占物种（如 `483` 限 `BD`、`484` 限 `SP`）与存档版本不符时，目标卡和定点查询页提示并提供「切换存档」，查询不能开始；启动预检再次校验，在任何按键前阻止启动。
  4. 启动时冻结 `profile`，本轮搜索、同步搜索、展示与反查均用冻结档案；运行中切换或编辑存档不影响本轮。
- **实机原因**：确保版本独占物种在开跑前被准确拦截，且候选表与反查结果的 PID／闪光判定与玩家真实存档完全一致。

### `SPEC-9C` 本项目旧配置格式退役与当前文件保护
- **审计编号**：重构计划 9C
- **权威行为**：
  1. 当前版本不再自动迁移本项目旧版 `shinyThresholdSec`、`starterShinyThresholdSec` 单阈值语义、单独 `starterDelay` 或 Windows QSettings Delay 导入。现行配置必须提供独立御三家判闪阈值和 `starterDelaysBySpecies`。
  2. 读取包含已退役字段、损坏 JSON 或不支持版本的文件时，返回清晰的备份与重新配置提示。禁止静默用默认值覆盖原文件。旧 `hunt.json` 可整体省略 `correction`。一旦提供该对象，必须包含 `maxAdv`、`attempts`、`onFail`、`reseedAttempts` 四个字段，残缺时连单项 Delay 编辑也不能写回。当前格式保存、关闭后重开、Delay 样本排除标记和存量 `legacy_baselines` 轮号继续保持。
  3. Project_Xs、EasyCon、PokeFinder 外部兼容格式及 QQ 当前持久化与协议字段继续按各自条款工作。已取消功能的中文定位诊断继续保留。

**第三轮追踪**　[真实 Gateway 事务回归](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)记录 483 专属槽、坏版本、Windows 拒绝替换、72 → 校准阈值 → 74、显式 100 和托管 77/78 分界。[启动与判闪回放](../crates/core_scenarios/tests/spec26_calibration.rs)覆盖模板和脚本来源、拒绝校正起步、首轮冻结及自定义御三家识别框。[轮次测试](../crates/bdsp_automation/src/hunt/tests/round.rs)覆盖托管和逃跑续搜在下一轮冻结时复核判闪阈值。`SPEC-01/03` 的[过场与缩放回放](../crates/core_scenarios/tests/hunt.rs)按轮次与真实等待边界驱动。详见[离线验收记录](records/ROUND3_VALIDATION.md)和[设备复测安排](HARDWARE_VALIDATION.md)。

**第四轮追踪**　IPC 全量草稿在补默认值之前核对原始结构。已有配置时，空对象、`null`、错误类型及缺少必填字段的请求在保存、预检和启动三个入口一律拒绝，`hunt.json` 与样本库逐字节不变；已有档案和校正对象的嵌套必填字段同样受保护。首次创建仍按默认值建档，旧客户端整项缺省档案等后续字段时沿用已保存值，见 [`empty_or_truncated_full_requests_cannot_reset_saved_player_settings`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)。提交 `delayUpdates`（含空列表）的现代请求不再用草稿中的陈旧普通策略填入空槽：三只御三家空槽加陈旧普通 100 只改阈值后，重启仍回退 66；显式普通 100 仍使托管拒绝启动，未传列表的旧调用保留首次填写，见 [`explicit_update_lists_never_turn_stale_draft_delays_into_slots`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)。预检、保存与启动共用同一显式托管更新校验，当前目标合法而另一只御三家的 fixed 78 时，预检 Delay 项也会缺失并定位图鉴号，见 [`preflight_save_and_start_reject_the_same_explicit_delay_updates`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)。运行页的「下轮预计」在冻结已纳入当前估算时回到冻结值；冻结后才提交的估算即使先于轮次摘要送达也保留。网关重连只回放比冻结修订号新的估算，已被纳入或被同桶高修订号覆盖的迟到广播不会倒灌，见[前端轮次用例](../frontend/src/pages/hunt-review.test.ts)和 [`reconnect_drops_estimates_superseded_by_a_new_round`](../crates/bdsp_core_gateway/src/events.rs)。

---

## 2. 御三家全自动托管（Managed Starter）

### `SPEC-08` 御三家托管起点帧 `Adv=1` 与精确 `19.190 s` 准备余量
- **审计编号**：`#2`、`STARTER-N01`
- **权威行为**：
  1. 御三家托管在 `NPC=1` 场景下每次眨眼推进 2 帧；测种完成后交接给御三家目标搜索与时钟的起点帧必须为 **`Adv = 1`**（与原版一致），确保奇偶可达性完全对齐。
  2. 筛选可用目标时，实际触发时刻必须严格晚于当前时刻加 `19.190 s`。准备余量恰等于 `19.190 s` 时也要跳过，不得用整数帧取整放行卡线目标。
  3. 两段选球倒计时任一归零时，迟到超过 `150 ms` 即放弃本轮选球（沿用既定防误选规则）。
- **实机原因**：起点差 1 帧会导致全部候选奇偶翻转、整批可达目标消失或错位；准备余量少算 1 拍会导致选球在关键动画处卡死线而放弃本轮。

---

## 3. 自动刷训练家 ID（Auto TID）与小卡比兽

### `SPEC-13` 自动 TID 捕获或求解失败按轮次策略重开
- **审计编号**：`TID-已有#2`
- **权威行为**：
  - 自动 TID 在 64 眨捕获失败或 Seed 求解失败时，移除隐藏的 `captureRetries = 0` 直接停机限制，改为服从当前轮次策略（`SPEC-LOOP`）：未达轮次上限且配置了测种脚本时，先做缩放检查（`SPEC-01`）再重跑测种脚本开启下一轮；单次模式或已达上限时停机。

### `SPEC-14` 自动 TID 取名时钟起点
- **审计编号**：`TID-N01`（保留主线行为）
- **权威行为**：
  - 与手动测种保持一致，统一以**第 64 次眨眼发生瞬间（测量点）**作为 `Adv = 0` 时钟起点，扣除求解与脚本准备耗时，并在脚本启动前及首条输入写出前按同一单调时钟复核是否已过帧。
  - **实机验证项**：在真实 Switch 上复核实测 TID 命中时的 `Delay` 偏置。

### `SPEC-22` 自动 TID 多目标池筛选与后台预检上限对齐
- **审计编号**：`TID-N02`
- **权威行为**：
  1. **多目标池筛选（保留主线行为）**：配置多个目标 ID 时，先过滤掉扣减 `Delay` 后已不可达（负触发帧）的目标，再从剩余可达目标中选取最早的候选，不因更早的不可达目标放弃整轮。
  2. **搜索范围上限对齐**：前后端按含边界的范围校验，搜索范围最大为 `1,000,000,000`。旧后台 `999,999` 截断已移除。
  3. **保护已保存的目标池和脚本**。已有 `tid.json` 时，保存、预检和启动一律拒绝空配置及缺少必填字段的草稿，原文件保持不变。首次建档允许缺省字段，完整草稿仍可显式清空目标池或脚本槽。

### `SPEC-23` 小卡比兽 64 眨测种结束时机
- **审计编号**：`TID-N03`
- **权威行为**：
  - 小卡比兽不存在双眨眼。当检测到第 64 次闭眼并收齐 64 个眨眼间隔后，**立即结束采样并求解 Seed**，严禁继续等待下一帧睁眼或画面变化。
- **实机原因**：继续等下一帧睁眼不仅白白引入约 `0.7 s` 延迟，还可能在停帧/切屏瞬间拖至采样超时导致测种失败。

### `SPEC-24` 清理自动 TID 可选屏幕 OCR 核对/反查废案
- **审计编号**：`TID-N04-WINDOW`、`TID-N04`
- **权威行为**：
  - 移除自动 TID 的屏幕 OCR 核对、反查计算延迟、相关界面与预检。旧 `ocrEnabled` 配置与旧 `displayTid` 区域不参与读数，加载旧配置不报错。
  - 取名脚本完成后直接结束，交由玩家在训练家卡片人工核对六位 Display TID。工作流不为核对 TID 读帧或执行 OCR。脚本自带的视觉语句及轮前缩放检查、视频故障保护仍按各自规则运行。

---

## 4. 手动测种、手动校正与 Seed 配置试测

### `SPEC-15` Seed 配置先保存再试测与「最近成功 Seed」全流程统一回填
- **审计编号**：`PROBE-N01`、`PROBE-N02`（含新规格）
- **权威行为**：
  1. **先保存再试测**：Seed 配置编辑器存在未保存修改时，禁止拿半截草稿直接试测；必须先保存（禁用试测并提示“请先保存后再试测”，或提供“保存并试测”），确保试测参数（含普通 NPC、过场参数等）与已保存配置 100% 一致。
  2. **「最近成功 Seed」统一回填**：以下任意入口测种成功后，均将当前真实 Seed 写入「最近成功 Seed」：
     - Seed 配置试测成功；
     - 手动测种成功；
     - **自动流程（自动定点 / 御三家托管 / 自动 TID）测种成功**。
  3. **眼睛匹配阈值**在编辑、保存、试测、手动采集和自动任务预检中均接受 `[0, 1]`，含两个端点。按保存值采集时，主角在 `0.01 < 匹配分数 < 阈值` 时进入闭眼判定，小卡比兽使用 `0.40 < 匹配分数 < 阈值`。若该区间为空，采集照常启动，眨眼计数为 0。
  4. **模板与识别框尺寸一致性校验**：手动采集、配置试测以及自动定点（含实际启用的过场配置）、御三家托管、自动 TID 的启动预检采用统一的尺寸规则——分别检查模板宽高不超过识别框宽高，以及识别框完整落入当前视频源画面；同尺寸合法，任一边小 1 像素即在发送任何游戏内按键前拒绝启动并报告具体尺寸问题。
  5. **时间延迟（`advanced.timeDelay`）输入与保存校验**：编辑器与后端统一只接受非负有限秒数（`>= 0`，保留小数精度如 `0.25`），拒绝负数或非有限值；同时保留 `timelineNpc = -1` 等历史哨兵字段语义不变。
- **实机原因**：避免试测结果与实际保存配置不一致导致误判；自动测种同步回填后，玩家停机后可直接衔接过场配置试测或手动继续校正。

### `SPEC-25` 手动校正搜索范围、20 眨 Timeline 与线性走表周期统一
- **审计编号**：`SEED-N01`（保留主线，对齐 `Project_Xs_CHN`）、`SEED-N03`
- **权威行为**：
  1. 手动校正默认搜索范围固定为 **`0 ～ 1,000,000`**（不额外增加最小/最大帧输入框，对齐 `Project_Xs_CHN` 默认行为）。
  2. 手动 **20 眨（1 只野生宝可梦干扰）** 校正成功后，实时帧数走表直接切换为含 1 只宝可梦随机推进的 **`Timeline`**（主角 `1.017 s`、宝可梦 `rangefloat(3, 12) + 0.285 s`）。
  3. **线性实时走表周期全线统一为 `1.018 s`**：手动测种、手动普通 7 眨校正以及自动流程线性走表统一采用 `1.018 s` 周期（对齐 `Project_Xs_CHN` 与原版），消除手动与自动的周期漂移。

---

## 5. OCR 面板识别与判闪校准

### `SPEC-26` 手动判闪校准 `× 1.2` 建议阈值、一键应用与物种默认模式
- **审计编号**：`TOOL-N02`
- **权威行为**：
  1. 手动判闪校准测得两段对话间隔后，自动按 **`实测间隔 × 1.2`** 计算并展示建议判闪阈值（如实测 `4.000 s` → 建议 `4.800 s`）。
  2. 玩家点击「应用建议阈值」时，按当前自动定点的任务模式写回。关闭「御三家全自动」时写入普通定点阈值，包括用自定义脚本刷御三家的情况。开启托管时写入御三家托管阈值。手动切换校准关键词只影响识别。
  3. 打开判闪校准时，依据当前自动定点所选物种自动默认匹配普通模式或御三家模式（仍允许手动切换）。

### `SPEC-27` 自动反查与手动「测试全部」同源 OCR、扩框重试、个性兜底与翻页节奏
- **审计编号**：`TOOL-N03`（含自动反查完整 OCR 兜底规格）
- **权威行为**：
  1. **统一稳妥翻页与等待节奏**（自动反查与手动「测试全部」共用）：
     - 反查脚本执行结束后，等待 **`1.0 s`** 再截取训练家笔记页；
     - 读完笔记页后，发送右键 **`RIGHT 200 ms`**，再等待 **`2.0 s`** 待能力页动画与文字完全稳定后，再截取能力页读取 6 项能力值（严禁使用 `100 ms + 100 ms` 或 `100 ms + 250 ms` 抢读未翻完的画面）。
  2. **个性全图 OCR 兜底**：
     - 读取训练家笔记页时，若固定「个性框」未匹配到 BDSP 标准个性词（常见于相遇地点换行导致文本下移），自动执行**全图 OCR 兜底**查找唯一高置信度标准个性词；若全图兜底仍未命中，才忽略个性，继续按性格与能力值反查。
  3. **能力页三级扩框包在自动反查外层**：
     - 能力页 6 项数值的 ROI 扩框层级固定为 **`原始 ROI (0%) → 每边扩大 12%（至少 4 px） → 每边扩大 24%（至少 8 px）`**（**禁止**扩到全图，防止误读等级、经验值或招式 PP 数字串位）。
     - 在自动反查中，该三级扩框重拍循环包在**反查外层**：无论出现 6 项读不全、触发 `max >= 50` 个位掉位防呆，还是**6 项都读出但反查匹配不到任何候选**（如单数字 `6/8` 误识），均间隔 **`0.5 s`** 进入下一级扩框重拍并重新执行反查，直到命中候选或 3 级全部用尽。
  4. **手动「测试全部」同源复用与部分框选**：
     - 手动「测试全部」必须复用与自动反查一致的 `PanelOcr` 引擎（含红字分行、词表吸附、个性全图兜底、能力页扩框防呆与 `RIGHT 200 ms + 2.0 s` 翻页节奏）。
     - 仅框选并保存了部分 OCR 框（例如仅保存 `hp` 1 框）时，自动跳过未框选项，不得被 8 框全量预检拦死。

---

## 6. 脚本录制、执行与功能边界

### `SPEC-29` 脚本录制暂停/停止的队列排空与立刻释放按键
- **审计编号**：`ECS-N01`
- **权威行为**：
  1. 在控制态录制脚本时，点击「暂停录制」或「停止录制」必须**先排空录制观察线程中已写入但尚未消费的按键事件**，消除“快速按完立刻点暂停/停止导致整段按键丢失”的竞态。
  2. 排空完成后，若仍有按键处于按下状态，既要在脚本文本中补写对应抬起指令（如 `A UP`），也要**立即向 Switch 发送归中松键报文**，不等待玩家物理松开键盘。

### `SPEC-30` 脚本录制掐头去尾与 Amiibo 彻底清理
- **审计编号**：`ECS-N02`、`ECS-N03`、`INPUT-N01`、`ECS-AMIIBO`
- **权威行为**：
  1. **首尾静默 `WAIT` 裁剪（`ECS-N02`）**：仅录制首次按键操作到末次按键释放之间的真实操作区间，不把点击开始后到首次按键前的发呆时间、以及末次松键后到点击停止前的发呆时间录成首尾 `WAIT`（空录不产出 `WAIT`）。
  2. **移除 Amiibo 功能（`ECS-AMIIBO`）**：移除串口动作、脚本执行路径、网关 IPC 和界面入口。脚本编译器保留旧 `AMIIBO` 语句及调用形式的中文不支持诊断与源码位置，并以回归测试锁定这一兼容行为。
  3. **无关损坏图像标签隔离**：脚本打包时若仓库中存在损坏的 `ImgLabel/*.IL` 文件，仅记录其错误映射而不阻断打包与编译；只有当主脚本或其 `IMPORT` 依赖实际引用了该损坏标签时，才在编译期报错并给出标签名与损坏原因，确保纯按键脚本（如 `取名.txt`）不受无关损坏标签牵连。
  4. **暂不实现 / 保持现状**：
     - `ECS-N03`：暂不新增脚本顶部 `_参数` 独立编辑表单，维持当前全文编辑与保存界面，留待后续专门设计。
     - `INPUT-N01`：维持控制浮窗 + 键盘接管，不在页面内新增鼠标虚拟手柄按钮。

---

## 7. 通知与查询工具

### `SPEC-16` QQ 通知私聊/群聊验证码绑定与旧版配置兼容
- **审计编号**：`TOOL-N01`
- **权威行为**：
  1. 保存并验证 QQ 机器人 AppID 与 AppSecret 后，选择私聊或群聊绑定。网关连接 QQ 官方机器人 WSS，监听就绪后展示 6 位验证码，每 60 秒换码。当前会话中与绑定类型相符的 QQ 消息携带当前完整验证码时，自动保存接收方并刷新绑定状态。取消和断线后的迟到消息不得保存接收方，真实连接错误须在界面显示。
  2. 本地配置兼容 `user_openid` / `group_openid` 与 `userOpenid` / `groupOpenid`。重绑仅替换对应私聊或主群，保留其他渠道与附加群。
  3. 操作步骤见 [QQ 机器人配置指南](QQ_BOT_SETUP.md)。

### `SPEC-28` 独立 ID 表查询页保持简洁布局
- **审计编号**：`TOOL-N04`（保留主线行为）
- **权威行为**：
  - 独立 ID 表维持当前简洁界面（固定从 `Adv 0` 生成、借用自动 TID 目标号码筛选），不额外新增「起始帧」及独立 `TID / SID / TSV` 筛选表单。

---

<a id="behavior-hardware-plan"></a>

## 8. 实机验证清单（完成代码落地后统一在真机复核）

离线测试通过后，在真实 Switch、采集卡与伊机控上执行 HW-01 至 HW-10、HW-12 和 HW-13。HW-11 使用真实 QQ 官方机器人和私聊、群聊客户端。按项目记录构建号、日期与结论，操作单见[行为规格基线待实机复测清单](HARDWARE_VALIDATION.md#behavior-hardware-checklist)。

| 编号 | 关联条款 | 实机复核重点 |
| --- | --- | --- |
| HW-01 | `SPEC-01` / `SPEC-13` / `SPEC-LOOP` | 已放大时直接捕获或校正，验证脚本起步与重开才检查缩放、失败按轮次策略处理 |
| HW-02 | `SPEC-02` / `SPEC-21` | 预留边界的脚本顺序，校正仍使用 Seed 的 `[0, N]` 表并按实际触发帧筛选 |
| HW-03 | `SPEC-03` / `SPEC-07` / `SPEC-18` / `SPEC-31` | 过场配置显式选择与提示、从首校起按配置采 7 或 20 眨、20 眨保活、按对应时钟撞闪、临近目标动态缩短 `_闪帧`（`FINAL_ADJUST`）与迟到顺延候选 |
| HW-04 | `SPEC-04` / `SPEC-05` / `SPEC-10` | 逃跑回起点后的状态复位、过帧槽 `_目标帧数` 预检、多段补过帧、超阈值及过场校正连败重开 |
| HW-05 | `SPEC-06` / `SPEC-LOCK` | 拔采集卡或关闭 OBS，归中、按末帧放大状态退 HOME、错误提示和通知 |
| HW-06 | `SPEC-08` | 御三家托管 `Adv=1` 奇偶、`19.190 s` 准备窗口与 `150 ms` 迟到边界 |
| HW-07 | `SPEC-09` / `SPEC-32` | 原版六槽同步机制（无体型筛选单表 / 有体型筛选双表、`advance` `$精灵切换开关` 切队首、481/488 `_瞬移精灵槽位` 注入）及玩家版本／TID／SID 档案生效 |
| HW-08 | `SPEC-11` / `SPEC-12` / `SPEC-20` / `SPEC-26` | 判闪并发、两段各 30 秒、未知保护、校准阈值与实机录像开关 |
| HW-09 | `SPEC-14` / `SPEC-22` / `SPEC-23` / `SPEC-24` | 第 64 次闭眼交接、多目标取名、实测 Delay 与人工核对 ID |
| HW-10 | `SPEC-17` / `SPEC-19` | 原表还有晚候选时先逃跑再校正，耗尽按轮次结束，最后一场未闪可反查，无可达候选三轮熔断 |
| HW-11 | `SPEC-16` | QQ 官方 WSS 私聊、群聊 6 位码绑定与真实出闪带图推送 |
| HW-12 | `SPEC-15` / `SPEC-25` / `SPEC-27` / `SPEC-28` | Seed 回填、手动校正、ID 表交接、能力页稳定时序及三级扩框反查 |
| HW-13 | `SPEC-29` / `SPEC-30` | 快速按键后暂停或停止录制、归中、首尾裁剪与浮窗状态 |

---

## 9. 落地追踪总表

Rust 基线为 `d2cfe29`（Wave 1）、`d18dc06`（Wave 2），以及候选版 `c3d1ea8`、`8ced7c4` 的验收回归修复。下表链接分别指向生产分支、Rust 测试和前端测试。属性测试包括枚举输入、边界或操作序列的回归。仅覆盖部分行为时在落实状态中注明。实机编号对应第 8 节。

| 规格编号 | 优先级 | 审计编号 | 变更类型 | 核心摘要 | 源码锚点 | 落实状态 | 离线验证锚点 | 实机复测 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `SPEC-01` | P0 | `#1` / `TID-已有#1` | 修复 + 锁定 | 仅脚本起步与第 2 轮起跑测种脚本前做缩放检查（无 OCR 走几何双帧确认并复验）；直接捕获/校正禁查 | [`play`](../crates/bdsp_automation/src/hunt/round.rs#L298)、[托管](../crates/bdsp_automation/src/starter.rs#L404)、[自动 TID](../crates/bdsp_automation/src/tid.rs#L106)、[`recover_zoom`](../crates/bdsp_automation/src/ports.rs#L504) | 已落地 | 单元 [`spec01_preserves_capture_and_correction_views_until_a_seed_script`](../crates/bdsp_automation/src/hunt/tests/round.rs#L4)<br>回归 [`zoom_recovery_checks_geometry_without_ocr`](../crates/bdsp_automation/tests/spec06_video_fault.rs#L149)<br>属性 [`zoom_recovery_requires_distinct_frames_and_verifies_home`](../crates/bdsp_automation/tests/spec06_video_fault.rs#L154)<br>端到端回放 [`zoom_is_checked_only_before_starting_a_seed_script`](../crates/core_scenarios/tests/hunt.rs#L908)<br>端到端回放 [`tid_without_ocr_checks_zoom_before_both_seed_scripts`](../crates/core_scenarios/tests/tid.rs#L913) | HW-01 待实机 |
| `SPEC-02` | P0 | `HUNT-N01` | 修复 | 修正过场预留分支方向与 `reserve=0` 禁用，同步修正前端提示文案 | [`advance_plan`](../crates/bdsp_automation/src/hunt/timing.rs#L50) | 已落地 | 属性 [`spec02_and_05_split_at_reserve_and_keep_advancing_until_wait`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L45)<br>集成 [`spec02_zero_reserve_does_not_require_a_transition_template`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L58)<br>前端 [预留为 0 时只走普通过帧](../frontend/src/lib/hunt-spec.test.ts#L27)<br>前端 [先过帧逼近预留，再进过场](../frontend/src/lib/hunt-spec.test.ts#L31) | HW-02 待实机 |
| `SPEC-03` | P0 | `HUNT-N02` + 第25项 + 审查#1/#2 | 修复 | 过场配置显式选择与普通/过场编辑回写隔离；未勾提示；从首校起按冻结配置采 7/20 眨并对应线性/Timeline 撞闪、首校全域 `0..=1,000,000`、`pokemonNpc` 独立控数、20 眨回退全量与 7 眨不截断 | [过场槽与提示](../frontend/src/pages/Hunt.tsx#L21)、[`beginSeedEdit`](../frontend/src/store.ts#L555)、[`hunt_preflight_route`](../crates/bdsp_core_gateway/src/automation.rs#L694)、[`CorrectionKind::settings`](../crates/bdsp_automation/src/hunt/capture.rs#L30)、[`player_seed_anchor`](../crates/bdsp_actions/src/blink.rs#L399) | 已落地 | 前端 [快照、迟到进度与 Adv 隔离](../frontend/src/desktop/tauri.test.ts)<br>组合 [48 个合法流程与原版 12 组双段补偿](../crates/bdsp_automation/tests/spec_hunt_flow.rs)<br>差分 [时间线逐帧、双表重复查询与补偿](../crates/bdsp_rng/tests/spec03_25_blink.rs#L175)<br>属性 [`spec03_transition_uses_full_first_search_then_the_template_mode`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L104)<br>集成 [`reidentify_replays_7_20_and_inclusive_fallback`](../crates/bdsp_actions/tests/blink_replay.rs#L592)<br>端到端回放 [`transition_correction_waits_for_the_frozen_clock`](../crates/core_scenarios/tests/hunt.rs#L1628)<br>前端 [`通过 %s 编辑、取消并重开普通与过场配置`](../frontend/src/pages/hunt-review.test.ts#L571)<br>前端 [过场与续搜补齐与重复定位](../frontend/scripts/verify-hunt-script-fixes.mjs)<br>前端 [`样例仅提示版本独占和同步限制，缺过场配置仍能补齐`](../frontend/src/sample/preflight.test.ts#L44)<br>Edge [定点与取名的短等待、同帧和零延迟](../frontend/scripts/shots.mjs) | HW-03 待实机 |
| `SPEC-04` | P0 | `HUNT-N06` | 修复 | 逃跑后重置过场状态，切回正常配置和线性时钟再校正 | [`hunt`](../crates/bdsp_automation/src/hunt/round.rs#L343) | 已落地 | 属性 [`spec04_escape_restores_tracking_and_normal_template_before_second_transition`](../crates/bdsp_automation/src/hunt/tests/round.rs#L850) | HW-04 待实机 |
| `SPEC-05` | P0 | `HUNT-N03` + 审查#4 | 修复 | 多段逼近，过场后逐段关闭地下开关，超过重测阈值重开。最大等待覆盖搜索上限且满足过场预留时可留空。已选过帧入口最外层唯一固定十进制 `_目标帧数`，参数准入与动作类型检查在首键前完成，普通计算可能到执行时才报错。存档布局参数在冻结时注入 | [`advance_plan`](../crates/bdsp_automation/src/hunt/timing.rs#L50)、[`advance_and_plan`](../crates/bdsp_automation/src/hunt/timing.rs#L21)、[`hunt_checker`](../crates/bdsp_automation/src/preflight.rs#L218)、[`input_issue`](../crates/bdsp_automation/src/scripts.rs#L406)、[`uses_save_layout`](../crates/bdsp_automation/src/scripts.rs#L50)、[`active_save_layout`](../crates/bdsp_core_gateway/src/automation.rs#L613)、[赋值视图与副本替换](../crates/ecs_runtime/src/compile.rs)、[动作与操作数检查](../crates/ecs_runtime/src/compile/automation_types.rs) | 已落地 | 属性 [`spec02_and_05_split_at_reserve_and_keep_advancing_until_wait`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L45)、[`spec05_advance_clears_legacy_underground_variable_for_each_post_transition_segment`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L240)、[`spec05_readonly_inputs_have_one_entry_declaration`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L118)、[`spec05_post_transition_switch_never_recaptures_with_the_original_template`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L84)、[`selected_advance_requires_a_compiled_target_parameter`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L375)<br>属性 [固定整数、声明层级、原式副作用、计数器、调用和数组访问](../crates/ecs_runtime/tests/script.rs)、[分槽类型和三份过帧脚本](../crates/bdsp_automation/tests/preflight_and_scripts.rs)、[`spec05_bundled_scripts_match_the_frozen_execution_baseline`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L1273)<br>网关 [`invalid_selected_advance_is_rejected_before_any_button`](../crates/core_scenarios/tests/hunt.rs#L30)、[`missing_advance_requires_wait_covering_the_whole_search`](../crates/core_scenarios/tests/hunt.rs#L53)、[`spec02_empty_slot_covers_wait_and_the_transition_boundary_before_any_input`](../crates/core_scenarios/tests/hunt.rs#L90)、[`spec05_preflight_and_start_agree_with_zero_reports`](../crates/core_scenarios/tests/advance_parameters.rs#L93)、[`spec05_one_based_duration_tables_are_checked_before_the_seed_key`](../crates/core_scenarios/tests/advance_parameters.rs#L842)、[`spec05_and_09_condition_error_stops_before_the_switch_key`](../crates/core_scenarios/tests/advance_parameters.rs#L40)<br>实发 [X56 原位拒绝、声明前移与 37 ms 按键](../crates/core_scenarios/tests/advance_parameters.rs)、[`spec05_post_transition_resets_signed_underground_before_the_first_advance_press`](../crates/core_scenarios/tests/hunt.rs#L2100)，见[兼容边界](DEFECT_REGISTER.md#x56-自定义过帧脚本的兼容边界)<br>前端 [`%s 预检关联本次请求，脚本内容不改变回执`](../frontend/src/sample/preflight.test.ts#L123) | HW-04 待实机 |
| `SPEC-06` | P0 | `HUNT-N04` / `TID-N06` | 修复 + 升级 | 视频硬故障（含首帧后持续 5 秒无新帧超时）立即拦截（0 游戏按键）→ 归中 → 末帧仅 OCR 确认放大时双按 HOME 退出缩放，再单按 HOME 回桌面，否则单按 HOME 回桌面 → 精准报错与通知。准备阶段第 0 轮同步回传 HOME 警告及归中结果 | [`hard_fault_at`](../crates/video_hub/src/hub.rs#L56)、[`check`](../crates/bdsp_automation/src/ports.rs#L425)、[缓存帧保护](../crates/bdsp_actions/src/zoom.rs#L164) | 已落地 | 录像断流、取消与换代 [`spec06_recording_loss_hands_the_neutral_controller_to_home_before_stopping`](../crates/core_scenarios/tests/hunt.rs#L2199)<br>属性 [`running_frame_fault_has_an_inclusive_five_second_boundary`](../crates/video_hub/src/hub.rs#L1646)<br>回归 [`sustained_no_frames_without_ocr_sends_one_home`](../crates/bdsp_automation/tests/spec06_video_fault.rs#L234)<br>回归 [`sustained_no_frames_without_ocr_confirmation_sends_one_home`](../crates/bdsp_automation/tests/spec06_video_fault.rs#L239)<br>回归 [`sustained_no_frames_with_ocr_confirmation_sends_three_homes`](../crates/bdsp_automation/tests/spec06_video_fault.rs#L244)<br>属性 [`cached_zoom_detection_selects_home_sequence_and_timing`](../crates/bdsp_actions/tests/spec06_zoom_fault.rs#L52)<br>端到端回放 [`video_fault_parks_controller_and_notifies_during_preparation_and_wait`](../crates/core_scenarios/tests/hunt.rs#L1443)<br>端到端回放 [`starter_countdown_blocks_buttons_after_sustained_video_outage`](../crates/core_scenarios/tests/starter.rs#L50)<br>回放 [TID 第 0 轮断流与归中失败](../crates/core_scenarios/tests/tid.rs)<br>端到端回放 [`tid_countdown_blocks_naming_after_sustained_video_outage`](../crates/core_scenarios/tests/tid.rs#L995)<br>前端 [即使没收到启动事件，设备故障仍可见](../frontend/src/lib/capture-spec.test.ts#L111)<br>[清理预览并保留末帧](../crates/bdsp_core_gateway/src/devices/retention_tests.rs) | HW-05 待实机 |
| `SPEC-07` | P0 | `HUNT-N05` | 修复 | 展示列预建后按最新单调时钟核对过期行、刚入等待窗口的跳帧与原锁。慢筛跨拍或首键迟到时同批顺延，等于触发帧仍按脚本规则处理 | [`lock_search`](../crates/bdsp_automation/src/hunt/search/mod.rs#L339)、[`hunt`](../crates/bdsp_automation/src/hunt/round.rs#L343)、[`hit`](../crates/bdsp_automation/src/hunt/timing.rs#L135) | 已落地 | 固定反例 [`spec07_missed_first_input_advances_within_the_same_window`](../crates/bdsp_automation/src/hunt/tests/search.rs#L4)<br>属性 [`spec07_trigger_boundaries_and_repeated_misses_use_one_batch`](../crates/bdsp_automation/src/hunt/tests/search.rs#L9)<br>回归 [首锁跨拍、重复行接替、托管微秒、展示外补行与末段顺延](../crates/bdsp_automation/src/hunt/tests/search_clock.rs)<br>持续走表回放 [同步单表和双表](../crates/core_scenarios/tests/hunt.rs)、[150 万帧](../crates/core_scenarios/tests/hunt.rs#L748)、[500 万帧](../crates/core_scenarios/tests/hunt.rs#L753)<br>属性 [`spec03_dense_timeline_preserves_every_reachable_row_and_the_earliest_lock`](../crates/bdsp_automation/src/hunt/tests/search_clock.rs#L971)<br>属性 [`spec03_and_07_timeline_hit_waits_for_the_actual_event_and_skips_overdue_targets`](../crates/bdsp_automation/src/hunt/tests/search_clock.rs#L1106)<br>Edge [定点与取名的短等待、同帧和零延迟](../frontend/scripts/shots.mjs) | HW-03 待实机 |
| `SPEC-08` | P0 | `#2` / `STARTER-N01` | 修复 | 御三家托管交接起点修正为 `Adv=1`，入口计入关菜单 RNG，固定节拍按微秒累计，严格按 `19.190 s` 校验准备余量 | [托管窗口计算](../crates/bdsp_automation/src/starter.rs#L325)、[`capture_with_guard`](../crates/bdsp_automation/src/hunt/capture.rs#L71) | 已落地 | 对话观察线程创建失败 [`spec_lock_starter_observer_failure_returns_the_neutral_lease_before_stop`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L731)<br>属性 [托管入口与归档双倒计时](../crates/bdsp_automation/src/starter.rs#L1169)、[迟到微秒边界](../crates/bdsp_automation/src/starter.rs#L1412)<br>属性 [`reachable_requires_correct_parity_and_strict_preparation_window`](../crates/bdsp_automation/tests/spec08_starter.rs#L54)<br>端到端回放 [`managed_starter_selects_at_target_minus_delay`](../crates/core_scenarios/tests/starter.rs#L730)<br>端到端回放 [`managed_starter_skips_when_countdown_is_over_150_ms_late`](../crates/core_scenarios/tests/starter.rs#L748) | HW-06 待实机 |
| `SPEC-09` | P0 | `#3` + 审查#3 | 修复 | 六槽复用，同步且收窄体型才查另一表。换队首开关至少一条最外层固定整数，成功后才翻转。同步游走 481/488 按队首注入唯一最外层瞬移槽。换轮按冻结能力筛选，首轮 Delay 估算按物种和模式隔离 | [`has_body_filters`](../crates/bdsp_automation/src/preflight.rs#L28)、[`missing_advance_input`](../crates/bdsp_automation/src/scripts.rs#L180)、[`teleport_issue`](../crates/bdsp_automation/src/scripts.rs#L188)、[`search_result`](../crates/bdsp_automation/src/hunt/search/reachability.rs#L62)、[`advance`](../crates/bdsp_automation/src/hunt/timing.rs#L106)、[`hit`](../crates/bdsp_automation/src/hunt/timing.rs#L135)、[`freeze_hunt_scripts`](../crates/bdsp_core_gateway/src/automation.rs#L642)、[前端全范围清理](../frontend/src/lib/target.ts) | 已落地 | 集成 [`spec09_six_slots_support_both_sync_start_modes`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L76)<br>集成 [`spec09_preflight_checks_only_the_parameters_each_sync_mode_uses`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L226)<br>属性 [`spec09_full_size_range_never_enables_body_filter_or_lead_switch`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L269)<br>属性 [`spec09_switch_commits_only_on_success_and_does_not_leak`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L509)<br>属性 [`spec09_only_sync_roamers_override_teleport_slot_for_each_lead`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L1106)<br>属性 [`spec09_only_body_filters_search_the_other_lead`](../crates/bdsp_automation/src/hunt/tests/search.rs#L456)<br>属性 [`spec09_prepare_search_searches_other_lead_iff_size_range_is_narrowed`](../crates/bdsp_automation/src/hunt/tests/search.rs#L517)<br>回放 [空槽保留当前队首可达候选，仅另一表可达时提示换队首](../crates/core_scenarios/tests/hunt.rs)<br>端到端回放 [`spec09_both_sync_modes_use_the_bundled_six_slots`](../crates/core_scenarios/tests/hunt.rs#L543)<br>前端 [全范围身高/体重规范化](../frontend/src/lib/hunt-spec.test.ts#L115)<br>前端 [`预检与重开 $mode / 旧槽 $legacy`](../frontend/src/pages/hunt-review.test.ts#L696)<br>网关 [显式列表优先于旧托管表](../crates/bdsp_core_gateway/tests/hunt_transactions.rs#L681)<br>前端 [`首轮摘要前按物种保留 Delay 估算 %i`](../frontend/src/pages/hunt-review.test.ts#L321)<br>预览 [同轮号两模式独立划除、清轮次保留样本](../frontend/src/lib/workspace-controls.test.ts)<br>网关 [`spec09_new_body_filter_reuses_only_the_frozen_scripts_executable_paths`](../crates/core_scenarios/tests/hunt.rs#L264)、[`spec05_advance_declaration_is_required_independently_of_active_switches`](../crates/core_scenarios/tests/hunt.rs#L151)、[条件声明、开关与瞬移预检](../crates/core_scenarios/tests/advance_parameters.rs)<br>属性 [`spec09_inactive_inputs_do_not_block_unrelated_modes`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L169)、[`spec05_and_09_every_entry_switch_write_matches_the_actual_lead`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L306)、[`spec09_called_guard_cannot_commit_a_skipped_lead_switch`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L1176)、[`spec09_condition_error_cannot_commit_the_lead`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L268) | HW-07 待实机 |
| `SPEC-10` | P1 | `#5` | 修复 | 过场校正连败 2 次直接进下一轮重跑测种脚本，普通校正保留原地补救重测，补救成功按新时钟重新判断 20 眨校正 | [`relocate`](../crates/bdsp_automation/src/hunt/capture.rs#L211)、[`hunt`](../crates/bdsp_automation/src/hunt/round.rs#L343)、[`reseed`](../crates/bdsp_automation/src/hunt/capture.rs#L274) | 已落地 | 前端 [校正范围、次数与旧档失焦](../frontend/src/pages/hunt-review.test.ts)、[实际保存与取消](../frontend/scripts/verify-hunt-draft.mjs)<br>属性 [`spec10_transition_failure_restarts_while_normal_failure_recaptures_in_place`](../crates/bdsp_automation/src/hunt/tests/round.rs#L558)<br>回放 [同 Seed 补救后重新校正、到点触发、取消与换代](../crates/core_scenarios/tests/hunt.rs) | HW-04 待实机 |
| `SPEC-11` | P1 | `#7` | 修复 | 判闪监看与撞闪/选球并发启动（游走按进战信号），普通定点按脚本结束起 30 s 等首段、按首段识别起 30 s 等第二段（跨脚本结束不重置） | [`measure_shiny`](../crates/bdsp_automation/src/hunt/judgment.rs#L185)、[`with_judgment`](../crates/bdsp_automation/src/hunt/judgment.rs#L24)、[`next_with_deadline`](../crates/bdsp_actions/src/timing.rs#L249)、[托管并发](../crates/bdsp_automation/src/starter.rs#L867)、[游走进战信号](../crates/bdsp_automation/src/scripts.rs#L218) | 已落地 | 属性 [`spec11_observer_reads_during_the_hit_and_is_reaped_on_error`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L84)<br>回放 [两段截止前后推理、判闪后的脚本输入和归中](../crates/bdsp_automation/src/hunt/tests/judgment.rs)<br>端到端回放 [`managed_starter_rejects_one_stopped_frame_with_delayed_ocr`](../crates/core_scenarios/tests/starter.rs#L759) | HW-08 待实机 |
| `SPEC-12` | P1 | `#8` + 审查#6 | 修复 | 目标为御三家时无论是否托管均用御三家判闪词；「未知」强制停机保护；关闭判闪或识别失败时轮次历史记 `unknown`（「未判定／待人工核对」），仅明确未闪才记 `notShiny` | [`judge_shiny`](../crates/bdsp_automation/src/hunt/judgment.rs#L110)、[`on_event`](../crates/bdsp_core_gateway/src/automation.rs#L1492)、[历史文案](../frontend/src/ui/run.tsx#L216) | 已落地 | 属性 [`spec12_and_20_preserve_unknown_and_hold_capture_only_for_enabled_shiny`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L515)<br>端到端回放 [`disabled_judgment_records_unknown_with_each_round_policy`](../crates/core_scenarios/tests/hunt.rs#L583)<br>前端 [`历史结果 $threshold 秒 / 识别成功 $recognized → $outcome`](../frontend/src/pages/hunt-review.test.ts#L747) | HW-08 待实机 |
| `SPEC-13` | P1 | `TID-已有#2` | 修复 | 自动 TID 捕获/求解失败服从轮次策略重开，移除隐藏 `captureRetries=0` 停机 | [自动 TID 重开](../crates/bdsp_automation/src/tid.rs#L166) | 已落地 | 属性 [`capture_and_solver_failures_follow_round_policy`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L719)<br>集成 [`capture_timeout_with_zero_legacy_retries_restarts_counted_round`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L669) | HW-01 待实机 |
| `SPEC-14` | 基线 | `TID-N01` | 保留主线 | 以第 64 眨测量点作 `Adv=0` 起点，补跨 Adv 求解耗时迟到回归 | [测量时钟](../crates/bdsp_automation/src/tid.rs#L423)、[首键迟到检查](../crates/bdsp_automation/src/tid.rs#L602) | 保留主线，扩充边界回归 | 前端 [取名倒计时迟激活与跨日到达时刻](../frontend/src/pages/tid-start.test.ts)<br>属性 [桌面视频时钟原点、取名首键微秒边界与求解迟到](../crates/bdsp_automation/tests/spec_tid_flow.rs#L829)<br>端到端回放 [`naming_trigger_and_both_first_report_gates_reject_late_work`](../crates/core_scenarios/tests/tid.rs#L801)<br>回放 [取名同名表达式的触发帧、按键与归中](../crates/core_scenarios/tests/tid.rs)<br>Edge [定点与取名的短等待、同帧、零延迟及各自图例](../frontend/scripts/shots.mjs) | HW-09 待实机 |
| `SPEC-15` | P1 | `PROBE-N01` / `PROBE-N02` / 审查#5/#8 | 修复 + 升级 | 先保存再试测；全入口统一回填「最近成功 Seed」；眼睛匹配阈值统一 `[0, 1]` 且逐帧沿用主角 `0.01`/小卡比兽 `0.40` 下界；全入口统一校验模板与识别框/画面尺寸（发键前拦截）；`timeDelay` 统一非负有限秒数 | [编辑器范围与延迟校验](../frontend/src/ui/SeedConfigEditor.tsx#L167)、[延迟校验工具](../frontend/src/lib/seedConfig.ts#L2)、[保存校验](../crates/bdsp_config_store/src/seed_config.rs#L386)、[试测与手动采集校验](../crates/bdsp_core_gateway/src/capture.rs#L267)、[自动模板尺寸预检](../crates/bdsp_automation/src/preflight.rs#L610)、[逐帧闭眼判定](../crates/bdsp_rng/src/blink.rs#L27) | 已落地 | 集成 [`probe_rejects_missing_config_or_unsaved_changes_before_looking_for_video`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L159)<br>属性 [`seed_eye_threshold_accepts_the_same_range_in_every_start_path`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L488)<br>集成 [`manual_capture_and_probe_validate_both_template_edges_before_any_input`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L707)<br>集成 [`template_must_fit_in_the_search_region_and_video`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L422)<br>属性 [`seed_delay_only_saves_nonnegative_finite_seconds`](../crates/bdsp_config_store/tests/migration.rs#L397)<br>前端 [`时间延迟 %s 的输入约束与预览保存一致`](../frontend/src/pages/hunt-review.test.ts#L770)<br>[快照释放与迟到回执](../frontend/src/ui/framing-lease.test.ts)<br>前端 [TID 单项与多项预检尺寸提示](../frontend/src/pages/tid-start.test.ts)、[定点尺寸提示、试测切页、托管和普通配置隔离](../frontend/src/pages/hunt-review.test.ts)<br>网关 [连续停止、试测来源、模板尺寸、补齐、重拍与重连](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)、[重复保活告警与快照](../crates/bdsp_core_gateway/src/events.rs)<br>回放 [睁眼新帧与重复闭眼、单双眨区分](../crates/bdsp_actions/tests/blink_replay.rs)<br>Edge [延后显示的眼睛画布与搜图标签、视角中心和源像素微调](../frontend/scripts/shots.mjs) | HW-12 待实机 |
| `SPEC-16` | P1 | `TOOL-N01` | 修复 | 桌面端补齐 QQ 私聊/群聊 6 位验证码绑定，兼容旧版下划线字段配置 | [绑定状态](../crates/notifier/src/qq_binding.rs#L129)、[网关绑定](../crates/bdsp_core_gateway/src/notifications.rs#L208)、[旧配置](../crates/notifier/src/qq_settings.rs#L6) | 已落地 | 属性 [`only_a_current_whole_code_for_the_right_target_completes_binding`](../crates/notifier/src/qq_binding.rs#L213)<br>集成 [`matched_code_auto_saves_once_and_refreshes_all_recipients`](../crates/bdsp_core_gateway/tests/spec16_qq_binding.rs#L332)<br>集成 [`cancellation_rejects_stale_bindings_on_each_transition`](../crates/bdsp_core_gateway/tests/spec16_qq_binding.rs#L430)<br>集成 [`legacy_recipient_fields_survive_loading`](../crates/bdsp_core_gateway/tests/spec16_qq_binding.rs#L285)<br>前端 [重新打开面板显示已落盘接收方](../frontend/src/lib/qq.test.ts#L22)<br>前端 [只显示网关当前有效的六位码](../frontend/src/lib/qq.test.ts#L51)<br>前端 [`样例不会伪造 %s 绑定码或绑定结果`](../frontend/src/lib/hunt-notify.test.ts#L127)<br>回放 [反查通知请求与回环端口探测隔离](../crates/core_scenarios/tests/hunt/qq.rs) | HW-11 待实机 |
| `SPEC-17` | P2 | `#4` | 修复 | 按搜索时可达数统计，连续三轮同 Seed 均无可达候选时熔断。已锁定后因末段时序错过不计为空轮 | [`HuntGuard::searched`](../crates/bdsp_automation/src/hunt/round.rs#L234)、[`search_result`](../crates/bdsp_automation/src/hunt/search/reachability.rs#L62) | 已落地 | 属性 [`spec21_and_17_count_the_inclusive_large_window_before_applying_the_table_limit`](../crates/bdsp_automation/src/hunt/tests/search.rs#L275)<br>属性 [`spec17_three_same_seed_rounds_stop_when_filtered_rows_are_all_unreachable`](../crates/bdsp_automation/src/hunt/tests/round.rs#L748)<br>端到端回放 [同 Seed 三轮无候选与连续四轮锁定后错过、余 2 或 3 帧实发对照](../crates/core_scenarios/tests/hunt.rs) | HW-10 待实机 |
| `SPEC-18` | P2 | `#6` / `SEED-N02` | 修复 | 自动定点 20 眨与自动 TID 64 眨保活失败（含眨次与底层错误）完整透传网关、时间线与运行日志 | [保活触发与告警](../crates/bdsp_actions/src/blink.rs#L290)、[`blink_lease`](../crates/bdsp_automation/src/hunt/capture.rs#L134)、[TID 保活上报](../crates/bdsp_automation/src/tid.rs#L357)、[`capture_keepalive_warning`](../crates/bdsp_core_gateway/src/capture.rs#L619)、[保活接管与取消分流](../crates/bdsp_automation/src/ports.rs) | 已落地 | 属性 [`keepalive_failures_are_warnings_at_every_scheduled_blink`](../crates/bdsp_actions/tests/spec18_23_blink.rs#L328)<br>回归 [`tenth_blink_write_failure_is_reported_before_device_loss`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L575)<br>属性 [`every_scheduled_tid_keepalive_reports_failure_and_final_blink_sends_no_keepalive`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L581)<br>集成 [`keepalive_lease_and_write_errors_are_visible_in_manual_and_probe`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L802)<br>故障注入 [TID 接管归中、占锁与取消换代](../crates/bdsp_automation/tests/spec_tid_flow.rs)、[定点接管后取消](../crates/bdsp_automation/src/hunt/tests/round.rs) | HW-03 待实机 |
| `SPEC-19` | P2 | `#9` | 修复 | 原表仍有晚候选时先逃跑再校正，随后按实际触发帧继续或收尾。未逃跑时按反查槽决定是否捕捉反查 | [`hunt`](../crates/bdsp_automation/src/hunt/round.rs#L343)、[反查槽预检](../crates/bdsp_automation/src/preflight.rs#L408) | 已落地 | 固定反例 [`spec19_only_runs_reverse_ocr_when_escape_is_unavailable_and_slot_exists`](../crates/bdsp_automation/src/hunt/tests/round.rs#L1409)<br>前端 [逃跑槽补齐和取消](../frontend/scripts/verify-hunt-script-fixes.mjs)<br>回放 [`spec19_and_21_replay_escape_then_relock_or_reverse_in_the_last_battle`](../crates/bdsp_automation/src/hunt/tests/round.rs#L1058)<br>端到端回放 [反查保护与筛选冻结](../crates/core_scenarios/tests/hunt.rs#L1229)<br>[实测与锁定同帧、偏移、复制和 CSV 回放](../crates/core_scenarios/tests/hunt.rs)、[证据跨页定位与选择](../frontend/scripts/verify-records-logs.mjs)<br>回放 [反查通知请求与回环端口探测隔离](../crates/core_scenarios/tests/hunt/qq.rs) | HW-10 待实机 |
| `SPEC-20` | P2 | `#10` | 新规格重构 | 移除录像脚本槽，改为定点/御三家统一「出闪自动录像」开关 + 内建 `Capture 5000` | [`HuntConfig`](../crates/bdsp_config_store/src/configs/schema.rs#L315)、[`record_shiny`](../crates/bdsp_automation/src/hunt/judgment.rs#L171)、[旧槽过滤](../crates/bdsp_core_gateway/src/script.rs#L834) | 已落地 | 录像断流、取消与换代 [`spec06_recording_loss_hands_the_neutral_controller_to_home_before_stopping`](../crates/core_scenarios/tests/hunt.rs#L2199)<br>属性 [`spec12_and_20_preserve_unknown_and_hold_capture_only_for_enabled_shiny`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L515)<br>集成 [`spec20_ignores_the_legacy_record_asset`](../crates/bdsp_automation/tests/spec_hunt_flow.rs#L14)<br>前端 [忽略旧录像脚本槽](../frontend/src/lib/hunt-spec.test.ts#L90)<br>前端 [两种模式共用录像开关](../frontend/src/lib/hunt-spec.test.ts#L99) | HW-08 待实机 |
| `SPEC-21` | P2 | `HUNT-N07` | 修复 | 同 Seed、同条件复用 `[0, N]` 完整候选表，校正只更新当前帧和时钟，界面最多展示 20 万行。普通与托管预检逐组检查，命中序号不受展示数量限制 | [`prepare_search`](../crates/bdsp_automation/src/hunt/search/mod.rs#L153)、[`search_result`](../crates/bdsp_automation/src/hunt/search/reachability.rs#L62)、[跨轮视图](../crates/bdsp_ledger/src/rows.rs#L196) | 已落地 | 回放 [超过 20 组的锁定及历史回读](../crates/core_scenarios/tests/hunt.rs)<br>固定反例 [`spec21_correction_entry_keeps_the_seed_bounds_when_candidates_are_past`](../crates/bdsp_automation/src/hunt/tests/search.rs#L172)<br>回放 [`spec19_and_21_replay_escape_then_relock_or_reverse_in_the_last_battle`](../crates/bdsp_automation/src/hunt/tests/round.rs#L1058)<br>属性 [`spec21_reaches_unfiltered_candidates_at_the_end_of_a_large_window`](../crates/bdsp_automation/src/hunt/tests/search.rs#L211)、[`spec09_and_21_publish_both_tables_from_seed_zero_with_distinct_rows_and_slots`](../crates/bdsp_automation/src/hunt/tests/search.rs#L694)<br>前端 [从 Seed 第 0 帧起算](../frontend/src/pages/hunt-review.test.ts#L655)<br>前端 [47 种原版定点预设的保底 V 数](../frontend/src/lib/hunt-spec.test.ts)<br>个性筛选 [编号优先与旧译名枚举](../crates/bdsp_automation/src/hunt/tests/search.rs)、[页面与静态表同一条件下的锁帧及按键](../crates/core_scenarios/tests/hunt.rs)<br>属性 [六项能力值上下界](../crates/bdsp_automation/tests/spec_hunt_flow.rs)、[测种前拒绝与既有配置保护](../crates/core_scenarios/tests/hunt.rs)、[`spec21_invalid_filter_fields_cannot_replace_a_hunt_or_static_preset`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs#L1565)、[名称与编号在编辑器中的回显](../frontend/src/pages/hunt-review.test.ts)<br>网关 [保底位置重复超过旧缓存容量时的体型和筛选](../crates/core_scenarios/tests/hunt.rs) | HW-02 待实机 |
| `SPEC-22` | P2 | `TID-N02` | 保留 + 修复 | 保留多目标池选最早可达目标。稀疏表填满首块且已锁定后结束搜索，未命中仍查至末帧。移除后台预检 `999,999` 硬截断对齐前端与原版。拒绝残缺草稿和磁盘位置数组，启动经接管及线程准入、复核原件后才提交 | [TID 搜索范围与目标池](../crates/bdsp_automation/src/tid.rs#L66)、[`tid_from_request`](../crates/bdsp_config_store/src/configs/store.rs#L332)、[预检上限](../crates/bdsp_automation/src/preflight.rs#L508) | 已落地 | 回放 [稀疏表命中、取消、视频换代](../crates/bdsp_automation/tests/spec_tid_flow.rs)<br>属性 [`range_bounds_and_large_scan_reach_final_candidate`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L789)<br>集成 [`earliest_pool_match_must_have_nonnegative_trigger`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L823)<br>前端 [自动 TID 保留十亿帧搜索上限](../frontend/src/pages/wave3-tools.test.ts)<br>前端 [启动仅一次提交、稀疏表定位与跨轮隔离](../frontend/src/pages/tid-start.test.ts)<br>回放 [`tid_start_commits_only_after_takeover_and_worker_admission`](../crates/core_scenarios/tests/tid.rs#L614)<br>网关 [损坏原件与可读旧文件](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)<br>网关 [拒绝残缺 TID 草稿](../crates/bdsp_core_gateway/tests/hunt_transactions.rs#L101) | HW-09 待实机 |
| `SPEC-23` | P2 | `TID-N03` | 修复 | 小卡比兽 64 眨无双眨眼，第 64 次闭眼立即结束采样并求解 | [末眨交接](../crates/bdsp_actions/src/blink.rs#L385) | 已落地 | 集成 [`munchlax_64_stops_on_the_last_closed_frame_and_hands_off_adv_zero`](../crates/bdsp_actions/tests/spec18_23_blink.rs#L344)<br>集成 [`munchlax_64_and_counter_match_golden`](../crates/bdsp_actions/tests/blink_replay.rs#L536)<br>回放 [相同睁眼跨冷却时的 64 次闭眼、Seed 与 Adv 0](../crates/bdsp_actions/tests/blink_replay.rs) | HW-09 待实机 |
| `SPEC-24` | P2 | `TID-N04` | 清理废案 | 彻底移除自动 TID 可选屏幕 OCR 核对/反查延迟代码与 UI | [取名收尾](../crates/bdsp_automation/src/tid.rs#L649)、[旧 OCR 区域](../crates/bdsp_core_gateway/src/ocr.rs#L195) | 已落地 | 集成 [`tid_ignores_legacy_ocr_fields_and_other_desktop_configs_roundtrip`](../crates/bdsp_config_store/tests/migration.rs#L828)<br>集成 [`display_tid_is_hidden_and_rejected_even_when_legacy_data_contains_it`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L122)<br>回放 [取名结果人工核对与自定义脚本文字识别分开检查](../crates/core_scenarios/tests/ocr_readiness.rs)<br>端到端回放 [`default_naming_keeps_the_scene_without_ocr`](../crates/core_scenarios/tests/tid.rs#L837)<br>前端 [自动 TID 和 OCR 页移除屏幕 TID 核对](../frontend/src/pages/wave3-tools.test.ts)<br>前端 [`历史轮次 %s 仅在完成取名时提示人工核对`](../frontend/src/pages/wave3-tools.test.ts#L486) | HW-09 待实机 |
| `SPEC-25` | P2 | `SEED-N01` / `SEED-N03` | 保留 + 修复 | 保留手动 `0..1,000,000` 与 20 眨 Timeline；线性实时走表周期统一为 `1.018 s` | [线性节拍](../crates/bdsp_actions/src/blink.rs#L365)、[`start_capture`](../crates/bdsp_core_gateway/src/capture.rs#L242) | 已落地 | 差分 [固定 NPC 的 7 眨位置与末眨状态](../crates/bdsp_rng/tests/spec03_25_blink.rs)<br>集成 [`twenty_blink_correction_searches_through_one_million_and_starts_timeline`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L1074)<br>集成 [`probe_and_manual_seed_capture_share_recent_success_and_use_saved_parameters`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L1017)<br>前端 [回填 Seed 时保留手动走表锚点](../frontend/src/lib/capture-spec.test.ts#L74) | HW-12 待实机 |
| `SPEC-26` | P2 | `TOOL-N02` | 修复 | 手动判闪校准补齐 `× 1.2` 建议阈值、按物种默认关键词（允许手动切换）及按「御三家全自动」开关一键写回当前任务实际读取的阈值字段 | [`applyCalibration`](../frontend/src/pages/Tools.tsx#L447)、[`calibrate_ocr`](../crates/bdsp_core_gateway/src/ocr.rs#L542)、[`StoreRoundConfigProvider::freeze`](../crates/bdsp_automation/src/hunt/provider.rs#L55) | 已落地 | 属性 [`calibration_suggests_one_point_two_times_the_measured_interval_in_either_mode`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L178)<br>前端 [`按物种 %i 默认选模式且允许手动反选`](../frontend/src/pages/wave3-tools.test.ts#L247)<br>前端 [OCR 切页保留草稿、保存和放弃](../frontend/scripts/verify-hunt-draft.mjs)<br>前端 [应用时并发保存和关键词隔离](../frontend/src/pages/wave3-tools.test.ts)<br>网关 [校准秒数单字段事务](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)<br>端到端回放 [`custom_starter_task_judges_using_the_applied_calibration_threshold`](../crates/core_scenarios/tests/spec26_calibration.rs#L134)<br>端到端回放 [`managed_starter_freezes_the_applied_threshold_on_launch`](../crates/core_scenarios/tests/spec26_calibration.rs#L18) | HW-08 待实机 |
| `SPEC-27` | P2 | `TOOL-N03` + 自动反查 OCR | 修复 | 个性全图兜底；能力页 `0%/+12%/+24%` 外层三级扩框重查；统一 `1.0 s` / `RIGHT 200 ms + 2.0 s`；手动支持部分框选并同源复用 | [OCR 反查外循环](../crates/bdsp_actions/src/ocr_panels.rs#L262)、[`test_ocr_summary`](../crates/bdsp_core_gateway/src/ocr.rs#L382) | 已落地 | 属性 [`spec27_reverse_rechecks_all_three_crops_when_valid_digits_match_nothing`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L401)<br>属性 [`partial_stats_test_every_subset_without_requiring_six_boxes`](../crates/bdsp_actions/tests/spec27_ocr_panels.rs#L298)<br>属性 [`standard_lease_timing_rejects_frames_taken_before_each_deadline`](../crates/bdsp_actions/tests/spec27_ocr_panels.rs#L386)<br>集成 [`test_all_with_only_hp_waits_for_the_stable_stats_and_expands_the_box`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L340)<br>集成 [`note_crop_missing_characteristic_uses_full_frame_without_overwriting_nature`](../crates/bdsp_actions/tests/spec27_ocr_panels.rs#L50)<br>前端 [`仅按已保存区域决定测试与翻页 $ids / $controller`](../frontend/src/pages/wave3-tools.test.ts#L212)、[画布引用交接](../frontend/src/pages/frame-lease.test.ts) | HW-12 待实机 |
| `SPEC-28` | 基线 | `TOOL-N04` | 保留主线 | 独立 ID 表维持简洁布局 | [ID 表页面](../frontend/src/pages/TidIdTable.tsx)、[`generate_tid`](../crates/bdsp_core_gateway/src/data/tid.rs#L147) | 已落地 | 网关 [`manual_tid_only_reports_arrival_with_a_measurement`](../crates/bdsp_core_gateway/src/data/tid.rs#L469)<br>单元 [`tid_checkpoint_preserves_id_sequence_and_anchor_timing`](../crates/bdsp_core_gateway/src/data/tid.rs#L405)<br>前端 [独立 ID 表按目标池、Seed 和测量时刻隔离结果及取消回执](../frontend/src/pages/wave3-tools.test.ts) | HW-12 待实机 |
| `SPEC-29` | P2 | `ECS-N01` | 修复 | 录制暂停/停止先排空事件队列，再补写抬起并立即向 Switch 发归中松键 | [排空与归中](../crates/bdsp_core_gateway/src/script.rs#L667) | 已落地 | Edge [切换场景前录制准入与切换后清理](../frontend/scripts/shots.mjs)<br>回放 [八方向录制和串口](../crates/core_scenarios/tests/script.rs)、[组合、部分抬起和暂停](../crates/bdsp_actions/tests/script_bridge.rs)<br>网关 [预留间隙与录制交接](../crates/bdsp_core_gateway/tests/spec29_recording.rs)<br>属性 [`ending_recording_preserves_written_edges_and_trims_idle_waits`](../crates/bdsp_core_gateway/tests/spec29_recording.rs#L178)<br>属性 [`recording_finish_releases_every_held_control`](../crates/ecs_runtime/tests/script.rs#L1032) | HW-13 待实机 |
| `SPEC-30` | P3 | `ECS-N02` / `ECS-AMIIBO` / 审查#7 | 修复 + 清理 | 录制裁剪首尾空等 `WAIT`；彻底清理 Amiibo 功能（语句显式报错）；无关损坏 `.IL` 隔离仅在被引用时编译报错；暂不做 `_参数` 表单与页内虚拟按钮 | [裁剪录制](../crates/ecs_runtime/src/recorder.rs#L64)、[损坏标签隔离](../crates/ecs_assets/src/repository.rs#L439)、[`compile_bundle`](../crates/ecs_runtime/src/compile.rs#L672)、[`unsupported_amiibo`](../crates/ecs_runtime/src/compile.rs#L804) | 已落地 | 回归 [导入库时长、参数遮蔽与暂停热改隔离](../crates/ecs_runtime/tests/script.rs)<br>属性 [`recording_idle_does_not_change_exports`](../crates/ecs_runtime/tests/script.rs#L981)<br>属性 [`removed_amiibo_command_reports_unsupported_at_source`](../crates/ecs_runtime/tests/script.rs#L1061)<br>回放 [自动脚本的文字标签在启动前检查，手动脚本按需识别](../crates/core_scenarios/tests/ocr_readiness.rs)<br>集成 [`damaged_labels_only_block_scripts_that_reference_them`](../crates/ecs_runtime/tests/script.rs#L654)<br>前端 [Tauri 录制入口提交开窗意图并显示宿主回执](../frontend/src/lib/virtual-pad.test.ts#L123) | HW-13 待实机 |
| `SPEC-31` | P1 | 审查#9 | 定案对齐 | 仅撞闪入口校验每处固定 `_闪帧`，首处决定等待。`6 <= remaining < declared_flash` 时入口全文缩短至 `remaining - 1` 并立即执行，成功后虚拟补 1 帧。区分缺省、显式零和错过 | [`compile_for_slot`](../crates/bdsp_automation/src/scripts.rs#L93)、[`execute`](../crates/bdsp_automation/src/scripts.rs#L231)、[`final_timing`](../crates/bdsp_automation/src/hunt/timing.rs#L88)、[`hit`](../crates/bdsp_automation/src/hunt/timing.rs#L135) | 已落地 | 回放 [`spec31_adjusts_flash_in_the_entry_function_before_home`](../crates/core_scenarios/tests/advance_parameters.rs#L519)、[`spec31_darkrai_adjusts_once_on_the_measured_timeline`](../crates/core_scenarios/tests/hunt.rs#L1720)、[`spec31_only_the_hit_slot_interprets_the_flash_header`](../crates/core_scenarios/tests/advance_parameters.rs#L645)<br>属性 [`spec31_prepare_keeps_the_original_event_phase_and_one_compensation`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L967)、[`spec31_original_final_adjust_and_fixed_wait_boundaries`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L681)、[`spec31_flash_boundaries_and_all_entry_writes`](../crates/bdsp_automation/src/hunt/tests/timing.rs#L614)、[固定等待与后续写回范围](../crates/bdsp_automation/tests/preflight_and_scripts.rs) | HW-03 待实机 |
| `SPEC-32` | P1 | 审查#10 | 定案对齐 | BDSP 共享玩家存档（`BD`/`SP`、16 位 `TID`/`SID`，默认 `BD / 12345 / 54321`），定点配置与查询用当前存档，启动冻结，提示与预检拦截版本独占冲突 | [`HuntTrainerProfile`](../crates/bdsp_config_store/src/configs/schema.rs#L187)、[`normalize_trainer_saves`](../crates/bdsp_config_store/src/configs/store.rs#L437)、[版本独占预检](../crates/bdsp_automation/src/preflight.rs#L228)、[`hunt_preflight_route`](../crates/bdsp_core_gateway/src/automation.rs#L694)、[`request`](../crates/bdsp_automation/src/hunt/search/mod.rs#L85)、[`SavesModal`](../frontend/src/ui/Saves.tsx#L125) | 已落地 | 属性 [`hunt_profile_defaults_round_trips_and_rejects_invalid_records`](../crates/bdsp_config_store/tests/migration.rs#L113)<br>属性 [`persisted_hunt_profile_migrates_only_legacy_bdsp_without_rewrite`](../crates/bdsp_config_store/tests/migration.rs#L161)<br>属性 [`trainer_saves_property_roundtrip_and_rejects_each_rule_without_rewrite`](../crates/bdsp_config_store/tests/migration.rs#L195)<br>集成 [`trainer_saves_gateway_roundtrip_and_rejection_preserve_file`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs#L1994)<br>集成 [`hunt_profile_rejects_exclusive_targets_before_any_input`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L525)<br>集成 [`hunt_search_uses_the_trainer_profile_frozen_at_admission`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L580)<br>前端 [`切换到存档 $version/$tid/$sid 后预检、保存都提交该档案`](../frontend/src/pages/hunt-review.test.ts#L798)<br>前端 [`合法存档列表往返不变，任一违规都被拒绝且原存档不变（种子 %i）`](../frontend/src/lib/saves.test.ts#L63)<br>前端 [`样例仅提示版本独占和同步限制，缺过场配置仍能补齐`](../frontend/src/sample/preflight.test.ts#L44) | HW-07 待实机 |
| `SPEC-9C` | P0 | 重构计划 9C | 修复 + 锁定 | 退役单阈值、缺字段、残缺校正对象、空对象、类型错误及旧 QSettings 语料均拒绝读取，错误提示要求备份并重新配置。三种自动任务提交前再次检查原件，接管期间损坏的文件原样保留。项目配置与样本库在解析前逐层检查重名字段，已退役的录像槽和 TID 识别字段仍忽略。目标、轮次、Delay 更新、Seed、OCR 框、标签和定点预设拒绝位置数组，起点、策略与覆盖方式按接口枚举校验，缺失文件仍可创建默认配置；现行 Delay 样本保留 `legacy_baselines`、排除标记与轮号 | [`saved_hunt`](../crates/bdsp_config_store/src/configs/store.rs#L132)、[Delay 样本库](../crates/bdsp_config_store/src/delay_store.rs#L214) | 已落地 | 宿主 [同目录互斥、跨进程和异常退出恢复](../tauri-shell/src/host/startup.rs)<br> 属性/回归 [`spec_9c_retired_and_partial_hunt_files_are_rejected_without_rewrite`](../crates/bdsp_config_store/tests/migration.rs#L26)<br>属性/回归 [`spec_9c_rejects_json_field_type_variants_and_preserves_bytes`](../crates/bdsp_config_store/tests/migration.rs#L47)<br>网关 [校正对象残缺时原文件不变](../crates/bdsp_core_gateway/tests/hunt_transactions.rs#L263)<br>前端 [跨页时物种、托管开关和启动点冲突](../frontend/src/pages/hunt-review.test.ts)<br>网关 [Delay 更新、定点预设及条件组完整性](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`selected_pixels_and_size_survive_a_same_generation_resize`](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs#L1517)、[具名标签与改写保护](../crates/bdsp_core_gateway/tests/labels.rs)、[目标字段、扩展与接管后复核](../crates/bdsp_config_store/tests/migration.rs)、[生效词条、预设重名与其他条目字段保护](../crates/bdsp_core_gateway/tests/hunt_transactions.rs) | HW-12 待实机 |
| `SPEC-LOCK` | 基线 | 独占契约 / `PAD-05` | 修复 + 锁定 | 自动定点、御三家托管、自动 TID 全程持有任务级预留（含准备/搜索/倒计时/脚本间隙与收尾保护），拦截一切手动重开与按键，保活与停机保护经预留发键 | [任务级预留与锁门禁](../crates/controller_port/src/controller.rs#L249)、[`launch_automation`](../crates/bdsp_core_gateway/src/automation.rs#L1031)、[`open_pad_with`](../tauri-shell/src/host/host_commands.rs#L535)、[钩子锁检查](../tauri-shell/src/host/keyboard_hook.rs#L991) | 已落地 | 对话观察线程创建失败 [`spec_lock_starter_observer_failure_returns_the_neutral_lease_before_stop`](../crates/bdsp_automation/src/hunt/tests/judgment.rs#L731)<br>属性 [`automation_reservation_spans_action_gaps_and_connection_changes`](../crates/controller_port/tests/easycon.rs#L620)<br>宿主 [`automation_reservation_blocks_open_and_resume_until_explicit_takeover`](../tauri-shell/src/host/host_commands.rs#L1591)<br>网关 [停止拦住同一次轮询和恢复中的下一键](../crates/core_scenarios/tests/script.rs)<br>宿主 [排空失败后的关窗重试与设备锁](../tauri-shell/src/host/host_commands.rs)<br>网关 [三类自动任务预留覆盖](../crates/bdsp_core_gateway/tests/support/synthetic_tasks.rs#L136)<br>前端 [停止请求与开跑交错、失败恢复、确认优先及换代复用编号](../frontend/src/desktop/tauri.test.ts)<br>端到端回放 [`reopening_virtual_pad_during_hunt_countdown_blocks_default_l`](../crates/core_scenarios/tests/spec_lock.rs#L70)<br>端到端回放 [`reservation_releases_after_natural_round_end_and_video_fault_protection`](../crates/core_scenarios/tests/spec_lock.rs#L148) | HW-05 待实机 |
| `SPEC-LOOP` | 基线 | 轮次契约 | 锁定 | 总轮次受策略控制，同 Seed 续搜不算新轮 | [`run_admitted`](../crates/bdsp_automation/src/hunt/round.rs#L42)、[TID 轮次](../crates/bdsp_automation/src/tid.rs#L166) | 已落地 | 组合 [单次、两轮及首轮命中后连续三轮无可达](../crates/bdsp_automation/tests/spec_hunt_flow.rs)<br>网关 [`exact_history_clear_and_concurrent_archive_share_the_committed_watermark`](../crates/bdsp_core_gateway/src/data/search_archive.rs#L526)、[停止前后清理及行表保留](../frontend/src/lib/workspace-controls.test.ts)<br>属性 [`capture_and_solver_failures_follow_round_policy`](../crates/bdsp_automation/tests/spec_tid_flow.rs#L719)<br>端到端回放 [`normal_reverse_freezes_filter_then_shiny_reverse_stops_without_more_bytes`](../crates/core_scenarios/tests/hunt.rs#L1245)<br>端到端回放 [`same_seed_zero_candidates_breaks_after_three_rounds`](../crates/core_scenarios/tests/hunt.rs#L862) | HW-01、HW-10 待实机 |
