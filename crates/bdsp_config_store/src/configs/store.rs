use super::{
    DraftDelays, HuntConfig, HuntDelay, HuntDelayUpdate, OcrRegion, PendingHunt, PendingTid,
    ResolvedOcrRegion, TidConfig, TrainerSaves,
    compat::{JsonObject, deserialize_regions},
    validate::{request_error, validate_persisted_hunt_format, validate_region, validate_size},
    validate_hunt_species,
};
use crate::{Rect, StoreError, atomic, invalid};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const FRAME_1080P: (u32, u32) = (1920, 1080);
// SPEC-24: OCR 框仅解析仍在使用的字段，历史训练家证框随其他未知字段安全忽略。
const OCR_FIELDS: [&str; 10] = [
    "nature",
    "characteristic",
    "hp",
    "atk",
    "def",
    "spa",
    "spd",
    "spe",
    "shinyDialog",
    "starterBattle",
];

#[derive(Serialize, Deserialize)]
struct Regions {
    version: u32,
    #[serde(deserialize_with = "deserialize_regions")]
    regions: BTreeMap<String, OcrRegion>,
}

/// 桌面业务设置仓库，沿用 Electron 用户数据子目录。宿主应通过一个实例串行写入同一目录。
pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    /// 设置应用用户数据根目录。构造时无 I/O。
    pub fn new(user_data: impl AsRef<Path>) -> Self {
        Self {
            root: user_data.as_ref().to_path_buf(),
        }
    }

    fn automation_path(&self, file: &str) -> PathBuf {
        self.root.join("automation").join(file)
    }

    fn regions_path(&self) -> PathBuf {
        self.root.join("ocr").join("regions-v1.json")
    }

    fn read_regions(&self) -> Result<Regions, StoreError> {
        // SPEC-9C：即便只删除另一个框也会写整份文件，先检查所有保留区域的原始结构。
        let damaged = |error: StoreError| match error {
            StoreError::Io(_) => error,
            _ => invalid(format!(
                "OCR 区域配置无效，请先备份原文件后重新配置：{error}"
            )),
        };
        let document = atomic::read_with_keys::<JsonObject<Regions>>(
            &self.regions_path(),
            Some(atomic::Keys::Ocr),
        )
        .map_err(damaged)?
        .map(|file| file.value)
        .unwrap_or(Regions {
            version: 1,
            regions: BTreeMap::new(),
        });
        if document.version != 1 {
            return Err(damaged(invalid("不支持此 OCR 区域配置版本。")));
        }
        for region in document.regions.values() {
            validate_region(*region).map_err(damaged)?;
        }
        Ok(document)
    }

    /// 获取各 OCR 插槽的生效区域。`source_size` 为 `(宽, 高)`，单位像素，缺省使用 1920×1080。
    /// 画面尺寸、文件格式或访问失败时返回错误。
    pub fn ocr_regions(
        &self,
        source_size: Option<(u32, u32)>,
    ) -> Result<BTreeMap<String, ResolvedOcrRegion>, StoreError> {
        let (width, height) = source_size.unwrap_or(FRAME_1080P);
        validate_size(width, height)?;
        let configured = self.read_regions()?.regions;
        Ok(OCR_FIELDS
            .into_iter()
            .map(|id| {
                (
                    id.to_owned(),
                    resolve_region(id, configured.get(id), width, height),
                )
            })
            .collect())
    }

    /// 保存或重置指定 OCR 插槽。保存前宿主应确认标定尺寸对应所选源帧。
    /// `None` 删除用户覆盖，恢复默认或零尺寸。失败时保留旧文件。
    pub fn set_ocr_region(
        &mut self,
        id: &str,
        region: Option<OcrRegion>,
    ) -> Result<(), StoreError> {
        if !OCR_FIELDS.contains(&id) {
            return Err(invalid("未知的 OCR 区域插槽。"));
        }
        let mut document = self.read_regions()?;
        if let Some(region) = region {
            validate_region(region)?;
            document.regions.insert(id.to_owned(), region);
        } else {
            document.regions.remove(id);
        }
        atomic::write_json(&self.regions_path(), &document, false)
    }

    /// 读取当前 `hunt.json`。文件缺失返回默认设置，损坏文件提示备份和重新配置。
    pub fn hunt(&self) -> Result<HuntConfig, StoreError> {
        Ok(Self::saved_hunt(&self.automation_path("hunt.json"))?.unwrap_or_default())
    }

    /// 读取已有 `hunt.json`，文件缺失返回 `None`，用于区分首次创建与覆盖已有配置。
    pub(super) fn saved_hunt(path: &Path) -> Result<Option<HuntConfig>, StoreError> {
        let value = match atomic::read_with_keys::<Value>(path, Some(atomic::Keys::Hunt)) {
            Ok(value) => value,
            // SPEC-9C: 损坏文件不得静默回退默认值，保留原件供玩家备份。
            Err(StoreError::Json(error)) => {
                return Err(invalid(format!(
                    "定点配置损坏，请先备份原文件后重新配置：{error}"
                )));
            }
            Err(error) => return Err(error),
        };
        let Some(mut value) = value else {
            return Ok(None);
        };
        // SPEC-32：旧版完整配置的默认档案是 BDSP，读取时只在内存中迁移为 BD，保留原文件供下次保存更新。
        if value
            .get("profile")
            .and_then(Value::as_object)
            .and_then(|profile| profile.get("version"))
            .and_then(Value::as_str)
            == Some("BDSP")
            && let Some(profile) = value.get_mut("profile").and_then(Value::as_object_mut)
        {
            profile.insert("version".into(), Value::String("BD".into()));
        }
        validate_persisted_hunt_format(&value)?;
        HuntConfig::normalize(value).map(Some)
    }

    /// 保存定点页面配置并返回规范化结果。新提交的御三家修改按图鉴号合并。
    /// 全量草稿的 Delay 表可初始化当前物种的空槽，已保存的策略只接受显式更新，避免陈旧窗口回写。
    /// 读取、校验或写盘失败时保留旧设置。
    pub fn save_hunt(
        &mut self,
        config: HuntConfig,
        starter_delay_updates: &BTreeMap<u32, HuntDelay>,
    ) -> Result<HuntConfig, StoreError> {
        self.save_hunt_with_delay_updates(config, starter_delay_updates, &BTreeMap::new())
    }

    /// 保存定点配置以及普通/御三家 Delay 显式更新的一次性事务。
    ///
    /// SPEC-9C: 所有校验在唯一一次写盘前完成，避免全量配置已提交后某个
    /// Delay 更新失败造成半成功。`ordinary_delay_updates` 和
    /// `starter_delay_updates` 只代表玩家本次明确修改的策略。
    pub fn save_hunt_with_delay_updates(
        &mut self,
        config: HuntConfig,
        starter_delay_updates: &BTreeMap<u32, HuntDelay>,
        ordinary_delay_updates: &BTreeMap<u32, HuntDelay>,
    ) -> Result<HuntConfig, StoreError> {
        let updates = [
            (false, ordinary_delay_updates),
            (true, starter_delay_updates),
        ]
        .into_iter()
        .flat_map(|(starter, table)| {
            table.iter().map(move |(&species, delay)| HuntDelayUpdate {
                species,
                starter,
                delay: delay.clone(),
            })
        });
        let draft = serde_json::to_value(config).map_err(StoreError::Json)?;
        self.prepare_hunt(Some((draft, DraftDelays::Legacy)), updates)?
            .commit()
    }

    /// 只更新指定物种与模式的 Delay 策略，当前运行轮次维持原快照。失败不写盘。
    pub fn update_hunt_delay(&mut self, update: HuntDelayUpdate) -> Result<HuntConfig, StoreError> {
        self.prepare_hunt(None, [update])?.commit()
    }

    /// SPEC-9C：读取最新设置，校验原草稿后合并显式更新。`draft` 为 IPC 原始草稿及其
    /// Delay 表语义，缺省表示只修改策略。原始草稿先按 [`HuntConfig::from_request`] 核对结构，
    /// 再按 [`DraftDelays`] 决定能否首次填入空槽；现代草稿不得固化回显值或回退值。
    /// 草稿残缺、同一物种及模式重复提交、策略损坏或文件异常均返回错误，不写盘。
    pub fn prepare_hunt(
        &self,
        draft: Option<(Value, DraftDelays)>,
        updates: impl IntoIterator<Item = HuntDelayUpdate>,
    ) -> Result<PendingHunt, StoreError> {
        let path = self.automation_path("hunt.json");
        let saved = Self::saved_hunt(&path)?;
        let mut updated = BTreeSet::new();
        let mut next = if let Some((raw, delays)) = draft {
            let mut next = HuntConfig::from_request(raw, saved.as_ref())?;
            // 草稿本身的非法值属于请求错误，与磁盘文件无关，不提示备份重建。
            next.validate()
                .map_err(|error| request_error(format!("定点配置无效：{error}")))?;
            let saved = saved.unwrap_or_default();
            let species = next.target.species;
            let mut ordinary = saved.delays_by_species;
            let mut starters = saved.starter_delays_by_species;
            // SPEC-09：只有旧调用的草稿能首次填入当前物种空槽。现代调用即使提交空列表，
            // 草稿里的普通 100 也可能来自陈旧窗口，写入后会把托管回退 66 永久改成显式 100。
            if delays != DraftDelays::Explicit {
                next.import_current_delay();
                if let Some(delay) = next.delays_by_species.remove(&species)
                    && let std::collections::btree_map::Entry::Vacant(slot) =
                        ordinary.entry(species)
                {
                    slot.insert(delay);
                    updated.insert((species, false));
                }
            }
            if delays == DraftDelays::Legacy
                && next.starter_auto
                && let Some(delay) = next.starter_delays_by_species.remove(&species)
                && let std::collections::btree_map::Entry::Vacant(slot) = starters.entry(species)
            {
                slot.insert(delay);
                updated.insert((species, true));
            }
            next.delays_by_species = ordinary;
            next.starter_delays_by_species = starters;
            next
        } else {
            saved.unwrap_or_default()
        };
        let mut seen = BTreeSet::new();
        for mut update in updates {
            validate_hunt_species(update.species, update.starter)?;
            update.delay.strategy_config()?;
            if !seen.insert((update.species, update.starter)) {
                return Err(invalid("同一物种与模式不能重复提交 Delay 策略。"));
            }
            updated.insert((update.species, update.starter));
            let table = if update.starter {
                &mut next.starter_delays_by_species
            } else {
                &mut next.delays_by_species
            };
            // SPEC-9C：客户端只认识自身版本的策略参数，不能清掉其他版本附带的字段。
            if let Some(previous) = table.remove(&update.species) {
                for (key, value) in previous.extra {
                    update.delay.extra.entry(key).or_insert(value);
                }
            }
            table.insert(update.species, update.delay);
        }
        next.attach_delay();
        Ok(PendingHunt {
            path,
            config: next,
            updated,
        })
    }

    /// 读取 `tid.json`，应用默认值和目标去重。文件缺失返回默认设置，坏文件返回错误。
    pub fn tid(&self) -> Result<TidConfig, StoreError> {
        Ok(Self::saved_tid(&self.automation_path("tid.json"))?.unwrap_or_default())
    }

    /// 读取 BDSP 模块共享的存档列表。文件缺失返回默认存档，不写入磁盘。
    /// 文件损坏或不符合存档契约时提示备份原文件后重新配置。
    pub fn trainer_saves(&self) -> Result<TrainerSaves, StoreError> {
        let path = self.automation_path("trainer-saves.json");
        let value = atomic::read_with_keys::<TrainerSaves>(&path, Some(atomic::Keys::All))
            .map_err(|error| match error {
                StoreError::Io(_) => error,
                _ => invalid(format!(
                    "玩家存档列表损坏，请先备份原文件后重新配置：{error}"
                )),
            })?
            .unwrap_or_default();
        normalize_trainer_saves(value).map_err(|error| {
            invalid(format!(
                "玩家存档列表无效，请先备份原文件后重新配置：{error}"
            ))
        })
    }

    /// 校验、规范化并原子保存 BDSP 模块共享的存档列表。失败时原文件保持不变。
    pub fn save_trainer_saves(&self, saves: TrainerSaves) -> Result<TrainerSaves, StoreError> {
        let normalized = normalize_trainer_saves(saves)?;
        // SPEC-9C：保存前先核对现有原件，损坏文件不能被一次合法提交静默覆盖。
        self.trainer_saves()?;
        atomic::write_json(
            &self.automation_path("trainer-saves.json"),
            &normalized,
            false,
        )?;
        Ok(normalized)
    }

    // SPEC-22/9C：页面可跨页缓存草稿。提交前按读取时的同一规则检查现有文件，避免
    // 完整草稿覆盖后来损坏的原件。旧版缺省字段仍可读取，只有文件不存在才按首次建档处理。
    pub(super) fn saved_tid(path: &Path) -> Result<Option<TidConfig>, StoreError> {
        // SPEC-22/24：旧对象仍按原字段补默认值并忽略已退役的 OCR 开关。
        atomic::read_with_keys::<JsonObject<TidConfig>>(path, Some(atomic::Keys::Tid))
            .and_then(|saved| saved.map(|file| file.value.normalize()).transpose())
            .map_err(|error| match error {
                StoreError::Io(_) => error,
                _ => invalid(format!("TID 配置损坏，请先备份原文件后重新配置：{error}")),
            })
    }

    /// SPEC-22/24：解析 IPC 的 TID 全量草稿，范围与 Delay 单位为帧。首次建档沿用缺省值，
    /// 已有文件时在补默认值前核对前端必填字段。错误不写盘，也不改变旧文件读取规则。
    pub fn tid_from_request(&self, raw: Value) -> Result<TidConfig, StoreError> {
        let object = raw
            .as_object()
            .ok_or_else(|| invalid("TID 配置必须是对象"))?;
        if Self::saved_tid(&self.automation_path("tid.json"))?.is_some() {
            // 显式空目标池和空脚本槽是合法编辑，缺少整个字段才是残缺提交。
            for field in [
                "targets",
                "seedConfigId",
                "range",
                "delay",
                "start",
                "loop",
                "scripts",
            ] {
                if !object.contains_key(field) {
                    return Err(invalid(format!("TID 配置不完整，缺少 {field}")));
                }
            }
        }
        Ok(serde_json::from_value(raw)?)
    }

    /// SPEC-22：校验并规范化 TID 草稿，成功或失败均不写盘。显式清空目标池或脚本仍可保存。
    pub fn prepare_tid(&self, config: TidConfig) -> Result<PendingTid, StoreError> {
        Ok(PendingTid {
            path: self.automation_path("tid.json"),
            config: config.normalize()?,
        })
    }

    /// 按 TID 契约校验并原子保存设置，返回已规范化的目标池与其他字段。失败时保留旧设置。
    pub fn save_tid(&mut self, config: TidConfig) -> Result<TidConfig, StoreError> {
        self.prepare_tid(config)?.commit()
    }

    // SPEC-9C/16：预设、设备偏好和通知也可能整份覆盖。读取时不把文件内容回显到错误或日志。
    fn read_settings<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
        atomic::read_with_keys(path, Some(atomic::Keys::All)).map_err(|error| match error {
            StoreError::Json(_) => {
                invalid("配置文件格式无效或含重复字段，请先备份原文件后重新配置。")
            }
            other => other,
        })
    }

    /// 读取 `static-presets.json` 中的定点预设，缺失返回 `None`。JSON 内容由上层解释。
    pub fn static_presets(&self) -> Result<Option<Value>, StoreError> {
        Self::read_settings(&self.automation_path("static-presets.json"))
    }

    /// 原子保存定点预设。接收前端配置的完整 JSON，写入失败时保留旧设置。
    pub fn save_static_presets(&mut self, value: &Value) -> Result<(), StoreError> {
        self.static_presets()?;
        atomic::write_json(&self.automation_path("static-presets.json"), value, false)
    }

    /// 读取 `desktop-preferences.json` 中的上次设备选择及其他偏好。缺失返回 `None`。
    pub fn device_preferences(&self) -> Result<Option<Map<String, Value>>, StoreError> {
        Self::read_settings(&self.automation_path("desktop-preferences.json"))
    }

    /// 原子保存上次设备偏好。接受完整配置对象，写入失败时保留旧设置。
    pub fn save_device_preferences(
        &mut self,
        value: &Map<String, Value>,
    ) -> Result<(), StoreError> {
        self.device_preferences()?;
        atomic::write_json(
            &self.automation_path("desktop-preferences.json"),
            value,
            false,
        )
    }

    /// 读取桌面通知设置。`qq` 为 `true` 时读取 QQ 专用设置。缺失返回 `None`。
    pub fn notifications(&self, qq: bool) -> Result<Option<Map<String, Value>>, StoreError> {
        Self::read_settings(&self.notification_path(qq))
    }

    /// 原子保存通知设置对象。`qq` 为 `true` 时写入 QQ 专用设置。失败时保留旧设置。
    pub fn save_notifications(
        &mut self,
        qq: bool,
        value: &Map<String, Value>,
    ) -> Result<(), StoreError> {
        self.notifications(qq)?;
        atomic::write_json(&self.notification_path(qq), value, false)
    }

    /// `auto_save` 为真时启用日志自动保存。以紧凑 JSON 原子替换 logs.json，失败时返回错误并保留原件。
    pub fn save_log_auto_save(&mut self, auto_save: bool) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(&serde_json::json!({"autoSave": auto_save}))?;
        Ok(atomic::write(&self.root.join("logs.json"), &bytes, false)?)
    }

    fn notification_path(&self, qq: bool) -> PathBuf {
        self.root.join(if qq {
            "qq-notifications.json"
        } else {
            "notifications.json"
        })
    }
}

fn normalize_trainer_saves(mut value: TrainerSaves) -> Result<TrainerSaves, StoreError> {
    if !(1..=20).contains(&value.saves.len()) {
        return Err(invalid("玩家存档数量须为 1–20 个。"));
    }
    let mut ids = BTreeSet::new();
    for save in &mut value.saves {
        save.id = save.id.trim().to_owned();
        if save.id.is_empty() || save.id.chars().count() > 40 {
            return Err(invalid("存档 ID 去首尾空白后须为 1–40 个字符。"));
        }
        if !ids.insert(save.id.clone()) {
            return Err(invalid("存档 ID 不能重复。"));
        }
        save.name = save.name.trim().to_owned();
        if save.name.is_empty() || save.name.chars().count() > 20 {
            return Err(invalid("存档名称去首尾空白后须为 1–20 个字符。"));
        }
        if !matches!(save.version.as_str(), "BD" | "SP") {
            return Err(invalid("存档版本须为 BD 或 SP。"));
        }
        if let Some(master_ball) = save.layout.master_ball
            && !(1..=30).contains(&master_ball)
        {
            return Err(invalid("大师球位置须为 1–30。"));
        }
    }
    value.active = value.active.trim().to_owned();
    if !ids.contains(&value.active) {
        return Err(invalid("当前存档必须对应存档列表中的 ID。"));
    }
    Ok(value)
}

fn resolve_region(
    id: &str,
    custom: Option<&OcrRegion>,
    width: u32,
    height: u32,
) -> ResolvedOcrRegion {
    const fn rect(x: u32, y: u32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }
    let reverse = match id {
        "nature" => Some(rect(112, 203, 230, 64)),
        "characteristic" => Some(rect(103, 569, 432, 64)),
        "hp" => Some(rect(517, 197, 54, 42)),
        "atk" => Some(rect(735, 315, 85, 64)),
        "def" => Some(rect(717, 478, 115, 54)),
        "spa" => Some(rect(224, 306, 63, 67)),
        "spd" => Some(rect(218, 487, 85, 42)),
        "spe" => Some(rect(475, 596, 85, 39)),
        _ => None,
    };
    if let Some(rect) = custom.and_then(|region| region.rect.clip(width, height)) {
        return ResolvedOcrRegion {
            rect,
            is_default: false,
        };
    }
    let fallback = match id {
        "shinyDialog" => {
            let lower = rect(0, height / 2, width, height - height / 2);
            Some(if custom.is_some() {
                lower
            } else {
                rect(6, 895, 1914, 175).clip(width, height).unwrap_or(lower)
            })
        }
        "starterBattle" => {
            let scale = |size, edge, base| (size * edge + base / 2) / base;
            let x = (width - 1).min(scale(width, 1540, FRAME_1080P.0));
            let y = (height - 1).min(scale(height, 620, FRAME_1080P.1));
            let right = (x + 1).max(scale(width, 1710, FRAME_1080P.0));
            let bottom = (y + 1).max(scale(height, 715, FRAME_1080P.1));
            Some(rect(x, y, right - x, bottom - y))
        }
        _ => {
            if custom.is_some() {
                None
            } else {
                reverse.and_then(|rect| rect.clip(width, height))
            }
        }
    };
    ResolvedOcrRegion {
        rect: fallback.unwrap_or_default(),
        is_default: fallback.is_some(),
    }
}
