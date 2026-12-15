# 第四轮专项修复与验收记录

2026-12-14，Windows x64（WSL 编辑，Windows 同步副本编译与运行）。开工基线 `ae7eab6`，本轮只处理第三轮独立验收发现的四个缺陷和一项 WebView2 测试问题，未新增业务功能，也未修改[禁止变更范围](#未变更的业务范围)内的行为。实体设备项目继续列在[实机复测安排](../HARDWARE_VALIDATION.md#2026-12-14-第四轮复测补充)。

| 任务 | 状态 | 提交 | 结论 |
| --- | --- | --- | --- |
| 01 空配置覆盖玩家设置 | 完成 | `980c8a8` | 历史缺陷。全量草稿在补默认值前核对原始结构 |
| 02 普通 Delay 草稿污染 | 完成 | `bd1c354` | 历史缺陷。带 `delayUpdates` 的请求不再用草稿填空槽 |
| 03 预检与保存、启动不一致 | 完成 | `e80087d` | 历史缺陷。三入口共用显式托管更新校验 |
| 04 跨轮次下轮预计 | 完成 | `2969650` | 前端与网关缓存都在新一轮作废旧估算 |
| 05 WebView2 可信按键测试 | 完成（测试驱动） | `934e672` | 测试在首帧呈现前投递按键而被浏览器丢弃，生产逻辑无缺陷 |

## 根因、修复与反例

| 任务 | 修前反例（均先在未修改代码上失败） | 根因 | 修复 |
| --- | --- | --- | --- |
| 01 | 保存 493/SP/444/555/7.5 s/`p.ecs` 后提交 `{"config":{},"delayUpdates":[]}`，返回成功并重置为 387/BDSP/12345/54321/4.0 s/空 | `HuntRequest.config` 直接按带 `serde(default)` 的结构解析，空对象被补成默认值后整体替换已保存配置 | 网关保留原始 JSON，`HuntConfig::from_request` 在解析前核对：非对象拒绝；已有 `hunt.json` 时缺少 13 个契约必填字段即拒绝；`profile`、`autoRecordOnShiny` 等 6 个后续字段缺省时沿用已保存值；首次创建仍按默认值建档。草稿校验失败同样按请求错误提示，不再误报“备份原文件” |
| 02 | 387/390/393 空槽、托管回退 66，陈旧草稿带普通 100 只改阈值并提交 `delayUpdates: []`，普通 100 写入空槽，重启后托管为 100 | `prepare_hunt` 的普通空槽首次填写不区分调用方是否提交了更新列表 | 新增 `DraftDelays`：带 `delayUpdates`（含空列表）时草稿中的 `delay`、`delaySpecies` 和两张表只是回显；只传 `starterDelayUpdates` 的旧调用保留普通空槽首次填写；两者都未传时另可填专属空槽 |
| 03 | 当前托管 387，同批提交 390 托管 fixed 78：预检 Delay 正常，保存和启动拒绝 | 预检只在 `start` 为真时调用 `resolve_estimates` | 抽出 `starter_update_issue`，按各物种托管桶真实估算校验本次全部显式托管更新。预检只估算被更新的槽，经 `HuntPreflight::delay_update_issue` 把 Delay 项标为缺失，保存与启动返回同一消息 |
| 04 | 首轮冻结 73，收到同桶预计 76，第二轮冻结 73，运行页仍显示 76。网关重连快照在第二轮摘要后回放 76 | 前端 `delayEstimate` 只在新任务时清除；网关缓存只在 `run.preparing` 清除 | 前端 `round.started` 的轮号变化时清空估算，同轮重复快照保留；网关缓存对新轮号作废 `delay.estimate.*` |
| 05 | 隐藏 WebView2 已加载、`activeElement` 为输入框、`hasFocus()` 为真，CDP 回执成功，但 `observed` 为空，5 秒超时 | 测试在脚本就绪后立即投递首键，此时页面约 50 ms、绘制记录为空。Chromium 丢弃首帧呈现前的输入，未入队的 CDP 按键仍立即回成功 | 测试等 `performance` 上报 `first-paint` 后再投递首个可信按键。保留 `isTrusted`、Esc×10、映射键发键及未映射键过滤的全部断言 |

### WebView2 排查证据

临时诊断（未入库）逐项排除：

1. **生产脚本**：`window_input.js` 的监听挂在 `document` 捕获阶段，测试监听挂在 `window` 捕获阶段，按 DOM 顺序先执行。`observed` 为空，说明事件没有进入 DOM，不是生产脚本吞掉了事件。
2. **窗口焦点与前台**：诊断全程 `GetForegroundWindow` 不变，`main.is_focused()` 为假，但后续按键均以 `isTrusted: true` 到达。可见浏览器内投递不依赖系统焦点，也没有调用 MoveFocus。
3. **AcceleratorKeyPressed 与事件类型**：去掉诊断回调后结果不变。`rawKeyDown/char/keyUp` 与原测试的 `keyDown/keyUp` 在首对之后都能到达。
4. **时序**：首对按键在 `performance.now()≈250 ms`、rAF 仅 4 次时发送，被丢弃；紧接着的 6 对和 1.5 s 后的一对全部到达。修复后打印首键前的绘制记录为 `[] @45–60 ms`，等到 `first-paint` 后首键即到达。

修复后该用例连续 3 次通过（0.84–0.95 s）。结论：属于测试驱动的时序问题，与生产键盘 Hook、手柄逻辑无关。物理按键、系统前台切换仍需设备复验。

## 属性测试与不变量

| 位置 | 覆盖 |
| --- | --- |
| [`empty_or_truncated_full_requests_cannot_reset_saved_player_settings`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs) | 原始反例、`{}`、缺 `config`、`null`/数组/字符串/数字/布尔、只有目标；13 个必填字段逐一缺失（带/不带更新列表）、置 `null`、错误类型；固定种子 `0x5EED0401` 的 48 组随机缺失组合。每例分别走保存、预检、启动，均返回“原配置未修改”，`hunt.json` 与样本库逐字节不变，内存、重新读取、重启一致。旧客户端缺省 6 个后续字段沿用已保存值；合法全量保存、单项 Delay、扩展字段、档案、脚本与托管表保留；首次创建 `{}` 建立默认档案 |
| [`explicit_update_lists_never_turn_stale_draft_delays_into_slots`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs) | 387、390、393、483、493 × 陈旧表项、顶层 `delay`+`delaySpecies`、托管表、全物种 100；只改阈值并提交空列表后表为空，重启后托管仍 66、普通仍 100。显式普通 100 托管拒绝启动，专属 70 优先，其他御三家仍 66。两种旧调用仍可首次填写且不改已有槽 |
| [`preflight_save_and_start_reject_the_same_explicit_delay_updates`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs) | 8 种策略 × 0、1、66、77、78、`u32::MAX`，伪造 `nextEstimate`，单条及普通/托管混合多物种批量。预检 Delay 项、保存、启动三者结论一致，消息定位图鉴 390 与托管模式；预检无副作用，拒绝时两个文件逐字节不变 |
| [`preflight_and_scripts.rs`](../../crates/bdsp_automation/tests/preflight_and_scripts.rs) | `delay_update_issue` 使 Delay 项缺失、保留修复入口并阻止就绪 |
| [前端轮次用例](../../frontend/src/pages/hunt-review.test.ts) `新一轮按实际冻结值重置下轮预计` | 三只御三家及普通 483 × Fixed/Last：首轮前事件、连续三轮、同轮重复快照、跨物种和跨模式事件、保存回执先到与事件先到、重连回放、上一任务结束后立即启动新任务 |
| [`reconnect_drops_estimates_superseded_by_a_new_round`](../../crates/bdsp_core_gateway/src/events.rs) | 三只御三家与普通模式：新一轮作废旧估算，同轮 `round.started`/`round.updated` 保留本轮估算，回放顺序在本轮摘要之后 |

已有测试夹具中 4 处在落盘后再提交缺必填字段的草稿，正是本轮要拒绝的形态。这些夹具改为以 `HuntConfig::default()` 补齐其余字段，与网关原先隐式补齐的值相同。`spec26_calibration` 原先依赖顶层 `delay` 加 `delayUpdates: []` 隐式填槽，改为显式 `delayUpdates`。未删除或放宽任何断言。

## 测试结果

| 命令 | 结果 |
| --- | --- |
| `cargo test --locked --offline --manifest-path crates/Cargo.toml --workspace --all-features --no-fail-fast` | 398 通过，0 失败，4 忽略（基线 394） |
| `cargo test --locked --offline --manifest-path tauri-shell/Cargo.toml --no-fail-fast` | 87 通过，0 失败，6 忽略 |
| `cargo test ... --lib hidden_webview_closes_on_first_escape_and_filters_mapped_text -- --ignored` | 连续 3 次通过 |
| `npm.cmd --prefix frontend test` | Node 脚本 4/4，Vitest 428 通过（基线 420） |
| `npm.cmd --prefix frontend run build`、`verify:build-order`、`node frontend/scripts/verify-pad-pixels.mjs` | 通过，构建顺序 4/4，像素 2/2 |
| `npm.cmd --prefix frontend run shots`、`verify:r2` | 56/56、73/73，截图写入非系统盘临时目录 |
| `python -B crates/test_corpus/verify_corpus.py` | 10/10 |
| `.\scripts\test-affected.Tests.ps1` | 全部 PASS |
| `.\scripts\check-rust-architecture.ps1 -Offline`、`.\scripts\test-affected.ps1 -Full` | 在 `934e672` 的临时 Windows clone 中运行，退出码 0（cargo 485 通过、10 忽略） |
| `git diff --check` | 无输出 |

**Delay 性能回归**　`cargo test --locked --offline --manifest-path crates/Cargo.toml -p bdsp_automation --release --test delay_allocations --test delay_pages -- --nocapture`：3 项通过。10、1000、100000 轮历史下单次冻结申请量均为 Fixed 1219 B、Last 1219 B、Mean 2355 B，不随历史量增长。预检只估算本次更新的托管槽。

**rustfmt**　本轮改动的文件已按 rustfmt 整理。`bdsp_automation/src/tid.rs`、`tests/spec_hunt_flow.rs`、`bdsp_core_gateway/src/seed.rs`、`bdsp_rng/tests/spec03_25_blink.rs`、`vision_ops/src/ocr.rs` 在 `ae7eab6` 已有格式差异，本轮未批量格式化。

## 未变更的业务范围

八种 Delay 算法、物种独立配置与样本桶、`Adv=1`、19.190 s、150 ms、200 帧窗口、两次定拍、普通定点及逃跑续搜、自动 TID、ManagedRecipe、OCR、采集卡与断流保护、虚拟手柄与租约、QQ 通知、外部兼容格式、已有配置与样本均未改动。

## 待验证

- 实体 Switch、采集卡与 EasyCon 上的托管启动拒绝、下轮预计显示和重连恢复。
- 物理键盘与系统前台下的 PAD-01 全程（本轮只修正了测试驱动）。
- 旧版前端（不发 `delayUpdates`）连接新后端的实际交互，目前只有网关级测试覆盖。
