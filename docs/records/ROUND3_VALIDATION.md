# 第三轮整改与验收记录

2026-12-13，Windows x64。`main` 开工时为 `ea9dec8`。两个更早的参照点为 `3ef82ce` 和 `d934688`。本轮生产代码截至 `60290b6`，补充枚举及格式整理后的构建候选为 `d22f23e51f8da52f65b20844f624ccf633a085fb`。历史复现一栏区分旧版、审查基线和本轮中间版本。未执行的设备步骤列在[实机复测安排](../HARDWARE_VALIDATION.md#2026-12-13-第三轮候选复测安排)。

| 任务 | 状态 | 结论 |
| --- | --- | --- |
| 2 配置保护与原子保存 | 完成 | 历史缺陷。拒绝非法原件，失败前后核对内存和磁盘 |
| 3 回退策略与保存校验 | 完成 | 历史回退污染及准入不一致。真实网关重启后跟随 74，显式 78 被拒绝 |
| 4 全自动配方 | 完成 | 补齐未接入的生产调用。只注册三只御三家 |
| 5 差分与分配 | 完成 | 修复差分参考与上层复制回归，保留历史独立对照和四版实测 |
| 6 回放竞态 | 完成 | 测试误把跨轮状态当作当前观察。十轮默认并发全部通过 |
| 7 样例和走查 | 完成 | 释放订阅和定时器，静态场景与真实计算分开验证。两套走查零失败 |
| 8 正式构建隔离 | 完成 | 修复验证脚本漏检和同名资源混入，四种构建顺序一致 |
| 9 性能与真实模型 | 离线完成，设备待验 | 单列复制、排队、引擎、编码、协议。未测 WebView 实绘或游戏准确率 |
| 10 文档、独审和交付 | 完成 | 更新架构、接口、规格追踪、使用说明、设备记录并解包核验两种分发物 |
| 交互桌面与实机 | 部分完成 | 隐藏 WebView2 可信按键补测失败。未执行实体设备、系统安装和外发消息验证 |

## 配置、Delay 和启动

以下用例使用临时数据目录。表中 Gateway 指[真实 IPC 事务测试](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)，通过 `CoreGateway::request` 进出，12 项全部通过。普通配置、御三家配置和样本库的非法数据均应在修改任何文件前报错。

| 归类及修前反例 | 根因与修复 | 不变量、测试与提交 |
| --- | --- | --- |
| 历史缺陷。专属槽写入 483，`ea9dec8` 读成成功且表为空 | `normalize` 先过滤再验证。改为校验原始普通表、托管表、顶层字段和库结构，再做规范化 | [migration.rs](../../crates/bdsp_config_store/tests/migration.rs) 先测 483，再测 `u32::MAX` 和 0…494。仅 387、390、393 读得 72，非法项提示物种、备份与重新配置。每次核对原件字节。迁移套件 12/12。`1e497ed`、`d22f23e` |
| 历史缺陷。库版本 2 时 4.0 改 7.5 返回错误，旧 `hunt.json` 已改变 | 保存先于校准库读取及响应构造。将普通和托管更新合并成候选，在同一校准快照下校验和估算，最后只替换一次 | Gateway `invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 组合 14 种损坏与 8 种入口。含 get、全量、单项、批量、预检、启动、排除和清空。均拒绝、提示备份重配，两个文件逐字节不变。`1e497ed`、`cbacdf6` |
| 历史缺陷。草苗龟普通 72，托管只改阈值，再改普通为 74，旧版仍取 72 | 有效回退被写成显式专属策略。配置表只表达保存意图，回退和实测估算在预检及轮次冻结时求值 | Gateway `threshold_edit_must_follow_72_then_74_across_restarts_and_stale_windows` 对三只御三家重复上述序列并交替切入 493。重启后均得 **74** 且专属槽为空，阈值、档案、筛选和脚本另存。`1e497ed`、`cbacdf6` |
| 网关校验缺口。旧版接受托管 78，预检才拒绝。中间版本又误信客户端估值 999 | 保存与准入共用配方的 200 帧窗口校验。固定策略取基准，动态策略取真实样本，客户端估算不参与准入 | Gateway `fixed_and_measured_delays_use_the_actual_200_frame_window` 覆盖 fixed、last、rolling 和单项、混合批量。0、1、66、77 可保存，78 和 `u32::MAX` 保持原件。普通显式 100 合法，托管回退到 100 时阻止启动。`87ddea7`、`cbacdf6`、`25a6a70` |
| 输入保护缺口。无效 `delay.window` 被正常物种表遮盖，混合请求仍能写入，旧版扩展字段丢失 | 先检查原始字段、模式、物种、重复项与互斥载荷，逐层保留未归属的扩展数据。空更新列表不能导入旧窗口表值 | Gateway `mixed_or_invalid_requests_are_atomic_even_after_cache_warmup`、`unrelated_edits_preserve_nested_extensions`、`empty_update_lists_never_import_stale_starter_readback`。缺档案仍按 SPEC-32 补齐。`cbacdf6`、`25a6a70` |
| 独审反例。相同长度的坏库还原修改时间后仍可保存，非法桶返回空页 | 缓存仅校验长度和修改时间不足。Windows 增查文件变更时间，Unix 检查 ctime，读取前验证桶。配置仓库保持独立于 RNG | Gateway `restored_write_time_cannot_hide_replaced_sample_library`、`invalid_buckets_do_not_return_a_plausible_empty_page`。`denied_atomic_replace_preserves_cached_and_persisted_values` 在 Windows 持有拒绝替换的句柄，批量更新、排除和清空均保持旧文件、旧内存和未排除样本。`25a6a70` |
| 独审反例。反查报错后样本从 1 条变 2 条，托管样本划除后通知普通 100 | `append_checked` 在候选样本快照上先完成可失败操作。排除请求和事件显式携带物种与模式，发布失败只记录旁路日志 | Gateway `corrupt_config_during_reverse_does_not_append_a_failed_round`、`baseline_exclusions_and_species_clear_only_affect_future_rounds`、`delay_events_follow_the_edited_species_and_bucket`。专属 72 划除后按本桶得到 66，保留同物种基线、轮号和已冻结结果。`e7799fd`、`f0467ec`、`25a6a70` |
| 启动事务缺口。点击先保存再启动，拒绝启动也会写入。中间版本成功回执中配置为空 | React 一次提交草稿和更新。Gateway 校验、预检、冻结首轮、获取许可并创建等待线程，提交成功后放行。失败关闭闸门并释放许可 | [启动回放](../../crates/core_scenarios/tests/spec26_calibration.rs) 和 [React 启动用例](../../frontend/src/pages/hunt-review.test.ts) 验证锁失败后重启、实际运行与 `{ runId, config }` 一致。`cbacdf6`、`fa882b1`、`f0467ec` |
| 独审反例。跨模式事件覆盖本轮估值，动态 71 显示普通 75，重连重放上一任务 71 覆盖新值 73 | 运行卡从本轮冻结值起算。只接收同物种、同模式的后续事件，重连按任务与轮次边界恢复 | [六组卡片状态序列](../../frontend/src/pages/hunt-review.test.ts) 修前 6 项失败，修后相关前端 170/170。保存 73 后新事件 76 生效。[事件重连](../../crates/bdsp_core_gateway/src/events.rs) 3/3。`816d413`、`60290b6` |

普通缺省值 100 不创建策略，托管在专属和普通都缺失时才使用 66。脚本切换不改变同物种普通桶。`normal` 和 `starter` 只共享该物种的只读历史基线。显式更新和兼容载荷见[接口约定](../../frontend/BACKEND_CONTRACT.md#5a-自动定点目标一种宝可梦--多组条件)。事务以一个宿主串行管理同一数据目录为边界。对恶意并发改写文件的外部进程没有跨进程事务保证。

## 托管配方与并发回放

`ea9dec8` 的配方声明尚未控制生产路径。`87ddea7`、`cbacdf6`、`f0467ec` 接通下列调用。只注册 387、390、393，选中托管且物种不支持时直接拒绝。

1. [Gateway](../../crates/bdsp_core_gateway/src/automation.rs) 在预检与启动使用 `HuntRecipe::resolve`。托管配方声明 Seed 种类、内置资源、必需脚本、OCR、起点、任务类型和模式。`configure` 只调整运行副本。`hunt_checker` 和 `HuntRunFrozen::new` 校验要实际执行的路径。
2. [首轮与后续冻结](../../crates/bdsp_automation/src/hunt/provider.rs) 使用 `ManagedRecipe::policy` 和对应样本桶。[托管动作](../../crates/bdsp_automation/src/starter.rs) 用 `anchor` 设置 Adv=1 与 NPC=1，`trigger` 按严格大于 19.190 秒筛选，`run` 进入选球与两拍，`recovery` 区分错过触发和未知停机。独立 OCR 观察线程不占用按键定拍。`Judgment::for_species` 同时为自定义脚本提供御三家判定。
3. 公共 `HuntRunner` 继续拥有任务和轮次、测种、搜索、校正、顺延、同 Seed 表、控制器租约、判闪、反查、故障保护、历史与通知。[循环策略](../../crates/bdsp_automation/src/loop_policy.rs) 负责重试和停机，自动 TID 仍由独立 `TidRunner` 执行。

未来增加全自动定点时，在 `bdsp_automation` 注册实际物种和动作模块，实现资源声明、起点、推进、可达性、时序、判定及恢复。为对应模板、脚本、OCR 区域补齐 `data/` 和打包映射。现有 `starterAuto`、`starterDelaysBySpecies`、`starter` 和 `TaskKind::Starter` 只描述御三家。新物种需要独立模式时，联动配置仓库、账本、Gateway 契约及 React 选择入口。增加真实预检、按键、取消和故障回放。共用测种到反查的流程仍由原运行器执行。

| 修前证据与类别 | 调整及修后验证 |
| --- | --- |
| 配方集成中间回归。直捕首轮预检错误地要求重开脚本，普通御三家错用 10×4 的框 | 按起点和轮次决定必需脚本，恢复判定区域及停机码。[预检](../../crates/bdsp_automation/src/preflight.rs) 修后相关 4/4。[SPEC-26](../../crates/core_scenarios/tests/spec26_calibration.rs) 按三个物种和三个入口验收，覆盖自定义 23×11 框、默认 6×5 框及实际判闪。`cbacdf6`、`f0467ec` |
| 独审发现运行中将判闪阈值改成 0 仍放行。逃跑续搜一直到第 5 轮捕获耗尽 | [轮次测试](../../crates/bdsp_automation/src/hunt/tests/round.rs) `next_round_cannot_disable_judgment_required_at_launch`、`escape_stops_before_restarting_with_zero_threshold` 修前均失败。每轮冻结复核，后者第 2 轮 `ScriptError`，没有重开动作。自动化单元测试 46/46。`b07a9ab` |
| 回放竞态。消费者迟读首轮快照时，第二轮 OCR 已计入全局次数，得到 1 而期望 0。全局读钟次数也可能早于实际定时等待，导致收不到 A | [Hunt 场景](../../crates/core_scenarios/tests/hunt.rs) 故意等到第二轮缩放 OCR 后才消费第一轮快照。用 runId、轮次和串口边界判断直捕、脚本与重开。[回放驱动](../../crates/core_scenarios/tests/hunt/replay.rs) 按真实等待和按下、释放回执推进虚拟时钟。覆盖 7/20 眨、NPC 0/1/2，保留 ETA 0.001 ms 与按键 3 ms 精度。`d604f9a` |
| 同类回放竞态。[TID 接管取消](../../crates/core_scenarios/tests/script.rs) 修前 7/8，冷启动第十眨的 L 保活尚未结束时继续送帧导致超时 | 取消按真实运行阶段和终态同步。[送帧用例](../../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs) 按眨眼叠加与保活回执同步。修后分别 8/8、17/17。`a1c862e`、`897e829` |

[御三家实际执行回放](../../crates/core_scenarios/tests/starter.rs) 5/5，覆盖两拍、迟到超过 150 ms、光标到达选择帧、慢 OCR 与视频停帧、断流禁止发键。工作区同时运行同 Seed 续搜和三轮熔断、逃跑、反查、`reverseGuard` 保留现场、取消与租约测试。对应 SPEC-01 至 12、17 至 21、26、27、31、32、LOCK 和 LOOP。规则原文见[行为规格](../BEHAVIOR_SPEC.md)。

## 浏览器和构建隔离

| 修前证据和归类 | 修复、回归位置和结果 |
| --- | --- |
| 历史订阅清理缺口。动态加载回调返回的清理函数没有交给 effect，重复挂卸仍有订阅和定时器 | `App.tsx` 在卸载时使异步连接失效，释放已建立的订阅和样例实例。[生命周期](../../frontend/src/lib/sample-lifecycle.test.ts) 与 `shots` 覆盖加载前卸载、StrictMode 两次挂卸、旧回调与录制定时器。`007c33c`、`5b3ca75`、`deefab2` |
| 静态化未收尾。浏览器仍计算 Delay，静态候选最多 64 条。旧走查查找“星或方”和 `framing-title` 超时 | 固定场景覆盖测种、等待、判闪、异常、托管运行和 TID。512 条候选跨三页、CSV 导出、Adv 2180 → 2260 两个固定事件。时钟、搜索、策略和串口由 Rust 场景验证。保留模板匹配、框选、历史、弹窗和错误展示。[交互](../../frontend/src/lib/workspace-controls.test.ts)、[通知](../../frontend/src/lib/hunt-notify.test.ts)。`007c33c`、`deefab2` |
| 样例与界面偏差。排除未指定桶的 6 例失败，启动发送两次的 16 例失败，自定义关键词 3 例、阈值 8 例、首轮可选脚本 27 例失败 | [定点页面序列](../../frontend/src/pages/hunt-review.test.ts) 等用例按物种、模式和起点组合。使用当前桶、一次启动请求和物种判闪关键词，保留独立阈值与直捕入口。`e7799fd`、`fa882b1`、`0fe7dd3`、`a73329a` |
| 走查判断缺口。聚焦前即尝试框选，错误匹配结论仍可通过，原反例 2 项失败 | 等待画布实际聚焦和编辑结束，核对放大范围、阈值及稳定结论。[框选用例](../../frontend/scripts/framing-check.test.mjs) 2/2。`2bb3e16` |
| 构建验证回归。npm 误吞 `--dev`，根级 `sample/` 漏检，清理会删除用户探针文件，同名图标能污染生产包 | [构建矩阵](../../frontend/scripts/verify-build-order.mjs) 直接执行 `copy-assets.mjs --dev`，先核对两份样例字节。生产清单从仓库源取值、保留用户文件。[资源属性](../../frontend/scripts/assets.test.mjs) 2/2，逐 JS 分块及根级、嵌套样例路径检查。`e9203ab`、`48c600e` |

隔离开发服务器上的 `npm.cmd --prefix frontend run shots` **56/56，失败 0**，保存 38 张 PNG、CSV 和 JSON。`npm.cmd --prefix frontend run verify:r2` **73/73，失败 0**，保存 19 张 PNG。两套均无页面脚本错误。人工查看了托管冻结卡、候选分页、模板框选和异常停机截图。启动方法和静态场景见[前端说明](../../frontend/README.md)。

`npm.cmd --prefix frontend test` 通过 Vitest 420 项、Node 4 项。生产 `tsc --noEmit` 和 Vite 构建成功。`node frontend/scripts/verify-pad-pixels.mjs` 的启用、待机两态均有 14 个半透明边缘像素。`verify:build-order` 的 clean → build、dev → build、build → dev → build、repeated build 各 **58 个文件、51 项正式资源**，全部相对路径和 SHA-256 相等。未检出 SampleBackend、开发场景、模拟 RNG、演示照片或 `window.__store`。

## 常规验收与独立审查

| 入口 | 实际结果 |
| --- | --- |
| `cargo test --locked --manifest-path crates/Cargo.toml --workspace --all-features --no-fail-fast` | 394 通过，0 失败，4 项按原配置跳过，分别是真实 OCR、两项 JPEG 测量和 Release 算法基准 |
| `cargo test --locked --offline --manifest-path tauri-shell/Cargo.toml --no-fail-fast` | 87 通过，0 失败，6 项按原配置跳过，涉及 WebView2、前台桌面、键盘操作与协议基准 |
| `./scripts/test-affected.ps1 -Full` | 退出码 0。含前端、构建隔离、手柄像素、架构与两套 Rust 检查，Rust 合计 481 通过、10 项按原配置跳过。与上述结果有重叠 |
| `./scripts/test-affected.Tests.ps1`、`./scripts/check-rust-architecture.ps1 -Offline` | 10/10，15 个成员、8 个通用 crate，依赖与边界通过 |
| `python -B crates/test_corpus/verify_corpus.py`、`export-core-contract` | 10 份语料及跨文件约束通过。Specta 重新导出的 TypeScript 与已跟踪契约统一换行后相同 |
| `rustfmt --edition 2024 --config skip_children=true --check` | 本轮变更的 Rust 文件通过。两份初查发现排版差异的文件已在 `d22f23e` 整理 |

`cargo test` 产出的同一个 `core_scenarios` Hunt 测试可执行文件连续无参数执行十次，保持默认并发，每次均为 11 通过、0 失败、0 跳过。下表按执行顺序列出进程报告的耗时。

| 轮次 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 秒 | 7.12 | 7.63 | 7.57 | 7.09 | 7.21 | 6.96 | 7.14 | 7.36 | 7.25 | 7.25 |

**额外检查失败**　单独启用原有 `hidden_webview_closes_on_first_escape_and_filters_mapped_text`，在键盘接管前，隐藏 WebView2 收到 CDP 成功回执但输入框未观察到可信 P，5 秒超时。后续 Esc 不能计为通过。常规 `pad01_first_escape_closes_and_stale_repeats_preserve_reopened_pad` 的真实 IPC、窗口销毁、旧请求隔离和模拟串口均通过。物理键、系统前台与 Switch 仍待设备复测。

**过程中的无效运行**　第一次全工作区检查与另一路编译竞争同名测试文件，Windows 返回 `os error 32`，Gateway 单元测试没有启动。错开重链接后执行完整默认并发检查。共享目录中的历史物种反例曾意外通过，改用新建的非系统盘编译目录后，`ea9dec8` 在 483 处明确返回 `Ok` 且专属表为空，当前版 12 项通过。前述无效运行均未计入通过结果。未增加超时、盲等或串行测试设置。

两名未参与对应实现的审查者分别检查了持久化与数学、配方与前端，核对历史代码、独立反例、实际测试程序和日志。第一轮发现的坏库换件、嵌套扩展、回退估算、轮次阈值、关键词、直捕入口、同名资源和框选问题均已纳入上表。复验覆盖 `25a6a70` 及 `60290b6` 的运行页和重连变更。主验收重新执行完整套件、浏览器走查和打包，不把审查意见计作测试通过数。

## 干净源码构建与模型验证

从 Git 对象导出 `d22f23e` 到新目录，按 gitlink 展开 Project_Xs_CHN `b6cfaae`、PokeFinder `2d5c6af`。使用锁文件安装前端依赖、按 [OCR 清单](../../tauri-shell/resources/ocr-manifest.json) 校验离线资源，执行 `./scripts/package-tauri-windows.ps1`。构建复用本机 Cargo 依赖缓存，项目内 crate 从候选目录编译。保留玩家工作区中的子模块改动，发布包只使用锁定内容。

| 本机输出目录 `tauri-shell/target/windows-package/artifacts/9c897fe7/` | 字节数 | 7-Zip 完整性与解包比对 |
| --- | ---: | --- |
| `Auto-BDSP-RNG-0.1.0-windows-x64-setup.exe` | 49,409,206 | 通过。66 项全部匹配，另有 6 个 NSIS 安装向导及插件文件 |
| `Auto-BDSP-RNG-0.1.0-windows-x64.zip` | 57,760,303 | 通过。66 项全部匹配，额外文件 0 |

按两份 Tauri 配置独立展开清单并逐项对比源文件 SHA-256，包含主程序、30 份脚本、17 份 Project_Xs 配置、2 份托管资源、9 份 OCR 文件、OCR 清单、4 份 CRT 与 2 份 PokeFinder 说明和许可。未发现玩家配置、样本库、演示照片或开发样例。检查到解包及模型加载，尚未在新 Windows 系统实际运行安装、升级和卸载流程。未发布。

### 真实 PP-OCRv6 small CPU

`a375914` 扩展 [real_onnx_inference](../../crates/vision_ops/tests/vision.rs)。按[运行说明](../../crates/vision_ops/README.md)设置七个 `VISION_TEST_*` 环境变量，用两张临时数字图分别测试识别和检测加识别。先测本机清单对应的模型，再替换为便携 ZIP 解出的模型、字典与 ONNX Runtime 1.30.0。两次均通过。每次各三对请求，借用和 owned 的原文、读数、CPU 后端都一致。单行 `123456`，双行依次为 `123456` 和 `987654`。

下表按运行顺序记录解包模型。每格为一次测量的**入队等待 µs / 引擎耗时 ms**。引擎计时含输入转换、预处理和模型调用，首个 DetRec 包含管线初始化。请求交替执行，样本量和暖机顺序不足以比较两条路径的模型速度。

| 图像与提交方式 | 第 1 次 | 第 2 次 | 第 3 次 |
| --- | ---: | ---: | ---: |
| 单行借用 | 67.2 / 29.9124 | 26.7 / 17.9628 | 59.4 / 17.3687 |
| 单行 owned | 88.7 / 17.8934 | 9.6 / 16.9989 | 55.1 / 17.1332 |
| 双行借用 | 12.9 / 263.3153 | 85.9 / 67.9733 | 41.5 / 64.1010 |
| 双行 owned | 18.9 / 67.8851 | 84.1 / 66.1466 | 51.1 / 60.1943 |

最初的本机模型读数也保留在下表，计时单位相同。

| 图像与提交方式 | 第 1 次 | 第 2 次 | 第 3 次 |
| --- | ---: | ---: | ---: |
| 单行借用 | 44.6 / 36.8008 | 20.4 / 24.1125 | 16.3 / 23.6878 |
| 单行 owned | 21.9 / 23.1759 | 21.8 / 25.6570 | 88.3 / 23.7511 |
| 双行借用 | 17.0 / 407.9358 | 43.2 / 95.7965 | 20.7 / 97.4007 |
| 双行 owned | 21.2 / 95.6918 | 20.3 / 102.6320 | 32.5 / 95.3325 |

上述读数仅验证数字图及 CPU 模型通路。真实游戏画面的六维准确率、GPU、定拍收益都需另测，本轮保留现有生产识别方式。

## Delay 正确性与分配

**测试回归**　`ea9dec8` 的参考实现对 Last 空库和 Rolling 全排除返回 `None`，正确答案均为 100。Dense 高端平局用饱和乘加给出 `18446744073709551613`，原算法的精确计算给出 `18446744073709551615`。三条反例在旧参考上均失败。原审查报告的 1,278 处差异指测试参考实现，不能据此认定生产算法发生同样偏差。

`6c2dbae`、`a8e19bc` 将[历史对照](../../crates/bdsp_rng/tests/fixtures/legacy_delay.rs)限定在测试模块中。核对 `git show 3ef82ce:crates/bdsp_rng/src/delay.rs`，从 `fn evaluate` 到文件末尾保留历史算法，仅调整 `decimal` 的测试可见性。[独立差分](../../crates/bdsp_rng/tests/delay_differential.rs) 比较返回值、`effective_strategy`、`used_fallback`、`valid_round_count`、`candidate_count` 和每轮状态。再按 Used 轮的去重候选数独立核计。固定答案另测半帧向上、同权、截尾 4/5 轮、EMA 极小系数、非法参数和极值。

| 对照集合 | 组合 | 差异 |
| --- | --- | ---: |
| 2,304 组边界 | Fixed、Last、Mode、Median、Rolling、Ema、Trimmed、Dense × Ignore/Weighted × 4 窗口 × 3 参考值 × 12 种历史。含空库、全排除、重复、全多候选和 u32/u64 边界 | 0 |
| 2,048 组生成序列 | 256 条八轮序列 × 8 策略，变化参考值、窗口、排除、EMA 和密集区间宽度 | 0 |
| 112 组窗口 | 8 策略 × 2 多候选规则 × 1…7 窗口 | 0 |

**第一轮性能回归**　上层预先复制全部候选与时间字符串，使固定和最近值的快速返回失去意义。`a8e19bc` 在 [Automation](../../crates/bdsp_automation/src/delay.rs) 按顺序借用基线与当前桶，交给 [RNG](../../crates/bdsp_rng/src/delay.rs) 的同一实现。Fixed 不扫描，Last 逆序取最近的有效唯一候选。窗口策略只收集参与估算的轮次，必要时仍需跳过无效尾部。[样本分页](../../crates/bdsp_automation/tests/delay_pages.rs) 验证翻页仍消耗同一窗口。[分配属性](../../crates/bdsp_automation/tests/delay_allocations.rs) 对八种策略比较 5 轮、1,000 轮和长多候选尾部，在相同有效窗口下申请字节一致。

### 四个 Git 节点的首轮冻结成本

每格为**单次中位数 ns / 单次申请字节 B**。同机、同一份 Release 测试源、同样的已载入校准库。输入为带 ISO 时间戳的 387 普通桶，每轮唯一候选 72，Fixed 基准 100，Mean 取最近 5 轮。调用 `StoreRoundConfigProvider::freeze_first_round`，包含策略解析、样本适配、数学与目标解析。排除建库、磁盘 I/O、IPC 与 UI。预热后自动校准每批次数，五批取中位数。测试线程用系统分配器累计新申请容量，含 realloc 新容量，不能用它推算峰值内存。

| 历史轮次 | 策略 | `3ef82ce` | `d934688` | `ea9dec8` | `d22f23e` |
| ---: | --- | ---: | ---: | ---: | ---: |
| 10 | Fixed | 398 / 1,219 | 1,286 / 2,139 | 1,500 / 2,139 | 419 / 1,219 |
| 10 | Last | 650 / 1,443 | 2,577 / 3,133 | 1,329 / 2,147 | 370 / 1,219 |
| 10 | Mean | 3,521 / 2,275 | 5,721 / 3,325 | 3,730 / 3,107 | 3,576 / 2,355 |
| 1,000 | Fixed | 295 / 1,219 | 172,325 / 93,219 | 133,942 / 93,219 | 315 / 1,219 |
| 1,000 | Last | 2,510 / 17,571 | 200,912 / 103,123 | 139,129 / 93,227 | 317 / 1,219 |
| 1,000 | Mean | 5,448 / 18,403 | 226,787 / 103,315 | 130,034 / 94,187 | 3,479 / 2,355 |
| 100,000 | Fixed | 371 / 1,219 | 16,482,300 / 9,201,219 | 16,192,100 / 9,201,219 | 309 / 1,219 |
| 100,000 | Last | 393,362 / 2,098,339 | 19,967,700 / 10,102,123 | 14,091,100 / 9,201,227 | 342 / 1,219 |
| 100,000 | Mean | 365,212 / 2,099,171 | 20,264,000 / 10,102,315 | 14,533,400 / 9,202,187 | 3,418 / 2,355 |

长历史下三个入口均消除了随总轮数增长的申请量。原版 Fixed 已有快速路径。10 轮时，本轮 Fixed 比原版多 21 ns，Mean 多 55 ns、80 B。短调用的细小时间差容易受调度影响。Last 在尾部大量排除或多候选时仍会向前扫描。表内时间只代表上述唯一候选输入。

复验时在四份 Git 归档中使用同一 `crates/bdsp_automation/tests/delay_allocations.rs`，三个历史版本只执行 `release_first_round_cost`，新版本还执行分配属性。首轮归档试编曾复用旧 RNG 而缺失 `DelayWindow` 和 `estimate_borrowed`。该次未采样。对受影响的归档更新临时源文件的时间戳，确认四份编译日志中的 `bdsp_rng`、`bdsp_config_store`、`bdsp_automation` 都指向对应版本。分别保存测试可执行文件，待编译结束后顺序计时。

```powershell
cargo test --locked --manifest-path crates/Cargo.toml -p bdsp_rng --release --test delay_differential --test golden -- --include-ignored --nocapture
cargo test --locked --manifest-path crates/Cargo.toml -p bdsp_automation --release --test delay_allocations --test delay_pages -- --nocapture
```

Release 差分与黄金套件 26/26，首轮分配与样本分页 3/3。工作区入口复测 100,000 轮时，Fixed、Last、Mean 各为 406、386、3,675 ns，申请量与四版对照中的候选一致。独立 RNG 窗口 32 的计时另计，10、1,000 轮各执行 30 次，旧版和当前总计分别为 368.8 / 333.5 µs、2.257 / 1.0848 ms。100,000 轮执行 3 次，共 15.609 / 0.1104 ms。

## 图像准备和预览

[预处理测量](../../crates/vision_ops/tests/vision.rs) 每轮处理八张 1920×1080 图片。旧路径复制 RGBA 再转换为 RGB，owned 路径保留 RGB 转换。下表单位为每八张的总毫秒数，不含排队和推理。单独测量的中位数减少 16.220 ms，约 43.7%。

| 处理方式 | 1 | 2 | 3 | 4 | 5 | 中位数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 旧路径 | 37.146 | 36.693 | 37.967 | 35.005 | 39.395 | 37.146 |
| owned | 18.313 | 20.926 | 19.357 | 22.100 | 25.859 | 20.926 |

构建并行期间另一次记录，旧路径为 61.804、51.045、57.835、63.355、57.383 ms，owned 为 29.408、39.355、36.546、35.304、29.184 ms。两次测量保留各自条件，未混合统计。

### 固定帧 JPEG 编码

[video_hub 基准](../../crates/video_hub/src/pixels.rs) 以 30 或 60 Hz 调度同一张 1920×1080 BGRA 图，JPEG 质量 80，Release 模式每轮两秒。只反映该节拍下的编码能力。

| 调度 | 五轮编码次数/秒 | 中位数 | 五轮进程 CPU 时间（ms） | 五轮进程峰值工作集（MiB） |
| --- | --- | ---: | --- | --- |
| 30 Hz | 30.00、30.00、29.99、29.99、30.00 | 30.00 | 453.125、437.5、437.5、453.125、437.5 | 26.4、26.5、26.5、26.5、26.5 |
| 60 Hz | 59.99、59.99、60.00、60.00、59.99 | 59.99 | 843.75、859.375、859.375、843.75、921.875 | 26.5、26.5、26.5、26.6、26.6 |

### Tauri 协议交付

[preview_cadence](../../tauri-shell/tests/preview_cadence.rs) 使用默认 test 构建、1080p 合成色条与原有 30 Hz 请求节拍。每种输入先预热 5 张不同帧，再按递增序号统计约 4 秒。最后停请求 1 秒，确认编码计数不增长。进程 CPU 单核按 100% 计。三次各 2/2 通过，六段均满足原有 20 FPS 门槛。

| 输入 FPS | 次序 | 秒 | 不同帧数 / 编码次数 | 交付 FPS | 预览 CPU | 仅采集 CPU |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 30 | 1 | 4.01 | 97 / 97 | 24.2 | 17.9% | 0.0% |
| 30 | 2 | 4.01 | 99 / 99 | 24.7 | 17.5% | 0.0% |
| 30 | 3 | 4.01 | 98 / 98 | 24.5 | 18.3% | 0.0% |
| 60 | 1 | 4.01 | 118 / 118 | 29.5 | 21.8% | 1.6% |
| 60 | 2 | 4.01 | 119 / 119 | 29.7 | 22.2% | 1.6% |
| 60 | 3 | 4.02 | 117 / 117 | 29.1 | 22.2% | 0.0% |

30 FPS 输入中位数 **24.5 FPS**，范围 24.2–24.7。60 FPS 输入中位数 **29.5 FPS**，范围 29.1–29.7。此前独立审查的参考中位数为 25.0 和 29.7。两次未做同一时段交替采样，差值不足以归因于本轮改动。未更改请求频率、质量与业务保护。上述测量不覆盖 WebView 绘制、采集卡及 Switch。

```powershell
cargo test --locked --manifest-path crates/Cargo.toml -p vision_ops owned_ocr_submission_preserves_reading_and_measures_copy_savings --release -- --nocapture
cargo test --locked --manifest-path crates/Cargo.toml -p vision_ops --release --test vision real_onnx_inference -- --ignored --nocapture
cargo test --locked --manifest-path crates/Cargo.toml -p video_hub --release --lib benchmark_preview_1080p_30_60_fps_five_rounds -- --ignored --nocapture
cargo test --locked --manifest-path tauri-shell/Cargo.toml --test preview_cadence -- --include-ignored --nocapture --test-threads=1
```

最后一条为独立协议计时入口。工作区、宿主常规套件和十轮 Hunt 都采用默认测试并发。
