# BDSP 配置与校准仓库

`bdsp_config_store` 接受应用用户数据目录，无工作区路径依赖。宿主应对同一目录使用一组仓库实例并串行提交。仓库之间使用独立文件，所有配置快照先写入同目录临时文件，调用 `sync_all` 后原子发布。

| 公开入口 | 文件或状态 |
| --- | --- |
| `SeedStore` | `seed-config/configs/config_*.json`、`seed-config/images/<SHA-256>.png`，可选只读 Project_Xs 根目录 |
| `ConfigStore` | `ocr/regions-v1.json`、`automation/static-presets.json`、`automation/hunt.json`、`automation/tid.json`、`automation/desktop-preferences.json`、`notifications.json`、`qq-notifications.json`、`logs.json`（写入日志自动保存开关） |
| `DelayStore` | `automation/delay-samples-v1.json`，持久化的校准库，生命周期独立于运行会话 |

宿主先按 `frameId`、`sourceId` 取得仍可使用的原始帧，再将原始帧和源像素矩形传入 `SeedStore::capture_template`。截图草稿只存在内存。取消编辑调用 `select_config(None)`，切换编辑对象传入新的配置名。保存时按草稿、显式复制源、现有模板的顺序选择模板。御三家开放模板、ROI 与阈值。`needs_template_capture` 为 `true` 时，宿主应引导玩家自截眼睛模板后再启动。托管 NPC、时序与 1 PK NPC 参数由后端提供。

`HuntConfig` 在原件读取和草稿提交时逐组核对目标数组、编号与选项，保留未知扩展字段。生效的性格与个性按[共享词表](../filter_names.rs)检查，非空的有效个性编号优先于旧文字。`validate_stat_bounds` 检查六项能力值的上下限，范围 1–999，单项留空表示不限。损坏的目标条件不会进入编辑器或在单独修改 Delay 时被写回。

`ConfigStore` 与 `DelayStore` 解码文件前按层检查对象中重复的字段名，包含转义后重名的键。当前文件损坏时，完整保存和单项修改都保留原件。`scripts.record`、`regions.displayTid` 和自动 TID 退役识别字段继续忽略，Project_Xs 外部文件由 `SeedStore` 按原格式读取。

Windows 宿主不再读取或导入本项目旧版 QSettings 数据。旧版配置无法自动迁移时会提示备份并重新配置，原文件保持不变。样本库内已有的旧版样本按物种保留为只读 `LegacyBaseline`，所有模式都可使用该基线。`append` 只追加到指定物种与模式的桶，并接续轮号。

在工作区 `crates/` 中运行以下命令。黄金语料测试覆盖 Project_Xs 配置、当前 Delay 往返、部分损坏和中断重试。宿主取帧接线仍需实机验证。

```powershell
cargo test -p bdsp_config_store --all-features
cargo clippy -p bdsp_config_store --all-features -- -D warnings
```
