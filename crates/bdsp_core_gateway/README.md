# BDSP 业务网关

`CoreGateway` 组装视频、伊机控、配置、测种与 OCR、脚本、自动流程、账本、表格及通知，并接入火红叶绿的方案与 2.0 脚本运行。宿主管理窗口、权限、全局键盘和更新。

## 宿主接入

- 使用 `GatewayOptions::new(config_dir, scripts_dir)` 指定目录，可提供 `legacy_root`、`host`、`clock` 和 `ocr`。无头端口提供内存剪贴板、内存加密及保存对话框取消语义。
- 宿主校验窗口权限后从工作线程调用 `request(command, payload)`，并透传 `GatewayError`。`app.activity` 返回核心阻塞项，宿主合并关窗与更新状态。
- 请求顶层为对象，直连旧调用可用 `null` 表示无参数。`records.clear` 仅支持空对象、指定运行或指定运行中的一轮。Delay 更新、坐标、标签和定点条件按字段名解码，位置数组无效。错误草稿与损坏的磁盘原件分别提示。
- 先调用 `subscribe_events()`，再读取 `snapshot_bundle()`。按顺序回放 `events`，再用 `sessionEpoch`、`sliceSeq` 或 `cursor` 去重。收到 `gap: true` 的 `log.reset` 时替换日志窗口和游标。`core_snapshot()` 保留既有 Specta 契约。
- 观察线程复用中立手柄、无阻塞活动和设备空闲时的事件正文。每个设备请求统一作废设备缓存，视频连接、手柄连接或占用时实时构造设备状态。所有事件仍经事件中心在锁内判重并推进水位。
- `frame_hub()`、`pinned_frames()` 和 `video_capture()` 共享视频连接代数。`preview_frame(key)` 依次查询最新帧、定格池、各窗编辑清单和兼容公告，未命中返回 `FRAME_EXPIRED`。业务取得原图引用后可独立完成处理。`template_drafts().png(id)` 返回草稿 PNG。已保存的 Seed 与搜图标签模板通过业务响应返回的原尺寸 PNG data URL 读取。
- `GatewayOptions.live_preview` 默认关闭，直连事件消费者可读最近四张公告原图。Tauri 开启此选项，帧键与公告时刻负责去重和 125 ms 节流，通知只带元数据。实时监看和独窗交付 JPEG 时无需登记原图。
- 宿主调用 `begin_frame_edit` 和 `end_frame_edit` 管理各窗会话。`confirm_frame_edit` 在等待编码前按请求号确认保留清单，`retain_live_frame` 在交付前复核会话及请求号。每窗稳态最多三张，按钮在途期间可另持旧帧。超过六张时保护本次送出帧并淘汰其余最小帧号。换代、硬故障扫描、窗口销毁或排空清理相应引用。眼睛单槽由 `devices.captureSnapshot`、`devices.releaseSnapshot` 管理，详见[视频和坐标](../../frontend/BACKEND_CONTRACT.md#4-视频和坐标框选精度依赖此约定)。
- `controller_port()` 提供共享手柄。宿主和页面使用 `next_manual_edge()` 分配同一手动输入序号。`GatewayHostPorts::takeover()` 将宿主键盘切至待机，网关结束录制。
- `emergency_stop()` 请求停止当前自动化和此刻登记的火红叶绿运行，`gamepad_opened(generation)` 与 `gamepad_closed(generation)` 绑定浮窗的录制生命周期。`shutdown_drain()` 在 5 秒真实单调时间内关闭准入、取消任务、核对归中回执、刷新日志并停止采集。失败返回 `DRAIN_FAILED`。用户再次关窗时，宿主可在资源已经释放后调用 `confirm_shutdown_exit()`，期间仅重试可恢复的日志写盘。

## 兼容行为

- `records.clear` 接收可选 `runId`。同时指定 `runId` 和 `round` 时只删除该已结束轮，事件通过 `round` 指示精确删除。按运行清理时，`throughRound` 为同一次提交删除的最大轮次。
- Delay 样本库仅读写当前数据目录下的 `automation/delay-samples-v1.json`。文件内已有的样本和旧版基线继续用于估算，新样本接续轮号。
- 手动测种、配置试测和校正把开始与结束记录写入 `capture` 日志。结束记录的 `context` 包含阶段、计数和识别参数。主角 40 眨求解失败时，`context.observation` 与 `context.npc` 可直接回放。`logs.export` 在 TSV 末列附带 JSON 格式的 `context`，自动保存沿用用户设置。
- 编辑器和自动化脚本都通过 `log` 流发布 `PRINT` 与 `ALERT`。`entry.context` 提供 `command` 和 `location`，自动化输出还带 `runId` 及 `round`。
- `devices.disconnectEasyCon` 或换口连接先封存旧输入并确认旧端点归中写入。归中失败时返回串口错误。手动 20、40 和 64 眨采集在手柄可用时每满 10 眨且采集未结束发一次 100 ms 的 L。

- `labels.*` 通过脚本仓库编辑可见 `.IL`，用户标签覆盖随包资源。截取和测试按帧号与来源会话取原始像素，帧失效返回 `FRAME_EXPIRED`。标签草稿与 Seed 草稿独立。脚本分数转换与 `labels.test` 共用实现，脚本运行中使用已打包的标签。

## 自动流程接口

- `run.preparing` 按当前 `runId` 只发布一次，重复准备保留已发布的轮次、进度和时间轴。`run.stopping` 只接收当前任务在释放前的首次请求，重连时保留其 `by` 来源。旧任务的停止、重复停止以及释放或结束后到达的停止均不更新快照、推进运行水位或广播。
- 定点配置的 `profile` 保存玩家游戏版本、表 ID 和里 ID。旧配置默认双版本通用 `BDSP`、TID `12345`、SID `54321`。预检依版本校验独占物种，候选和反查使用启动时冻结的档案。玩家 ID 影响显示 PID。
- 普通定点冻结 `seed`、`advance`、`shiny`、`transition`、`reverse`、`escape` 六个脚本槽。历史 `sync_switch`、`sync_shiny` 路径仍可随配置读取。`autoRecordOnShiny` 默认为 `true`，定点和御三家均使用内建长按 `Capture 5000`。旧 `scripts.record` 安全忽略。
- `capture.state.lastSuccessfulSeed` 和 `capture.lastSuccessfulSeed` 事件都携带 `seed0`、`seed1`、`source`。自动入口的 `source` 为 `hunt`、`starter` 或 `tid`。同 Seed 连续测种成功也逐次广播，快照保留最近一次。
- 自动 TID 的 `naming.result.status` 为 `done`、`skippedLate` 或 `failed`。旧 `ocrEnabled` 和 `displayTid` 区域安全忽略。取名结束后由玩家核对。
- 采集硬故障以 `run.stopped.report.detail` 传递精确原因，配置的 Toast 与 QQ 通知复用该原因。准备阶段停止时 `report.round` 为 0。
- `ocr.calibrateShiny` 返回 `suggestedThresholdSec`，等于实测间隔乘以 `1.2`，单位为秒。QQ 绑定状态含 `status`、`generation`、`remainingSeconds`，监听期间提供 `code`、`expiresAt`。
- OCR 检查入口把调用方取消 token 透传到图像识别，识别期间停止请求不会写入过期结果。

## 火红叶绿

- `frlg.options` 返回版本、性格、闪光筛选（`shinyFilters`：不限、星形、方形、星形或方形）、各物种特性与中文名、需要捕捉准备的定点目标、定点目标、野生地点与中文名称。
- `frlg.settings` 和 `frlg.saveSettings` 读写配置目录下的 `frlg/settings.json`，上限 64 KB。`packageDir`、`request`、`options`、`entry`、`supervision` 按字段解析；保存只改请求里出现的字段，`request`、`options` 再按子字段并入原值后整体校验，未提交的子字段保持原值。`entry` 只收文字，嵌套对象（如 `reverseExpansion`）只按字段名写；范围检查与规划、生成共用（`PlanRequest::validate_basic`、`RunOptions::validate`，例如 SID 0–65535、个体值各 6 项，版本、方法与各项筛选只收原版文字，已填写的指定 Seed 与帧数也检查，队伍空位不论是否开启道具乱数都须在 1–5），日版御三家开关不能开启。界面提交的未知字段（含 `reverseExpansion` 等嵌套对象里的）一律拒绝；原件中的其他字段，包括新版本写在 `request`、`options` 及其嵌套对象里的字段，读取时不参与校验并原样保留。还没有搜索条件时局部保存以界面缺省的最小帧 3000 为底。`frlg.plan`、`frlg.eligibility`、`frlg.run` 同样拒绝未知键、`{"timeline": null}` 式枚举和按位置写的对象（`INVALID_PAYLOAD`）；规划另外检查特性名属于该物种，直接指定的野生方案须是该地点该方式真实出现的物种。写进脚本的整数须在 ±2147483647 以内、文字不能含换行等控制字符，`frlg.eligibility` 与 `frlg.run` 结论一致。原件损坏、有重复字段或已知字段无效时，读取和保存都返回 `CONFIG_INVALID`；请求无效返回 `INVALID_PAYLOAD`；两种情况原件都不变。写入串行进行，写独立临时文件后原子替换。
- `frlg.plan` 接收 `request`（字段同原版 `AutoSearchRequest`，驼峰命名），返回原版 `to_dict()` 结构，另附 `seedMode`、方案编号 `planId` 和 `runSupport`（路线能否运行及原因、麻痹与点到为止是否有效、道具乱数是否有效）。新的搜索开始时取消旧的，`frlg.cancelPlan` 取消正在进行的搜索。自动选中的启动设置没有对应的 Seed 模式时返回 `SEED_MODE_UNSUPPORTED`，并说明改为手选模式。其他错误码为 `INVALID_REQUEST`、`NO_MATCHING_TARGET`、`NO_REACHABLE_PLAN`、`WORK_LIMIT` 或 `CANCELLED`。
- `frlg.package` 与 `frlg.run` 共用一套脚本包检查：入口与库齐全、主脚本与库共 33 个文件、入口参数各出现一次、入口引用的标签都存在、模板可读且不大于范围、方法 14 的模板带透明通道；两个入口分别以野生与定点可抓捕的样例方案、开启预校准，走一遍本应用的全部补丁（预校准、目标出闪证据、能力页出闪处理、闪光策略），锚点缺失即不可用，补丁后的野生工程须能编译（标签检查也基于它）。标签按运行时的同一判定（`check_label_executable`）检查：方法在伊机控 1.6.4a 编号与兼容模式下须有算子（方法 6–9、13 没有），实际读取的区域在 1920×1080 内（方法 107 按目标矩形，且不大于搜索范围）；运行时遇到同样的组合报 `LABEL_INVALID`。结果附脚本指纹和已核对的版本，未登记的指纹只给警告。
- `frlg.eligibility` 接收与 `frlg.run` 相同的参数（不含 `supervision`），返回 `canRun`、`reason` 与失败时的 `code`：脚本包、入口、路线和所选脚本包对该方案的运行资格：开启预校准时读取 `frlg/precalibration.json`（损坏为 `PRECALIBRATION_INVALID`），再按启动完全相同的步骤在内存里生成工程（脚本自己的搜索下界、全部补丁锚点）并编译补丁后的工程，失败为 `PROJECT_FAILED`。与启动的首键前检查是同一判定，不写盘。页面把它与路线支持分开显示。
- `frlg.run` 与 `frlg.eligibility` 传回 `planId` 时沿用该方案，请求与搜索时不同返回 `PLAN_STALE`，编号失效返回 `PLAN_EXPIRED`；不带 `planId` 时只接受直接指定 Seed 与帧数（`directMode`），否则返回 `INVALID_REQUEST`，不在这里跑不可取消的完整搜索。首键前依次检查脚本包、方案能否运行（日版只开放搜索，`ROUTE_UNSUPPORTED`）、脚本自己的搜索下界（目标帧低于下界时 `PROJECT_FAILED`）和视频（当前代有 1920×1080 画面，否则 `VIDEO_UNAVAILABLE`）。对目标无效的选项在生成前清掉。
- 准备阶段：检查通过（伊机控已连接、视频当前代有 1920×1080 画面）后才占住交互工具槽、交出手动输入，并按当前连接代预留控制器，再登记本次运行的编号、取消标志、视频代和控制器连接代，直到交给工作线程为止。准备期间编辑器脚本、录制、测种与 OCR 被工具槽挡住，手动串口被预留封住，`app.activity` 显示「火红叶绿准备中」（`kind: script`，`stage: preparing`，前端据此锁住游戏切换），宿主的 Esc 因此可紧停。`scripts.stop`、宿主紧停、断开或重连伊机控、关窗排空都会取消本次运行；交接时在停止命令共用的锁内先复核同一次请求，复核通过才从预留取得动作租约：已停止返回 `STOPPED`，伊机控换代返回 `CONTROLLER_LOST`，视频断开或换代返回 `VIDEO_UNAVAILABLE`，都不写串口。已有脚本在运行或准备时返回 `SCRIPT_BUSY`。工程目录在 `frlg/runs/` 下独占创建，未启动即删除，成功启动后才清理到最近 3 个，正在运行的这一个始终保留（系统时间回拨时它的名字可能最小）。
- 运行在脚本槽里，运行态、停止和 `PRINT` 输出与编辑器脚本相同，但不能暂停（`canPause` 为假，`scripts.pause` 返回 `NOT_PAUSABLE`）。`emergency_stop()` 也会取消此刻登记的火红叶绿运行（准备中或运行中），之后的新运行不受影响。标签按伊机控 1.6.4a 的编号求值，方法 14 为透明遮罩的归一化平方差。每次调度最多执行 512 条字节码，等待剩余 16 ms 以内改用高精度线程休眠。每次发键前、每轮调度和认定正常结束前都复核取消、控制器、阶段故障与视频（请求时那一代仍有 1920×1080 画面）；`OCR` 与识图标签前后也过同一关卡：已停止时立即中断同一批后续指令并按停止收尾，读帧失败、同一视频代改成别的分辨率时登记视频问题。视频断开、换源或分辨率改变时停止，只留归中，并写一条 `frlg` 警告。阶段故障与视频问题的收尾状态为 `error` 并带原因，结束前不先发布无错的空闲态；松键与摇杆回中不受这道检查拦截，故障收尾不会多出“释放失败”；玩家停止或断开伊机控时不再按收尾时刻补判阶段超时。
- 运行时提供 `OCR(x, y, w, h, 模型)` 内建函数，按源像素裁剪最新帧并用应用 OCR 识别；没有 OCR 引擎时返回 `OCR NOT SUPPORT`，参数无效返回 `OCR ARGS ERR!`。`supervision` 为真时开启原版的标签故障保护：每条输出先按输出时刻结算当前阶段的期限（等于预算即超时，与原版相同），再处理其中的标记，迟到的 `END`、`PROGRESS` 或新的 `BEGIN` 不能清除已经超时的阶段；登记任何故障（超时或脚本报告失败）后在这条输出处中断，同批后续指令不再执行。故障只在收尾时报告一次。
- 生成的工程由 `frlg_automation::project::write_project_with` 写出，含归档版的能力页出闪处理与野生闪光策略，见[本库说明](../frlg_automation/README.md#模块)。
- `options.updatePrecalibration` 为真时，生成前读取 `frlg/precalibration.json`：Seed 值按上下文，帧值按有效帧奇偶方案与神秘礼物（`options.mysteryGiftEnabled`）所在的作用域。脚本自然跑完、没有阶段故障或视频问题、且输出了完整命中标记才保存，结果写一条 `frlg` 日志。只采纳能完整解析的标记，前面带同样前缀的调试或截断行不会占位；同一次运行输出多条不一致的完整标记时不保存并警告。V=2 标记的帧开关须与本次上下文一致。野生和定点（非道具模式）确认配置目标出闪后提前结束也会输出带 `EVIDENCE=TARGET_SHINY` 的证据，目标与帧开关须与本次生成冻结的一致才保存。记录文件有重复字段时读取和更新都拒绝，原件不变；更新只改本上下文的记录，其他记录和扩展字段原样保留。

## 无硬件验证

启用 `SyntheticOptions.enabled` 后，`devices.list` 提供 `测试彩条 · 实时眨眼模拟 (Synthetic)` 和 `VIRTUAL-EASYCON`。合成视频为 1920×1080 BGRA8。在 `(904, 488, 16, 16)` 可选取睁眼模板。用相同大小的 ROI、阈值 `0.85` 和 `npc=0` 测普通主角 Seed。`blink64` 或 `tid_punctual` 选择小卡比兽时序。虚拟串口的八字节手柄报告进入 `easycon` 调试日志。

实时眨眼模拟接入 `VirtualClock` 时，同一毫秒只生成一帧。回放需等目标帧的发布钩子执行完，再按需等识别、保活和[主角末眨封存](../bdsp_actions/README.md#入口与时钟)。可参考 [synthetic_gateway](tests/synthetic_gateway.rs)。`latest` 在钩子执行前已可见。

回放清单示例为 `{"fps":30,"looping":true,"frames":[{"path":"frames/0001.png","atMs":0}]}`。路径相对于清单，显式毫秒时间戳严格递增。裸帧可使用 `raw` 对象指定 `width`、`height`、`pixelFormat` 和 `planes`。每个平面的 `offset` 与 `stride` 单位为字节。

默认时钟与视频总线共享原点。注入时钟时，合成彩条按该时钟登记帧时间。网关依次尝试从配置目录、宿主资源目录和可执行文件同级的 `ocr/` 加载 `det.onnx`、`rec.onnx`、`dict.txt` 和 ONNX Runtime 动态库。Windows 发布包自带这组资源。实际采集画面的识别、物理设备、全局键盘与 QQ 联网需实机确认。QQ 支持测试与已绑定接收人推送，开放平台实时绑定待后续联网验证。

## 验证

```powershell
cargo test --manifest-path crates/Cargo.toml -p bdsp_core_gateway --all-features
cargo clippy --manifest-path crates/Cargo.toml -p bdsp_core_gateway --all-features --all-targets -- -D warnings
cargo run --locked --manifest-path crates/Cargo.toml -p bdsp_core_gateway --features specta --bin export-core-contract
powershell -ExecutionPolicy Bypass -File scripts/check-rust-architecture.ps1
```

Windows 下在仓库根目录运行 `cargo test --release --locked --manifest-path crates/Cargo.toml -p bdsp_core_gateway --all-features -- --ignored --nocapture --test-threads=1 bench`，测量观察线程空闲唤醒和进程 CPU 时间，并在独立进程的每次网关启动中单列 OCR 加载耗时和工作集增量。启动基准从 `BDSP_BENCH_RESOURCE_DIR` 下的 `ocr/` 读取[发行资源](../../tauri-shell/README.md#ocr-资源加载)。变量缺省时使用应用的默认漫游数据目录，配置和脚本使用测试临时目录。

同一命令还配对测量复用前后空闲扫描的分段耗时和状态事件构造次数，统计完整日志查询的响应字节数，以及 1080p BGRA 原帧按像素缓冲区去重后的占用。`bench_frame_retention` 计入兼容公告、双窗编辑、显式定格、当前帧、预览缓存和模拟的驱动待取单槽。`bench_frame_retention_scenarios` 分六种场景单列实时预览与编辑持有量，检查退出与断开后的回收。
