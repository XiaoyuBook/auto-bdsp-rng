# 防御性模式：配置持久化

玩家的配置、预设、OCR 区域和 Delay 样本只在 `crates/bdsp_config_store/` 里经 `atomic` 模块原子替换。网关和前端决定什么时候写、写什么。这一领域的事故几乎都是“某个入口在原件或请求无效时仍然写了盘”，或“写回时丢了未操作的内容”。路由见 [README](README.md)。

## CFG.1：写盘前用同一读取函数复核磁盘原件

**适用**：新增或修改写 `automation/`、`ocr/` 下任何文件的入口；在准备与提交之间加入可能阻塞的步骤（接管设备、估算、等待工作线程）；给配置读取加缓存。
**防止**：`X07`、`X50a`、`X50b`、`X50c`、`X57a`、`X57b`、`C02d`、`X87`
**评审时问**：
- 写入前是否调用了该文件的读取函数（如 `saved_tid`、`saved_hunt`、`static_presets`），而不是只校验请求或页面缓存的草稿？
- 读取是否按原始字节检查各层字段重名（`read_with_keys`），而不是先转成 `Value` 或映射再检查？
- 准备与提交之间有阻塞步骤时，提交时是否再读一次原件？`PendingTid::commit`、`PendingHunt::commit` 是现成写法。
- 复核走缓存时，缓存键能否被备份工具还原的修改时间骗过？Delay 样本库的戳记包含文件系统变更时间。
- 原件无效时，是否每个入口都拒绝、提示“先备份原文件后重新配置”，且原件一个字节都不改？

复核确认的是“原件仍然有效”，不是“原件没有变”。同一数据目录只允许一个宿主写入，由数据目录锁保证。

**验证**：对每个写入口，把原件改成残缺 JSON、重复键、位置数组或错误类型，断言请求失败且原件逐字节不变。有阻塞步骤的，在准备之后、提交之前改坏原件。
**依据**：R.2、R.3、`SPEC-9C`、`SPEC-22`
**现有回归**：[`corrupt_tid_file_blocks_cached_drafts_but_readable_legacy_files_still_work`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`prepared_tid_preserves_damage_during_takeover`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`prepared_hunt_and_starter_configs_preserve_damage_during_takeover`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`append_checked_revalidates_changed_original_before_commit`](../../crates/bdsp_config_store/src/delay_store.rs)、[`restored_write_time_cannot_hide_replaced_sample_library`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`settings_saves_merge_by_field_and_never_overwrite_a_broken_original`](../../crates/bdsp_core_gateway/tests/frlg.rs)

## CFG.2：所有可失败步骤成功之后才写盘，且只写一次

**适用**：保存、启动、校准、反查等会落盘的流程；改前端按钮的请求顺序；在流程中加入新的可失败步骤。
**防止**：`S02`、`C04a`、`C02b`、`C03e`、`X86`
**评审时问**：
- 前端点击启动时是否只发一次启动请求，而不是先保存再启动？
- 网关是否在设备预留、接管、工作线程准入、取消和设备换代检查全部通过之后才调用 `commit`？
- 追加样本、写配置这类副作用，是否排在估算、校验等可失败步骤之后？
- 系统拒绝原子替换时，内存中的缓存是否也保持旧值？

**验证**：在每个可失败步骤注入失败（设备被占用、接管取消、换代、拒建线程、拒写、配置损坏），断言原件逐字节不变、样本数不变、没有发出游戏键。成功路径断言只提交一次。
**依据**：R.3、R.5、`SPEC-9C`、`SPEC-22`、`SPEC-LOCK`
**现有回归**：[`tid_start_commits_only_after_takeover_and_worker_admission`](../../crates/core_scenarios/tests/tid.rs)、[`corrupt_config_during_reverse_does_not_append_a_failed_round`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`denied_atomic_replace_preserves_cached_and_persisted_values`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`log_settings_commit_only_after_session_flush`](../../crates/bdsp_core_gateway/src/data/logs.rs)、[tid-start.test.ts](../../frontend/src/pages/tid-start.test.ts)、[hunt-review.test.ts](../../frontend/src/pages/hunt-review.test.ts)

## CFG.3：配置按名解析；已有配置时，缺失、`null`、位置数组和重复键不能变成默认值覆盖原件

**适用**：增删配置字段或 IPC 请求字段；给结构体加 `#[serde(default)]`、枚举或嵌套对象；读取旧版本文件的兼容分支。
**防止**：`D01`、`G26a`、`X52b`、`X52c`、`X57d`、`X57e`、`X61c`、`X61d`、`X61f`
**评审时问**：
- 嵌套对象是否经 `named_object` 读取，拒绝按字段顺序解码的数组？
- 枚举选项是否经 `enum_name` 只读字符串，`{"script":null}` 不会被当成一个选择？
- 新字段属于哪一类：已有配置时必填（缺失即拒绝）、可选（旧客户端可省略，沿用已保存值），还是只在首次建档时取默认值？分类是否与[后端契约](../../frontend/BACKEND_CONTRACT.md)一致？
- 已有配置时，必填字段缺失或类型错误是否拒绝，而不是补默认值后覆盖玩家设置？
- 旧文件缺字段时，补出的默认值是否只用于显示和兼容，不会当成玩家选择去判闪或启动（如缺 SID 的档案）？
- 请求本身残缺时，错误是否提示重新读取页面，而不是让玩家备份原件？

显式的空值是玩家的选择，不算缺失：TID 的 `targets: []`、`scripts: {}` 可以保存。

**验证**：已有配置时，对每个必填字段穷举“缺失、`null`、位置数组、重名、类型错误”，断言保存、预检、启动都拒绝且原件不变；可选字段缺省时断言沿用已保存值；首次建档断言取默认值。旧文件兼容用真实旧版样本断言仍可读取。
**依据**：R.2、`SPEC-9C`、`SPEC-22`、`SPEC-32`
**现有回归**：[`empty_or_truncated_full_requests_cannot_reset_saved_player_settings`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`tid_drafts_cannot_reset_saved_targets_or_scripts`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`named_seed_settings_and_ocr_boxes_reject_positional_payloads`](../../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)、[`spec32_persisted_partial_profiles_never_use_default_ids`](../../crates/bdsp_config_store/tests/migration.rs)、[`invalid_documents_cannot_be_hidden_or_replaced_by_any_entry`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)

## CFG.4：写回保留未操作的内容

**适用**：编辑预设、Delay 策略或配置中的一项，再整份写回的代码；把接口类型改为直接序列化到磁盘。
**防止**：`C02g`、`X65c`
**评审时问**：
- 未被本次操作改到的条目，写回的是读到的原始对象，还是接口投影？
- 承载磁盘内容的结构体是否有 `#[serde(flatten)] extra` 字段，保留新版本或旧版本的未知字段？
- 以名称为唯一键删除或覆盖时，读取阶段是否已拒绝重名？

**验证**：原件中放入未知的顶层、嵌套和条目级字段，编辑另一项后重读，断言这些字段原样保留。
**依据**：R.2、`SPEC-9C`、`SPEC-21`
**现有回归**：[`unrelated_edits_preserve_nested_extensions`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`spec9c_editing_one_preset_preserves_other_raw_filters`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`settings_saves_merge_by_field_and_never_overwrite_a_broken_original`](../../crates/bdsp_core_gateway/tests/frlg.rs)

## CFG.5：预检、保存和启动共有的草稿校验结论一致

**适用**：新增或修改配置校验（Delay 可达性、阈值范围、字段格式）；新增一种更新请求（如批量 Delay 更新）；改启动专属的业务预检。
**防止**：`C03c`、`D03`、`X06`、`AN15a`
**评审时问**：
- 新校验属于哪一类：草稿本身是否合法（格式、范围、可达性），还是只有启动才需要的业务预检（目标池非空、设备与模板就绪）？
- 草稿校验是否放在预检、保存、启动共用的函数里，而不是只加在其中一个入口？
- 启动专属的预检是否没有误加到保存上，让玩家无法保存未完成的草稿？
- 批量更新时，校验是否覆盖本次提交的每个槽，而不只是当前选中的槽？
- 试测等辅助入口读取的是即将正式使用的已保存配置吗？有未保存改动时是否提示先保存？
- 同一请求里新旧两种更新格式同时出现时，是否只有一种生效，且三个入口一致？

**验证**：对同一组草稿校验的合法和非法输入，依次调用 `preflight`、`saveConfig`、`start`，断言三者结论一致，非法输入同时断言原件不变。对启动专属预检，断言保存成功而启动拒绝（如 TID 空目标池）。
**依据**：R.3、`SPEC-08`、`SPEC-09`、`SPEC-15`、`SPEC-22`
**现有回归**：[`preflight_save_and_start_reject_the_same_explicit_delay_updates`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`fixed_and_measured_delays_use_the_actual_200_frame_window`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`modern_delay_lists_supersede_legacy_starter_updates_in_all_requests`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)、[`probe_rejects_missing_config_or_unsaved_changes_before_looking_for_video`](../../crates/bdsp_core_gateway/tests/spec_ocr_seed.rs)、[`tid_drafts_cannot_reset_saved_targets_or_scripts`](../../crates/bdsp_core_gateway/tests/hunt_transactions.rs)
