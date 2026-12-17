# BDSP RNG 纯计算库

工作区入口在 `crates/`。本库只处理确定性的随机数、采集分数、单调时钟和候选数据，无工作区路径依赖。

```powershell
Set-Location crates
cargo test -p bdsp_rng --all-features
cargo clippy -p bdsp_rng --all-features -- -D warnings
```

## 调用约定

- `BlinkTracker` 接收 `(timestamp_sec, match_score)`，调用方负责帧去重。手动/试测保留首眨。自动定点和 TID 入口可配置丢弃开始后最多 1 秒内的首眨。主角最后一眨计入进度后，等待从首次闭眼起超过 0.7 秒再提交分类，两次闭眼之间短暂睁眼仍可识别为双眨。重复 ROI 可通过 `finish_player_window` 推进结束时钟。`offset_time` 始终取末眨的首次闭眼时刻。
- `recover_player_seed` 定位在末次主角眨眼对应调用之前。`recover_munchlax_seed` 定位在末次间隔完成之后。普通校正的结果保留原 Seed 和匹配 Adv，噪声校正遵守归档窗口长度与最少跳步规则。`AdvAnchor` 使用测量时刻。跟踪采用 1.018 秒，Timeline 采用 1.017 秒并可插入独立宝可梦眨眼。手动测种把新状态作为 Adv 0，校正则使用匹配后的状态和匹配 Adv。
- `species::filter_characteristic_ids` 解析 PokeFinder 原始个性编号，速度为 15–19。编号为空才使用名称，兼容前端的八种旧译名。未知的生效编号或名称返回错误。
- `ScanRange.extra_adv` 的首尾都纳入生成。归档 ID 示例的 `max_advances` 为排他帧数，换算为本接口时减一。`offset` 仅影响 RNG。筛选与取消在生成期间执行，候选按 Adv 排序。`StaticRow.matched_groups` 与 `matching_groups` 使用内联小容器 `MatchedGroups`（不超过 4 组时不分配堆内存，超出后自动转为堆上存储）；只需要帧键时可调用 `generate_static_keys` 跳过完整行构造与未用到的抽取/能力值计算；手动查询可通过 `generate_static_prefiltered` 与 `StaticPrefilter` 在早期按闪光类别和精确 PID 预筛。`reverse_lookup` 使用指定的等级、努力值和面板，并按版本展开玫瑰公园同组。
- `generate_ids` 支持精确筛选，返回含前导零的六位展示文本。自动取名用 `generate_numeric_ids` 获取全量数值行，两个入口共用原始 ID 为零时的帧内重抽规则。
- 性格与个性使用从零开始的索引。面板、种族值和 IV 数组均按 HP / 攻击 / 防御 / 特攻 / 特防 / 速度。个性词条按游戏的 HP / 攻击 / 防御 / 速度 / 特攻 / 特防 扫描顺序编号。
- Delay 的候选为非负整数帧，同轮重复候选先去重。加权模式把每轮权重均分给候选，使用有理数保留同权判断和半帧舍入。
- `estimate_borrowed` 接受从旧到新的排除标记和 `u32` 或 `u64` 候选切片。Fixed 不读样本，Last 从末尾找唯一候选，其余策略只收集有效窗口。`bdsp_automation::delay` 将同物种 `legacy_baselines` 接在当前模式样本之前。分页从最新轮开始使用 `DelayWindow` 分类，跳过前页时仍扣除其中有效的轮次。

## 参考与验证

- [Project_Xs_CHN b6cfaaeca](https://github.com/HaKu76/Project_Xs_CHN/tree/b6cfaaeca8aa6a95e2f07ccaef606e301fa8ad7a) 提供眨眼规则和小卡比兽安全区间。Rust 的 GF(2) 消元以 `u128` 保存系数，同时验证最终秩和真实观测。许可见同目录的 `LICENSE.Project_Xs.txt`。
- [PokéFinder 4.3.2](https://github.com/Admiral-Fish/PokeFinder/tree/2d5c6afed9240f2bdb98634b5b8b1fab352aefa5) 提供 BDSP 生成规则及 `Core/Resources/Personal/Gen8/personal_bdsp.bin`。冻结的二进制数据 SHA-256 为 `4e5cbcb1fbe7ffe559ead6555dc02878e0d9b8700ce185998b381cfbb4db7ec3`。`species_data.rs` 和[共享的性格与个性词表](../filter_names.rs)按原始顺序从[共享数据目录](../../data/pokefinder/)中的 `pokefinder-bdsp.json` 和 `iv-species-bdsp.json` 提取预设、词条和物种名。PokéFinder 数据版权为 © 2017–2024 Admiral_Fish、bumba 和 EzPzStreamz，许可见同目录的 `LICENSE.PokeFinder.txt`。
- [Rayon 1.12.0](https://docs.rs/rayon/1.12.0/) 扫描 4096 帧的连续分块。[num-rational 0.4.2](https://docs.rs/num-rational/0.4.2/) 和 [num-bigint 0.4.8](https://docs.rs/num-bigint/0.4.8/) 用于精确重现归档 Delay 的 `Fraction` 语义。
- 集成测试加载 `crates/test_corpus/rng/` 下的四份黄金记录。`first_blink_entry_diff.json` 另测三种首眨时刻和六种玩家入口。NCC、真实视频采样延迟、脚本触发与手柄上报需要对应模块或实机继续验收。
- `tests/delay_differential.rs` 使用 `3ef82ce` 冻结的测试专用算法，逐轮对照分类、估值、实际策略、回退及参与计数。另有手写答案覆盖空库、多候选、半帧及极值。
- 在 `crates/` 下运行 `cargo test -p bdsp_automation --release --test delay_allocations -- --nocapture` 可测真实首轮冻结入口。历史对照可将同一测试和 `tests/support/allocations.rs` 一起复制到旧版独立目录。使用带 ISO 时间、候选为 72 的 10、1,000、100,000 轮内存快照，均值取最近 5 轮。计时为预热后 5 批的单次调用中位数（纳秒），字节数为该线程调用中申请的总容量，含重新分配的新容量和目标解析，不含读盘与建库。
