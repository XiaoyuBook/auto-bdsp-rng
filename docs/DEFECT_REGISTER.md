# Rust 迁移后缺陷登记

按可独立复现的行为编号。重复发现沿用同一行，重开时保留旧修复。日期均为 2026 年，取能查到的最早报告或失败版本。未记录玩家构建时用「未知」，不把审查版本当成玩家构建。条款数字指 [SPEC](BEHAVIOR_SPEC.md)，HW 数字指[实机操作单](HARDWARE_VALIDATION.md#behavior-hardware-checklist)。原版为 `archive/pyside6@5d926c9`，与规格引用的 `4aeb226` 同树。

「迁」为迁移漏项，「旧」为既有实现缺陷，「回」为后续改动引入的回归，「测」为测试或验收工具问题。引入列只记有代码证据的版本，`≤` 表示至迟已存在。P0 为现场保护或核心结果错误，P1 为主要流程错误或数据损失，P2 为有替代路径的错误或明显延迟，P3 为操作不便。**离线关闭**须有实现与对应回归，硬件列独立结算。下次登记时用 `待验` 表示已有修复、仍需核对当前候选。`—` 表示无对应修复或不需设备。

## 当前离线状态

[稳定性专项验收](records/STABILITY_VALIDATION.md)在候选 `7a9f694` 记录 415 项，其中历史 190 项、专项 225 项，405 项离线关闭、10 项 P2 暂缓。候选之后另登记并离线关闭 X85（测试工具）、X86（日志设置）、X87（Delay 样本）、X88（运行停止事件）、X89（日志保留文案）、X90（WGC 下载中关闭窗口）、X91（编辑原帧）、X92（眼睛快照）。截至 12-17 共 423 项，413 项离线关闭，9 项按契约变更结案，1 项 P2 暂缓。P0、P1 没有已确认且仍未关闭的条目。硬件列有编号的 321 项仍按实机操作单复测。

[X56d、i、j、k、l、m、n、o、p](#x56-自定义过帧脚本的兼容边界) 的 9 项历史误拒按 SPEC-05 契约变更结案。X56a～c、e～h 保留原位曾获支持的修复记录，现也要求前移常量声明。仍暂缓的 [X77](records/STABILITY_VALIDATION.md#x77-同步搜索的去重内存) 是双表全命中时去重集合占用随可达键数量增长。X74 已查明归档参考值回绕，游戏实际体型仍待确认。R02 等已撤回或不成立的结论见下文，不计入总数。

## 来源与版本

|代号|首次记录、观察点与原证据|
|---|---|
|H|[实机记录](HARDWARE_VALIDATION.md)，玩家反馈与开发回放分别采信|
|A|12-08 [原版对照](records/AUTOMATION_PARITY_AUDIT.md) `0137bcb` → `f0d4113`，同期 [SPEC 追踪表](BEHAVIOR_SPEC.md#9-落地追踪总表)|
|B|12-09 对照与复审 `d4b8ab2` → `8c3d065`。B1 为首轮实机前审查，`35680ba` → `3efef73`。B2 为对 `00bd685` 的复审，`00bd685` → `5ea1c8d`。审查原稿未入库，本表保留可复测的最小输入|
|C|12-13 [第三轮](records/ROUND3_VALIDATION.md) `ea9dec8` → `d722c15`，候选 `d22f23e` → `7fe9db4`|
|D|12-14 [第四轮](records/ROUND4_VALIDATION.md) `ae7eab6` → `eb4f763`，候选 `934e672` → `31408f2`|
|R|12-14 六项审查及用户批注 `ee05869` → `3500c62`，结案 `2ae4166` → `82905a3`|
|S|12-14 八项审查 `82905a3`，及其历史追溯和纠正。X 为本次专项，起点同 S|

核对区间 `03b4a8b^..82905a3` 共 173 个提交，`ffb229e..82905a3` 共 69 个。`5ea1c8d..82905a3` 的 57 个提交没有消除 B2 的 1、2、3、5、6。下表保留其最小输入，换机器后也能复测。B2 的 4、7、8 分别登记，避免误把预览差异全部关闭。

## 12-09 遗留、最新八项和专项追查

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|S01|B2.1 = S.1 / 03、31 / P1|达克莱伊 295−0−60，20 眨到 217，首补 5。把 222+1 换成带补偿的新锚点，复核成 228，漏发 HOME|回 5ea1c8d|离线关闭 2b5fdbf，`spec31_darkrai_adjusts_once_on_the_measured_timeline` 实际首 HOME 在 12/17 秒，随后 +140 ms HOME、36 次 A、归中|03|
|S02|S.2 / 22、LOCK / P1|TID `[123456]` 改 `[456789]`，接管失败。页面先保存，网关又在准备前写盘|旧 4634ebb、e9cba5a|离线关闭 2821d53，`tid_start_commits_only_after_takeover_and_worker_admission` 逐字节验接管、取消、换代、拒建线程、拒写及成功，`tid-start.test.ts` 检查单次提交|09|
|S03a|S.3 / 02、05 / P1|上限及最大等待 60，过场预留 10，空槽，锁 59 后才发现需要过帧。普通等待修复漏过场|旧 ≤5ea1c8d|离线关闭 bfc9165，`spec02_empty_slot_covers_wait_and_the_transition_boundary_before_any_input`、`spec02_next_delay_is_checked_before_restarting_with_an_empty_slot`|02、04|
|S03b|B2.3 = S.3 / 09、17、21 / P1|491、noSync、固执、冷静、身高 0–254、250/500，空槽。不可换队首的同步 0 抢占当前表 2|回 5ea1c8d|离线关闭 bfc9165，`spec09_empty_slot_preserves_the_executable_candidate_in_the_current_table` 锁 2、按 A、完成|07|
|S04a|B2.2 = S.4 / 05 / P1|神奥图鉴首行局部变量令编辑器参数扫描提前结束，误拒第二行整数声明|回 5ea1c8d|离线关闭 e00ab63。`advance_integer_declarations_match_the_executed_controller_inputs` 验三份随包按键及计算式拒绝，`spec05_bundled_scripts_match_the_frozen_execution_baseline` 验自动副本|04|
|S04b|B2.5 = S.4 / 05 / P1|`_目标帧数 = "100"` 仅校验名称，40 眨后才报类型不符|旧 ≤5ea1c8d|离线关闭 e00ab63，`rejects_invalid_advance_before_any_controller_input` 验错误类型、重复、仅引用与缺声明均零输入。下标另见 X19|04|
|S05|S.5 / 03、06、07、21 / P2|等待窗口内密集可达性逐行从同一锚点正反模拟，停止及锁定滞后|旧 dd91719，全表 b6d7d3e|离线关闭 8a9eb00，`spec03_dense_timeline_preserves_every_reachable_row_and_the_earliest_lock` 对照三组 NPC 的全部可达行与首锁，16384 行 0/0 从 9378352 降至 19067 µs。另验稀疏取消、故障及 1391/1392 ms|03、05|
|S06|S.6 / 26、27、9C / P2|7.5 秒、reverse.txt，跳转 OCR 再返回，卸载丢失本地表单及未保存标记|旧 ≤5ea1c8d|离线关闭 b9e8d75，`verify-hunt-draft.mjs` 编辑性格框后返回、同值校准、另存策略及放弃，`hunt-review.test.ts` 覆盖迟到回执|08、12|
|S07|S.7 / LOCK、29 / P2|预留中无动作租约，录制只检查租约，能开始却无法归中停止|回 e54af4c 漏接预留门禁|离线关闭 b1a8aac，`automation_reservation_blocks_recording_even_in_action_gaps`、`ending_recording_during_automation_handoff_keeps_edges_without_second_neutral` 与三任务回放|05、13|
|S08|B2.6 = S.8 / 03、19 / P3|高级区折叠，过场或逃跑脚本失效，补齐未展开或未传打开动作|旧 ≤5ea1c8d|离线关闭 a044d84，`hunt-review.test.ts` 折叠双入口与 `verify-hunt-script-fixes.mjs` 实测取消、重复、选择、保存|04|
|B2-04|B2.4 / 09 / P2|显式 0–255 按字段存在启用双表，错误要求切换开关|回 5ea1c8d|离线关闭 0c4774b `spec09_full_size_range_never_enables_body_filter_or_lead_switch`|07|
|B2-07|B2.7 / 05、19 / P2|预览与生产对过帧空槽、录像、缺文件或逃跑空槽给出不同准入|旧 ≤5ea1c8d|离线关闭 52688f6、82905a3、3a02d60，`hunt-review.test.ts` 验三份过帧、录像、空逃跑和缺文件，复杂表达式提示桌面复核|—|
|B2-08|B2.8 / 12、26 / P2|草苗龟自定义显示普通判词，界面误按托管开关选词|旧 ≤5ea1c8d|离线关闭 62d3d17 `hunt-review.test.ts` 物种提示|08|

### 本次专项新增

X 的首次复核日期为 12-14，跨日复核另注。无另注时基于 `82905a3`，本次改动引入的反例标出首次失败版本。字母子项有独立触发条件。模拟串口、归档对照和虚拟时钟只计离线证据。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|X01|X 托管原版对照 / 08 / P1|托管目标 401、Delay 40，生产入钟漏关菜单的 RNG 消耗，归零从 158.524123 提前至 157.048438 秒|迁 ≤ac2f576，88bc75f 延续|离线关闭 b393fd0，`spec08_managed_timeline_matches_archive_rng_and_both_countdowns` 验归零和选球，`managed_starter_selects_at_target_minus_delay` 验实际报文|06|
|X02|X 托管边界 / 08 / P1|单调钟 65536 秒以后叠加固定拍，浮点误差使恰好 150 ms 被当成迟到，19.190 秒准备边界也随原点变化|旧 ≤82905a3|离线关闭 b393fd0，`spec08_countdown_lateness_is_inclusive_to_the_microsecond`、`spec08_preparation_boundary_holds_for_each_monotonic_origin` 逐微秒验证两端|06|
|X03a|X 判闪 / 11、12 / P1|OCR 在 44990 ms 取帧，推理 10 ms 恰到截止点。只在取帧前检查期限，可能误判未闪|回 ≤dd91719|离线关闭 8f9f7ce，`spec11_ordinary_hit_uses_two_timeout_origins` 验两段期限、推理跨界、画面间隔，超时保留现场|08|
|X03b|X 判闪 / 11、12、LOCK / P1|`A 32000` 后接 `B 1`，并发已判未闪或未知，脚本仍执行 B|回 dd91719|离线关闭 8f9f7ce，`spec11_only_a_shiny_result_permits_the_rest_of_the_hit_script` 验停止、副本归中、疑似闪光正常收尾|08|
|X04|X / 03、07、31 / P1|无补偿，准备跨越 1016→1017 ms，重建锚点丢失相位，迟到仍按 HOME|回 5ea1c8d|离线关闭 2b5fdbf 与 S01 同修，`spec31_prepare_keeps_the_original_event_phase_and_one_compensation` 覆盖 48 种时钟组合与顺延锚点|03|
|X05|X / 03、05、09 / P1|过场后需换队首，剩 301、最大等待 500、重测阈值 300。等待决定被改为过帧，绕过重开，错用起点模板|回 ≤5ea1c8d|离线关闭 bfc9165，`spec05_post_transition_switch_never_recaptures_with_the_original_template` 比较 299–301、499–501 和普通等待|04、07|
|X06|X 新旧配置 / 09、9C / P1|显式 `delayUpdates: []` 同传旧托管策略，旧表仍写入，72 变 70|回 ≤8f8ff80|离线关闭 a92d7c1，`modern_delay_lists_supersede_legacy_starter_updates_in_all_requests` 与预览回归验三入口|07|
|X07|X 数据保护 / 22、9C / P1|页面已有完整 TID 草稿，磁盘 `tid.json` 后来损坏。只检查请求，仍能覆盖原件|旧 ≤82905a3|离线关闭 295bdcc，`corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work` 验三入口、逐字节原件和可读旧版|09|
|X08|X `b9e8d75` / 08、9C / P1|跨页分别改物种、托管开关和起点，逐字段合并可能组成 493 托管或 387 托管从校正开始|回 b9e8d75|离线关闭 d7264d8，`hunt-review.test.ts` 6 个冲突和 9261 组组合，不冲突编辑仍保留|06|
|X09a|X 手动测种 / 15、25 / P2|连续停在 1/40、0/40、0/40，进度和结果分别缓存导致 7 个事件只收 4 个，重连显示旧进度|旧 7553a2c|离线关闭 e45bf75，`repeated_capture_starts_and_stops_each_advance_the_watermark`、`consecutive_manual_capture_stops_match_live_events_and_reconnect`|12|
|X09b|X 保活 / 18 / P2|连续两次测种手柄均占用，第二次相同告警被当作重复状态|旧 ≤dd91719|离线关闭 e45bf75，`each_capture_reports_the_same_keepalive_failure` 验每次均可见|12|
|X10|X Seed 编辑 / 03、15 / P1|试测时切 TID 子页、折叠过场或换托管，组件卸载未停试测。迟到的停止还可能停掉手动采集|旧 ≤82905a3|离线关闭 f75f5e8，`hunt-review.test.ts` 的编辑器卸载与异源停止序列，`consecutive_manual_capture_stops_match_live_events_and_reconnect` 验网关锁内来源|12|
|X11|X Seed 编辑 / 03、15 / P2|收起编辑卡后预览清理连未存模板一起释放，再保存找不到模板|旧 ≤82905a3|离线关闭 f75f5e8，`hiding_seed_preview_keeps_the_template_until_save_or_explicit_cancel` 验收起、重开与显式取消|12|
|X12|X Seed 编辑 / 03、08、15 / P1|普通和托管编辑复用同一槽名，旧保存回执把配置绑到另一模式|旧 ≤82905a3|离线关闭 f75f5e8，`hunt-review.test.ts` 的 Seed 绑定隔离，按模式、原 ID 与草稿匹配|03、06|
|X13|X 关窗 / LOCK / P2|首次排空失败，标题栏关闭被硬件锁一起拦截，不能按提示重试|回 d17bb08|离线关闭 c0c86b4，`main_close_can_retry_failed_drain_only_outside_close_and_install` 验 8 状态和 4 命令，仍拦截安装与硬件|05|
|X14|X 独立 ID 表 / 28 / P2|目标池 42 换成等长的 77，切页后仍用旧命中。结果未绑定完整查询和作业|旧 4634ebb|离线关闭 97a3301，`wave3-tools.test.ts` 验 Seed、时间、范围、等长池、取消与迟到，Edge 两种尺寸检视|12|
|X15|X 桌面时钟 / 08、14 / P1|生产 `VideoClock` 从毫秒回填微秒，64 眨后首键在下一拍 7482802.448 µs 之后仍放行|旧 b2945e8、b6938e2|离线关闭 1871516，`desktop_clock_keeps_submillisecond_time_on_the_video_origin`、`tid_first_input_rejects_the_first_microsecond_after_the_next_blink` 验 7482802 发 A、7482803 和 7482900 无输入|06、09|
|X16|X 编辑器 / LOCK / P1|停止发生在松开 A 或恢复串口写入时，同一次解释轮询仍向串口发 B|迁 3a51ca7|离线关闭 cb08eb9，`stopping_during_release_or_resume_prevents_the_next_physical_edge` 验两个阻塞点、拒绝继续和归中|05、13|
|X17|X 自动 TID / 22 / P2|范围 200 万、目标 905180、Delay 8190，锁 8193。大表首块后行偏移 8192，按 Adv 直取为空，换轮还会闪现旧号码|旧 7bfcac6、≤09dd20e|离线关闭 c3ef655，`tid-start.test.ts` 验密集、稀疏、错行和迟到。Edge 实际回显 905180、64988、03797|09|
|X18|X 启动页 / 15 / P2|模板 16 对区域 15，网关写 `why`，两页只读 `detail`。多项缺失或窄栏时无法读到比较双方|旧 d68240a，5ea1c8d 补网关|离线关闭 af1283f，`automatic_preflight_reports_both_template_edges_in_the_missing_item`、两页 8 组单缺与多缺、Edge 156 像素栏换行|12|
|X19|X `e00ab63` / 05 / P1|`_序号=1` 后 `_目标帧数=[4000][_序号]`，只取元素类型丢失常量长度，预检放行越界|回 e00ab63 未覆盖已知变量下标|离线关闭 7612956，原按整数求值对照。现由 `rejects_invalid_advance_before_any_controller_input` 验下标式声明一律首键前拒绝，普通动作下标见 X84|04|
|X20|X 自定义撞闪 / 31 / P1|撞闪函数内 `_闪帧=60`、余 9 帧；读取入口全文但只在主调用帧覆盖，函数仍等 60 秒|回 5ea1c8d|离线关闭 5eb153d，`spec31_adjusts_flash_in_the_entry_function_before_home` 验 7999/8000 ms、原件、导入与下次运行|03|
|X21a|X 录制 / 29、30 / P1|录上键得到 `UP DOWN`，编译为松开下。G03 仅验证可编译|迁 fba0a2e|离线关闭 2f990bc，`keyboard_hat_recordings_round_trip_through_editor_and_serial` 录制八方向各 100 ms 后 A 不带方向|13|
|X21b|X 脚本 / 29、30 / P1|按上再点右上，松开后继续脚本上键复活。方向帽只记末键，暂停按完整键名恢复|迁 1eb5eee、fba0a2e|离线关闭 2f990bc，`hat_chords_and_partial_releases_survive_pause_without_reviving_a_direction` 验八乘八组合和归中|13|
|X22|X 手动表 / 14、28 / P2|Seed 1/2、无测量时间，网关以生成时刻填绝对时间，导出也错|旧 939fed5|离线关闭 a9b9622，`manual_tid_only_reports_arrival_with_a_measurement` 验有无锚点、显式 0、12285 ms、大小表和 CSV|12|
|X23a|X 清记录 / LOOP、24 / P1|停机后清会话，先清再读运行号，重连回放已删时间轴和 TID 行表。只记末次删除时，连删 2、1 再收 2 的归档也复活|回 2d26725，缓存 7553a2c|离线关闭 4131877，`cleared_tid_history_does_not_reappear_on_reconnect`、`consecutive_exact_deletes_do_not_restore_a_late_archive`、`session_clear_at_round_change_preserves_the_next_tid_target`|09|
|X23b|X 清记录 / LOOP、24 / P2|清理发生在归档和停机广播之间，页面只在 stopped 清行表且漏单轮。样例还删活跃轮|旧 09dd20e，单轮 2d26725|离线关闭 4131877，`workspace-controls.test.ts` 验停机前后、精确轮、批量、迟到及活跃轮和手动表保留|09|
|X24|X 配置 / 09、9C / P1|同目录两个进程读 68/69，各自保存普通 70、托管 71，后写覆盖前写。样本清空也可被旧快照还原|迁 3705b07|离线关闭 9d9c257，`same_data_root_rejects_competing_writers_until_the_host_closes` 与 `data_root_lock_is_cross_process_and_released_without_running_destructors` 验同目录互斥和异常退出恢复。原生提示待桌面复核|12|
|X25|X `3a02d60` / 05、LOCK / P3|键盘待机样例测试引用不存在的触发脚本，文件预检加强后到不了接管分支|测 3a02d60|离线关闭 1382b34，`workspace-controls.test.ts` 用随包阿尔宙斯重验真实接管，不放宽准入|—|
|X26|X 脚本原版对照 / 05、30 / P2|库和主文件的 `$时长` 各为 100 和 5000，调用库函数错误按 A 5000 ms。解释器未区分定义方|迁 fba0a2e|离线关闭 187a777，`imported_durations_keep_their_own_values_across_calls_pause_and_restart` 验 A 101、B 5000、A 102，暂停热改与重入|13|
|X27|X 校准 / 26、9C / P1|读取后另存 new.json、reverse.txt 并换托管，应用建议时旧整份配置盖回 old.json 且写错模式|旧 ≤e54af4c|离线关闭 418ec28，`calibration_commits_only_the_threshold_for_the_latest_saved_mode`、`spec26_calibration.rs`、`wave3-tools.test.ts` 验同锁单项、失败原件及回读|08|
|X28|X 校正弹窗 / 03、05、10 / P2|上限 0、校正 11、重测 6，失焦保存变为 1、10、5，旧档 1001000 也降为 1000000。输入框范围偏离原版|旧 d68240a|离线关闭 a364749，`hunt-review.test.ts` 四组失焦反例和 `verify-hunt-draft.mjs` 的取消、确认、保存、重开。五次测种失败仍停机|04|
|X29|X `418ec28` / 05、09 / P1|`$页=[1]`、`$表=$页+$页`、`_目标帧数=$表[2]` 仍显示就绪。中间集合只留首元素类型，既漏越界又误拒第二个整数|回 e00ab63，7612956 仅补直接下标|离线关闭 4a4d366，原枚举拼接下标 84 组。`rejects_invalid_advance_before_any_controller_input`、`advance_integer_declarations_match_the_executed_controller_inputs` 验合法或非法下标式均不能声明推进量|04|
|X30|X `e00ab63` / 05、09、31 / P2|改网关、脚本或自动化公开契约，选测漏掉新增的 `advance_parameters`。原检查只验证已列出的目标|测 e00ab63|离线关闭 78db7e1，`test-affected.Tests.ps1` 反向枚举 Cargo 全部九个场景及三入口选测|—|
|X31|X `b1a8aac` / LOCK、29 / P3|Edge 切换样例时强求倒计时或未连接也开录，收到正确拒绝而中断走查|测 b1a8aac|离线关闭 22def31，`shots.mjs` 先断言空闲开录、忙或断开拒绝，再查切页和 StrictMode 后零泄漏，60/60|—|
|X32a|X `64456d6` / 9C / P3|Edge 旧夹具省略托管阈值，期待把普通 6.5 自动搬入托管，实际读到默认 5|测 46c3965 后过期|离线关闭 8698135，`verify-hunt-config.mjs` 验现行 4 和 6.5 两阈值、保存普通 0 后回读、托管跨物种及本轮冻结|—|
|X32b|X `64456d6` / 09 / P3|201 轮预览夹具仍等待浏览器自行计算 Last，卡在预期 66|测 6e5e484 后过期|离线关闭 8698135，`verify-hunt-compat.mjs` 对真实分页、划除命令与两次固定响应分别验 66、67。算法独立对照见验收报告|—|
|X32c|X `64456d6` / 14、24、26、27 / P3|旧版走查等待静态活帧自行推进，后续还选默认框、已退役的 TID 识别页|测 e3f9716 后过期|离线关闭 8698135，`verify-device-tools.mjs` 两种尺寸验事件推进、停止重开、只读性格与速度、校准取消和再试|—|
|X33a|X `64456d6` / 09 / P2|浏览器样例 387 两种模式同毫秒，划除普通读数后托管也被划除。旧键只含物种和时间|旧 4634ebb，6e5e484 分模式读取仍共用标记|离线关闭 8698135，`workspace-controls.test.ts` 的两种已保存模式、旧调用、恢复及清空后拒改|—|
|X33b|X `64456d6` / 09、LOOP / P2|浏览器清轮次后 493 两个样本一起消失。样本页直接查询会话摘要|旧 4634ebb|离线关闭 8698135，`workspace-controls.test.ts` 验清历史仍保留 81、79 及划除标记，仅清对应物种样本才消失|—|
|X34a|X 预审 `64456d6` / 05 / P1|过场后补帧，函数内或再次赋值 `$地下过帧 = 1`。仅主调用帧第一次赋值覆盖，实发 B 应为 A|迁 dd91719|离线关闭 a4a6b1a。`spec05_underground_local_in_an_entry_function_only_affects_that_run` 验四次复用，`spec09_numeric_switches_preserve_imports_and_following_expressions` 验整条替换、关闭时的原式和库隔离|04|
|X34b|X 预审 `64456d6` / 09 / P1|切换开关初值 0，注入 17 后分支再写 0，实发 B 但内部已翻转队首|回 5ea1c8d|离线关闭 a4a6b1a，`spec05_and_09_every_entry_switch_write_matches_the_actual_lead` 验 5 种写入位置与 4 段操作，实际报文 B、Y 改为 A、X|07|
|X35a|X 预审 `64456d6` / 05 / P1|`$参数=0` 后 `IF 0` 内写 1，再声明 `10/$参数`。预检顺序扫描所有赋值，能放行除零或反向拒绝合法脚本|回 e00ab63|离线关闭 9222669，原按条件核对分母、下标和类型。`rejects_invalid_advance_before_any_controller_input`、`advance_integer_declarations_match_the_executed_controller_inputs` 验两种条件下的计算式均拒绝|04|
|X35b|X 预审 `64456d6` / 05 / P2|返回 INT 的函数接收字符串或 `1/0`，预检只看返回类型。初改又误拒嵌套的合法 DOUBLE 实参|回 e00ab63|离线关闭 9222669。普通调用由 `spec05_integer_action_arguments_are_checked_inside_expressions` 核对实参，自动声明中的函数调用见 X37|04|
|X35c|X `090e821` 上的分支修复草稿 / 05、30 / P1|`FOR 1` 先 BREAK 后声明，或计数器 `$i=1 TO 1`、仅 `$i==0` 声明，脚本成功结束却只按 A 1 ms。遗漏跳转、计数器遮蔽与跨轮读值|回 本次未提交草稿|离线关闭 9222669。历史回归 `a_counted_guard_sees_the_iteration_variable_and_not_the_outer_value` 枚举 64 组实发 38/1 ms，`integer_declarations_must_run_once_on_the_selected_path` 验多层跳转、空路径及重复只读|04|
|X35d|X `090e821` 上的分支修复草稿 / 05、09、31 / P1|默认 1000 时进入 `IF _目标帧数>300` 写切换开关，注入 37 后漏写，内部仍翻转。过场和瞬移槽同类|回 本次未提交草稿|离线关闭 9222669。`spec05_advance_declaration_is_required_independently_of_active_switches` 验过场和同步组合，`sync_injection_requires_real_main_script_initializers` 验两个同步模式及关闭时的条件声明|04、07|
|X35e|X `090e821` 上的分支修复草稿 / 09、21 / P1|首轮无体型，切换开关为 0 才声明推进量。另存身高 0–254 后次轮仍用独立布尔值，错误锁另一表 0|回 本次未提交草稿|离线关闭 9222669。原条件目标声明现首轮拒绝。`spec09_new_body_filter_reuses_only_the_frozen_scripts_executable_paths` 以顶层目标、缺换队首开关的脚本验真实保存和第二轮锁定当前表 2、两次 A、无 B|07|
|X36a|X 预审 `64456d6` / 18 / P2|TID 自动捕获首次归中超时，尚未进入第 10 眨回调即返回，日志与警告均 0 条|迁 7bfcac6|离线关闭 f521302，`keepalive_lease_failures_are_reported_before_capture` 验超时与占锁两类停机、各一日志一警告及零游戏键，`cancellation_or_video_change_during_takeover_has_no_keepalive_warning` 验取消与换代|09|
|X36b|X `a4a6b1a` / 18、LOCK / P2|自动定点在接管归中写出时取消，外层拦截所有错误，额外记录「眨眼保活租约失败：运行已取消」|旧 dd91719|离线关闭 f521302，`spec18_only_failed_controller_takeover_warns_about_the_blink_lease` 验只有实际占锁失败才产生警告|05|
|X37|X `f521302` / 05 / P1|`_目标帧数=初始帧()` 的函数会按 B，或切换后下标越界。运行时在右值产生副作用后才覆盖参数|迁 dd91719|离线关闭 f8c4901，旧自动副本由 B、A 变为仅 A。`spec05_preflight_and_start_agree_with_zero_reports` 验现行自动准入拒绝。`spec05_expressions_block_automatic_advance_but_keep_ordinary_rhs_effects`、`spec05_execution_copy_preserves_source_and_imports` 分别验普通覆盖先按 B 与底层替换只按 A 17/37 ms|04|
|X38|X 预审 `64456d6`、B2.3 的提示 / 09、17 / P3|S03b 范围缩至 1，仅同步表 0 仍可达，过滤后只提示没有候选，丢失换队首原因|回 bfc9165 只修抢锁|离线关闭 090e821，`spec09_only_an_otherwise_reachable_lead_switch_explains_the_empty_search` 验停机详情、Delay 2 和 off 反向对照、零游戏键|07|
|X39|X `090e821` 上的执行前检查 / 05、10 / P3|校正失败夹具跳过预检并将只有 `B 1` 的脚本塞入过帧槽，执行前复核后暴露无法注入|测 ffb229e|离线关闭 9222669，`spec10_transition_failure_restarts_while_normal_failure_recaptures_in_place` 验实际注入 2 后按一次 B，原校正超时、重开、补救断言均保留|—|
|X40|X 独立预审 `d43476f` / 21、32 / P2|飘飘球及 7 种化石目标卡片显示无保底 V。原版和 Rust 均为 3V，仅前端预设抄成 0|旧 d68240a|离线关闭 510bbd4，`hunt-spec.test.ts` 渲染 47 种目标。Edge 两种尺寸共 94 次选择，16 处错误归零，生成算法不变|—|
|X41a|X 独立预审 `d43476f` / 05 / P2|`FOR 2` 先声明、按 A 再 `BREAK`，或常真 `WHILE` 声明后直接跳出。按循环上限误推重复写，漏掉计数器只选一轮的分支|回 9222669|离线关闭 406d75a。历史回归 `counted_guards_admit_exactly_one_real_parameter_write` 验 720 组和大跨度，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 以达克莱伊 295、Delay 258 验网关发 A 37 ms 后归中|04|
|X41b|X 独立预审 `d43476f` / 05 / P2|`$x=0`、`$y=1`、`FOR 2` 内 `$x=$y`，之后 `IF $x` 声明。未区分循环外不变的读数与被改写的变量，误拒合法副本|回 9222669|离线关闭 406d75a。历史回归 `spec05_loop_declaration_drives_one_real_advance_press` 验复制、跳过首轮、次轮退出和单轮声明等六个副本均实发一次 A 37 ms|04|
|X41c|X `510bbd4` 后隔离草稿 / 05 / P1|`$x=2`，`$i=0 TO 1` 中条件 `$i!=$x`，用空环境将外部变量当成 0，可能准入重复写入|回 本次未提交草稿|离线关闭 406d75a，`rejects_invalid_advance_before_any_controller_input` 验未经证明的比较不能当作常量边界，启动前零报文|04|
|X42|X 验收 `d43476f`、`4db5db1` / 工具 / P2|显式限制 `CARGO_BUILD_JOBS=1` 后选测仍发 `-j 4`。两次全量在不同宿主目标报缺少 rlib，无法用环境变量降低并发。未证实操作系统层原因|测 397eaca|离线关闭 43baf54，`test-affected.Tests.ps1` 验默认 2 及指定 1/2/4，选测 22 项。原库重链和全空缓存两路构建各通过 93 项|—|
|X43|X 独立预审 `4db5db1` / 05 / P2|`FOR $i=1 TO 2` 第二轮写入推进量，第一轮 `ELSE` 只写 `$计数=0`。X41a 把无关统计当成参数写入|回 9222669，406d75a 仅部分覆盖|离线关闭 76a165d。历史回归 `unrelated_loop_writes_do_not_count_as_parameter_writes` 验 128 组，`spec05_loop_declaration_drives_one_real_advance_press` 增验仅按一次 A 37 ms 和归中|04|
|X44a|X 独立预审 `4db5db1` / 05、09 / P1|493、Seed 两半 1/2、noSync、勤奋、体型 119/68、Delay 0、上限 100。锁同步 37，函数在小于 50 时将 `$$允许` 清零，跳过唯一开关，只发 B 却提交换队首。X35d 漏掉调用|回 5ea1c8d，e00ab63 暂拒分支，9222669 重现|离线关闭 f57080d，`spec09_called_input_guards_are_rejected_before_the_seed_script` 验同步、关闭及游走槽，`spec09_called_guard_cannot_commit_a_skipped_lead_switch` 验 37/100、两队首、直驱副本和预检拦截，`spec05_and_09_skipped_task_inputs_cannot_finish_as_success` 验三类遗漏|04、07|
|X44b|X 独立预审 `4db5db1` / 05、30 / P2|`$允许=0`，调用写 1 后仅在允许时声明推进量。沿用调用前的值，误拒实际会执行的声明。反向则会误放|回 9222669 的条件追踪漏调用|离线关闭 f57080d。历史回归 `called_writes_determine_whether_the_only_initializer_runs` 验 64 组，`function_effects_respect_scope_and_the_actual_call_site` 验形参、导入库、间接调用与后续覆盖|04|
|X44c|X `4db5db1` 扩展 / 09、30 / P1|入口整数开关已声明，调用把它重写成字符串或布尔。只检入口同名赋值，执行器才报类型错误|回 5ea1c8d，e00ab63 漏函数内重写|离线关闭 f57080d。`sync_injection_requires_real_main_script_initializers` 验开启与关闭同步，`spec09_switch_expressions_block_only_the_enabled_override` 验入口函数中的非法写回|07|
|X44d|X `4db5db1` 扩展 / 05、09 / P1|两轮各先读 `$$门` 再调用函数清零，循环后按最后读数声明。旧判定漏算上轮末尾的调用，沿用第一轮真值|回 9222669|离线关闭 f57080d。历史回归 `call_effects_follow_replacements_short_circuits_and_loop_boundaries` 验 2/17 轮、提前退出与跨度 2147483647，未知递归不据此放行|04、07|
|X44e|X `76a165d` 后调用追踪草稿 / 05、09 / P1|`_目标帧数=改()` 中的函数把门从 0 改成 1。自动副本替换右值后并不调用，初稿仍按已调用放行换队首|回 本次未提交草稿|离线关闭 f57080d。历史回归 `call_effects_follow_replacements_short_circuits_and_loop_boundaries` 对比实际覆盖前后、入口赋值和 A 37 ms，X37 原用例保留|04、07|
|X44f|X `76a165d` 后调用追踪草稿 / 05 / P2|`IF 1 OR 改()`、函数内 `IF 0` 的写入被当成可能改变条件，误拒合法脚本。直接包装一层调用也会丢失常量|回 本次未提交草稿|离线关闭 f57080d。历史回归 `call_effects_follow_replacements_short_circuits_and_loop_boundaries` 验字面短路、死分支、嵌套与相反初值|04|
|X45|X 独立预审 `b39e19c` / 21、32 / P1|493、黄金 Seed、范围和等待 102、Delay 100。编号 0 加旧文字「有一点点爱慕虚荣」。页面和独立表只认 0，自动取并集，误锁个性 26 的 Adv 100 并按 A|旧 ac2f576，独立表 939fed5|离线关闭 0247c73，`spec21_characteristic_ids_take_priority_over_legacy_labels` 验 30×30 和旧译名，`spec21_characteristic_ids_win_in_both_searches_and_on_the_wire` 验 6 组保存、双入口和按键，`hunt-compat.test.ts` 验页面|07|
|X46a|X 独立预审 `b39e19c` / 15、18 / P2|主角在 2000 ms 闭眼，2100、2710 的睁眼像素相同，4000 再闭眼。去重后未结束冷却，第二眨丢失。原版也可复现|旧 归档 5d926c9，Rust 1eb5eee|离线关闭 a33fb08，`spec15_repeated_open_frames_preserve_each_player_blink` 验单双眨和三个睁眼时间，`spec15_repeated_closed_frames_do_not_invent_a_double_or_another_blink` 验重复闭眼。实际画面频率未知|12|
|X46b|X 独立预审 `b39e19c` / 14、23 / P2|小卡比兽 64 眨黄金语料仅加一张相同睁眼帧时漏掉 12794 ms，逐眨加则仅 32/64。与 X46a 共因，末眨规则独立|旧 归档 5d926c9，Rust 1eb5eee|离线关闭 a33fb08，`spec23_repeated_open_frames_keep_all_64_closures_and_the_seed` 验逐眨时间、Seed 及末眨闭眼 Adv 0。另测 30/60 FPS 稳定与单像素变化均 64/64|09|
|X47a|X 独立预审 `b39e19c` / 14、24、31 / P2|取名用 `_闪帧=1+1` 后按 A，原版可执行，网关却套用定点固定等待限制，预检和启动均误拒|迁 0843ab7，接线 e9cba5a|离线关闭 f34a443，`spec14_naming_may_use_a_normal_expression_named_flash` 验五种参数、Adv 2 的 A 和归中|09|
|X47b|X `b39e19c` 扩展 / 05、31 / P2|同名表达式放测种、过帧、过场、反查、逃跑及撞闪槽。以前六槽都拒绝，浏览器预览又将撞闪错误当作 0|迁 0843ab7，预览 ≤3a02d60|离线关闭 f34a443，`spec31_only_the_hit_slot_interprets_the_flash_header` 验只有撞闪拒绝、启动零报文，`spec31_flash_header_is_only_a_deadline_in_the_shiny_slot` 验固定数边界，`preflight.test.ts` 验样例|04|
|X48a|X 独立预审 `b39e19c` / 21、9C / P2|能力值上限 0 或下限 1000 只检查区间顺序，覆盖旧档，测完 40 眨发 L 三次后无候选。下限 0 或上限 1000 还能命中并按 A|旧 4128979、b2945e8|离线关闭 062953a，`spec21_stat_bounds_are_checked_per_field_and_per_group` 枚举 294 组，`spec21_stat_bounds_block_before_seed_and_do_not_drop_other_groups` 验多组和零报文，`preflight.test.ts` 验样例|07|
|X48b|X `b39e19c` 扩展 / 21、9C / P2|独立表及预设把空能力值边界代为 0、9999。公共或第二组条件中的 0、1000 可发布查询、替换有效预设|旧 939fed5|离线关闭 062953a，`static_stat_bounds_reject_out_of_range_in_common_and_additional_filters` 验四种越界，`spec9c_stat_bounds_cannot_replace_a_saved_target_or_a_static_preset` 验预设、原件及单项更新|07|
|X48c|X 独立预审 `b39e19c` / 9C、21 / P2|旧档 `statMin:0` 在条件卡片触发数组方法异常。未校验原始组字段，错误长度、标量和非法元素可落盘。存在旧档或绕过正常编辑器时触发|旧 4128979，页面 0ccb337|离线关闭 062953a，`spec9c_malformed_target_arrays_never_reach_the_editor_or_replace_settings` 验九类字段、原字节、合法空值和扩展，`preflight.test.ts` 验样例|—|
|X48d|X `f34a443` 扩展 / 9C、21 / P2|个体值 32、体型倒置或特性 3 可覆盖旧配置，预览还会先把越界体型视作不限。保存时没有检查条件值|旧 4128979|离线关闭 062953a，`spec9c_malformed_target_arrays_never_reach_the_editor_or_replace_settings` 另验 IV、体型、编号、枚举与 100 种合法组合，`preflight.test.ts` 验三入口|—|
|X49a|X 独立预审 `b39e19c`，复核 `062953a` / 05 / P2|初始 `$门=0`，计数 1～2，仅 0 时 BREAK，轮末写 1。循环外按开关声明一次。分段检查只保留唯一写入轮，丢失稳定的轮末值|回 9222669，406d75a 未覆盖|离线关闭 0025d30。历史回归 `constant_flag_loops_match_the_actual_injection_and_input` 对照轮末值，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验 295 帧目标与 A 37 ms|04|
|X49b|X 独立预审 `b39e19c`，复核 `062953a` / 05 / P2|循环两轮，仅第一轮置 1，按开关声明后轮末清零。只按计数器判次数，误拒跨轮条件决定的唯一写入|回 9222669，406d75a 未覆盖|离线关闭 0025d30。历史回归 `constant_flag_loops_match_the_actual_injection_and_input` 验正负步长、跳转、内外两种声明共 2560 组与超大边界，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验第二轮声明|04|
|X49c|X 独立预审 `b39e19c`，扩展 12-15 `062953a` / 05、09 / P2|`$y=0 OR 改()`，函数写 1 后条件才满足。只要调用前有短路指令，就把确定的条件当成未知。嵌套时还要按优先级逐层判定|回 f57080d 的调用追踪仍误拒，旧预检 5ea1c8d 只看头部|离线关闭 0025d30。历史回归 `short_circuit_calls_only_change_the_gate_if_evaluated`、`nested_short_circuit_calls_use_each_left_operand` 验 64＋32 组和三类未知，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验右侧调用|04|
|X49d|X 12-15 `062953a` 后隔离草稿 / 05 / P1|初值 0，三轮中第三轮先写 1，开关为真时声明，轮末写 1。反向检查漏掉第二轮已声明，误放重复写入。只在隔离试验中出现|回 本次未提交草稿|离线关闭 0025d30。历史回归 `constant_flag_loops_match_the_actual_injection_and_input` 验重复写入，`rejects_invalid_advance_before_any_controller_input` 验预检、启动和零报文|04|
|X50a|X 12-15 独立预审 `673fb21` / 22、9C / P1|磁盘 `[]` 或 `[[654321],"custom.json",100]` 按序补成 TID 配置，缓存草稿 123456 覆盖原件。X07 对语法损坏的防护漏掉位置数组|旧 4128979，295bdcc 未覆盖|离线关闭 5afe9db，`corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work` 核对四入口、重复键、BOM 及旧对象|09|
|X50b|X 12-15 `673fb21` / 22、LOCK、9C / P1|预检通过后接管中途原件被写坏，TID 仍提交并返回运行号。待提交对象未复查原件|回 2821d53|离线关闭 5afe9db，`prepared_tid_preserves_damage_during_takeover` 与 `tid_start_commits_only_after_takeover_and_worker_admission` 验旧文件、无准备事件、零游戏键与释放|09|
|X50c|X 12-15 `673fb21` / 08、9C / P1|定点或托管已完成合并，提交前文件只剩左花括号，旧事务仍成功写回。两个入口共用未复查的待提交设置|回 556d07a|离线关闭 5afe9db，`prepared_hunt_and_starter_configs_preserve_damage_during_takeover` 验两模式均保留原始字节|—|
|X51|X 12-15 独立预审 `673fb21` / 06、LOCK / P2|第 0 轮断流，串口首报或 HOME 失败。运行器先排空并丢掉清理结果，网关只向弹窗和通知发视频错误|旧 01dd053|离线关闭 b3042b2，`video_fault_parks_controller_and_notifies_during_preparation_and_wait`、`tid_preparation_keeps_video_and_neutral_failures_in_the_round_zero_report` 验 HOME 时序、失败与未确认、重连及通知|05|
|X52a|X 12-15 `b3042b2` / LOOP、22、9C / P1|定点与 TID 轮次填 `["infinite"]` 或 `["count",2]` 被当成有名称的轮次对象。磁盘与提交均接受|旧 4128979|离线关闭 05414de，`tid_drafts_cannot_reset_saved_targets_or_scripts`、`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 验三种轮次与文件保护|—|
|X52b|X 12-15 `b3042b2` / 01、09、22、9C / P1|起点写成 `{"script":null}`，或 Delay 策略写成 `{"fixed":null}`，枚举按对象解码，启动和保存都误认成有效选择|旧 4128979|离线关闭 05414de，`corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work`、`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 验起点、策略和多候选选项|—|
|X52c|X 12-15 `b3042b2` / 21、9C / P1|`target:[387,[{}]]` 位置数组能通过保存并在下一次编辑时改写原件。没有要求目标对象按名读取|旧 4128979|离线关闭 05414de，`empty_or_truncated_full_requests_cannot_reset_saved_player_settings`、`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 验草稿与已有文件|—|
|X52d|X 12-15 独立预审 `673fb21`，复核 `b3042b2` / 10、9C / P1|四个字段齐全但 `onFail:"oops"`。存储只检查字符串类型，运行器把未知值当进入下一轮，可能丢掉本轮补救机会|旧 4128979|离线关闭 05414de，`empty_or_truncated_full_requests_cannot_reset_saved_player_settings` 与 `invalid_documents_cannot_be_hidden_or_replaced_by_any_entry`。自 d68240a 起类型契约仅 nextRound 和 reseed|04|
|X52e|X 12-15 `b3042b2` / 09、9C / P2|`syncMode:"oops"` 能覆盖原配置。有效选项只在普通运行预检中检查|旧 4128979|离线关闭 05414de，`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 核对单项和整档读写，三种合法状态由 `legal_hunt_pairs_reach_the_expected_slot_and_trigger` 覆盖|—|
|X52f|X 12-15 `b3042b2` / 9C、24 / P1|OCR 文件 `[1,{}]`、框或矩形为位置数组，编辑另一个框后整份文件被改写。读取按顺序匹配字段|旧 4128979|离线关闭 05414de，`positional_ocr_data_cannot_be_rewritten_as_named_regions`，另验 `ocr_regions_use_legacy_defaults_and_source_pixel_overrides` 中退役区域被忽略|12|
|X52g|X 12-15 `b3042b2` 同轮工作稿 / 9C / P3|OCR 版本 2 或矩形越界时拒绝读写，但只报原因，漏掉备份和重配提示|旧 4128979|离线关闭 05414de，`positional_ocr_data_cannot_be_rewritten_as_named_regions` 验版本、坐标和保护提示|—|
|X52h|X 12-15 `b3042b2` / 09、10、22、9C / P2|样例把位置轮次、对象起点或未知选项保存为回放设置。按钮入口只查缺字段，未核对已填写的类型|旧 ≤82905a3|离线关闭 05414de，`preflight.test.ts` 逐个核对两个任务的保存、预检、启动及原配置|—|
|X53a|X 12-15 独立预审 `673fb21` / 05 / P2|两轮、初值 0、轮末置 1，按 `$门==1` 或 `$门!=0` 声明一次。比较式强制要求一边是只读计数器，X49b 只接受裸开关|回 9222669，0025d30 覆盖不足|离线关闭 8dac607。历史回归 `spec05_loop_flag_comparisons_follow_the_previous_pass` 及 `spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验 37 ms 实发|04|
|X53b|X 12-15 独立预审 `673fb21` / 05、09 / P2|函数在 `(0 OR 改()) OR 0` 或首个 IF 条件写入开关，声明一次却拒绝。X49c 只沿赋值的右子树找调用|回 f57080d，0025d30 覆盖不足|离线关闭 8dac607。历史回归 `spec05_short_circuit_calls_follow_both_subtrees_and_if_conditions`、`spec05_short_circuit_writes_cannot_prove_a_skipped_branch`、`spec05_loop_advance_reaches_the_wire_after_gateway_admission`|04|
|X54a|X 12-15 独立预审 `1007dc8` / 19 / P2|锁定和反查都是 Adv 20，候选编号同为 `1:20`，停机证据按编号找到普通行。反查沿用搜索行的命名|迁 ac2f576|离线关闭 e8874d4，`spec19_reverse_evidence_keeps_its_row_in_selection_copy_and_export` 和 `normal_reverse_freezes_filter_then_shiny_reverse_stops_without_more_bytes` 验同帧、错帧和保护停机|10|
|X54b|X 12-15 独立预审 `1007dc8` / 19 / P2|锁 20 实测 20 或 22，分页按行号能查到，复制返回 0，快照、轮次和会话导出都漏实测。导出仍读追加反查前的表|迁 939fed5|离线关闭 e8874d4，`spec19_reverse_evidence_keeps_its_row_in_selection_copy_and_export` 核对 TSV 和四种范围的真实 CSV|10|
|X54c|X 12-15 `1007dc8` / 19 / P2|第 101 行为反查，第一页有同 Adv 行。证据按钮未翻页，候选编号和快照行号混用|旧 e55a184|离线关闭 e8874d4，`verify-records-logs.mjs` 验证据与停机按钮跨页定位、切回锁定行及复制目标|10|
|X54d|X 12-15 `1007dc8` / 19 / P3|真实唯一命中只有 `unique`，页面要求同时有 `matched`，不显示唯一徽标|迁 ac2f576 与 4634ebb 组合|离线关闭 e8874d4，`verify-records-logs.mjs` 只给唯一标签，检查实测行文案|10|
|X54e|X 12-15 `1007dc8` / 19、LOOP / P3|样例连续同物种两轮沿用同一组候选编号，反查保护又直接替换锁定行。无法复现桌面双行选择|测 e3f9716|离线关闭 e8874d4，`workspace-controls.test.ts` 检查跨轮唯一、同帧分行与停机证据|—|
|X54f|X 12-15 `1007dc8` / 19 / P3|样例用不存在的快照行号复制，仍写空摘要覆盖剪贴板。空结果判断只看候选编号|测 e55a184、4634ebb|离线关闭 e8874d4，`workspace-controls.test.ts` 先命中再落空，只写一次|—|
|X55a|X 12-15 独立预审 `1007dc8` / 05、09 / P2|初值 0，循环两轮，开关为真时声明并按 A，轮末加 1。跨轮只识别常量写入，漏掉第二轮唯一声明|回 9222669 覆盖不足|离线关闭 a81545e。历史回归 `spec05_counted_gate_updates_follow_the_real_pass`、`spec05_counted_gate_keeps_the_last_value_and_counter_scope` 与 `spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验更新顺序、计数器与实发|04|
|X55b|X 12-15 独立预审 `1007dc8` / 05 / P2|门、开均初始 0，循环两轮按门给开赋 1 或 0，轮末门置 1。循环外按开声明并按 A。反向扫描错过轮末更新|回 9222669 覆盖不足|离线关闭 a81545e。历史回归 `spec05_last_conditional_assignment_drives_the_gate_after_the_loop`、`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验 0、1 和多轮与注入 37 ms|04|
|X55c|X 12-15 独立预审 `1007dc8` / 05、09 / P2|`$x=NOT (0 OR 改())`，函数置门为 1 并返回 1，按门声明。未穿过外层 NOT 追踪实际调用|回 f57080d，8dac607 未覆盖|离线关闭 a81545e。历史回归 `spec05_wrapped_short_circuit_calls_still_follow_evaluation_order`、`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验实际短路与按键|04|
|X55d|X 12-15 `1007dc8` 后隔离草稿 / 05、09 / P1|门初始 0，改写 1 返回 0。`$x=NOT ($$门 OR 改())` 后按 `$$门 AND NOT $x` 声明。以新门值重算先前入栈的左值会误放，实际未声明|回 本次未提交草稿|离线关闭 a81545e。历史回归 `spec05_wrapped_short_circuit_calls_still_follow_evaluation_order` 和 `rejects_invalid_advance_before_any_controller_input` 验实际跳过及首键前拦截|04|
|X56a|X 12-15 `1007dc8` → `a81545e` / 05 / P2|门初始 0，两轮开头门等于 2 则 CONTINUE，门为真时声明并按 A，轮末置 1。含跳转的路径仍可能误拒|回 5ea1c8d，9222669 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56b|X 12-15 `1007dc8` → `a81545e` / 05 / P2|门初始 0，两轮只在门非零时声明并按 A，轮末加 1073741824。可能有 32 位回绕，等差计算拒绝证明唯一命中|回 5ea1c8d，a81545e 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56c|X 12-15 `1007dc8` → `a81545e` / 05 / P2|开初始 0，三轮按开是否不等于 1 写入 1 或 0，循环后按开声明并按 A。分支反过来改变下一轮条件，无稳定常量|回 5ea1c8d，9222669 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56d|X 12-15 `1007dc8` → `a81545e` / 05 / P2|门初始 0，改写 0 返回 0。`$x=NOT ($$门 OR 改())` 后按 x 声明并按 A。预检只推断返回类型，不能证明返回值|回 5ea1c8d，f57080d 未覆盖|契约变更结案，需前移声明。历史上 a81545e 的 `spec05_leading_constant_keeps_the_action_inside_the_guard` 验返回值替代写法，原因见下|04|
|X56e|X 12-15 `beecd48` 追加差分 / 05 / P2|`$a=0`、`$b=1`，两轮按 a 声明并按 A，轮末 `$a=$b`。变量互赋未按稳定常量传播，第二轮的唯一声明被拒|回 5ea1c8d，9222669 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56f|X 12-15 `beecd48` 追加差分 / 05 / P2|`$a=0`、`$b=1`，两轮按 `$a OR $b` 声明并按 A，轮末 b 清零。分段不跟踪复合条件两侧的跨轮变化|回 5ea1c8d，9222669 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56g|X 12-15 `beecd48` 追加差分 / 05 / P2|`$a=1`，计数器 i 从 1 到 2，只在 `$i==$a` 时声明并按 A。阈值只认整数常量，不能假定外部值在循环内不变|回 5ea1c8d，406d75a 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。四轮同类写法由 918e1af 与 X71 同测。现按契约前移，见下|04|
|X56h|X 12-15 `beecd48` 追加差分 / 05 / P2|a 初值 0，三轮中第 2 轮先清零，按 a 声明并按 A，轮末 a 加 1。条件复位打断等差更新，误拒第三轮的唯一声明|回 5ea1c8d，a81545e 未覆盖|离线关闭 9d8bf8f，曾原位按 A 37 ms。现按契约前移，见下|04|
|X56i|X 12-15 `beecd48` 追加差分 / 05 / P2|门和 y 初值 0，`IF $y` 后 `ELIF 改()` 写门 1、返回 1，条件链外按门声明并按 A。未跟踪前序分支是否会跳过该调用|回 5ea1c8d，f57080d 未覆盖|契约变更结案，需前移声明。历史上 beecd48 的隔离对照与 `spec05_leading_constant_keeps_the_action_inside_the_guard` 的前移方法见下|04|
|X56j|X 12-15 `8a040e7` → `9d8bf8f` / 05 / P2|a=0、b=1，两轮开头 a=b，按 a 声明并按 A，随后 BREAK。跳转与复制共存时无法从计数器独立推断退出点|回 5ea1c8d，9d8bf8f 未覆盖|契约变更结案，需前移声明。历史上 9d8bf8f 的隔离对照及 `spec05_leading_constant_keeps_the_action_inside_the_guard` 的替代写法见下|04|
|X56k|X 12-15 `8a040e7` → `9d8bf8f` / 05 / P2|a=0、b=1，四轮中先 a=b，按 a 置门为 1 或 0，再 b=a，循环外按门声明并按 A。长区间内的反馈、复合条件和多次改写未证明稳定|回 5ea1c8d，9d8bf8f 未覆盖|契约变更结案，需前移声明。历史上 9d8bf8f 的隔离对照及 `spec05_leading_constant_keeps_the_action_inside_the_guard` 的替代写法见下|04|
|X56l|X 12-15 独立复审 `2d2e2e7` / 05 / P2|四轮从 1 开始，先 `$g=$i`，再按 `$g==1` 声明并按 A。副本随计数器改写，当时只识别直接比较和等差增减，不能直接套用 X71|回 5ea1c8d，918e1af 未覆盖|契约变更结案，需前移声明。历史上 a3ffdda 的 `spec05_leading_constant_keeps_the_action_inside_the_guard` 验前移声明。复制前后的读数可能跨轮，不能一律将副本替换为当前计数器|04|
|X56m|X 12-15 独立复审 `2d2e2e7` / 05 / P2|函数返回 0，`$v=(1 AND f()) OR 1` 后按 v 声明并按 A。即使结果必为真，预检仍保守处理含调用的复合表达式|回 5ea1c8d，f57080d 未覆盖|契约变更结案，需前移声明。历史上 a3ffdda 的 `spec05_leading_constant_keeps_the_action_inside_the_guard` 验前移声明。左侧调用仍会执行，不能折叠后跳过其写入和失败路径|04|
|X56n|X 12-15 独立复审 `bdcebf9` / 05 / P2|g 初值 0，两轮开头按 g 声明并按 A，轮末置 1。仅加外层 IF 1 或单轮 FOR 就误拒。短循环按轮分析只处理顶层|回 5ea1c8d，9d8bf8f 未覆盖嵌套|契约变更结案，需前移声明。历史上 bdcebf9 [四种形态的 16 个网关实跑和六版参数对照](records/STABILITY_VALIDATION.md#x56n-短循环包在必经的外层时被拒绝)。a3ffdda 的 `spec05_leading_constant_keeps_the_action_inside_the_guard` 覆盖同类前移方法。原分析需证明外层不重入且不改变绑定|04|
|X56o|X 12-15 `2ca68ea` 后隔离整改 / 05 / P2|检查函数给共享计数加 1，外层包装始终返回 9。循环按包装结果小于 3 继续，退出后计数等于 1 才声明，原位脚本只按一次 A。预检不推算任意外层返回值|回 7777a3f，排除 X78e 后不再假定只调用一次|契约变更结案，需前移声明。历史上 7777a3f 的 `spec05_while_calls_must_compare_the_return_of_the_actual_writer` 和 `spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验前移常量后按 A 37 ms。直接将包装函数当作透传会误放，见下|04|
|X56p|X 12-15 `2ca68ea` 追加差分 / 05 / P2|计数从 0 开始，循环判断为 1 AND 检查结果小于 3，或在循环体写入 4。分别只有 3、5 能在退出后按一次 A。预检未证明复合短路或非等差反馈的终值|回 5ea1c8d，e00ab63 至 2ca68ea 仍拒绝|契约变更结案，需前移声明。历史上 7777a3f 的 `spec05_while_calls_do_not_leak_the_first_pass_through_other_paths` 验条件变动及前移，另实跑两例。随轮次改变的左值或其他写入可能跳过调用，见下|04|
|X57a|X 12-15 独立预审 `beecd48` / 9C、32 / P1|`hunt.json` 先写残缺档案再写完整同名档案，改一次校准阈值就覆盖原件。转 JSON 值时合并了重复名称，条件、轮次和策略表也受影响|旧 4128979，46c3965 未覆盖|离线关闭 9ca2339，`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 验根对象、转义后同名、条件数组与策略，以及校准、启动和样本操作逐字节拒写|12|
|X57b|X 12-15 `beecd48` / 22、9C / P1|`tid.json` 取名槽先写文件名再写同名空值。顶层原件检查挡不住脚本字典合并|旧 4128979，5afe9db 未覆盖|离线关闭 9ca2339，`corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work` 验缓存草稿不能覆盖原件，旧版仍可读|09|
|X57c|X 12-15 `beecd48` / 24、27、9C / P1|`hp` 区域或其坐标重名，保存另一框后丢失原值。忽略废弃框时先合并了有效框|旧 4128979，dd91719 也先转值|离线关闭 9ca2339，`duplicate_active_fields_abort_writes_but_retired_fields_stay_ignored` 验 BOM、区域、尺寸、坐标、退役字段与文件字节|12|
|X57d|X 12-15 `beecd48` / 09、9C / P1|387 的普通桶后再写同名空桶或重复物种，读取就会吞掉首桶。模式与物种都直接解成映射|旧 4128979|离线关闭 9ca2339，`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 验载入、划除、清空和配置联动失败后仍保留两文件|12|
|X57e|X 12-15 `beecd48` / 21、9C / P1|预设里一种异色条件重名，读取时只剩最后一项，保存其它条目时永久丢失|旧 4128979|离线关闭 9ca2339，`duplicate_fields_in_presets_preferences_and_switches_keep_the_original` 验列表内的对象及完整保存保护|—|
|X57f|X 12-15 `beecd48` / 9C / P2|设备偏好同一字段先假后真，全量写入未复核原件，导致无法还原之前的选择|旧 4128979|离线关闭 9ca2339，`duplicate_fields_in_presets_preferences_and_switches_keep_the_original` 验读取和直接保存都拒绝|—|
|X57g|X 12-15 `beecd48` / 16、9C / P1|两类通知文件含相互矛盾的同名开关，原先后值覆盖前值且允许写入|旧 4128979|离线关闭 9ca2339，`duplicate_fields_in_presets_preferences_and_switches_keep_the_original` 用合成开关验两种文件均拒写，错误不回显内容|11|
|X58|X 12-15 独立预审 `beecd48` / 14、22 / P2|809900 在 Adv 2，Delay 2。1.5 亿帧的稀疏表已填满首块仍扫描余下范围，Release 搜索 19.514 秒，过帧不取名|回 dd91719 引入稀疏表后沿用全扫|离线关闭 bbb86f5，`sparse_search_ends_after_the_preview_and_earliest_reachable_target`、`sparse_search_checks_stop_and_video_before_publishing_a_hit` 与 `range_bounds_and_large_scan_reach_final_candidate` 验首块、第二块、全表、末帧和故障|09|
|X59|X 12-15 独立预审 `beecd48` / 08、21 / P2|21 组可保存，普通和托管却预检缺失。将条件数限于 20，原版只限制运行详情的展示行数|迁 b2945e8|离线关闭 8a244ac，`spec21_automatic_targets_validate_every_group_without_a_display_limit`、`spec21_hunt_keeps_late_and_overlapping_indices_beyond_the_twentieth_group` 验锁定、回读与实发，`static_filters_use_common_predicate_and_report_all_groups` 验独立表位宽|06、12|
|X60a|X 12-15 `beecd48` 网关追查 / 09、9C / P1|直连网关传 `[387]` 可清空样本，顶层数组也被当成写入、删除或设置请求。Tauri 宿主已拦截顶层非对象|旧 7553a2c 起直连分发未检查，具体命令陆续接入|离线关闭 8d1fd1e，`positional_command_payloads_cannot_change_samples_or_other_files` 验两桶文件、预设、估算事件和旧无参调用|—|
|X60b|X 12-15 `beecd48` 网关追查 / LOOP、24 / P1|清理传 `runID`、`runId:null` 或指定运行但 `round:null`。通用范围忽略未知键、将空值当缺省，可能误删全部已结束记录|旧 939fed5|离线关闭 8d1fd1e，`malformed_clear_scope_never_expands_to_a_whole_session_or_run`、`cleared_tid_history_does_not_reappear_on_reconnect` 验拒绝、行表、清理事件与三种有效范围|09|
|X60c|X 12-15 `beecd48` 预览追查 / LOOP、24 / P2|样例 TID 已结束两轮，传数组会删两轮，指定单轮也会删整个运行。清理没有处理精确轮号|旧 ≤82905a3，样例入口 4634ebb|离线关闭 8d1fd1e，`workspace-controls.test.ts` 验错误请求零变更，精确移除第一轮时第二轮号码仍可用|—|
|X61a|X 12-15 独立预审 `beecd48` / 09、9C / P1|`delayUpdate` 用 `[387,true,策略]` 或批量第二项用 390 的位置数组，策略均能改成固定 74。只检查了外层列表|旧 e9cba5a，556d07a 未覆盖|离线关闭 90a09a1，`named_delay_updates_reject_tuples_before_any_commit_or_broadcast` 验三入口拒绝、批量原子性、重开和零广播|12|
|X61b|X 12-15 `beecd48` / 09、9C / P3|传数组策略，配置本身可读却提示备份重建。载荷解码错误套用了磁盘损坏文案|旧 ≤82905a3|离线关闭 90a09a1，`named_delay_updates_reject_tuples_before_any_commit_or_broadcast` 验旧表、混用和格式错误提示原配置未修改|—|
|X61c|X 12-15 `beecd48` / 03、15、9C / P1|`config.saveSeed` 提交 `advanced:[]` 会把两段补偿归零，整个配置、ROI 数组和对象式覆盖选项也会被按顺序或枚举解码|旧 3a51ca7|离线关闭 90a09a1，`named_seed_settings_and_ocr_boxes_reject_positional_payloads` 验模板、预览、更新、原件与 Project_Xs 磁盘四元坐标兼容|03、12|
|X61d|X 12-15 `beecd48` / 27、9C / P1|OCR 保存 `rect:[100,100,120,35]` 可改写原有 HP 框。只在文件读取时检查了矩形形状|旧 3a51ca7，05414de 未覆盖请求|离线关闭 90a09a1，`named_seed_settings_and_ocr_boxes_reject_positional_payloads` 在合成帧验证读写及原文件字节|12|
|X61e|X 12-15 `beecd48` / 30、9C / P1|107 文字标签、范围和目标用位置数组或 `mode` 用对象仍可覆盖「对白」。试匹配和截图也接受错误形状|旧 6106d42|离线关闭 90a09a1，`named_label_geometry_preserves_the_saved_object_on_bad_input` 验原标签名、文本、文件及截图入口|12|
|X61f|X 12-15 `beecd48` / 21、9C / P1|独立定点查询、档案、公共条件、附加组及预设项接收位置数组，或将对象解成性别、异色等选项。删除其它预设可连带改写损坏条目|旧 939fed5|离线关闭 90a09a1，`named_static_filters_reject_tuples_in_queries_and_persisted_presets` 验生成、保存、删除与原件|—|
|X61g|X 12-15 `beecd48` / 03、09、15、21、27、30 / P2|预览选框传位置数组可更新 OCR 样例，Delay 错误项报未定义属性，未统一核对对象形状|旧 ≤82905a3，入口分批接入|离线关闭 90a09a1，`preflight.test.ts` 验样例更新、模板、档案、框、标签与合法单项对照|—|
|X62a|X 12-15 独立复审 `8a040e7` / 05、09 / P1|g=1，第二轮才 h=g，每轮末尾 g=0。循环外按 h 声明，右侧读取没参与反查，40 眨锁 295 后发 L 三次及 B 才报错。换队首及瞬移同因|回 76a165d，a81545e 只追条件|离线关闭 9d8bf8f，`rejects_invalid_advance_before_any_controller_input`、`spec09_called_input_guards_are_rejected_before_the_seed_script` 验三种注入在首键前阻断，81,312 组误放 28 → 0|04|
|X62b|X 12-15 独立复审 `8a040e7` / 05 / P1|g=0，第二轮 h=g，末写 g=1。在循环外先声明再按 h 声明。漏读上轮末值，实际第二次写只读参数才失败|回 76a165d|离线关闭 9d8bf8f。历史回归 `spec05_cross_pass_reads_use_the_previous_tail_for_each_write` 枚举正负步长、首末轮、前置声明及复制链，32 项独立对照从 12 项分歧到 0|04|
|X62c|X 12-15 独立复审 `8a040e7` / 05、09 / P2|与 X62b 同样的开关但无前置声明。只有一次合法赋值，原先被按 g 的初值误拒|回 5ea1c8d，76a165d 未覆盖|离线关闭 9d8bf8f，原按跨轮写入判断。`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验原位拒绝、前移后 A 37 ms，`sync_injection_requires_real_main_script_initializers` 验同步两个槽位按模式拦截|04|
|X62d|X 12-15 `8a040e7` 后隔离草稿 / 05 / P1|g、h 均 0，四轮先按 h 声明，再 h=g、g=1。第三轮才读到 1，三轮抽样漏了第四轮重复写入|回 本次未提交草稿|离线关闭 9d8bf8f。历史回归 `spec05_copied_flag_may_only_reach_the_declaration_on_the_third_pass` 验两种极性及长区间，46,080 组误放 39 → 0|04|
|X63a|X 12-15 独立复审 `8a040e7` / 03、14 / P2|采样时余 900 ms，晚到 400 ms 后重连仍显示 900。快照、增量和信标从收件重新倒数|旧 d68240a|离线关闭 ef31117，`tauri.test.ts` 验两类任务、重复进度、增量、乱序、调时、清除和 Adv 不变|03、09|
|X63b|X 12-15 `8a040e7` 界面追查 / 14 / P2|挂载一分钟后才收到取名进度。上次刷新时间混用新时钟，首次显示多一分钟，归零后预计到达还会顺延|旧 d68240a|离线关闭 ef31117，`tid-start.test.ts` 验迟激活、归零和跨日固定到达时刻。后端发键时间未改|09|
|X64a|X 12-15 独立复审 `8a040e7` / 08、21、9C / P2|第二组性格或生效的个性含未知名称，预检无法启动但可以覆盖正常配置，磁盘坏档还可单改 Delay。只校验字符串类型|旧 4128979，062953a 未覆盖|离线关闭 2828432，`spec9c_filter_names_protect_saved_hunt_and_starter_targets`、`spec9c_filter_names_are_checked_again_after_takeover`、`spec21_stat_bounds_block_before_seed_and_do_not_drop_other_groups` 验三入口、原件、零广播和零按键|12|
|X64b|X 12-15 `8a040e7` 网关追查 / 21、9C / P2|独立表保存时不收未知名称，但已存坏方案只检查对象形状，删除另一项会连带改写原件|旧 939fed5，90a09a1 未覆盖|离线关闭 2828432，`spec9c_filter_names_protect_static_queries_and_stored_presets` 验公共及附加条件，`spec9c_filter_names_preserve_legacy_labels_and_prefer_nonempty_ids` 验旧文字兼容|—|
|X64c|X 12-15 `8a040e7` 样例追查 / 21、9C / P2|无效名称在预览显示就绪，普通、托管及独立查询和预设都只验文字类型|旧 0ccb337、4634ebb|离线关闭 2828432，`preflight.test.ts` 验坏名称、编号优先、独立表性格精确匹配和原配置|—|
|X64d|X 12-15 `8a040e7` 编辑器追查 / 21 / P2|旧档「 胆小 」「 喜欢跑步 」两端含空格，自动搜索识别而编辑器没勾选对应选项。名称匹配未去除空白|旧 0ccb337、4634ebb|离线关闭 2828432，`hunt-review.test.ts` 验勾选和未编辑时原文回传|—|
|X65a|X 12-15 `2828432` 网关追查 / 21、9C / P1|磁盘两个不同方案恰好同名，按名称删除会一次删掉二者。名称是唯一键，读取时未检查冲突|旧 939fed5|离线关闭 f4eb0ac，`spec9c_preset_updates_require_an_unambiguous_valid_list` 验列举、保存、删除均拦截且保留原字节|—|
|X65b|X 12-15 `2828432` 网关追查 / 21、9C / P2|磁盘预设空名、81 字或 33 个附加组仍允许被其它修改带回。只有新提交才检查名称和组数|旧 939fed5|离线关闭 f4eb0ac，`spec9c_preset_updates_require_an_unambiguous_valid_list` 验 80/81、32/33 和三条读取路径|—|
|X65c|X 12-15 `2828432` 网关追查 / 21、9C / P1|存有额外字段的旧预设，保存另一项时公共、附加组和外层对象中的扩展均丢失。将接口投影当作磁盘原文写回|旧 939fed5|离线关闭 f4eb0ac，`spec9c_editing_one_preset_preserves_other_raw_filters` 验覆盖、新增、删除其它方案，接口维持原格式|—|
|X65d|X 12-15 `2828432` 样例追查 / 21 / P2|样例独立表 33 个附加组可生成或保存，空名和超长名称可写，首尾空格使覆盖变为追加|旧 4634ebb|离线关闭 f4eb0ac，`preflight.test.ts` 验 32/33、80/81、空名和同名原位覆盖|—|
|X66|X 12-15 独立复审 `8a040e7` / LOCK、接口 5c / P3|引用 OCR 的编辑器脚本在 WAIT 能暂停，且跳过分支时不读帧。契约仍描述原生脚本无法暂停、执行前检测视频|迁 ≤3a51ca7|离线关闭 c6ac9ff，`skipped_ocr_branch_makes_zero_label_requests_and_zero_frame_reads` 校验运行回执、重连快照和分支报错，`wait_hot_edit_freezes_exact_remainder_and_restores_held_input` 验暂停及归中|13|
|X67a|X 12-15 独立复审 `b90b796` / 06、07、09、21 / P1|483、直接捕获、全命中、noSync、上限及最大等待 500 万、Delay 0、无过帧。首次复筛每次超过一拍，反复从头去重而漏锁，Release 36 秒内零 A|旧 ≤b6d7d3e|离线关闭 90db07d，`spec07_slow_filter_locks_on_the_next_tick_without_another_full_sweep` 验 1.018 秒前后，`dense_window_sync_single_and_both_leads` 实发 A，另测 Release 500 万帧 5.592 秒锁 6 并按一次 A。`spec06_refilter_checks_devices_and_cancel_inside_the_expiring_prefix` 验取消和断流|03、05、07|
|X67b|X 12-15 `b90b796` 相邻流程 / 07、17、31 / P1|同一表每次复筛用一拍，正闪帧 10，进入末段时恰剩 0。每次错过都丢掉筛选状态，前四次注入耗时后锁到 20 才执行|回 5ea1c8d 的末段分支沿用 b6d7d3e 的重筛|离线关闭 90db07d，`spec07_missed_flash_keeps_the_live_filter_until_the_actual_press` 验逐条锁 11～17、六次错过、缩短为 5、仅按一次 A，显式零对照和空轮计数不变|03、10|
|X67c|X 12-15 `b90b796` 相邻流程 / 03、07、09、21 / P1|488、noSync、Timeline 固定 NPC 1、最大等待 3、旧锁 6。5 与 6 同 PID/EC，推进到 2 时 5 入窗跳帧。只查暂选行 2，漏掉恢复可达的旧锁 6 和其他行状态|旧 ≤b6d7d3e|离线关闭 90db07d，`spec07_rechecks_live_rows_and_recovers_preferred_before_publishing` 验锁 6 且可达 2、4、6。`spec07_clock_updates_preserve_duplicate_successors_counts_and_tail_order` 逐行核对 5,280 个观测点，`spec07_managed_clock_expires_on_the_preparation_microsecond` 验托管严格准备余量|02、03、06、07|
|X67d|X 12-15 `b90b796` 相邻提示 / 07、09、17 / P2|仅另一队首 0 可达，空过帧槽。发布时进到 1，却仍用初筛的换队首提示|回 090e821|离线关闭 90db07d，`spec07_expired_other_lead_does_not_request_an_advance_script` 对比 1017 和 1018 毫秒，确认只在仍可换时提示|07|
|X67e|X 12-15 `b90b796` 后隔离草稿 / 07、21 / P2|校正至 199998，旧锁 200000 在展示外。复核每跨一拍就重建同一块，注入慢补行后锁 200001|回 本次未提交草稿|离线关闭 90db07d，`spec07_publishing_the_same_overflow_lock_does_not_rebuild_it_each_tick` 验复用同一静态行、锁 200000、计数 16384 及账本定位。耗时为故障注入|02|
|X68a|X 12-15 `513bd68` Edge / 03、07、14 / P3|854×480，定点 199881→199885→200001 或取名 115→116→234。按原比例绘制短等待，标签重叠 53 或 71 px|旧 d68240a|离线关闭 827227c，`shots.mjs` 核对两端与触发帧读数、同帧合并和实际矩形不相交|03、09|
|X68b|X 12-15 `513bd68` Edge / 03、07、14 / P2|Delay 和脚本等待都为 0，仍给末段至少 18% 宽度。轨道 723 px，0→20→20 多画 130 px，3→3→3 画满|旧 d68240a|离线关闭 827227c，`shots.mjs` 检查零延迟无蓝条、非零延迟条带可见，两种任务各六组|03、09|
|X68c|X 12-15 `513bd68` Edge / 07、14 / P3|目标 Adv 字样压到轨道。目标卡样式复用了轴端类名且带有 8 px 间距|回 0ccb337|离线关闭 827227c，`shots.mjs` 比对标签上沿与实际轨道下沿，另验两种尺寸共 30 组|03、09|
|X69|X 12-15 `513bd68` 全量 / 16、19 / P2|本机 QQ 夹具先收到根路径请求即退出，反查用例收不到鉴权。以无凭据空 GET 和 HEAD 复现，原请求来源与方法未记录|测 ba48368|离线关闭 50e8a8c，`local_qq_rejects_root_probes_without_consuming_a_delivery` 核对 404 与随后两次投递，`normal_reverse_freezes_filter_then_shiny_reverse_stops_without_more_bytes` 验通知内容、顺序与不重复，八种错误请求仍被拒|—|
|X70a|X 12-15 独立复审 `513bd68` / 05 / P1|目标及预留 295、最大等待 1、Delay 0、7 眨，出洞后 `$地下过帧=+1` 未归零，实际 Y。X34a 改写数字前缀时漏掉 Rust 已支持的显式正号|回 a4a6b1a，8698135 尚正常|离线关闭 2c23220，`spec05_post_transition_resets_signed_underground_before_the_first_advance_press` 验四种写法均仅 B、X 和归中。原版解释器不接受一元正号|04|
|X70b|X 12-15 `513bd68` 相邻写入 / 05、09 / P1|切换与出洞的开关先写 0、1 再写 +0、+1，实发 B、Y，内部已翻转队首。X34b 只覆盖了无符号重复写入|回 5ea1c8d，a4a6b1a 漏正号|离线关闭 2c23220。`spec05_and_09_every_entry_switch_write_matches_the_actual_lead` 验带空白的正负号、循环、函数及四种组合，注入时 A、X，下次默认 B、Y。`spec09_switch_expressions_block_only_the_enabled_override` 验启用时拦截后续运算、复合赋值及十六进制|04、07|
|X71|X 12-15 独立复审 `513bd68` / 05、09 / P2|参数 `_首轮=1`，循环 4 次，每次先加 1，再与首轮比较，仅相等时声明推进量并按 A。长循环只按字面量切分，换成不变参数就误拒|回 5ea1c8d，9d8bf8f 只覆盖短循环|离线关闭 918e1af，原验 1,152 组及改写、遮蔽和注入反例。`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验首轮及末轮的声明前移后按 A 37 ms，`rejects_invalid_advance_before_any_controller_input` 验原位与重复写入零输入|04|
|X72a|X 12-15 `2d2e2e7` Edge / 15 / P2|1150×900，画布 439×212。抓拍聚焦后按旧的零尺寸再平移，偏 219.5×106 px。第二次框选按到画布外，第三次把 320×160 缩为 2×2|旧 233fc21，视图更新来自 d68240a|离线关闭 f5a1817，`shots.mjs` 核原框、低分、恢复、缩窗、角点、方向键及中心，四种顺序的隔离探针均保持三次拖动结果|12|
|X72b|X 12-15 `2d2e2e7` 相邻时序 / 15 / P2|打开眼睛范围，抓拍回执和 40 ms 聚焦都先于首个非零尺寸，放大请求丢失，仍为全图 19.6%|旧 233fc21|离线关闭 f5a1817，`shots.mjs` 延后显示，核对实际帧、中心和 59.2% 比例，普通重拍保持手动视角|12|
|X72c|X 12-15 `2d2e2e7` 搜图 / 15、27 相邻共用画布 / P3|画布无尺寸时依次选择「上吧嘴」与「站在艾姆利多面前」，动画帧里两次请求都丢，恢复后仍为全图|旧 bb78522|离线关闭 f5a1817，`shots.mjs` 记录浏览器实际绘图，按最后一次选择的范围 872、305、177、105 核对留白和两轴中心|12|
|X72d|X 12-15 `2d2e2e7` 验收 / 15 / P2|样例选框缩放比例正确，偏移半幅的视图仍满足聚焦条件，缩窗只查比例为正|测 924f15e|离线关闭 f5a1817，`framing-check.test.mjs` 枚举四档宽度、两档高度、三种偏移及居中对照，`shots.mjs` 验缩窗后仍对准原中心源像素|—|
|X72e|X 12-15 `2d2e2e7` 后隔离走查 / 15 / P3|1920×1080，视口 517×766，按中心强制留空会有 46 px 黑边。初稿断言误拒正常贴顶的画面|测 本次未提交草稿|离线关闭 f5a1817，`framing-check.test.mjs` 核小画布贴边，`verify-r2.mjs` 核宽屏。另验普通和严格渲染的三种尺寸、重拍及关闭后旧回执|—|
|X73|X 12-15 `2d2e2e7` Edge / 14 / P3|取名页 511−118=393，蓝色 Delay 误用定点的「按键到遭遇」解释，读数和启动时刻正确|旧 d68240a|离线关闭 057b5d5，`shots.mjs` 各六组核对定点与取名含义和本轮读数|09|
|X74|X 12-15 独立复审 `2d2e2e7` / 09、21 / P2|425，Seed 8111CB9EFB320434、2CC998FEDA5FE13B，首行 3V 需取数 34 次。归档第 33 次重读头部，体重 116，连续取数为 57。另一 Seed 重读会卡在两个槽|测 归档 5d926c9 的 32 槽缓存回绕，d474933 起 Rust 连续取数|离线关闭 95972c1，`spec09_static_size_uses_fresh_draws_after_duplicate_guaranteed_ivs` 验两组 Seed、四行 IV 与体型、入选和排除。归档只扩容至 64/128/256 均支持连续取数。保留现算法，真实游戏体型待证|07|
|X75a|X 12-15 独立复审 `bdcebf9` / LOCK、LOOP / P2|点取消准备，开跑、首轮摘要先到，停止 IPC 被拒。忽略开跑并退回点击时的准备状态，等待触发时仍显示取消准备|旧 e55a184|离线关闭 81f7e1f，`tauri.test.ts` 三类任务均按启动事件恢复运行，Adv 42 可见，可重试。Edge 两种尺寸各查三页，收到停机回执后不再恢复|05|
|X75b|X 12-15 `bdcebf9` 相邻时序 / LOCK、03、14 / P2|运行中点停止，换轮后唯一倒计时或眨眼进度在 IPC 失败前送达。停止中一律丢弃，恢复后仍缺读数|旧 2ccfe8c|离线关闭 81f7e1f，`tauri.test.ts` 检查当前轮的眨数 7 与 Adv 42，过滤旧轮、异号和停机确认后的采样|05|
|X75c|X 12-15 `bdcebf9` 会话交接 / LOCK / P2|两代快照复用相同运行号，两次停止重叠。只检查运行号就处理旧失败，误解锁新请求并弹旧错误|迁 a7f7833 只重置事件读模型|离线关闭 81f7e1f，`tauri.test.ts` 让两次点击同毫秒，按请求身份丢弃旧回执，仅新请求失败才能恢复准备按钮。宿主换代用模拟 IPC|—|
|X75d|X 12-15 `bdcebf9` 错误提示 / LOCK / P3|停止失败返回含 message 的宿主对象，直接转字符串显示 [object Object]|旧 2ccfe8c|离线关闭 81f7e1f，`tauri.test.ts` 核对结构化错误原文和重试，Edge 显示中文提示|—|
|X76a|X 12-15 独立复审 `60991f7` / 06、20、LOCK / P1|出闪长按截图键时断流或持续 5 秒无新帧。原手柄在线，松键后异步归中延迟 2 ms，停机保护被同一任务占锁，0 次 HOME|旧 dd91719，录像中断先传播错误，跳过静默释放|离线关闭 420cd2f，`spec06_recording_loss_hands_the_neutral_controller_to_home_before_stopping` 走网关和 40 眨，核延迟 25 ms、录像中途与近结束断流、单次和三次 HOME 全时序、换代零补键。实时时钟以合成帧验证自然超时|05、08|
|X76b|X 12-15 `60991f7` 相邻取消 / 20、LOCK / P2|录像按住 10 ms 时主动停止，已松键却因异步归中在途，停机报告仍为 inputsStopped=false|旧 dd91719，同 X76a 的提前返回|离线关闭 420cd2f，`spec06_recording_loss_hands_the_neutral_controller_to_home_before_stopping` 另核取消时松键一次、零 HOME、报告输入已停且解除预留，保留判闪结果|05、08|
|X76c|X 12-15 `60991f7` 相邻接管 / 08、06、LOCK / P2|托管 390 接管后创建对话观察线程失败，额外异步归中在途，动作租约仍忙。同一任务不能立即接管停机保护|旧 0db179f，观察器创建错误在结算前返回|离线关闭 86f4add，`spec_lock_starter_observer_failure_returns_the_neutral_lease_before_stop` 注入创建失败，核原错误、只两次接管归中、零选球输入和立即再接管。未耗尽系统线程，未观察到实机故障|—|
|X77|X 12-15 独立复审 `513bd68`，`2ca68ea` 复算 / 09、21 / P2|体型双表、两种队首都可执行且几乎全命中。上限 200 万，展示 20 万、缓存 3,178,320 键，去重集合仍含 3,999,771 个不同键|回 ecf4dd1，修复 20 万截断后对所有块统一去重。6a16251 的分块只限制检索缓存，X67 的跨拍修复保留原规则|暂缓 未修复，2ca68ea 的 `dense_window_sync_single_and_both_leads` 验首键与锁帧，独立计数及[进程峰值](records/STABILITY_VALIDATION.md#x77-同步搜索的去重内存)另测。确认内存随可达键增长，未观察到耗尽。直接截断或清空会误计跨块同源候选，分区须再验去重、锁定时机和取消。先用所需的筛选条件，避免极宽全命中双表|07|
|X78a|X 12-15 第二轮独立复审 `2ca68ea` / 05、09 / P1|计数从 0 开始，检查函数自增并返回。`WHILE 检查()<2` 后仅计数等于 1 时声明。把首次写入当终值，491 锁 295、Delay 258，已发 ZL、三次 L、B 才报未赋值。切换与瞬移同源|回 f57080d，76a165d 拒绝|离线关闭 7777a3f。历史回归 `spec05_while_calls_block_a_skipped_assignment_before_the_first_seed_key`、`spec09_called_input_guards_are_rejected_before_the_seed_script`、`spec05_while_calls_do_not_leak_the_first_pass_through_other_paths` 验必选和已选、保留脚本、三参数拦截、两种队首与关闭同步、间接调用及零报文|04、07|
|X78b|X 12-15 独立复审 `2ca68ea` 相邻输入 / 05 / P1|先声明再按 A，随后与 X78a 相同循环，计数等于 2 时再次声明。原先忽略条件调用或只看首次，未识别只读参数重复写入|回 9222669，e00ab63 拒绝，f57080d 仍误放|离线关闭 7777a3f。历史回归 `spec05_while_calls_include_the_exit_test_before_the_guarded_input`、`rejects_invalid_advance_before_any_controller_input` 核实际重复赋值失败和启动零报文|04|
|X78c|X 12-15 独立复审 `2ca68ea` 反向对照 / 05、09 / P2|不预先声明，退出值为 2 或 3 时恰好写一次。早期只认文件头，后续追踪仍未算最后一次检查|回 5ea1c8d，f57080d 仍误拒|离线关闭 7777a3f，原验等差增减、正反边界。`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验前移常量后按 A 37 ms 并归中，`sync_injection_requires_real_main_script_initializers` 验条件内的切换与瞬移声明拒绝|04、07|
|X78d|X 12-15 `2ca68ea` 追加差分 / 05 / P1|`WHILE NOT 检查()>=3` 后直接 BREAK，按计数 1 声明。NOT 先把结果转成布尔值，运行时报需要整数。预检只要比较含有动态值就推断结果为布尔|回 f57080d，76a165d 拒绝|离线关闭 7777a3f。历史回归 `spec05_while_calls_check_types_before_an_immediate_break`、`rejects_invalid_advance_before_any_controller_input` 验关系比较、相等比较、括号和首键前拦截|04|
|X78e|X 12-15 `2ca68ea` 后隔离草稿 / 05 / P1|`WHILE 包装(检查())<3`，包装返回 9，内层只增至 1。草稿将内层终值当成 3，可能漏写或多写。2ca68ea 未复现该误放|回 本次未提交草稿|离线关闭 7777a3f。历史回归 `spec05_while_calls_must_compare_the_return_of_the_actual_writer` 验漏写与重复。前移要求见 X56o|—|
|X79a|X 12-15 第一轮独立复审 `a073fa5` / 05 / P1|491 锁 129，Delay 92。先赋 `_目标帧数=10`、`B _目标帧数`，再 `FOR 0 AND 1`。预检就绪，实际 ZL、三次 L、B 37 ms 后才报错。编译只建循环指令，未查次数、上下界及步长类型|迁 fba0a2e，b2945e8 接入自动预检|离线关闭 73fd62c，`spec05_valid_injection_does_not_hide_operand_or_variable_errors`、`spec05_non_integer_actions_block_before_any_seed_or_advance_key` 验声明前后、最大等待等于上限、报错行和零输入，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验合法 37 ms|04|
|X79b|X 12-15 `a073fa5` 交叉回放 / 05、30 / P1|先 B 后 `A true` 或 `WAIT 1 OR 0`，先发游戏键才发现非整数。摇杆时长及 WHILE 退出后沿用的布尔量同源。动作只在求值时检查类型|迁 fba0a2e，b2945e8 接入|离线关闭 73fd62c，`spec05_loop_and_action_operand_types_follow_the_lexical_scope`、`spec05_action_types_preserve_the_source_scope_and_actual_hold` 验作用域、错误行、小数极角与实按，`spec05_non_integer_actions_block_before_any_seed_or_advance_key` 验网关|04|
|X79c|X 12-15 第一轮独立复审 `a073fa5` / 05 / P1|声明和注入有效，`B 100` 后 `$x=0` 再 `$x=NOT $x`，运行才报局部整数不能改成布尔。只追踪了必需参数依赖|迁 fba0a2e，b2945e8 接入|离线关闭 73fd62c，`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验变量名、行号和零输入。未启用的队首开关仍按 SPEC-09 单独判断|04|
|X79d|X 12-15 `a073fa5` 追加类型差分 / 05、30 / P1|`B 100` 后 `FOR RAND(false)`、`WAIT LEN([1,true])`，外层虽返回整数，实参、字面量、下标或运算不合法。初稿只查最外层，792 组里仍错放 151 组|迁 fba0a2e，b2945e8 接入|离线关闭 73fd62c，`spec05_integer_action_arguments_are_checked_inside_expressions`、`spec05_action_arrays_distinguish_literal_types_from_concatenation`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验嵌套和入口。原版同样运行时报错的普通除零另作对照|04|
|X79e|X 12-15 `a073fa5` 后隔离复审 / 05、30 / P2|`$a=[true]` 后整表替换为 `[37]`，按 `A $a[0]`。初稿沿用原类型误拒，反向则漏报，分支和函数写入也可能改变元素|回 本次未提交草稿|离线关闭 73fd62c，`spec05_action_arrays_distinguish_literal_types_from_concatenation`、`spec05_action_element_types_come_from_the_actual_array` 验替换、同型字面量、拼接、确定分支及实际毫秒|—|
|X79f|X 12-15 `a073fa5` 后隔离复审 / 05、30 / P2|传入 `[37]`，函数形参为布尔数组并将首元素用作时长。初稿按签名判为布尔，Rust 实际只检查数组类别。返回常量表同源|回 本次未提交草稿|离线关闭 73fd62c，`spec05_action_element_types_come_from_the_actual_array` 验单处实参、直接返回的常量表、只取长度、相反类型与实按。多处调用和动态元素仍须运行检查|—|
|X79g|X 12-15 `a073fa5` 后隔离复审 / 05、30 / P2|`A APPEND([true][0:0],37)[0]`。切片已空，初稿按原首元素拒绝。给空表追加布尔值时反而漏检|回 本次未提交草稿|离线关闭 73fd62c，`spec05_action_element_types_come_from_the_actual_array` 对照空表、空切片、嵌套和布尔时长，验证真实解释器按键及释放|—|
|X80a|X 12-15 第一轮独立复审 `b846c63` 与主线互证 / 05、30 / P1|491 锁 295、Delay 258。已声明推进量，在 B 后执行 `FOR $i=1 TO 1`，正文 `$i=2`。预检只记整数，发 ZL、三次 L、B 后才报只读。嵌套和复合赋值同源|迁 fba0a2e，b2945e8 接入自动预检|离线关闭 c4bd408，`spec05_readonly_counter_is_local_to_the_active_loop`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验计数器遮蔽、行号和零报文，`spec05_loop_advance_reaches_the_wire_after_gateway_admission` 验循环外赋值实按 37 ms|04|
|X80b|X 12-15 第一轮独立复审 `b846c63` 与主线互证 / 05、09 / P1|锁 129、Delay 92。合法注入 B 37 ms 后，同域 `_页=1` 再 `_页=2`。原检查只追踪必需参数的重复定义|迁 fba0a2e，b2945e8 接入|离线关闭 c4bd408，`spec05_readonly_constants_are_distinct_from_the_injected_parameter`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验整数、文本、内层、互斥和函数。普通单一赋值在多轮执行才重复的情况两端均留运行期判断，和注入参数分开|04|
|X80c|X 12-15 `b846c63` 相邻分支 / 05 / P1|已按 B，调用空 INT 函数或仅在参数为真时返回，传 0 走到函数尾。只看签名漏掉隐式空返回|迁 fba0a2e，b2945e8 接入|离线关闭 c4bd408，`spec05_typed_functions_cannot_fall_through_to_the_implicit_return`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验空体、缺分支、循环跳过、完整分支和末尾兜底|04|
|X80d|X 12-15 `b846c63` 相邻分支 / 05、30 / P1|`IF 1` 内 `$时长=true`，结束后 `A $时长`。解释器在调用帧保留值，预检在块尾丢弃，按 B 后才报错。确定进入的 FOR 同源|迁 fba0a2e，b2945e8 接入，73fd62c 未覆盖|离线关闭 c4bd408，`spec05_guaranteed_branch_values_keep_their_runtime_type`、`spec05_function_calls_use_the_active_state_instead_of_the_last_root_value`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验分支和帧作用域。08a7713 重开后，读取条件和分支末值的独立触发见 X81a、c、g|04|
|X80e|X 12-15 第一轮独立复审 `b846c63` / 05 / P1|`A ([true]+[false])[1+0]`。折叠前丢失下标或同型元素证据，B 后才发现时长为布尔。切片、嵌套、局部复制和纯函数返回同源|迁 fba0a2e，b2945e8 接入，73fd62c 未覆盖|离线关闭 c4bd408，`spec05_known_index_expressions_select_the_actual_element_type`、`spec05_dynamic_indices_need_a_common_element_type`、`spec05_array_element_types_survive_indirect_bounds_and_pure_returns`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验常量、动态下标和网关。08a7713 重开后，实际返回元素与计数器的独立触发见 X81b、d|04|
|X80f|X 12-15 `b846c63` 相邻输入 / 05、30 / P1|`A [37][WAIT(1)]` 将 VOID 当作可省略的切片边界。另有未赋值变量默认整数零，作为 LEN 或下标目标时误作未知|迁 fba0a2e，b2945e8 接入|离线关闭 c4bd408，`spec05_known_index_expressions_select_the_actual_element_type`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验数组、切片和默认整数|04|
|X80g|X 12-15 `b846c63` 相邻输入 / 05、30 / P1|B 后 `CALL 指(1)`，形参 PTR。把所有整数都当成空指针，运行只接受零。返回 PTR 同源|迁 fba0a2e，b2945e8 接入|离线关闭 c4bd408，`spec05_pointer_conversion_only_accepts_known_null_integers`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验正负数、零、表达式及实际注入|04|
|X80h|X 12-15 `b846c63` 组合回放 / 05 / P1|`$i=0`，计次循环两轮仅写 `$i=1-$i`，按 `A ([true]+[37])[$i]`，循环后下标为零。丢失末值后放行布尔时长|迁 fba0a2e，b2945e8 接入，73fd62c 未覆盖|离线关闭 c4bd408，`spec05_static_loop_indices_do_not_reuse_the_first_iteration` 验不动点、交替、直接下标和切片、提前跳出与输入依赖。复杂动态脚本仍由解释器校验|04|
|X80i|X 12-15 `b846c63` 组合回放 / 05、30 / P2|`WHILE 0` 内 `$时长=true`，退出后用默认整数参与按键。预检采信不会执行的赋值，拒绝能按 A 的脚本|回 73fd62c|离线关闭 c4bd408，`spec05_guaranteed_branch_values_keep_their_runtime_type`、`spec05_function_calls_use_the_active_state_instead_of_the_last_root_value` 验空循环、提前退出和实际输入|04|
|X80j|X 12-15 `b846c63` 组合回放 / 05 / P2|`$i=0` 再取反为 1，`A ([true]+[37])[$i:][0]` 实为整数，动态切片按首项拒绝。左表切空再拼接同源|回 73fd62c|离线关闭 c4bd408，`spec05_dynamic_indices_need_a_common_element_type`、`spec05_static_loop_indices_do_not_reuse_the_first_iteration` 验同型和异型切片、末值及执行副本|04|
|X80k|X 12-15 `b846c63` 后隔离复核 / 05、30 / P2|字符串从非空改成空，再用 LEN 选时长。草稿保留首次长度，错选布尔项。反向也会误放|回 本次未提交草稿|离线关闭 c4bd408，`spec05_known_lengths_follow_exact_replacements` 验两种顺序和实际按键|—|
|X80l|X 12-15 `b846c63` 后隔离复核 / 05、30 / P2|计数器遮蔽期间或根变量赋值前调用函数，草稿用主流程终值判断下标或只读写入。常量真分支返回及已短路的实参也可能误拒|回 本次未提交草稿|离线关闭 c4bd408，`spec05_function_calls_use_the_active_state_instead_of_the_last_root_value`、`spec05_array_element_types_survive_indirect_bounds_and_pure_returns` 验调用前后、常量与短路、同名遮蔽和末轮|—|
|X81a|X 12-15 第一轮独立复审 `08a7713` / 05、30 / P1|491 锁 295，Delay 258。B 后设 `_开=1`，`IF _开` 内新建 `$n=true`，块外 `A $n`。先分析跳转后才看变量，读到稳定值也当作未知。已知次数、返回整数 1 的条件同源|迁 fba0a2e，b2945e8 接入，c4bd408 只覆盖字面量|离线关闭 540c78a，`spec05_known_conditions_use_only_values_available_at_the_branch`、`spec05_call_results_and_new_globals_reach_their_actual_reader`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验实参、返回值和首键前拦截|04|
|X81b|X 12-15 第一轮独立复审 `08a7713` / 05、30 / P1|锁 295，先 B 37 ms，再 `A 表()[0]`。函数把 `[true]` 赋给局部表再返回，签名只表明是数组，原检查只认识直接返回字面量。跨层转发和多次传表同源|迁 fba0a2e，b2945e8 接入，c4bd408 未覆盖|离线关闭 540c78a，`spec05_returned_local_arrays_keep_their_actual_elements`、`spec05_returned_arrays_flow_through_callers_without_using_the_declaration`、`spec05_repeated_calls_and_parameters_keep_the_individual_argument`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验两类签名和实际元素|04|
|X81c|X 12-15 `08a7713` 作用域差分 / 05、30 / P1|对注入量取模作条件，两臂均给新变量赋布尔值，块后作时长。两边都会失败，但分支出口均丢失类型|迁 fba0a2e，b2945e8 接入|离线关闭 540c78a，`spec05_all_paths_must_agree_before_a_dynamic_value_is_rejected`、`spec05_join_only_the_last_assignment_of_each_reachable_arm` 验同型、异型、缺省和函数内部的末值|04|
|X81d|X 12-15 第一轮独立复审 `08a7713` 及网关扩展 / 05 / P1|`FOR $i=1 TO 1` 内 `A ([37]+[true])[$i]`，只记计数器类型，漏掉必选布尔项。范围 0 到 2 经过中间坏项也会先按键|迁 fba0a2e，b2945e8 接入，c4bd408 未覆盖|离线关闭 540c78a，`spec05_known_counter_range_and_constant_count_respect_shadowing`、`spec05_counted_durations_cover_only_the_elements_actually_selected`、`spec05_counter_stride_intersects_slices_and_shared_array_segments`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验遮蔽、步长、共享段、切片和网关。cfc1023 重开后的偏移、复制及条件分支见 X84a～c|04|
|X81e|X 12-15 `08a7713` 相邻语法复核 / 05、30 / P1|先调用函数首次写 `$$n=true`，然后 `A $$n`。解释器将双美元变量写入主帧，检查器当作函数局部量|迁 fba0a2e，b2945e8 接入|离线关闭 540c78a，`spec05_call_results_and_new_globals_reach_their_actual_reader`、`spec05_valid_injection_does_not_hide_operand_or_variable_errors` 验单美元与双美元、已跳过调用、数组及首键前拒绝|04|
|X81f|X 12-15 `08a7713` 入口表达式差分 / 05 / P1|`$i=0`，`_目标帧数=改()` 中原函数把下标改为 1。注入后该调用消失，实际 `A ([true]+[37])[$i]` 取到首项。原检查把调用当作可能写入，后续草稿又当作必然写入|回 f8c4901 先替换原式后暴露|离线关闭 540c78a，`spec05_injected_initializer_does_not_call_the_original_rhs` 验旧表达式、独立 CALL、相反表序与短路实按。瞬移槽另见 X81m|04|
|X81g|X 12-15 `08a7713` 作用域差分 / 05、30 / P2|`$g=0`，`WHILE $g` 内建布尔变量，块外用默认整数。或在不会进入的 IF 内改变量类型、重复定义常量。预检误拒 Rust 能执行的三种脚本|回 73fd62c，常量分支 c4bd408|离线关闭 540c78a，`spec05_known_counter_range_and_constant_count_respect_shadowing`、`spec05_all_paths_must_agree_before_a_dynamic_value_is_rejected` 验零条件，解释器按 B、A 各 37 ms。归档拒绝，不扩大原版结论|04|
|X81h|X 12-15 `08a7713` 包装调用差分 / 05、30 / P2|INT 函数仅实参为真时返回 37，两次经同一层包装传 1。按签名分析所有分支，误拒两次都能返回的调用|回 c4bd408|离线关闭 540c78a，`spec05_reused_call_sites_distinguish_later_arguments_and_loop_writes` 验两个 1 放行、第二次为 0 时预检拒绝|04|
|X81i|X 12-15 `08a7713` 后隔离复核 / 05 / P1|`WHILE $g` 首拍为真，体内改为零。第二稿丢失正常回边出口，漏查 END 后的布尔时长及重复只读写入|回 本次未提交草稿|离线关闭 540c78a，`spec05_while_exit_is_checked_after_the_first_true_test` 验直接赋值、递减和函数写入，第二稿失败|—|
|X81j|X 12-15 `08a7713` 后隔离复核 / 05、30 / P1|包装函数在同一行转发 1 后转发 0，第二次缺返回值。草稿只核首组实参，循环内函数还会沿用第一轮的根值，漏掉短路右侧错误|回 本次未提交草稿|离线关闭 540c78a，`spec05_reused_call_sites_distinguish_later_arguments_and_loop_writes`、`spec05_nested_checks_do_not_unroll_recursive_or_branching_calls` 验直调、两层、三层、根值变化与递归|—|
|X81k|X 12-15 `08a7713` 后隔离复核 / 05 / P2|取模两臂都先给表赋布尔值再改为整数，第二稿按首次写入合并，拒绝实际可按 A 的表|回 本次未提交草稿|离线关闭 540c78a，`spec05_join_only_the_last_assignment_of_each_reachable_arm` 验主程序和函数内互换先后，反向漏检归入 X81c|—|
|X81l|X 12-15 `08a7713` 后隔离计时 / 05、30 / P2|64 个相同实参的调用点，函数体 64 次形参加一，重复扫描使测试态预检中位用时从 880 增至 15889 µs|回 本次未提交草稿|离线关闭 540c78a，`spec05_nested_checks_do_not_unroll_recursive_or_branching_calls`、`spec05_call_results_and_new_globals_reach_their_actual_reader` 保留递归终止和返回值。相同实参仅在无外部读写和嵌套调用的标量函数中复用，计时另列|—|
|X81m|X 12-15 `08a7713` 后分槽复核 / 05、09、31 / P1|撞闪槽 `_瞬移精灵槽位=改()` 把下标改为 1，随后 B、A 取混合表。草稿将所有入口参数当成整段替换，忽略实际调用，正反表序会误放或误拒|回 本次未提交草稿|离线关闭 540c78a。`spec09_ordinary_rhs_effects_remain_visible_to_action_type_checks` 验混合表正反序，`spec09_inactive_inputs_do_not_block_unrelated_modes` 和 `spec09_teleport_expression_runs_only_as_an_ordinary_parameter` 验同步游走拒绝函数初值、关闭时按 B 再按 A，普通覆盖见 `spec09_runtime_overrides_evaluate_the_original_rhs_before_assignment`|—|
|X82|X 12-15 第一轮独立复审 `08a7713` / 01、10、13、24、30 / P1|普通定点关闭判闪和反查，或 TID 脚本起步。B 后读方法 107 的「对白」，缺引擎时仍先按 B。只核对引用标签存在，未查其文字识别依赖|旧 b2945e8，7553a2c 网关可触发|离线关闭 124cd5d，`automatic_label_methods_require_ocr_only_for_referenced_text`、`required_text_labels_block_before_the_first_key_and_keep_the_saved_config`、`active_hunt_slots_check_their_own_text_labels`、`optional_seed_keeps_the_first_capture_and_skips_an_unavailable_restart`、`available_text_labels_and_ordinary_scripts_reach_both_buttons`、`managed_starter_uses_its_own_scripts_and_still_requires_dialog_ocr`、`automatic_label_checks_are_static_but_manual_ocr_is_lazy` 验 15 种方法、导入、可选重开、托管及手动分支|04、09|
|X83|X 12-15 `5efbbaf` 强制检查 / 工具 / P2|新增文字标签场景未登记选测，单文件变化退回全场景包，网关等公开契约变化则漏跑该场景。全量入口在自检阶段失败|测 124cd5d|离线关闭 7a464a8，`test-affected.Tests.ps1` 修前分别复现直接目标和公开契约两种错误，修后 10 个场景均可直选，六处公开入口均选中文字标签回放，24 项自检通过|—|
|X84a|X 12-15 第一轮独立复审 `cfc1023` / 05、30 / P1|一基循环 1 到 2 用 `[$i-1]` 取注入值和布尔值作 A 时长。转为算式就丢下标，491 的 Adv 295、Delay 258 先发 ZL、三次 L 和 A 37 ms 才失败。反向及隔项也受影响|迁 fba0a2e，b2945e8 接入，540c78a 只覆盖直接下标|离线关闭 11de343，`spec05_one_based_duration_tables_are_checked_before_the_seed_key`、`spec05_transformed_counter_indices_match_real_holds_and_failures`、`spec05_nonuniform_indices_use_only_proven_points` 验最大等待 1 和 295 均首键前拒绝、坏项移动和实际按键|04|
|X84b|X 12-15 `cfc1023` 相邻路径 / 05、30 / P2|先复制下标或用函数传参、返回，再读外层表。只看最后一个参数或签名，遗漏选中项的非法类型。若赋给同一局部变量，第二次赋值即失败|迁 fba0a2e，b2945e8 接入，540c78a 覆盖不全|离线关闭 11de343，`spec05_counter_proofs_follow_local_variables_and_call_arguments`、`spec05_counter_expression_types_survive_return_and_further_arithmetic`、`spec05_selected_values_cannot_change_the_type_of_a_local_between_iterations`、`spec05_read_only_helpers_may_use_the_injected_duration_or_an_outer_table` 核行号及两轮实按|04|
|X84c|X 12-15 `cfc1023` 条件差分 / 05 / P2|循环按固定页码跳过或退出，仅在中间一轮读取布尔时长。遇跳转就放弃整段检查，会遗漏必经的坏项|迁 fba0a2e，b2945e8 接入，540c78a 覆盖不全|离线关闭 11de343，`spec05_counter_guards_and_early_jumps_preserve_the_visited_indices`、`spec05_interior_counter_guards_do_not_reduce_to_endpoints`、`spec05_early_exit_limits_the_proof_to_the_first_reached_index` 核读前和读后退出、4410 份对照|04|
|X84d|X 12-15 `cfc1023` 后独立差分 / 05 / P2|首稿只比跨度绝对值，乘法回绕使实际下标 2、3、0 被当成 2、1、0，误拒未读的 1|回 本次未提交草稿|离线关闭 11de343，`spec05_signed_span_distinguishes_wraparound_from_interior_indices` 核有符号跨度、两端极值与实际访问|—|
|X84e|X 12-15 `cfc1023` 后独立差分 / 05、30 / P2|首稿把选中的空切片边界当普通下标拒绝。只看最后一个异常类型又会让末尾空值或小数极角掩盖中间的布尔值|回 本次未提交草稿|离线关闭 11de343，`spec05_selected_void_can_omit_a_slice_bound_but_cannot_index_an_array`、`spec05_mixed_bounds_and_angles_check_all_reached_types` 核合法省略、极角和不合法中间项|—|
|X84f|X 12-15 `cfc1023` 后跳转回归 / 05 / P2|第五稿对读后立即 BREAK 的分段登记整段，误拒第二项，实际只访问第一项|回 本次未提交草稿|离线关闭 11de343，`spec05_unused_or_skipped_table_entries_cannot_block_automation`、`spec05_early_exit_limits_the_proof_to_the_first_reached_index` 等三项在第五稿失败，修后通过|—|
|X84g|X 12-15 `cfc1023` 后调用回归 / 05、30 / P2|复制下标后由函数改写再取值，第七稿沿用旧副本，误拒实际只读整数的脚本|回 本次未提交草稿|离线关闭 11de343，`spec05_call_writes_clear_old_counter_copies` 核直接与间接写入，X84b 另验只读调用|—|
|X84h|X 12-15 `cfc1023` 后独立计时 / 05 / P2|同型表共享拼接 28 次，步长 16385，首稿对偏移下标重复求交，测试态预检中位用时从 151 增至 81277 µs|回 本次未提交草稿|离线关闭 11de343，`spec05_counter_stride_intersects_slices_and_shared_array_segments` 核共享段和切片，同型表直接用元素类型，隔离复测偏移 585 µs|—|
|X85|X 12-15 CI 偶发失败 / 04、11、19 / P2|`spec04_escape_restores_tracking_and_normal_template_before_second_transition` 首次运行得 4 次搜索（期望 3），重跑通过。判闪线程等画面时与运行线程共用测试 sleeper，各自累加虚拟时钟；运行线程开始监看后、首键复核前被抢占约 20 µs，时钟即被推过触发帧，判迟到并重搜。真实时钟下轮询不让时间多走，生产逻辑无误。`spec19_and_21_replay_escape_then_relock_or_reverse_in_the_last_battle` 同理。已有用例从不在这段窗口制造抢占，所以没有拦住|测 ≤ffb229e|离线关闭 fd32173，`judge_waits_for_runner` 让判闪线程在脚本期间只等运行线程推进时钟；两项用例加种子化调度扰动（撞闪阶段运行线程随机停顿 0～1 ms），修前分别得 5 次搜索和按键 [B, X]，修后 4 路并行 40 轮 0 失败|—|
|X86|X 12-15 配置写盘 / — / P2|自动保存开启，旧会话缓冲区有待写数据，关闭时刷新失败。先发布设置并取走句柄，导致请求报错而磁盘已关闭、内存仍开启|旧 939fed52|离线关闭，先刷新同步再发布设置，成功后释放句柄。`log_settings_commit_only_after_session_flush` 穷举 12 组初值、目标与刷新结果，核对文件、内存和事件|—|
|X87|X 12-15 配置写盘 / 9C / P0|已有一轮样本，`append_checked` 回调把原件写成 `{` 后成功返回。只在回调前刷新，提交时把坏原件覆盖成两轮样本|回 88bc75f|离线关闭，提交前按文件戳复核原件。已有回归只在追加前改坏文件，漏掉回执计算窗口。`append_checked_revalidates_changed_original_before_commit` 在回调内覆盖未改、损坏、重复键、坏版本与合法改写五种情况，拒绝时核对原件字节、缓存及修订号|—|
|X88|X 12-15 `bb67e0e3` 网关回放 / LOCK、LOOP / P2|A 停止并结束，B 收到系统停止后，迟到的 A 用户停止覆盖 B 的停止来源，运行水位从 7 升到 8，订阅多收到一条。停止入口复制许可后释放锁，分开去重和更新缓存，发布时未核对当前运行号|旧 7553a2c0，停止入口 e9cba5a2|离线关闭，事件缓存持锁按当前 `runId` 判重。[`late_stop_cannot_replace_the_current_run_stop`](../crates/bdsp_core_gateway/src/events.rs#L900) 保留反例，[`late_stops_and_repeated_preparations_preserve_every_run_snapshot`](../crates/bdsp_core_gateway/src/events.rs#L934) 穷举 66 组插入，[`stale_task_stop_preserves_the_next_run_until_its_own_stop`](../crates/bdsp_core_gateway/src/automation.rs#L2187) 核对取消令牌、账本进度与终态订阅|—|
|X89|X 12-16 完整日志 / — / P3|桌面打开完整日志，勾选框固定显示「自动保存（7 天）」，会话日志没有按天清理逻辑|旧 4634ebb9|离线关闭，显示每段 32 MiB，所有会话合计保留最近 8 段，提示保留旧版文件。[FullLogModal.test.ts](../frontend/src/ui/FullLogModal.test.ts) 在设置未返回、关闭和开启时核对原反例、轮转文案与[验收脚本](../frontend/scripts/verify-records-logs.mjs)的复选框名称|—|
|X90|X 12-16 `683a5844` 静态审查 / 06 / P1|WGC 取到时间戳 0，阻塞第 2 帧下载，关闭 OBS 再放行，读取线程在下一轮窗口检查前取得第 2 帧|旧 a6754939，下载后仅检查取消就写入单槽|离线关闭。已有用例只覆盖取时间戳前关闭。[spec06_window_change_during_download_never_replaces_the_last_valid_frame](../crates/video_hub/src/wgc/native.rs) 复现误发，下载后复查关闭、句柄和最小化，实时取帧立即报 `WindowClosed`，仅保护路径可读第 1 帧。自动化门禁待实机|05|
|X91|X 12-16 `be2a329e` / 27 / P2|OCR 或标签画出 A，按下、取消再离页，定格池仍持有 A。连续操作 13 帧残留 12 张。`devices.pinFrame` 没有对应释放路径|旧 OCR 2ccfe8ca、标签 bb78522d、网关 7553a2c0|离线关闭。编辑原帧按窗随绘制和业务引用确认，离页清空。[画布操作序列](../frontend/src/pages/frame-lease.test.ts)覆盖取消、失败、方向键和切页，[双窗清单](../crates/bdsp_core_gateway/src/devices/retention_tests.rs)逐步核对可读性与最终回收|—|
|X92|X 12-16 `be2a329e` / 15 / P2|抓拍 A 后关窗、换源或直接保存，快照槽未释放。清理分散在部分退出按钮，迟到回执缺少身份校验|旧 233fc21d、网关 7553a2c0|离线关闭。画布按来源和帧号归还单槽。[退出路径穷举](../frontend/src/ui/framing-lease.test.ts)核对每次抓拍对应的释放次数与帧键，[静帧重拍](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)核对迟到释放与模板像素|—|
|X93a|X 12-16 虚拟回放 / 15 / P2|末眨后 820 ms 空读，随即入环。游标只等下一刻度，测试又只等快照，停钟后无法封存|回 V5b 未提交|离线关闭。[同刻发布](../crates/bdsp_actions/tests/spec18_23_blink.rs)验等待可被打断，[合成网关](../crates/bdsp_core_gateway/tests/synthetic_gateway.rs)验钩子和业务回执|—|
|X93b|X 12-16 虚拟回放 / 06 / P2|虚拟源同刻忙读，停钟时需单独取消。虚拟代豁免墙钟超时时也屏蔽了后端故障|回 V5b 未提交|离线关闭。[源取消](../crates/bdsp_core_gateway/src/synthetic.rs)验空读与停机，[故障门禁](../crates/video_hub/src/hub.rs)验失效和末帧隔离|—|
|X93c|X 12-16 虚拟回放 / 18 / P2|第十眨回调跨过期限 1 ms，虚拟钟跳过期限复核，仍发送 L|回 V5b 未提交|离线关闭。[保活回归](../crates/bdsp_actions/tests/spec18_23_blink.rs)验逐项读钟复核和零次迟到按键|—|
|X93d|X 12-16 虚拟回放 / 06、18 / P2|虚拟钟冻结且保活按下后窗口关闭，等待只检查取消和换代，同代故障不能松键|虚拟手动回放，首次版本未知|离线关闭。[手动和试测](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)验立即归中并保留窗口关闭原因|—|
|X93e|X 12-17 自动流程 / 06、26 / P1|每轮 DetRec 预热把取消、断连统一映射为 ScriptError，且第 2 轮最新参数错误可能被首轮预热覆盖|回 V5b 未提交|离线关闭。[自动化轮次](../crates/bdsp_automation/src/hunt/round.rs)保留 UserStopped、DeviceLost 和原始参数错误，预热账本采用终态 outcome|—|
|X93f|X 12-17 判闪 / 18 / P1|期限内已接纳的末帧在 NCC 或进度回调跨过截止点后被复查为 TimedOut|回 V5b 未提交|离线关闭。[判闪观测](../crates/bdsp_actions/src/blink.rs)只在发送保活前复核期限，末帧边界回归保留已接纳样本|—|
|X93g|X 12-17 虚拟等待 / 06、11 / P2|`advance_signal` 已返回目标毫秒但等待器丢弃当前值，推进竞态下继续等待下一刻度|回 V5b 未提交|离线关闭。[CaptureClock](../crates/bdsp_automation/src/ports.rs)比较返回毫秒和等待目标|—|
|X93h|X 12-17 虚拟等待 / 06、11 / P2|空读后用 `now_ms` 再算剩余预算，读钟驱动回放一次循环产生额外推进|回 V5b 未提交|离线关闭。[FrameCursor](../crates/bdsp_actions/src/timing.rs)用无副作用 `peek_ms`，补调用次数回归|—|
|X93i|X 12-17 判闪环 / 15、23 / P2|越界裁剪错误清空环内更早的有效帧，消费者提前返回 InvalidRegion|回 V5b 未提交|离线关闭。[EyeRing FIFO 回归](../crates/bdsp_actions/tests/blink_replay.rs)保持 FIFO，错误项按序交付并单测有效帧后接错误帧|—|
|X93j|X 12-17 OCR / 06 / P2|缓存命中路径缺少入口取消检查，已停止任务返回旧的未命中结果|回 V5b 未提交|离线关闭。[缓存对话识别](../crates/bdsp_actions/tests/ocr_panels.rs)覆盖取消且命中缓存|—|
|X93k|X 12-17 判闪诊断 / 10 / P3|EyeFrames 构造阶段首帧区域错误直接返回，未经过 Drop，缺少 Diagnostics 事件|回 V5b 不改|现行契约要求非法识别区在任何采样前不发事件，构造期补 Diagnostics 会触发既有 `manual_capture_and_probe_share_pixel_boundaries` 的回调断言；对应验证保留在 [blink_replay 回归](../crates/bdsp_actions/tests/blink_replay.rs)|—|
|X93l|X 12-17 网关 OCR / 06 / P3|`inspect_ocr` 接收取消 token 却固定向图像识别传 `None`|回 V5b 未提交|离线关闭。[inspect_ocr](../crates/bdsp_core_gateway/src/ocr.rs)透传调用方 token|—|
|X93m|X 12-17 接口清理 / 06 / P3|无调用的 `Clock::use_frame_hook`、`ActionClock::is_virtual` 和恒真钩子开关增加时钟接口分支|回 V5b 未提交|离线关闭。[时钟接口](../crates/arbiter/src/clock.rs)、[动作时钟](../crates/bdsp_actions/src/timing.rs)及回放用例完成清理|—|
|X94|X 12-17 性能审计 / 06 / P2|网关 `sync_devices_locked`/`devices_wire` 与 `/live` 每 16 ms 调用 `latest()` 强制物化待解码 MJPG，使按需解码在实机应用中失效（30/60 FPS 仍达约 23/20 次解码/秒）|旧 `69a696b`|离线关闭（`5334dee`）。新增 `FrameMeta` 与 250 ms 节流的 `latest_meta`，[sync_devices_does_not_force_decode_every_pending_mjpg_frame](../crates/bdsp_core_gateway/src/devices/bench.rs) 与 [latest_meta_matches_latest_on_valid_frames_and_throttles_like_status](../crates/video_hub/src/hub.rs) 覆盖反例与属性|—|
|X95|玩家 12-19 构建未知 / P2|COM7 握手后空闲拔线仍显示绿灯。串口线程无限等作业，连接状态未失效|旧 ≤ dcbc5121|离线关闭。空闲查询原句柄，失联按代撤销。[空闲拔线和重连](../crates/controller_port/tests/easycon.rs)覆盖有无租约且无额外写入|HW-14 待验|
|G1|复审 F3 / 27 / P2|连续切换 OCR、搜图和 OCR 时，空闲页的结束回执晚于新页建会话，第三个会话淘汰仍有在途命令的最旧会话|复审 `review-fix.md`|离线关闭。空闲旧会话的 `endFrameEdit` 回执串入同窗建会话链，在途旧会话继续独立保留。[G1：空闲旧会话结束回执先于新会话，在途旧会话不阻塞首帧](../frontend/src/pages/frame-lease.test.ts)与 `third_same_window_session_evicts_the_oldest_session` 覆盖|—|
|G2|复审 F4 / 27 / P2|`beginFrameEdit` 建立失败和 `endFrameEdit` 结束失败共用异常处理，非白名单 begin 错误误报结束失败|复审 `review-fix.md`|离线关闭。未建立会话时不发送结束请求也不提示，结束请求自身失败仍提示。[F4：beginFrameEdit 成功但 endFrameEdit 失败时提示结束失败](../frontend/src/desktop/live-preview.test.ts)覆盖错误源|—|
|G3|复审 F1 / 15 / P2|快照释放回归只发布一帧，最新帧路径可掩盖定格槽已被错误释放|复审 `review-fix.md`|离线关闭。静帧 42 推进到 43 后检查定格协议和最终释放。[late_snapshot_release_cannot_release_replaced_snapshot](../crates/bdsp_core_gateway/src/devices/retention_tests.rs)与 `pinned_snapshot_remains_available_after_latest_advances` 覆盖|—|
|G4|复审 F1 / 15 / P3|缺少 `snapshotId` 时用帧号伪造快照序号，破坏旧客户端按帧身份释放的兼容路径|复审 `review-fix.md`|离线关闭。仅有非空快照号时发送 `snapshotId`，缺失或空串时发送完整帧身份。[G4：释放快照兼容路径（$name）不伪造 snapshotId](../frontend/src/ui/framing-lease.test.ts)覆盖三种回执|—|
|G5|复审 F1/F2/F5 / 15、27 / P3|前端抓拍回执顺序、变尺寸框选和边缘显示器夹紧缺少针对性断言|复审 `review-fix.md`|离线关闭。补双挂起抓拍顺序、旧回执归还、快照原图坐标和边缘夹紧回归|—|

### X56 自定义过帧脚本的兼容边界

**12-15 契约变更**。按 [SPEC-05](BEHAVIOR_SPEC.md)，自动过帧要求在入口主流程最外层直接声明一次固定十进制 `_目标帧数`。X56a～p 共 16 项、18 份原文（n、p 各两份）保存在 [`X56`](../crates/core_scenarios/tests/advance_parameters.rs#L310)。切换前网关放行 a～c、e～h 七份，拒绝其余十一份。切换后 [`spec05_loop_advance_reaches_the_wire_after_gateway_admission`](../crates/core_scenarios/tests/advance_parameters.rs#L332) 验证所有原位写法均报告位置问题，启动返回 `PREFLIGHT_BLOCKED`，串口零报文。仅前移 `_目标帧数=10`，保留条件与按键，18 份都锁定达克莱伊 295、Delay 258，只按一次 A 37 ms 后归中。七份原位可用脚本也需迁移。九项暂缓按契约变更结案，原位兼容性未恢复。

**历史证据**。下列样本量和误拒数按各自修订当时的准入条件统计。旧版只认头部声明，这些脚本在专项起点已被拒绝。以下三批数字记录 `9d8bf8f` 之前的历史结果。放宽后仍有一部分能实际注入一次的自定义脚本在游戏输入前被拦截。36,800 份不同脚本中，两端运行器均只按一次 A 而预检拒绝的有 4,770 份。按文本先归入含跳转的 4,279 份（BREAK 2,943、CONTINUE 1,336，可能同时含大整数），其余为大整数 129、跨轮反馈 48、依赖函数结果 314。这是构造样本的分组，不能推算玩家遇到的概率。

另一批 17,280 份两端均能编译的脚本中有 1,249 份误拒，依次归入跳转 580、ELIF 调用 56、变量互赋 399、复合条件 128、变量阈值 63、多次更新 23。独立复核另按跳转和函数组合构造 15,360 份，复现 2,090 份误拒。各批输入可能重叠。三批均未观察到将未赋值或多次赋值的情形错误放行。这三个样本集未覆盖 X62 的跨轮复制后再声明。

`9d8bf8f` 使 X56a～c、e～h 的七个原写法通过。17,280 组重跑仍有 654 份误拒，按跳转 452、复合条件 70、ELIF 调用 56、变量比较 45、互赋 24、多次改写 7 分类。654 份在原版和 Rust 都能按一次 A、持续 37 ms。15,360 组重跑仍误拒 1,454 份，其中函数 480、循环 974。两个样本集均无误放。第一批 36,800 份重算后，10,022 份只按一次 A，其中准入 5,960 份、误拒 4,062 份。新增准入 708 份，原先放行的没有丢失，其余 26,778 份均拒绝。

另测两个相邻循环 55,296 份，Rust 准入 13,741 份，未见误放，误拒 6,975 份。其中单声明 36,864 份与原版逐项核对，只有一次 A 的共 9,064 份，误拒 3,704 份。另 18,432 份含两处声明，原版重复写入规则不同，仅作 Rust 自检。第一批和相邻循环单声明合计对照 73,664 份，再执行 7,766 份声明前移的替代写法，原版共 81,430 次执行未见按键差异。

`513bd68` 的独立复审另测 19,200 个组合，4,105 个正确准入，误拒 744 个，未见误放。误拒原文与声明前移两种写法，原版和 Rust 均各执行 1,488 次，只按一次 A 37 ms。此批与上述批次可能重叠。X71 复核 30 份历史脚本和变体，四轮计数器和等差变量都可使用不变阈值，X56d/i/j/k 的原写法仍误拒。按原样重放 17,280 组，新增放行 15 个变量比较脚本，误拒从 654 降至 639。逐一确认输入和解释器结果不变，未见新的误拒或误放。另有 40,320 次阈值检查，固定阈值原来误拒的 690 次均已放行，2,190 次无效输入仍拒绝。其余组中实际唯一写入但预检拒绝的 9,076 次含改写 6,225、调用 1,153、跳转 1,698。此批含重复输入、两处声明及声明在循环外生效而无需按 A 的情况，只比较 Rust 预检与执行器，不能加到原版脚本数中。

`2d2e2e7` 的独立复审另构造 37,152 份循环与短路调用脚本，3,257 份在 Rust 可执行但被拒，未见误放。为这批脚本加入按键 A，分别在原位置和仅前移常量声明后注入 37。两端均可执行的 2,897 份按优先级分为 BREAK 811、CONTINUE 558、长循环复制 560（其中计数器复制 458）、ELIF 608、函数结果 360（其中结尾 OR 1 的有 40），均各按一次 A 37 ms。另 360 份在分支外使用分支内变量，原版两种写法都不能编译，不纳入原版对照。另以 X56d/i/j/k/l/m 六个最小例复验生产网关。原写法都在启动前被拦，串口零报文。只前移数字常量后都锁定达克莱伊 295，Delay 258，实际按 A 37 ms 后归中。当时暂缓扩展静态分析，避免为个例放宽关键路径的准入或在预检运行用户代码。

`bdcebf9` 首轮独立验收另测 31,936 组。单层、嵌套定长循环分别误拒 536、1,450 组，单次和两次调用短路分别误拒 0、1,272 组。未见误放。双调用组全部被拒，不能据此证明此类条件可安全放宽。归档解释器按 37 注入，3,258 份误拒脚本的原位与常量前移版都只按一次 A 37 ms。X56d/i/j/k/l/m 和新增的 X56n 另用生产网关核过首键、时间与归中。X56n 在顶层两轮可以执行，外层必经时也应只在第二轮执行一次。直接取消嵌套判断会影响外层可重复进入、跳过或改变变量作用域的脚本，也可能增加逐层展开成本。当时要求保留内层一轮和三轮分别未写与重复写入的反例。其他复杂门值、函数返回和调用顺序的变体沿用对应编号，不按样本数重复记账。

`2ca68ea` 第二轮复审后追加 24,640 组条件调用样本，比较预检和实际赋值，含未写、唯一写与重复写。其中 2,240 组是 `NOT` 先产生布尔值再与整数比较的类型错误。修前误放 1,064 组，含上述类型错误 560 组。`7777a3f` 后这批未见误放。实际完成且写入的 11,200 组里，准入从 3,808 降为 1,092，保守拒绝从 7,392 增至 10,108。此批特意组合了循环体改写、两层调用、短路、跳转与外层重复执行，包含数字声明在前或在后的情况，只比较 Rust。简单等差类 24 组另测，修后准入 6 组，零误拒和误放。两批不能相加。另将单声明样本的改前改后及[原版按键逐份对照](records/STABILITY_VALIDATION.md#x56op-的实际影响)，原本可执行且曾获准的 280 个构造组合在该版需调整声明位置。

X56o、p 的三例均先在归档解释器原位和只前移一个常量声明后注入 37，各实际按一次 A 37 ms。原位在当时网关预检拒绝，启动被拦且零报文。前移后同一金样锁定 295，Delay 258，均按一次 A 37 ms 后归中。X56o 在 `2ca68ea` 曾可用。包装结果并不一定等于实参，未知调用不能凭一次成功假设每轮终值。X56p 两例从 `e00ab63` 起的五份历史副本均拒绝。不能把复杂表达式或带副作用的声明直接移到入口。

跳转可能绕过更新或提前退出，回绕会破坏单调性，反馈和函数结果可能依赖前序状态。历史验收曾以证明原位只写一次为目标。当前准入只核对声明层级、数量与固定整数格式，普通计算和实际执行仍遵守 ECS 规则。X35、X41、X43、X44、X49、X53、X55、X62、X71、X78 中的条件声明也按此要求前移。涉及开关及瞬移时按 SPEC-09 单独核对启用条件。迁移示例见[使用指南](USAGE.md)。

## 上轮六项和撤回决定

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|R01|R.1 / 03、10 / P2|20 眨失败后原地 40 眨成功，旧校正标志遮住线性时钟。玩家指出实际很难测成|旧 ≤3500c62|离线关闭 82905a3 `noisy_correction_is_required_again_after_successful_rescue`|04|
|R03|R.3 / 05 / P1|上限 60、等待 50，空槽放行远目标。按批注要求等待覆盖上限|旧 ≤3500c62|离线关闭 82905a3 `missing_advance_requires_wait_covering_the_whole_search`，特殊分支见 S03a/b|04|
|R04|R.4 / 22 / P1|已有 TID 后提交空对象，反序列化补默认覆盖目标池|旧 e9cba5a|离线关闭 82905a3 `tid_drafts_cannot_reset_saved_targets_or_scripts`，完整请求另见 S02|09|
|R05|R.5 / 9C / P1|磁盘 correction 仅 maxAdv，无关 Delay 编辑把缺项永久补成默认|旧 ≤3500c62|离线关闭 82905a3 `partial_disk_correction_blocks_even_an_unrelated_delay_edit`|12|
|R06|R.6 / 09 / P2|首轮摘要前 387、390 同模式广播共用一个估算，丢 387 的新值|旧 ≤3500c62|离线关闭 82905a3 `hunt-review.test.ts` 首轮乱序|07|

以下决定不计入缺陷总数。

- **R02**（R.2，原报 P1）已撤回。已有可达候选后末段只剩 2、3 帧，未声明 `_闪帧` 可等待，声明 60 则顺延。SPEC-17 只统计搜索阶段无可达候选，见 `82905a3` 的 `spec31_original_final_adjust_and_fixed_wait_boundaries` 和 `090e821` 的 `spec17_four_late_locks_on_one_seed_never_count_as_empty_searches`，两种余量均验证同 Seed 四次锁定后错过、三次重开、未声明对照实发 A。
- **B-LOCK**（12-09 `e641a7b`，原报 P2）已撤回。预检后收回手柄，即使 `RUN_BUSY` 也保持待机，按玩家决定 `3efef73` 和 SPEC-LOCK 验收。
- **X-SCOPE**（12-15 `673fb21`，X53 的对照组）原版拒绝在 `IF` 外读取分支内首次声明的 `_目标帧数`。无 `IMPORT` 的 Rust 脚本已有较宽的跨块读取规则，见 `187a777` 的兼容分支。没有把三份原版编译失败的脚本当作合法性依据，也不额外禁止现有 Rust 脚本。与原版共用时请在同一分支声明和使用。
- **B-NPC** 首校强制至少一只的建议未采用。用户要求提示后始终用实际配置，填 0 就用 0。眼睛阈值按 Project_Xs 接受闭区间，逐帧比较仍为开区间。TID 首轮脚本前检查缩放、64 眨测量点起算、手动校正默认范围、独立 ID 表简洁布局均按已确认主线行为保留。

## 第三轮配置、Delay 与启动

下列 C、D 编号沿用各轮任务号，同一任务内可分别复现的现象分行。配置事务经过真实网关，详见 [`hunt_transactions.rs`](../crates/bdsp_core_gateway/tests/hunt_transactions.rs)。界面与事件顺序分别见 [`hunt-review.test.ts`](../frontend/src/pages/hunt-review.test.ts) 和 [`events.rs`](../crates/bdsp_core_gateway/src/events.rs)。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|C02a|C.2 / 9C / P1|专属槽写 483，归一化先过滤，读取成功却变空表|旧 ≤d722c15|离线关闭 e9a0a0a、7fe9db4，`spec_9c_rejects_unsupported_starter_species_without_filtering_or_rewrite` 枚举 0–494 和 u32 最大值，保留原件|12|
|C02b|C.2 / 9C / P1|样本库版本 2，阈值 4 改 7.5 秒。校验库之前已落盘，报错仍改了配置|旧 ≤d722c15|离线关闭 e9a0a0a、556d07a，`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 覆盖 14 种坏文件与 8 个入口，`denied_atomic_replace_preserves_cached_and_persisted_values` 另验系统拒写|12|
|C02c|C.2 / 9C / P1|顶层 `delay.window=0`，387 普通策略有效，解析回填遮住非法原值|旧 ≤d722c15|离线关闭 556d07a、06697c4，`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry` 的 shadow、ordinary、invalid_strategy 分支|12|
|C02d|C.2 / 9C / P1|缓存预热后以等长坏库换件并还原修改时间，长度和时间都命中，仍允许保存|旧 ≤556d07a|离线关闭 06697c4，`restored_write_time_cannot_hide_replaced_sample_library` 复读并拒写|12|
|C02e|C.2 / 9C / P2|请求 483 托管或 494 普通样本，查询前未验物种与模式，返回貌似有效的空页|旧 ≤556d07a|离线关闭 06697c4，`invalid_buckets_do_not_return_a_plausible_empty_page` 验四种非法桶|—|
|C02f|C.2 / 9C / P1|全量配置混传单项更新，或同一普通槽批量写 74 和 77。请求未先检查互斥与重复|旧 ≤d722c15|离线关闭 556d07a、06697c4，`mixed_or_invalid_requests_are_atomic_even_after_cache_warmup` 逐次比对磁盘原件|—|
|C02g|C.2 / 9C / P1|保存无关配置时重建已知字段，嵌套扩展丢失|旧 ≤556d07a|离线关闭 06697c4，`unrelated_edits_preserve_nested_extensions` 检查修改及重读|—|
|C03a|C.3 / 08、9C / P1|387 普通 72，托管只改阈值，再改普通为 74。把回退 72 固化为专属策略|旧 ≤d722c15|离线关闭 e9a0a0a、556d07a，`threshold_edit_must_follow_72_then_74_across_restarts_and_stale_windows` 三物种重启后均得 74|06|
|C03b|C.3 / 08、9C / P1|草稿含陈旧专属 72，显式更新为空，保存时仍从回显表导入专属槽|旧 ≤556d07a|离线关闭 06697c4，`empty_update_lists_never_import_stale_starter_readback` 覆盖两种空列表，普通空槽另见 D02|06|
|C03c|C.3 / 08 / P1|托管 fixed 78 保存成功，启动才因 200 帧窗口拒绝。保存未复用可达性校验|旧 ≤d722c15|离线关闭 38cc64f、556d07a，`fixed_and_measured_delays_use_the_actual_200_frame_window` 覆盖 0、1、66、77、78 及 u32 最大值|06|
|C03d|C.3 / 08 / P1|真实样本 77，客户端回传 `nextEstimate=999`。托管更新误信回显，合法策略被拒|回 38cc64f|离线关闭 556d07a、06697c4，`fixed_and_measured_delays_use_the_actual_200_frame_window` 核对单项、混合批量、回执、重读和预检|06|
|C03e|C.3 / 19、9C / P1|反查期间配置损坏，返回失败，样本却从 1 增至 2。追加先于可失败步骤|旧 ≤556d07a|离线关闭 88bc75f，`corrupt_config_during_reverse_does_not_append_a_failed_round`|10|
|C03f|C.3 / 09、9C / P1|在托管弹窗划除第 1 轮，请求漏传当前模式，可能改动同物种普通样本|旧 ≤d722c15|离线关闭 872ce70，`hunt-review.test.ts` 划除轮号与模式，556d07a 的 `baseline_exclusions_and_species_clear_only_affect_future_rounds` 复核冻结值和基线|06|
|C03g|C.3 / 09 / P2|托管样本 72 已划除，发布估算时错取普通 100，托管应为 66|旧 ≤556d07a|离线关闭 88bc75f、06697c4，`delay_events_follow_the_edited_species_and_bucket` 检查通知物种和模式|07|
|C03h|C.3 / 09 / P2|运行卡托管 71 被同物种普通 75 覆盖，事件未按运行上下文筛选|旧 ≤d722c15|离线关闭 a7c1b9e、748ebb9，`hunt-review.test.ts` 下轮估算只接收当前物种和模式|07|
|C03i|C.3 / 09 / P2|新任务冻结 73，重连重放上一任务 71，缓存跨任务保留|旧 ≤d722c15|离线关闭 748ebb9，`reconnect_only_replays_estimates_from_this_run_after_the_frozen_round`，同任务跨轮见 D04|07|
|C04a|C.4 / LOCK、9C / P1|启动时设备被占用。React 先保存再启动，锁失败也改变原配置|旧 ≤d722c15|离线关闭 556d07a、e99bf8f、88bc75f，`hunt-review.test.ts` 启动仅一次提交，`managed_starter_freezes_the_applied_threshold_on_launch` 验拒绝后重启|05、08|
|C04b|C.4 / 26、9C / P1|启动接受草稿后回执配置为空，界面已改读 started.config，网关仍只返回 runId|回 e99bf8f|离线关闭 88bc75f，`managed_starter_freezes_the_applied_threshold_on_launch` 对照返回的 runId、配置与实际任务|08|
|C04c|C.4 / 01、08 / P1|托管从直接捕获启动，首轮无重开脚本，预检错误地要求重开槽|回 C.4 中间版，提交未知|离线关闭 88bc75f，`starter_preflight_distinguishes_77_from_78_and_rejects_bad_filters` 先验证仅有反查脚本时可启动|01、06|
|C04d|C.4 / 12、26 / P0|自定义脚本选御三家，配方集成错取 10×4 判定框，可能错判战斗提示|回 38cc64f|离线关闭 556d07a、88bc75f，`custom_starter_task_judges_using_the_applied_calibration_threshold` 验 23×11 自定义框与 6×5 默认框|08|
|C04e|C.4 / 08、12 / P0|托管启动后把判闪阈值改为 0，后续冻结未复核必需判闪条件|旧 ≤88bc75f|离线关闭 241720a，`next_round_cannot_disable_judgment_required_at_launch`|08|
|C04f|C.4 / 12、19 / P0|逃跑续搜时把判闪阈值改为 0，下一轮仍重开，直至第 5 轮捕获耗尽|旧 ≤88bc75f|离线关闭 241720a，`escape_stops_before_restarting_with_zero_threshold` 在第 2 轮报脚本错误，未重开|08、10|

## 第三轮性能、回放与构建

参考算法的 1,278 处差异归入 C05a–c，不能推断生产估值有相同偏差。下列测量沿用[第三轮同机对照](records/ROUND3_VALIDATION.md#delay-正确性与分配)，申请字节按每次调用累计，OCR 只计图像准备。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|C05a|C.5 / 09 / P2|Last 空库，差分参考返回 None，漏用基准 100|测 d6faf23|离线关闭 f870719、b4c0604，`oracle_last_empty`|—|
|C05b|C.5 / 09 / P2|Rolling 全部划除，参考把无有效轮当成无结果，应回退 100|测 d6faf23|离线关闭 f870719、b4c0604，`oracle_rolling_excluded`|—|
|C05c|C.5 / 09 / P2|Dense 在 u64 上界平局，参考使用饱和乘加，结果比最大值小 2|测 d6faf23|离线关闭 f870719、b4c0604，`oracle_dense_tie` 与 `legacy_fallback_and_dense_u64_extremes_are_replayed_exactly`|—|
|C05d|C.5 / 09 / P2|首轮只取 Fixed、Last 或最近 5 轮，适配层仍复制全部历史候选与时间文本。10 万轮 Fixed 申请 9,201,219 B|回 2506fec|离线关闭 b4c0604，`history_outside_the_window_and_ignored_candidates_allocate_nothing`，`release_first_round_cost` 同输入 Fixed、Last 各 1,219 B，Mean 2,355 B|—|
|C06a|C.6 / 01 / P2|消费者迟读首轮快照，全局计数已包含第二轮缩放 OCR，误判首轮多执行一次|测 ≤38cc64f|离线关闭 56e6b77，`zoom_is_checked_only_before_starting_a_seed_script` 按任务、轮次和串口边界断言|—|
|C06b|C.6 / 03 / P2|回放用读钟次数推进虚拟时间，等待尚未开始便放行，偶发收不到 A|测 ≤38cc64f|离线关闭 56e6b77，`transition_correction_waits_for_the_frozen_clock` 按等待与按下、释放回执推进|—|
|C06c|C.6 / LOCK / P2|TID 接管后依靠观察时序取消，运行状态与终态错位，历史仅 7/8 通过|测 ≤d722c15|离线关闭 309a23d，`tid_takeover_keeps_keyboard_in_standby_after_cancel` 等实际阶段与终态|—|
|C06d|C.6 / 18、32 / P2|档案冻结回放冷启动时第十眨 L 尚未完成就送下一帧，随后超时|测 ≤d722c15|离线关闭 e849d58，`hunt_search_uses_the_trainer_profile_frozen_at_admission` 等叠加及保活回执|—|
|C07a|C.7 / 样例 / P2|动态加载后重复挂卸，effect 未接收异步返回的清理函数，订阅和录制定时器残留|旧 ≤d722c15|离线关闭 d095651、e70f656、6e5e484，`sample-lifecycle.test.ts` 和 `shots.mjs` 验加载前卸载、旧回调与 StrictMode 两次挂卸|—|
|C07b|C.7 / 样例 / P2|静态候选上限 64 条，无法走查单页 200 条之后的定位和完整导出|测 ≤d722c15|离线关闭 d095651、6e5e484，`shots.mjs` 验 512 条跨三页、末项定位与 CSV 行数|—|
|C07c|C.7 / 样例 / P2|浏览器演示仍计算 Delay，静态回放与生产计算混在一起，无法固定输入事件|测 ≤d722c15|离线关闭 6e5e484，`shots.mjs`、`verify-r2.mjs` 核对固定场景，策略另按 C05 复核|—|
|C07d|C.7 / 走查 / P3|旧走查查找「星或方」和 `framing-title` 超时，定位条件与界面脱节|测 ≤d722c15|离线关闭 d095651、6e5e484，`shots.mjs`、`verify-r2.mjs` 走查实际入口|—|
|C07e|C.7 / 15 / P2|画布未聚焦即拖框，编辑尚未结束便读回范围|测 ≤6e5e484|离线关闭 924f15e，`framing-check.test.mjs` 检查静帧与当前眼睛放大范围，`verify-r2.mjs` 等待聚焦和编辑结束|—|
|C07f|C.7 / 15 / P2|模板匹配结果错误仍通过走查，断言漏验阈值和稳定性|测 ≤6e5e484|离线关闭 924f15e，`framing-check.test.mjs` 只接受 0.80 且匹配稳定|—|
|C08a|C.8 / 构建 / P2|npm 吞掉 `--dev`，开发后再构建实际未准备开发样例|测 ≤d722c15|离线关闭 d095651、36fd552，`verify-build-order.mjs` 直接运行复制脚本，先核对两份样例字节|—|
|C08b|C.8 / 构建 / P2|正式目录根级 `sample/` 或非入口 JS 含开发内容，原检查漏报|测 ≤d722c15|离线关闭 36fd552，`assets.test.mjs` 验根级、嵌套路径及所有脚本分块|—|
|C08c|C.8 / 构建 / P1|`public/sample` 已有用户探针，资源准备按整目录清理导致丢失|回 533829b|离线关闭 36fd552，`assets.test.mjs` 核对已有文件全部保留|—|
|C08d|C.8 / 构建 / P1|开发目录放同名图标，生产包采用开发副本，构建顺序改变产物|旧 ≤36fd552|离线关闭 6ef06f0，`verify-build-order.mjs` 对照仓库正式资源及四种构建顺序|—|
|C09|C.9 / 27 / P2|OCR 已持有图像，转 RGB 前仍再次复制 RGBA。八张 1080p 图像准备中位数 37.146 ms|旧 ≤45b7dec|离线关闭 e50635f、9f5f30e、246da8c，`owned_ocr_submission_preserves_reading_and_measures_copy_savings` 同输入 20.926 ms，`real_onnx_inference` 另验模型读数|12|

## 第四轮专项

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|D01|D.01 / 9C、32 / P1|已有 493、SP、444/555、7.5 秒、`p.ecs`，提交空 config 和空更新，反序列化补默认覆盖玩家设置|旧 ≤eb4f763|离线关闭 bebad96，`empty_or_truncated_full_requests_cannot_reset_saved_player_settings` 逐一缺失 13 个字段及 48 组组合，三入口校验原件|07、12|
|D02|D.02 / 08、9C / P1|387 两槽空，托管 66。草稿带普通 100，空 `delayUpdates` 只改阈值，普通空槽被填，重启后托管变 100|旧 ≤eb4f763|离线关闭 8f8ff80，`explicit_update_lists_never_turn_stale_draft_delays_into_slots` 验五种目标和旧调用首次填写|06|
|D03|D.03 / 08、9C / P1|当前托管 387 合法，批量更新 390 fixed 78。预检只看当前槽，保存和启动拒绝|旧 ≤eb4f763|离线关闭 f82ed16，`preflight_save_and_start_reject_the_same_explicit_delay_updates` 非法值验三入口，合法值验预检和保存|06|
|D04|D.04 / 09 / P2|首轮冻结 73，估算 76，第二轮仍冻结 73。界面与重连缓存只在换任务时清理，继续显示 76|旧 ≤eb4f763|离线关闭 d88ee2a，`reconnect_drops_estimates_superseded_by_a_new_round` 和 `hunt-review.test.ts` 复核换轮与同轮重复摘要|07|
|D05|D.05 / PAD-01 / P2|隐藏 WebView2 首帧绘制前投递可信 P，CDP 成功却未进入 DOM，5 秒超时|测 ≤eb4f763|离线关闭 31408f2，`hidden_webview_closes_on_first_escape_and_filters_mapped_text` 先等 first-paint。历史显式运行连续 3 次通过，默认跳过|PAD-01|

## Git 补录的网关、自动流程与脚本反例

G 取自上述 173 个提交中可定位的源码差异和回归。日期取首次明确记录该问题的提交，不能当作玩家报告日期。同根因的后续补测直接补入原编号。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|G01|G 12-06 / LOOP / P1|准备阶段已接收任务，首轮前出错或取消，处理器只发通知，账本缺终态|迁 e9cba5a|离线关闭 8f4e22c、3519de9，`preparation_failure_and_cancel_publish_round_zero_before_reconnect` 验失败和取消的轮号、报告与重连|05、09|
|G02|G 12-06 / 22 / P2|TID 取名脚本首行错误，预检用页面槽名查内部失败表，详情和补齐入口丢失|迁 e9cba5a|离线关闭 8f4e22c、83ecf43，`readiness_replays_correlations_and_tid_slot_fix` 对照 naming 和 tidNaming|09|
|G03|G 12-06 / 29 / P1|录制右上转左下，导出 `UP_RIGHT` 等旧方向名，脚本无法编译|迁 3a51ca7|离线关闭 2c292a3，`direction_changes_record_compilable_keys` 验按下、间隔、松开与重新编译|13|
|G04|G 12-06 / LOCK / P1|编辑器脚本首行即发键，工作线程可先于初始运行态写手柄|迁 3a51ca7|离线关闭 2c292a3、3519de9，`first_editor_key_sees_the_published_running_state` 在首个串口报文检查运行态|05|
|G05a|G 12-06 / 13、23 / P1|自动 40 眨或小卡比兽 64 眨耗时超过 120 秒，原统一预算提前终止正常采集|迁 e9cba5a|离线关闭 c216cec，`automated_capture_timeout_covers_40_and_64_blink_replays` 只验普通、过场、托管 600 秒及 TID 1,200 秒的配置值|01、09|
|G05b|G 12-06 / 15、23 / P1|手动小卡比兽 64 眨与 40 眨共用 600 秒，长间隔样本提前超时|迁 3a51ca7|离线关闭 c216cec，`manual_capture_timeout_extends_for_munchlax_64_blinks` 只验 64 眨 1,200 秒和其他入口 600 秒|12|
|G06a|G 12-06 / 14、LOCK / P0|取名脚本等待后首键已迟，仍先租用手柄，额外写出归中报文|迁 ≤7bfcac6|离线关闭 d82ee7e、81e5267，`first_input_guard_releases_without_extra_report_or_video_access` 与 `naming_replays_all_four_late_paths_and_reports_no_input_after_fence`|05、09|
|G06b|G 12-06 / 14、LOCK / P0|首键检查时尚可达，慢串口交接跨过目标帧，原先没有在交接边界复核|旧 ≤d82ee7e|离线关闭 81e5267，`naming_slow_handoff_crosses_frame_without_sending_any_bytes_in_window` 核对窗口内零字节|05、09|
|G07a|G 12-06 / LOCK / P0|编辑器按键未松时断开或更换端口，旧连接未先归中|迁 ≤7553a2c|离线关闭 81e5267，`disconnect_and_replacement_neutralize_a_held_editor_key` 核对旧端口最后一帧|05|
|G07b|G 12-06 / LOCK / P1|旧端口已拔出，断开时归中失败，调用端未获得真实错误|迁 ≤7553a2c|离线关闭 81e5267，`disconnect_reports_failure_when_the_old_endpoint_is_unplugged`|05|
|G08a|G 12-06 / 06、08 / P0|托管对话停在一帧，轮询多次把同帧识别成连续稳定对话|迁 0db179f|离线关闭 5bde714、9c7b308，`managed_starter_rejects_one_stopped_frame_with_delayed_ocr` 检查独立采集帧|05、06|
|G08b|G 12-06 / 06、08 / P0|慢 OCR 返回时已换观察阶段或画面过期，用推理结束时刻冒充采集时刻|迁 0db179f|离线关闭 5bde714、9c7b308，`observer_rejects_stale_generation_and_detaches_blocked_ocr` 与 `managed_starter_rejects_one_stopped_frame_with_delayed_ocr`|05、06|
|G09a|G 12-06 / 05 / P1|过帧脚本默认 1,000，本次推进 3,000，冻结脚本执行时没有注入本次数值|迁 ac2f576|离线关闭 81e5267，`one_frozen_advance_script_gets_current_frames_and_selects_the_recovery_route` 验 A 键及下次仍用默认值|04|
|G09b|G 12-06 / 05 / P1|推进 900,001，校正上限 900,000，过帧后仍校正，未转入重测|迁 ac2f576|离线关闭 81e5267，`one_frozen_advance_script_gets_current_frames_and_selects_the_recovery_route` 核对等于上限和多一帧|04|
|G10|G 12-06 / ECS / P1|图像标签方法 2、4 的原始分数被截到 0–100，脚本比较大于 100 永远不触发|迁 1eb5eee|离线关闭 81e5267，`archive_raw_image_scores_drive_both_ecs_button_branches` 按 35,272,200 和 7,391,883 分别发 A、B|12|
|G11a|G 12-06 / ECS / P2|编辑器运行两行 PRINT、ALERT，执行输出没有带行号进入实时日志|迁 ≤3a51ca7|离线关闭 81e5267，`editor_print_and_alert_reach_the_live_log_once_with_source_lines` 验级别、文件、行号和次数|—|
|G11b|G 12-06 / ECS / P2|自动任务脚本输出缺少可追溯的轮次和脚本位置，无法对应本轮动作|迁 ≤e9cba5a|离线关闭 81e5267，`automation_print_and_alert_keep_script_position_and_round`|—|
|G12a|G 12-06 / 记录 / P1|`records.clear` 只指定部分轮号，后端忽略筛选，可能连带清除其他历史|迁 939fed5|离线关闭 2d26725，`exact_history_clear_and_concurrent_archive_share_the_committed_watermark` 核对保留与删除的轮号|—|
|G12b|G 12-06 / 记录 / P1|指定轮次清理与归档并发，事件水位和实际清理结果分两次读取，可能不一致|迁 ≤939fed5|离线关闭 2d26725，`exact_history_clear_and_concurrent_archive_share_the_committed_watermark` 核对同一次提交的水位|—|
|G13|G 12-06 / 18、25 / P1|手动一只 NPC 校正共 20 眨，租约只给至少 40 眨的任务，第十眨漏发 L|迁 3a51ca7|离线关闭 2d26725，`manual_one_pokemon_npc_correction_keeps_alive_on_blink_ten_only` 只在第十眨保活|03、12|

## Git 补录的预览、配置、设备与验收反例

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|G14a|G 12-06 / 15、27 / P1|预览已显示某帧，采集推进后再框选，原帧未保留，编辑和识别无法对应所见画面|迁 ≤3705b07|离线关闭 cf8dba5，`gateway_serves_live_advertised_and_pinned_frames` 逐一检查直播、已发布与固定帧|12|
|G14b|G 12-06 / 27 / P1|frameSeq 与 frameId 不同且帧号超过 JS 安全整数，混用序号或转成数字导致 OCR 请求错帧|迁 ≤3705b07|离线关闭 cf8dba5，`live-preview.test.ts` 核对独立序号及完整 u64 字符串|12|
|G15|G 12-06 / 29 / P1|浮窗已重开并开始新录制，上一代重复关窗到达，误停当前录制|旧 ≤cf8dba5|离线关闭 deda257，`delayed_duplicate_pad_close_preserves_the_next_recording`|13|
|G16a|G 12-06 / 回放 / P2|空闲广播先于终态且被合并，回放仍在终态后等待下一次空闲，偶发超时|测 ≤a54933e|离线关闭 2c0e18c，`real_snapshot_seeds_tauri_watermarks_and_replays_task_in_causal_order` 先查当前占用|—|
|G16b|G 12-06 / 回放 / P2|关窗归中与日志刷盘并发，注入刷盘失败前可能还没有日志，无法稳定复现重试|测 ≤a54933e|离线关闭 2c0e18c，`second_close_retries_recoverable_log_flush` 先同步写入模拟串口日志|—|
|G17|G 12-06 / ECS / P3|加载搜图标签列表后每张缩略图还要额外请求预览，依赖临时预览状态|旧 6106d42|离线关闭 ada116c，`label_list_embeds_every_bundled_template_without_preview_requests` 验随包模板均含 PNG|—|
|G18|G 12-06 / 27 / P3|同一 OCR 目录以 Windows 普通路径和扩展路径出现，诊断重复列出缺失项|旧 ≤ada116c|离线关闭 9ea7aa4，`windows_verbatim_and_plain_ocr_roots_deduplicate_in_diagnostics`|—|
|G19a|G 12-07 / 15 / P0|主角第 40 眨闭眼、睁眼后再次闭眼，第一次睁眼就封存，双眨误分为单眨|迁 d474933|离线关闭 42298a1，`player_40_double_blink_has_an_open_frame_between_closures`|12|
|G19b|G 12-07 / 15 / P1|末眨后超过 0.7 秒，后续新帧睁眼区域相同，去重跳过窗口结束判断|旧 ≤f56467e|离线关闭 42298a1，`identical_open_roi_after_final_blink_still_closes_the_window`|12|
|G19c|G 12-07 / 15 / P2|试测求解失败，日志没有保留求解所用的原始观测，无法独立回查|迁 ≤f56467e|离线关闭 42298a1，`failed_seed_test_logs_the_observation_used_by_the_solver`|12|
|G20|G 12-07 / 视频 / P2|同一采集卡提供目标尺寸流畅模式和低帧率原生模式，排序优先格式或分辨率，预览卡顿|旧 ≤f56467e|离线关闭 42298a1，`smooth_target_beats_slow_native_format_and_4k` 验排序，实际帧率仍须设备确认|05|
|G21a|G 12-10 / 03、10 / P2|校正或补救重测刚开始，第一眨之前未发送 0 进度，界面保留上次进度|旧 ≤5ea1c8d|离线关闭 b709c17，`capture_and_correction_attempts_emit_zero_progress_before_first_blink`|03、04|
|G21b|G 12-10 / 15、25 / P2|自动任务开始采集后，眼睛识别叠加与任务实际模板、代次或翻转状态不同步|旧 ≤5ea1c8d|离线关闭 b709c17，`automation_sink_live_blink_overlay_respects_generation_state_flip_and_cleanup`、`automated_hunt_capture_emits_live_eye_overlay_and_clears_on_stop`|03、12|
|G22|G 12-12 / 选测 / P2|改动公共 crate 后选测脚本仍提交 `b_hunt` 等旧别名，Cargo 无对应目标|测 ≤45b7dec|离线关闭 ac52add，`test-affected.Tests.ps1` 枚举目标和实际场景文件|—|
|G23|G 12-12 / 9C / P1|已存文件缺独立托管阈值或专属表，补默认后被当作现行配置，旧字段或错误类型也缺少备份提示|旧 ≤46c3965|离线关闭 9c354e7，`spec_9c_retired_and_partial_hunt_files_are_rejected_without_rewrite` 与 `spec_9c_rejects_json_field_type_variants_and_preserves_bytes`|12|
|G24a|G 12-12 / 构建 / P2|先开发再正式构建，开发样例随静态目录复制到正式产物|回 545a912|离线关闭 533829b、36fd552，`verify-build-order.mjs` 比较四种构建顺序，清理误删另见 C08c|—|
|G24b|G 12-12 / 构建 / P2|生产页面也挂出 `window.__store`，调试状态入口没有限制在开发模式|旧 ≤545a912|离线关闭 533829b、36fd552，`assets.test.mjs` 及 `verify-build-order.mjs` 检查脚本分块|—|
|G25a|G 12-12 / PAD-03 / P2|生产像素检查依赖已禁用的开发入口，无法注入启用和待机状态|测 533829b|离线关闭 d722c15，`verify-pad-pixels.mjs` 通过 Tauri 事件桥检查两态像素|—|
|G25b|G 12-12 / 09、9C / P2|六槽冻结夹具缺托管阈值与专属表，触发新格式拒绝，未进入待测分支|测 9c354e7|离线关闭 d722c15，`hunt_freeze_uses_six_current_slots_even_with_legacy_sync_paths` 补齐现行字段|—|
|G26a|G 12-14 / 32、9C / P0|磁盘 profile 仅含 SP 和 TID，缺 SID 被补默认值，可能用另一档案判闪|旧 ≤31408f2|离线关闭 3500c62，`spec32_persisted_partial_profiles_never_use_default_ids` 穷举三字段子集并保留原件|07|
|G26b|G 12-14 / 32、9C / P1|全量请求有 profile 或 correction，但对象内部缺字段，顶层齐全仍可覆盖原值|旧 ≤31408f2|离线关闭 3500c62，`empty_or_truncated_full_requests_cannot_reset_saved_player_settings` 穷举两种对象的残缺子集，磁盘校正另见 R05|07、12|
|G27a|G 12-14 / 09 / P2|轮次冻结修订 10 后提交 11，估算 76 先于摘要到达，换轮无条件清空，显示回退 73|回 d88ee2a|离线关闭 3500c62，`reconnect_keeps_newer_delay_revision_across_round_publication` 和 `hunt-review.test.ts` 遍历 6 种顺序|07|
|G27b|G 12-14 / 09 / P2|同桶新版 11 已到，冻结修订 10 的旧广播迟到，按到达顺序覆盖新版|旧 ≤31408f2|离线关闭 3500c62，`reconnect_keeps_newer_delay_revision_across_round_publication` 验旧版迟到和下一轮吸收新版|07|
|G28a|G 12-14 / PAD-01 / P1|按住小键盘键后改变 NumLock、Shift 或布局，松开时 VK 改变，原映射键未释放|旧 ≤31408f2|离线关闭 3500c62，`pad01_release_always_uses_key_down_mapping` 依据按下时的扫描码映射释放|PAD-01|
|G28b|G 12-14 / PAD-01 / P1|按住映射键时拔下设备，末次松开缺失。两台键盘共用同键时还须保留另一台的按住状态|旧 ≤31408f2|离线关闭 3500c62，`pad01_removal_releases_only_last_physical_owner`，见[实体键复测](HARDWARE_VALIDATION.md#第四轮后整机审查原始键盘松键pad-01)|PAD-01|

## H · 玩家反馈及同次排查的独立反例

[12-07 键盘与浮窗记录](HARDWARE_VALIDATION.md#2026-12-07-实机反馈)中，PAD-01 的初报构建未知。21:17:03、21:32:18、21:40、22:07:52、23:35:16 等构建交付后仍有失败反馈。22:44–22:47 用受控输入经 COM7 验证了 Switch 菜单进出，只覆盖输入分发之后的链路。**12-08 00:07 玩家确认 00:04:26 构建的主窗键盘捕获通过**。该结论只归 H01，不外推到当前候选、其他键位或 PAD-02～04。H01a–i 是同一排查中可分别回放的原因或诊断缺口，H01 不另计一条。键盘操作基准见[原版 EasyCon 与验收入口](HARDWARE_VALIDATION.md#虚拟手柄--windows-tauri-桌面版)。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|H01a|H 12-07 PAD-01 / LOCK / P1|菜单开窗即点 L，开窗与启用分两次请求，创建或显示期间首键穿透|旧 ≤42298a1|离线关闭 c347413，主动开窗先启用再创建，`first_key_during_pad_creation_reaches_serial_before_show`、`first_mapped_key_on_pad_presentation_obeys_open_intent` 区分录制开窗|PAD-01|
|H01b|H 12-07 PAD-01 / LOCK / P1|开窗归中尚未写完，L 按下又松开。两条边沿合并后仅写中立|旧 ≤21:32:18 构建|离线关闭 c347413，`first_keyboard_tap_survives_opening_neutral_and_reopen` 验首个非中立报告单发、下帧松开及重开|PAD-01|
|H01c|H 12-07 PAD-01 / LOCK / P1|外窗前台首按 L 或 Esc，钩子重查异步键态，误放行新按下|旧 ≤21:40 构建|离线关闭 c347413，按收到的边沿去重，`native_first_down_and_repeats_follow_observed_edges_across_windows` 对照未绑定 P|PAD-01|
|H01d|H 12-07 PAD-01 / LOCK / P1|排队超过 100 ms 后重新按 L，旧输入归中时连当前启用状态一起清掉|旧 12-07 修前回放，构建未知|离线关闭 c347413，`queued_keyboard_timeout_preserves_only_the_current_background_session` 区分后续新按键、旧边沿和租约交接|PAD-01|
|H01e|H 12-07 PAD-01 / LOCK / P1|主窗输入页发暂停标志，L 可打字却无 A，切到别的软件才有效。见[现场截图](evidence/virtual-pad-mapped-text-foreground.jpg)|旧 ≤22:44:45 构建|离线关闭 c347413，显式待机才放行，`enabled_pad_accepts_first_key_in_any_foreground_with_ui_signals` 与 `virtual-pad.test.ts` 跨页组合|PAD-01|
|H01f|H 12-07 PAD-01 / LOCK / P1|23:38 仍无响应。仅应用内设备边沿到达时缺输入通道，默认 C 无 HOME|旧 ≤23:35:16 构建|离线关闭 c347413，接入 Wry 设备输入，`device_only_keys_drive_serial_and_close_through_the_native_pump`、`native_release_before_delayed_device_press_cannot_leave_a_held_key`|PAD-01|
|H01g|H 12-07 PAD-01 / LOCK / P1|[十次 Esc 仍未关闭](evidence/virtual-pad-foreground-escape-count.png)，窗口脚本只累计计数，首键未请求关闭|旧 ≤23:44 现场，构建未知|离线关闭 c347413，`window-pad-input.test.ts` 验首个 Esc、IME、重试，`window_escape_only_closes_the_active_capture_generation` 验旧代隔离。走查故障见 D05|PAD-01|
|H01h|H 12-07 PAD-01 / 诊断 / P3|[21:17:47 只见开窗](evidence/virtual-pad-open-only-2117.png)。单次 L 已入队也可能没有中间日志，无法区分接收与写出|旧 ≤21:17:03 构建|离线关闭 c347413，`mapped_input_stages_are_reported_once_without_unmapped_keys_or_key_releases` 按窗口记录各阶段，`opening_boundary_keeps_first_tap_and_diagnostics_in_its_generation` 核对归属|—|
|H01i|H 12-07 PAD-01 / LOCK / P2|开窗期间宿主已启用，较早的待机广播覆盖快照，控制状态显示相反|旧 ≤12-07 开发回放|离线关闭 c347413，`tauri.test.ts` 枚举快照前、后、再次读取期间的启用、待机和不可用切换|PAD-01|
|H02|H 12-07 PAD-02 / LOCK / P1|按住 D 切窗松手，停止操作数秒后仍有动作。慢写可重放积压输入，现场触发环节未确定|旧 ≤12-07，构建未知|离线关闭 c347413，`expired_manual_backlog_neutralizes_without_replaying_or_recording_old_actions` 验 100 ms 过期归中，`keyboard_window_after_slow_write_merges_fields_and_records_only_wire_changes` 验写完后至少 30 ms 才发下一帧。另测物理松键见 G28a/b|PAD-02|
|H03|H 12-07 PAD-03 / 浮窗 / P2|拖到文字上，标题、关闭钮及矩形底板可见，[旧图](evidence/virtual-pad-window-before.png)可区分窗体样式和外壳透明问题|旧 ≤12-07，构建未知|离线关闭 9ea7aa4、c347413、e9c29bf、0bb9dd3，`real_win32_pad_styles_and_dpi_size_survive_non_client_redraw`、`verify-pad-pixels.mjs` 验 100×100 逻辑像素、实体遮字和透明四角。像素工具另见 G25a|PAD-03|
|H04|H 12-07 PAD-04 / LOCK / P1|外部文本框输入 L、P，控制态两键都能打字。钩子只允许本应用前台接管|迁 e1cfbdc|离线关闭 c347413，`original_routing_accepts_remapped_keys_only_in_control`、`global_gameplay_keeps_held_keys_across_focus`。控制态只留 p，待机及关窗后均为 lp|PAD-04|
|H05a|H 12-08 开发回放 / 浮窗 / P2|两指按住，第二指先松开并丢失捕获，误取消第一指的切换|旧 ≤e9c29bf|离线关闭 0bb9dd3、f0d4113，`virtual-pad.test.ts` 验第一指切换一次、宿主取消零次|触屏|
|H05b|H 12-08 开发回放 / 浮窗 / P2|右拖 100→110，另一指针取消，再拖到 120。宿主清掉拖动基点，窗口到 130|旧 ≤0bb9dd3|离线关闭 f0d4113，`virtual-pad.test.ts` 仅所属指针可取消，最终位置 120|触屏|
|H06|H 12-08 HUNT-01 = A.1 / 01 / P0|[放大画面直接捕获](HARDWARE_VALIDATION.md#自动定点--首轮直接捕获-seedhunt-01)，分起点前双 HOME，眼睛离开识别框，首轮无法测种。玩家构建未知|迁 ac2f576|离线关闭 dd91719、ecf4dd1，`spec01_preserves_capture_and_correction_views_until_a_seed_script`、`zoom_is_checked_only_before_starting_a_seed_script` 验直接捕获保持放大，第二轮脚本前再查|01|
|H07|H 12-10 REC-01 / 记录、21 / P1|[产生搜索快照后进入轮次记录](HARDWARE_VALIDATION.md#records-snapshot-black-screen)，运行中、停机后均黑屏。网关仅给顶层 seed0/1，页面直接读取嵌套 seed。玩家构建未知|迁 e9cba5a|离线关闭 f08d369，`search_snapshot_wire_and_records_snapshots_always_include_seed_object` 验规范化快照，`wave3-tools.test.ts` 验嵌套、顶层及缺省回退|REC-01|

## A · 12-08 原版逐项对照

[原报告](records/AUTOMATION_PARITY_AUDIT.md)检查 `0137bcb`，与 `f0d4113` 同树。第 1 项的首轮直接捕获见 H06。下列 A01 是另一处独立的托管接管时机。TID 首轮脚本前检查放大按已确认的主线规则保留。旧报告中的 `d2cfe29`、`d18dc06`、`c3d1ea8`、`8ced7c4` 分别与主线 `01dd053`、`dd91719`、`ffb229e`、`ecf4dd1` 同树。主要回归见[定点用例](../crates/bdsp_automation/src/hunt/tests/)、[托管用例](../crates/bdsp_automation/tests/spec08_starter.rs)及[TID 用例](../crates/bdsp_automation/tests/spec_tid_flow.rs)。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|A01|A.1 / 01、08 / P0|御三家锁定后仍在放大画面，托管入口跳过退出放大，直接识别博士对话|迁 0db179f|离线关闭 01dd053，`zoom_recovery_failure_stops_before_starter_dialogue` 失败即停，未启动对话|01、06|
|A02|A.2 / 08 / P0|NPC=1，目标 401，博士对话起点 201。测种沿用普通 Adv 0，奇偶性相反，漏掉可达目标|迁 ac2f576|离线关闭 01dd053、dd91719，托管从 Adv 1 交接，`reachable_requires_correct_parity_and_strict_preparation_window`、`managed_starter_selects_at_target_minus_delay`。关菜单消耗另见 X01|06|
|A03|A.3 / 09 / P0|开启同步且收窄体型，唯一匹配在另一队首。固定一种首位生成候选，漏锁|迁 ac2f576|离线关闭 dd91719 增加双表，5ea1c8d 按体型启用，0c4774b 的 `spec09_prepare_search_searches_other_lead_iff_size_range_is_narrowed`、`spec09_same_batch_prefers_the_active_lead_at_equal_adv`。旧槽问题见 B1-03|07|
|A04|A.4 / 17 / P2|无限循环连续三轮同 Seed，原始候选数大于零但全部不可达，按原始数计数导致继续重开|迁 ac2f576|离线关闭 dd91719、ffb229e，`spec17_three_same_seed_rounds_stop_when_filtered_rows_are_all_unreachable` 第三轮熔断。已锁定后错过的撤回决定见 R02|10|
|A05|A.5 / 10 / P1|过场眼睛位置已变，普通失败策略选补救，过场校正连败两次仍用起点模板抓 40 眨|迁 ac2f576|离线关闭 dd91719、ffb229e，`spec10_transition_failure_restarts_while_normal_failure_recaptures_in_place` 区分按轮重开与原地补救。普通补救成功另见 R01|04|
|A06|A.6 / 18 / P2|自动校正 20 眨传空手柄租约，第 10 眨漏 L 100 ms|迁 ac2f576|离线关闭 dd91719，e54af4c 的 `transition_correction_waits_for_the_frozen_clock`、`keepalive_failures_are_warnings_at_every_scheduled_blink` 验 7 眨不发、20 眨只发一次。手动入口见 G13|03|
|A07a|A.7 / 11 / P1|撞闪脚本 8 秒，文字在第 2、6 秒出现。脚本返回才开读帧游标，漏掉两段对话|迁 ac2f576|离线关闭 dd91719，`spec11_observer_reads_during_the_hit_and_is_reaped_on_error` 验并行监看与失败回收，游走按进战信号启动|08|
|A07b|A.7 / 11 / P1|脚本第 1 秒结束，文字在第 3、30 秒出现。间隔 27 秒，第二段按 25 秒提前超时|迁 ac2f576|离线关闭 dd91719 改两段各 30 秒，e54af4c 的 `spec11_ordinary_hit_uses_two_timeout_origins` 验第二段 29 秒成功、31 秒超时。首段起算另见 B04|08|
|A08a|A.8 / 12 / P1|387、390、393 关闭托管，自定义脚本出现「去吧／上吧→战斗」，按托管开关选普通判词导致超时|迁 ac2f576|离线关闭 dd91719 按物种选词，e54af4c 的 `custom_starter_task_judges_using_the_applied_calibration_threshold`。页面提示见 B2-08，判定框见 C04d|08|
|A08b|A.8 / 12 / P1|自定义御三家判闪无读数，保护只认托管，可能反查、逃跑或重开而丢现场|迁 ac2f576|离线关闭 dd91719，`spec12_and_20_preserve_unknown_and_hold_capture_only_for_enabled_shiny` 验未知停机。关闭识别的历史结果见 B1-06|08|
|A09|A.9 / 19 / P2|未闪且有更晚候选，反查、逃跑均启用，先捕捉翻页破坏逃跑起点。初修又按旧战斗时钟提前排除晚候选|迁 ac2f576|离线关闭 dd91719、ffb229e，12-09 `8c3d065` 按原表先逃跑再校正，`spec19_and_21_replay_escape_then_relock_or_reverse_in_the_last_battle` 验续锁、耗尽与末场反查|10|
|A10|A.10 / 20 / P2|判到闪光，录像脚本留空，仅保留当前帧停机，漏发默认录像键|迁 ac2f576|离线关闭 dd91719、ffb229e，按新定案用统一开关和内建 Capture 5000 ms，`spec12_and_20_preserve_unknown_and_hold_capture_only_for_enabled_shiny`、`spec20_ignores_the_legacy_record_asset`|08|
|A-TID|A.TID 已有 2 / 13、LOOP / P1|64 眨失败，已配置脚本且尚有下一轮，旧 `captureRetries=0` 直接停机，正值则同画面重抓|迁 7bfcac6|离线关闭 dd91719，`capture_and_solver_failures_follow_round_policy`、`capture_timeout_with_zero_legacy_retries_restarts_counted_round` 验捕获与求解失败均服从轮次策略|01、09|

## B · 12-09 复审五项

以下按[实机复测单](HARDWARE_VALIDATION.md#pad-05)五个连续条目的顺序编号。每行保留当时审查用的版本。五项修复 `e641a7b` 与主线 `e54af4c` 同树。预检后遇 `RUN_BUSY` 的待机决定见 B-LOCK，首校强制至少一只的撤回建议见 B-NPC。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|B01|B PAD-05 `d4b8ab2` / LOCK / P0|撞闪倒计时重开手柄按 L，动作租约已空，手动 A 混入本轮|旧 ≤8c3d065|离线关闭 e54af4c，任务级预留贯穿接管、空档与收尾，`reopening_virtual_pad_during_hunt_countdown_blocks_default_l` 验手动 A 从 1 变 0。录制另见 S07|05|
|B02|B [HUNT-N02](HARDWARE_VALIDATION.md#hunt-n02-config) `ffd369f` / 03 / P0|过场未勾 1 PK NPC，首校仍强制 20 眨，页面无提示。勾选后 NPC 数也须按实际设置|旧 ≤df8e10e|离线关闭 e54af4c，`hunt-spec.test.ts` 验提示与可启动，`transition_correction_waits_for_the_frozen_clock` 验 7 眨线性、20 眨按 0/1/2 只走表|03|
|B03|B [TOOL-N02](HARDWARE_VALIDATION.md#tool-n02-threshold) `81ba071` / 26 / P2|草苗龟自定义，实测 4 秒，按关键词模式把 4.8 写入托管。普通阈值仍 4，遇 4.5 秒误停|回 ffb229e|离线关闭 e54af4c，`wave3-tools.test.ts` 按应用时开关写回，`custom_starter_task_judges_using_the_applied_calibration_threshold` 验普通读 4.8 判未闪|08|
|B04|B [普通判闪](HARDWARE_VALIDATION.md#hunt-first-dialog-timeout) / 11 / P1|脚本 0–20 秒，文字第 35、39 秒。并发监看从启动扣首段预算，第 30 秒已超时|回 dd91719|离线关闭 e54af4c，`spec11_ordinary_hit_uses_two_timeout_origins` 验间隔 4 秒、首段缺失第 50 秒超时、第二段跨脚本结束不重置|08|
|B05|B [眼睛匹配](HARDWARE_VALIDATION.md#seed-match-threshold) `4d5b3e8` / 15 / P1|阈值 0.35 可存，编辑器下限 0.50、部分入口要求大于 0.40，混淆输入范围与闭眼判据|旧 ≤63b5065|离线关闭 e54af4c，`seed_eye_threshold_accepts_the_same_range_in_every_start_path` 验 0、0.01、0.35、0.40、1，逐帧仍严格比较主角 0.01 和小卡比兽 0.40 下界|12|

## B1 · 12-09 首轮实机前审查

审查版本 `35680ba`，与 `3efef73` 同树。[十项操作及复测入口](HARDWARE_VALIDATION.md#pre-hardware-review-2026-12-09)保留 8 项离线缺陷和 2 项原版差异。第 9、10 项在本轮按原版定案，单列实现追踪，不把此前未定案的差异计作玩家报障。对应修复 `5ea1c8d` 与下一轮观察点 `00bd685` 同树。前端回归见[配置页](../frontend/src/pages/hunt-review.test.ts)，实际执行见[网关回放](../crates/core_scenarios/tests/hunt.rs)。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|B1-01|B1.1 / 03 / P1|测种选 `config_cave.json`，编辑 `config_transition.json` 后两槽都变成过场 ID。两入口共用 `hunt.seed` 保存通知|旧 0ccb337|离线关闭 5ea1c8d，`hunt-review.test.ts` 分离 `hunt.transition`，验直接编辑及预检补齐、取消、保存和重开|03|
|B1-02|B1.2 / 03 / P1|未选过场 ID，唯一预设 `config_starter_room.json` 自动显示却不可编辑，启用过场后仍报缺配置|旧 ≤0ccb337|离线关闭 5ea1c8d，`hunt-review.test.ts` 验无、单、多预设及失效 ID，未选显示「请选择」，正预留且有脚本才必需|03|
|B1-03a|B1.3 / 09 / P1|481 固执，配置随包测种、过帧、撞闪，开启同步就额外要求 `sync_switch`、`sync_shiny`，六槽方案被拒|回 dd91719|离线关闭 5ea1c8d，`spec09_both_sync_modes_use_the_bundled_six_slots`、`spec09_switch_commits_only_on_success_and_does_not_leak` 验过帧副本切换，`spec09_only_sync_roamers_override_teleport_slot_for_each_lead` 限 481、488|07|
|B1-03b|B1.3 / 09 / P1|无身高体重筛选也查双表，产生额外换队首动作。与 A03 的漏查方向相反|回 dd91719|离线关闭 5ea1c8d，`spec09_only_body_filters_search_the_other_lead`。已填写但全范围见 B2-04，空槽候选见 S03b|07|
|B1-04a|B1.4 / 05 / P1|最大等待 0、目标 Adv 100，过帧选 `录屏.txt`，只检查可编译，40 眨后实际按 Capture 5000|迁 b2945e8|离线关闭 5ea1c8d，`invalid_selected_advance_is_rejected_before_any_button` 拦截缺 `_目标帧数` 的脚本。声明位置和类型见 S04a/b|04|
|B1-04b|B1.4 / 05 / P1|过帧文件选定后被移走，预检仍按未选的可选项处理，允许启动|迁 b2945e8|离线关闭 5ea1c8d，`selected_advance_requires_a_compiled_target_parameter` 验已选文件可加载且可编译。主动留空规则后改，见 R03、S03a/b|04|
|B1-05|B1.5 / 15 / P1|64×64 画面，16×16 模板配 8×8 框。自动预检没比两边尺寸，先发 ZL 后报错|迁 ≤b2945e8|离线关闭 5ea1c8d，`template_must_fit_in_the_search_region_and_video`、`manual_capture_and_probe_validate_both_template_edges_before_any_input` 验同尺寸及任一边小 1 像素|12|
|B1-06|B1.6 / 12 / P1|普通单次，阈值 0 且无反查，把流程执行完成写为 `notShiny`，无依据显示未出闪|迁 ac2f576|离线关闭 5ea1c8d，`disabled_judgment_records_unknown_with_each_round_policy`、`history_preserves_round_outcome_independently_of_the_stop_code` 分开停机码与判闪结论|08|
|B1-07|B1.7 / 30 / P1|纯按键 `取名.txt` 同目录中未引用的 `.IL` 仅含左花括号。打包遍历所有标签，单个坏 JSON 阻断脚本|迁 ≤3efef73|离线关闭 5ea1c8d，`damaged_labels_only_block_scripts_that_reference_them`、`preflight_and_start_report_only_referenced_corrupt_labels` 只在主文件或导入实际引用时拒绝|09|
|B1-08|B1.8 / 15 / P3|编辑器接受 Time Delay −1 秒，保存才失败，控件下限与后端非负要求不一致|旧 ≤3efef73|离线关闭 5ea1c8d，`seed_delay_only_saves_nonnegative_finite_seconds`、`hunt-review.test.ts` 验负值、零和小数，保留 `timelineNpc=-1`|12|
|B1-09|B1.9 定案 / 31 / P1|达克莱伊 Adv 0，目标 99、Delay 30、`_闪帧=60`，余 9 帧，固定副本比原版多等 52 次|旧 ≤3efef73|离线关闭 5ea1c8d，`spec31_original_final_adjust_and_fixed_wait_boundaries` 验副本改 8、内存 Adv 加 1。补偿和原时钟相位见 S01、X04，未声明等待见 R02|03|
|B1-10|B1.10 定案 / 32 / P1|SP 选择 483，网关固定 BDSP、12345/54321，放行版本独占，部分展示 PID 也与存档不同|旧 e9cba5a|离线关闭 5ea1c8d，`hunt_profile_rejects_exclusive_targets_before_any_input`、`hunt_search_uses_the_trainer_profile_frozen_at_admission` 验档案预检、冻结和搜索。残缺档案另见 G26a/b|07|

## A 补录 · 12-08 规格初稿与候选回归

下表补齐 `96e2938` 的审计编号和当晚 `ffb229e`、`ecf4dd1` 的验收反例。AN 以规格号编号。初稿对应的迁移实现可在 `f0d4113` 核对，`≤` 只给已证实存在问题的上界。现行验收按[规格追踪表](BEHAVIOR_SPEC.md#9-落地追踪总表)。定点分支见[运行器](../crates/bdsp_automation/src/hunt/round.rs)与[回放](../crates/bdsp_automation/src/hunt/tests/round.rs)，时钟边界见[观测与走表](../crates/bdsp_rng/tests/spec03_25_blink.rs)，设备故障见[控制器保护](../crates/bdsp_automation/tests/spec06_video_fault.rs)。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|AN01|A 候选 `c3d1ea8` / 01 / P0|测种脚本前画面已放大但未装 OCR，恢复函数直接返回，跳过缩放检查|迁 ≤ffb229e|离线关闭 ecf4dd1，`zoom_recovery_checks_geometry_without_ocr`、`zoom_recovery_requires_distinct_frames_and_verifies_home` 验独立双帧与退出复验。断流单帧见 AN06c|01|
|AN02a|A HUNT-N01 / 02 / P0|预留 500、剩 501，旧分支直接过场，剩 500 却不过场。比较方向反了|迁 ac2f576|离线关闭 dd91719、ffb229e，`spec02_and_05_split_at_reserve_and_keep_advancing_until_wait` 验先过 1 帧，等于预留才过场|02|
|AN02b|A HUNT-N01 / 02 / P0|预留 0、已选过场脚本，任意正剩余量都触发过场，还要求过场模板|迁 ≤f0d4113|离线关闭 dd91719，`spec02_zero_reserve_does_not_require_a_transition_template` 验禁用过场、仅走普通推进|02|
|AN03a|A HUNT-N02 / 03 / P0|过场后按普通提示和上限校正，真实观测超出该窗口，首次定位失败|迁 ac2f576|离线关闭 dd91719，`spec03_transition_uses_full_first_search_then_the_template_mode` 首校无提示搜 0～1,000,000，再校正沿用过场模板。首校眨数后按 B02 定案|03|
|AN03b|A HUNT-N02 / 03 / P0|20 眨成功后仍线性等待，网关只交接 NPC 和勾选值，白屏等待与两段推进补偿未生效|迁 ac2f576、e9cba5a|离线关闭 01dd053、dd91719，`timeline_agrees_with_archived_counter_at_compensation_and_wild_blinks`、`spec03_and_07_timeline_hit_waits_for_the_actual_event_and_skips_overdue_targets` 验冻结时钟贯穿撞闪|03|
|AN03c|A 第 25 项 / 03 / P0|20 眨观测取自 Adv 130,000，提示 0，前 20,000 帧落空就返回失败|迁 d474933|离线关闭 01dd053、dd91719，`noisy_hint_miss_reuses_observation_in_full_search` 复用同批观测回退至全域，不重复采集|03|
|AN03d|A 第 25 项 / 03 / P0|7 眨上限允许超过百万，观测从 1,001,000 开始，普通求解器仍截到百万|迁 d474933|离线关闭 01dd053、dd91719，`bounded_reidentification_accepts_last_frame_at_and_above_default_limit` 验设定上下限和闭区间末帧|03|
|AN04|A HUNT-N06 / 04 / P0|过场并逃跑回到起点，仍用过场模板校正，已过场标志阻止再次过场|迁 ac2f576|离线关闭 dd91719、ffb229e，`spec04_escape_restores_tracking_and_normal_template_before_second_transition` 验复位后切回普通模板和线性时钟|04|
|AN05a|A HUNT-N03 / 05 / P0|最大等待 300，首段过帧并校正后仍剩 650。已过帧标志禁止第二段，远目标提前放弃|迁 ac2f576|离线关闭 dd91719，`spec02_and_05_split_at_reserve_and_keep_advancing_until_wait` 验 650、510、301 继续推进，300 等待|04|
|AN05b|A HUNT-N03 / 05 / P0|出洞后再过帧，脚本的 `$地下过帧` 仍取原文件值，沿用洞内动作|迁 ≤f0d4113|离线关闭 dd91719，`spec05_advance_clears_legacy_underground_variable_for_each_post_transition_segment` 验每段执行副本置 0|04|
|AN05c|A HUNT-N03 / 05 / P0|出洞后需推进 1,001，重测阈值 1,000，旧分支在不同画面用起点模板重测|旧 ≤f0d4113|离线关闭 dd91719，`spec02_and_05_split_at_reserve_and_keep_advancing_until_wait` 验直接重开。普通阈值见 G09b，等待内换队首见 X05|04|
|AN06a|A HUNT-N04、TID-N06 / 06 / P0|倒计时中采集源报告硬故障但未换代，门禁只查代数与手柄，仍可能发游戏键，故障原因丢失|迁 ≤f0d4113|离线关闭 01dd053、dd91719、ffb229e，`source_lost_during_wait_blocks_the_next_game_button`、`video_fault_parks_controller_and_notifies_during_preparation_and_wait` 验阻键、归中、HOME 和通知|05|
|AN06b|A 候选 `c3d1ea8` / 06 / P0|实时源已有首帧，此后一直无帧。按暂时缺帧处理，6.1 秒后倒计时仍可继续|旧 ≤ffb229e|离线关闭 ecf4dd1，`running_frame_fault_has_an_inclusive_five_second_boundary` 验满 5 秒封住本代，`starter_countdown_blocks_buttons_after_sustained_video_outage`、`tid_countdown_blocks_naming_after_sustained_video_outage` 验零游戏输入|05|
|AN06c|A 候选 `8ced7c4` / 06 / P0|断流仅剩一帧黑边亮框，单帧几何误认放大，无 OCR 确认也可能额外双 HOME|回 ecf4dd1|离线关闭 6a16251，`sustained_no_frames_without_ocr_confirmation_sends_one_home`、`sustained_no_frames_with_ocr_confirmation_sends_three_homes`，只认末帧 OCR 确认|05|
|AN07a|A HUNT-N05 / 07 / P0|同 Seed 有两个可达目标，准备期间错过第一帧，旧分支直接放弃整轮|迁 ac2f576|离线关闭 dd91719，b6d7d3e 的 `spec07_missed_first_input_advances_within_the_same_window`、`spec07_trigger_boundaries_and_repeated_misses_use_one_batch` 验等于可发、迟到顺延、整批耗尽|03|
|AN07b|A 候选 `8ced7c4` / 07、17、21 / P0|扫描 150 万帧期间又推进 3 帧，早期区块的旧时钟仍用于选优及熔断计数，锁到了已过期行|旧 ≤ecf4dd1|离线关闭 6a16251、b6d7d3e，`spec07_run_locks_a_live_target_after_scanning_1_500_000_frames`、`spec07_and_17_search_results_follow_the_clock_at_the_end_of_the_window` 按扫完时刻复核|03、10|
|AN08|A STARTER-N01 / 08 / P0|Adv 1、目标 239，整数余量看似有 19 拍，测量时首拍已消耗，实际不足 19.190 秒|迁 ac2f576|离线关闭 01dd053、dd91719，`nineteenth_tick_is_late_from_starter_adv_one` 拒 239、收 241，严格大于准备余量。奇偶交接见 A02，微秒边界见 X01|06|
|AN18a|A SEED-N02 / 18 / P2|手动或试测第 10 眨，租约获取失败被转为空值，写入失败事件也未显示|迁 3a51ca7|离线关闭 01dd053、dd91719、ffb229e，`keepalive_lease_and_write_errors_are_visible_in_manual_and_probe` 验占用及真实写入错误可见|03、12|
|AN18b|A 候选 `c3d1ea8` / 18 / P2|自动 TID 第 10 眨 L 写失败并换代，只剩设备丢失，遮住具体眨次和底层错误|旧 ≤ffb229e|离线关闭 ecf4dd1，`tenth_blink_write_failure_is_reported_before_device_loss`、`every_scheduled_tid_keepalive_reports_failure_and_final_blink_sends_no_keepalive` 验 10～60 眨与末眨|09|
|AN21|A 候选 `c3d1ea8` / 17、21 / P0|前 20 万行都不可达，尾部仍有匹配，展示上限截掉搜索和计数，误判空轮|旧 ≤ffb229e|离线关闭 ecf4dd1、6a16251，`spec21_reaches_unfiltered_candidates_at_the_end_of_a_large_window`、`spec21_and_17_count_the_inclusive_large_window_before_applying_the_table_limit` 验尾行可锁且不误熔断|02、10|
|AN22|A TID-N02 / 22 / P2|界面输入 1,000,000 帧，预检将搜索范围硬编码为最多 999,999 帧，拒绝有效设置|迁 b2945e8|离线关闭 dd91719、ffb229e，`range_bounds_and_large_scan_reach_final_candidate` 验 10 亿帧上限及末候选。多目标池本身沿用原规则|09|
|AN23|A TID-N03 / 23 / P2|小卡比兽第 64 次闭眼后不再来帧。继续等睁眼导致求解延迟或超时|迁 ≤f0d4113|离线关闭 01dd053，`munchlax_64_stops_on_the_last_closed_frame_and_hands_off_adv_zero` 验末次闭眼即封存。主角双眨见 G19a/b|09|

### 试测、通知、OCR 和录制

同批入口回归见[网关试测和校准](../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)、[QQ 本地回环](../crates/bdsp_core_gateway/tests/spec16_qq_binding.rs)、[双页 OCR](../crates/bdsp_actions/tests/spec27_ocr_panels.rs)、[录制交接](../crates/bdsp_core_gateway/tests/spec29_recording.rs)与[脚本导出](../crates/ecs_runtime/tests/script.rs)。回环不能证明真实私聊、群聊已收到通知。

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|AN15a|A PROBE-N01 / 15 / P1|编辑 NPC 或过场参数后未保存即试测，入口可读草稿，正式采集却读已保存配置，结果不能复用|迁 3a51ca7|离线关闭 dd91719、ffb229e，`probe_rejects_missing_config_or_unsaved_changes_before_looking_for_video`、`transition_probe_uses_the_saved_correction_mode_and_advanced_settings` 验保存提示及实际试测参数|12|
|AN15b|A PROBE-N02 / 15 / P1|试测或自动流程求解成功后返回 Seed 工具，缺少各入口共享的最近成功结果，仍见旧值|旧 ≤f0d4113|离线关闭 dd91719、ffb229e，`probe_and_manual_seed_capture_share_recent_success_and_use_saved_parameters`、`capture-spec.test.ts` 验事件、快照和手动锚点相互独立|12|
|AN16a|A TOOL-N01 / 16 / P1|凭据已验证，点私聊或群聊绑定，网关固定返回失败，没有监听回传|迁 e9cba5a|离线关闭 01dd053、dd91719、ffb229e，`matched_code_auto_saves_once_and_refreshes_all_recipients`、`cancellation_rejects_stale_bindings_on_each_transition` 验六位码、换码、取消及保存|11|
|AN16b|A TOOL-N01 / 16 / P1|加载带 `user_openid`、`group_openid` 的旧配置，序列化只认驼峰键，已绑定收件方显示为空|迁 e9cba5a|离线关闭 01dd053、dd91719，`legacy_recipient_fields_survive_loading` 兼容旧键并保留额外群|11|
|AN25|A SEED-N03 / 25 / P2|手动测种或 7 眨校正后已过 1.017 秒，线性走表沿用观测量化周期，比自动走表提前推进|迁 ≤f0d4113|离线关闭 01dd053、dd91719，`linear_ticks_use_tracking_period_at_every_npc_stride` 验首拍及第 1,000 拍按 1.018 秒，Timeline 另计|12|
|AN26|A TOOL-N02 / 26 / P2|判闪校准测得 4 秒，仅返回间隔，缺建议阈值和应用入口，打开页面也未按物种选默认判词|迁 ≤f0d4113|离线关闭 dd91719、ffb229e，`calibration_suggests_one_point_two_times_the_measured_interval_in_either_mode`、`wave3-tools.test.ts` 验 4.8 秒、手动反选、确认写回。错写模式见 B03|08|
|AN27a|A TOOL-N03 / 27 / P2|反查后立即读笔记，翻页按住和等待自动为 100/100 ms、手动为 100/250 ms，可能读到切页动画|迁 ac2f576、3a51ca7|离线关闭 01dd053、dd91719，`standard_lease_timing_rejects_frames_taken_before_each_deadline` 验笔记稳定 1 秒，右键 200 ms、松开后再等 2 秒取新帧|12|
|AN27b|A TOOL-N03 / 27 / P2|笔记地点换行，个性文字移出框，局部读取失败时无全图补缺|迁 ≤f0d4113|离线关闭 01dd053、dd91719，`note_crop_missing_characteristic_uses_full_frame_without_overwriting_nature`、`partial_notes_skip_unconfigured_fields_and_reject_ambiguous_fallback` 仅补唯一命中|12|
|AN27c|A 自动反查 / 27 / P1|能力六项都读到合法数字却查无匹配。原扩框循环在数字读全时就返回，错误读数没有复查机会|迁 1eb5eee、ac2f576|离线关闭 01dd053、dd91719，`spec27_reverse_rechecks_all_three_crops_when_valid_digits_match_nothing`、`retries_ocr_and_reverse_lookup_in_one_bounded_loop` 验间隔 0.5 秒取新帧，按 0%、+12%、+24% 重查|10、12|
|AN27d|A TOOL-N03 / 27 / P2|只存性格或 HP 框点「测试全部」，旧入口遍历八框、总要求手柄，不能只测所选项|迁 3a51ca7|离线关闭 01dd053、dd91719、ffb229e，`partial_stats_test_every_subset_without_requiring_six_boxes`、`test_all_with_only_hp_waits_for_the_stable_stats_and_expands_the_box`。只测笔记不翻页|12|
|AN29a|A ECS-N01 / 29 / P1|短按后立刻暂停或停止，串口已经写出，观察线程尚未消费就结算录制，导出缺失这次操作|迁 3a51ca7|离线关闭 dd91719，`pause_or_stop_keeps_the_press_already_in_the_serial_driver` 验在途按下与边沿排空|13|
|AN29b|A ECS-N01 / 29 / P1|按住 A 直接停止，结算只生成文本，没有立即释放 Switch 上的按键|迁 3a51ca7|离线关闭 01dd053、dd91719，`recording_finish_releases_every_held_control`、`ending_recording_preserves_written_edges_and_trims_idle_waits` 验导出 UP 与实际归中。自动接管例外见 S07|13|
|AN30|A ECS-N02 / 30 / P3|开录后空等，松手后再空等，导出带首尾 WAIT，空录也产生等待|迁 fba0a2e|离线关闭 01dd053，`recording_idle_does_not_change_exports`、`empty_recording_has_no_wait` 验裁剪空闲，动作间及实际按住时间保留|13|

### 原有正确行为、规则变更及范围决定

以下不另计缺陷。编号沿用 12-08 初稿 `96e2938`，执行时按最新 SPEC。

- `HUNT-N07`（21）在初稿保留校正后相对搜索。12-09 `8c3d065` 改为同 Seed、同条件复用 `[0, N]` 绝对范围，校正只更新当前帧与时钟。`spec21_correction_entry_keeps_the_seed_bounds_when_candidates_are_past` 验校正起点越界不会扩窗，显示截断和旧时钟锁定见 AN21、AN07b。
- `TID-已有#1`（01）、`TID-N01`（14）分别保留首轮脚本前检查放大、第 64 眨测量点作 Adv 0。`TID-N02`（22）的目标池仍先排除负触发帧再选最早可达目标，见 `earliest_pool_match_must_have_nonnegative_trigger`。范围缺口见 AN22。
- `TID-N04-WINDOW`、`TID-N04`（24）按定案取消屏幕 OCR 核对和反查延迟，`dd91719`、`ffb229e` 后由玩家读卡片。`default_naming_keeps_the_scene_without_ocr`、`tid_ignores_legacy_ocr_fields_and_other_desktop_configs_roundtrip` 验停在现场及兼容旧配置。
- `SEED-N01`（25）保留手动默认 0～1,000,000 和 20 眨 Timeline，见 `twenty_blink_correction_searches_through_one_million_and_starts_timeline`。`TOOL-N04`（28）保留独立 ID 表简洁布局，见 `wave3-tools.test.ts`。`SEED-N02` 的手动保活和告警分别见 G13、AN18a。
- `ECS-AMIIBO`（30）由 `01dd053` 退役，`removed_amiibo_command_reports_unsupported_at_source` 验原行提示。`ECS-N03`、`INPUT-N01` 对应的独立参数表单与页内虚拟按钮暂缓，保留全文编辑和既有控制入口。
