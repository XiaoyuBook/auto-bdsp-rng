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
- `ScanRange.extra_adv` 的首尾都纳入生成。归档 ID 示例的 `max_advances` 为排他帧数，换算为本接口时减一。`offset` 仅影响 RNG。筛选与取消在生成期间执行，候选按 Adv 排序。`reverse_lookup` 使用指定的等级、努力值和面板，并按版本展开玫瑰公园同组。
- 性格与个性使用从零开始的索引。面板、种族值和 IV 数组均按 HP / 攻击 / 防御 / 特攻 / 特防 / 速度。个性词条按游戏的 HP / 攻击 / 防御 / 速度 / 特攻 / 特防 扫描顺序编号。
- Delay 的候选为非负整数帧，同轮重复候选先去重。加权模式把每轮权重均分给候选，使用有理数保留同权判断和半帧舍入。

## 参考与验证

- [Project_Xs_CHN b6cfaaeca](https://github.com/HaKu76/Project_Xs_CHN/tree/b6cfaaeca8aa6a95e2f07ccaef606e301fa8ad7a) 提供眨眼规则和小卡比兽安全区间。Rust 的 GF(2) 消元以 `u128` 保存系数，同时验证最终秩和真实观测。许可见同目录的 `LICENSE.Project_Xs.txt`。
- [PokéFinder 4.3.2](https://github.com/Admiral-Fish/PokeFinder/tree/2d5c6afed9240f2bdb98634b5b8b1fab352aefa5) 提供 BDSP 生成规则及 `Core/Resources/Personal/Gen8/personal_bdsp.bin`。冻结的二进制数据 SHA-256 为 `4e5cbcb1fbe7ffe559ead6555dc02878e0d9b8700ce185998b381cfbb4db7ec3`。`species_data.rs` 按原始顺序从桌面版 `desktop/static-data/pokefinder-bdsp.json` 和 `desktop/src/iv-species-bdsp.json` 提取预设、词条和物种名。PokéFinder 数据版权为 © 2017–2024 Admiral_Fish、bumba 和 EzPzStreamz，许可见同目录的 `LICENSE.PokeFinder.txt`。
- [Rayon 1.12.0](https://docs.rs/rayon/1.12.0/) 扫描 4096 帧的连续分块。[num-rational 0.4.2](https://docs.rs/num-rational/0.4.2/) 和 [num-bigint 0.4.8](https://docs.rs/num-bigint/0.4.8/) 用于精确重现归档 Delay 的 `Fraction` 语义。
- 集成测试加载 `crates/test_corpus/rng/` 下的四份黄金记录。`first_blink_entry_diff.json` 另测三种首眨时刻和六种玩家入口。NCC、真实视频采样延迟、脚本触发与手柄上报需要对应模块或实机继续验收。
