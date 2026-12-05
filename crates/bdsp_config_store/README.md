# BDSP 配置与校准仓库

`bdsp_config_store` 接受应用用户数据目录，无工作区路径依赖。宿主应对同一目录使用一组仓库实例并串行提交。仓库之间使用独立文件，所有配置快照先写入同目录临时文件，调用 `sync_all` 后原子发布。

| 公开入口 | 文件或状态 |
| --- | --- |
| `SeedStore` | `seed-config/configs/config_*.json`、`seed-config/images/<SHA-256>.png`，可选只读 Project_Xs 根目录 |
| `ConfigStore` | `ocr/regions-v1.json`、`automation/static-presets.json`、`automation/hunt.json`、`automation/tid.json`、`automation/desktop-preferences.json`、`notifications.json`、`qq-notifications.json` |
| `DelayStore` | `automation/delay-samples-v1.json`，持久化的校准库，生命周期独立于运行会话 |

宿主先按 `frameId`、`sourceId` 取得仍可使用的原始帧，再将原始帧和源像素矩形传入 `SeedStore::capture_template`。截图草稿只存在内存。取消编辑调用 `select_config(None)`，切换编辑对象传入新的配置名。保存时按草稿、显式复制源、现有模板的顺序选择模板。御三家开放模板、ROI 与阈值。`needs_template_capture` 为 `true` 时，宿主应引导玩家自截眼睛模板后再启动。托管 NPC、时序与 1 PK NPC 参数由后端提供。

Windows 宿主启动时调用 `DelayStore::import_windows_qsettings`，打开当前用户旧版 `delay_profiles_json` 值。也可通过 `import_qsettings_text` 或 `import_qsettings_json` 导入脱敏数据。旧版样本保存为每个物种一份的只读 `LegacyBaseline`，所有模式都可使用该基线，`append` 只追加到指定物种与模式的桶。建议在开放新的校准采样前导入，以便从基线接续轮号。导入回执包含逐物种诊断。

在工作区 `crates/` 中运行以下命令。黄金语料测试覆盖 Project_Xs 配置、首次 Delay、部分损坏和中断重试。Windows 旧版实机注册表值及宿主取帧接线仍需实机验证。

```powershell
cargo test -p bdsp_config_store --all-features
cargo clippy -p bdsp_config_store --all-features -- -D warnings
```
