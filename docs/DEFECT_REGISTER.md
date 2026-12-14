# Rust 迁移后缺陷登记

按可独立复现的行为编号。重复发现沿用同一行，重开时保留旧修复。日期均为 2026 年，取能查到的最早报告或失败版本。未记录玩家构建时用「未知」，不把审查版本当成玩家构建。条款数字指 [SPEC](BEHAVIOR_SPEC.md)，HW 数字指[实机操作单](HARDWARE_VALIDATION.md#behavior-hardware-checklist)。原版为 `archive/pyside6@5d926c9`，与规格引用的 `4aeb226` 同树。

「迁」为迁移漏项，「旧」为既有实现缺陷，「回」为后续改动引入的回归，「测」为测试或验收工具问题。引入列只记有代码证据的版本，`≤` 表示至迟已存在。P0 为现场保护或核心结果错误，P1 为主要流程错误或数据损失，P2 为有替代路径的错误或明显延迟，P3 为操作不便。**离线关闭**须有实现与对应回归，硬件列独立结算。`待验` 表示历史修复已有证据、仍需在当前候选核对。`—` 表示无对应修复或不需设备。

## 来源与版本

|代号|首次记录、观察点与原证据|
|---|---|
|H|[实机记录](HARDWARE_VALIDATION.md)，玩家反馈与开发回放分别采信|
|A|12-08 [原版对照](AUTOMATION_PARITY_AUDIT.md) `0137bcb` → `f0d4113`，同期 [SPEC 追踪表](BEHAVIOR_SPEC.md#9-落地追踪总表)|
|B|12-09 [对照与复审](thread://01a259ce-1909-73b2-9c7e-c09c0105e87a?hostId=local) `d4b8ab2` → `8c3d065`。B1 为本机 `PRE_HARDWARE_REVIEW_2026-12-09.md`，`35680ba` → `3efef73`。B2 为本机 `PRE_HARDWARE_REVIEW_00bd685.md`，`00bd685` → `5ea1c8d`|
|C|12-13 [第三轮](ROUND3_VALIDATION.md) `ea9dec8` → `d722c15`，候选 `d22f23e` → `7fe9db4`|
|D|12-14 [第四轮](ROUND4_VALIDATION.md) `ae7eab6` → `eb4f763`，候选 `934e672` → `31408f2`|
|R|12-14 [六项审查及用户批注](thread://01a2730a-25ca-7592-bd48-985370ef016e?hostId=local) `ee05869` → `3500c62`，结案 `2ae4166` → `82905a3`|
|S|12-14 [八项审查](thread://01a2738b-dca2-7f53-a9bc-98ad1732b56d?hostId=local) `82905a3`，另见[历史追溯及纠正](thread://01a2739f-19e6-73a3-9025-900b8cc22bce?hostId=local)。X 为本次专项，起点同 S|

核对区间 `03b4a8b^..82905a3` 共 173 个提交，`ffb229e..82905a3` 共 69 个。`5ea1c8d..82905a3` 的 57 个提交没有消除 B2 的 1、2、3、5、6。下表保留其最小输入，换机器后也能复测。B2 的 4、7、8 分别登记，避免误把预览差异全部关闭。

## 未闭环反例与本次复核

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|S01|B2.1 = S.1 / 03、31 / P1|达克莱伊 295−0−60，20 眨到 217，首补 5。把 222+1 换成带补偿的新锚点，复核成 228，漏发 HOME|回 5ea1c8d|离线关闭 2b5fdbf，`spec31_darkrai_adjusts_once_on_the_measured_timeline` 实际首 HOME 在 12/17 秒，随后 +140 ms HOME、36 次 A、归中|03|
|S02|S.2 / 22、LOCK / P1|TID `[123456]` 改 `[456789]`，接管失败。页面先保存，网关又在准备前写盘|旧 4634ebb、e9cba5a|离线关闭 2821d53，`tid_start_commits_only_after_takeover_and_worker_admission` 逐字节验接管、取消、换代、拒建线程、拒写及成功，`tid-start.test.ts` 检查单次提交|09|
|S03a|S.3 / 02、05 / P1|上限及最大等待 60，过场预留 10，空槽，锁 59 后才发现需要过帧。普通等待修复漏过场|旧 ≤5ea1c8d|离线关闭 bfc9165，`spec02_empty_slot_covers_wait_and_the_transition_boundary_before_any_input`、`spec02_next_delay_is_checked_before_restarting_with_an_empty_slot`|02、04|
|S03b|B2.3 = S.3 / 09、17、21 / P1|491、noSync、固执、冷静、身高 0–254、250/500，空槽。不可换队首的同步 0 抢占当前表 2|回 5ea1c8d|离线关闭 bfc9165，`spec09_empty_slot_preserves_the_executable_candidate_in_the_current_table` 锁 2、按 A、完成|07|
|S04a|B2.2 = S.4 / 05 / P1|神奥图鉴首行局部变量令编辑器参数扫描提前结束，误拒第二行整数声明|回 5ea1c8d|开放，三份随包脚本都要验证实际执行|04|
|S04b|B2.5 = S.4 / 05 / P1|`_目标帧数 = "100"` 仅校验名称，40 眨后才报类型不符|旧 ≤5ea1c8d|开放，非法声明须零输入|04|
|S05|S.5 / 03、06、07、21 / P2|等待窗口内密集可达性逐行从同一锚点正反模拟，停止及锁定滞后|旧 dd91719，全表 b6d7d3e|开放，Release 比较 4096/8192/16384|03、05|
|S06|S.6 / 26、27、9C / P2|7.5 秒、reverse.txt，跳转 OCR 再返回，卸载丢失本地表单及未保存标记|旧 ≤5ea1c8d|离线关闭 b9e8d75，`verify-hunt-draft.mjs` 编辑性格框后返回、同值校准、另存策略及放弃，`hunt-review.test.ts` 覆盖迟到回执|08、12|
|S07|S.7 / LOCK、29 / P2|预留中无动作租约，录制只检查租约，能开始却无法归中停止|回 e54af4c 漏接预留门禁|离线关闭，`automation_reservation_blocks_recording_even_in_action_gaps`、`ending_recording_during_automation_handoff_keeps_edges_without_second_neutral` 与三任务回放|05、13|
|S08|B2.6 = S.8 / 03、19 / P3|高级区折叠，过场或逃跑脚本失效，补齐未展开或未传打开动作|旧 ≤5ea1c8d|离线关闭 a044d84，`hunt-review.test.ts` 折叠双入口与 `verify-hunt-script-fixes.mjs` 实测取消、重复、选择、保存|04|
|B2-04|B2.4 / 09 / P2|显式 0–255 按字段存在启用双表，错误要求切换开关|回 5ea1c8d|待验 0c4774b `spec09_full_size_range_never_enables_body_filter_or_lead_switch`|07|
|B2-07|B2.7 / 05、19 / P2|预览与生产对过帧空槽、录像、缺文件或逃跑空槽给出不同准入|旧 ≤5ea1c8d|部分 52688f6、82905a3，复核四组|—|
|B2-08|B2.8 / 12、26 / P2|草苗龟自定义显示普通判词，界面误按托管开关选词|旧 ≤5ea1c8d|待验 62d3d17 `hunt-review.test.ts` 物种提示|08|
|X01|X / 08 / 待核|御三家托管生产入口与归档、黄金时钟的关菜单 RNG 消耗疑似不同|待查|待复现，核对 401/40 及实际选球报文|06|
|X05|X / 03、05、09 / P1|过场后需换队首，剩 301、最大等待 500、重测阈值 300。等待决定被改为过帧，绕过重开，错用起点模板|回 ≤5ea1c8d|离线关闭 bfc9165，`spec05_post_transition_switch_never_recaptures_with_the_original_template` 比较 299–301、499–501 和普通等待|04、07|
|X04|X / 03、07、31 / P1|无补偿，准备跨越 1016→1017 ms，重建锚点丢失相位，迟到仍按 HOME|回 5ea1c8d|离线关闭，2b5fdbf 与 S01 同修，`spec31_prepare_keeps_the_original_event_phase_and_one_compensation` 覆盖 48 种时钟组合与顺延锚点|03|

## 上轮六项和撤回决定

|编号|来源 / SPEC / 级别|最小输入及根因|引入|状态、修复和回归|HW|
|---|---|---|---|---|---|
|R01|R.1 / 03、10 / P2|20 眨失败后原地 40 眨成功，旧校正标志遮住线性时钟。玩家指出实际很难测成|旧 ≤3500c62|待验 82905a3 `noisy_correction_is_required_again_after_successful_rescue`|04|
|R03|R.3 / 05 / P1|上限 60、等待 50，空槽放行远目标。按批注要求等待覆盖上限|旧 ≤3500c62|待验 82905a3 `missing_advance_requires_wait_covering_the_whole_search`，特殊分支见 S03a/b|04|
|R04|R.4 / 22 / P1|已有 TID 后提交空对象，反序列化补默认覆盖目标池|旧 e9cba5a|待验 82905a3 `tid_drafts_cannot_reset_saved_targets_or_scripts`，完整请求另见 S02|09|
|R05|R.5 / 9C / P1|磁盘 correction 仅 maxAdv，无关 Delay 编辑把缺项永久补成默认|旧 ≤3500c62|待验 82905a3 `partial_disk_correction_blocks_even_an_unrelated_delay_edit`|12|
|R06|R.6 / 09 / P2|首轮摘要前 387、390 同模式广播共用一个估算，丢 387 的新值|旧 ≤3500c62|待验 82905a3 `hunt-review.test.ts` 首轮乱序|07|

以下决定不计入缺陷总数。

- **R02**（R.2，原报 P1）已撤回。已有可达候选后末段只剩 2、3 帧，未声明 `_闪帧` 可等待，声明 60 则顺延。SPEC-17 只统计搜索阶段无可达候选，见 `82905a3` 的 `spec31_original_final_adjust_and_fixed_wait_boundaries`。
- **B-LOCK**（12-09 `e641a7b`，原报 P2）已撤回。预检后收回手柄，即使 `RUN_BUSY` 也保持待机，按玩家决定 `3efef73` 和 SPEC-LOCK 验收。
- **B-NPC** 首校强制至少一只的建议未采用。用户要求提示后始终用实际配置，填 0 就用 0。眼睛阈值按 Project_Xs 接受闭区间，逐帧比较仍为开区间。TID 首轮脚本前检查缩放、64 眨测量点起算、手动校正默认范围、独立 ID 表简洁布局均按已确认主线行为保留。
