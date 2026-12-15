use super::{HuntConfig, LoopMode, OcrRegion, StartPoint, TidConfig, filter_names};
use crate::{StoreError, invalid};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// SPEC-08：现行御三家策略表和样本桶允许的全国图鉴号。
pub const STARTER_SPECIES: [u32; 3] = [387, 390, 393];
/// SPEC-9C：IPC 全量草稿被拒绝时的固定说明，网关据此区分请求错误与磁盘文件损坏。
pub const HUNT_REQUEST_REJECTED: &str = "已拒绝本次提交，原配置未修改";
/// SPEC-32/9C：`frontend/src/contract/types.ts` 中 `HuntConfig` 的必填字段。
/// 已有 `hunt.json` 时全量草稿必须逐项提供，缺失说明草稿残缺（空对象、截断或错误调用），
/// 若交给 Serde 补默认值会把玩家的目标、档案、阈值与脚本整体重置。
/// `autoRecordOnShiny` 由前端兼容补齐（SPEC-20），归入可沿用字段。
const HUNT_REQUIRED_FIELDS: [&str; 13] = [
    "target",
    "seedConfigId",
    "range",
    "maxWait",
    "start",
    "loop",
    "delay",
    "scripts",
    "starterAuto",
    "shinyThresholdSec",
    "escapeContinue",
    "correction",
    "transitionReserve",
];
// SPEC-32/9C：显式嵌套对象必须包含的字段，不改变持久化默认值。
const HUNT_PROFILE_FIELDS: &[&str] = &["version", "tid", "sid"];
const HUNT_CORRECTION_FIELDS: &[&str] = &["maxAdv", "attempts", "onFail", "reseedAttempts"];
/// SPEC-32/20/26：后续版本新增、旧客户端可能不认识的可选字段。
/// 已有配置时缺省沿用磁盘值，避免旧调用丢失玩家档案等设置；首次创建时使用默认值。
const HUNT_INHERITED_FIELDS: [&str; 6] = [
    "profile",
    "autoRecordOnShiny",
    "starterShinyThresholdSec",
    "reverseWindow",
    "syncMode",
    "syncNature",
];

/// 校验 HP、攻击、防御、特攻、特防、速度六项实际能力值的闭区间，空端点不限。
/// SPEC-21/9C：保存、自动定点和独立表使用相同的 1–999 范围。越界或倒置返回错误，不改写条件。
pub fn validate_stat_bounds(
    min: [Option<u16>; 6],
    max: [Option<u16>; 6],
) -> Result<(), StoreError> {
    if min.into_iter().zip(max).any(|(low, high)| {
        let (low, high) = (low.unwrap_or(1), high.unwrap_or(999));
        low < 1 || high > 999 || low > high
    }) {
        return Err(invalid(
            "六项能力值须为 1–999 的整数或留空，且下限不能大于上限。",
        ));
    }
    Ok(())
}

fn validate_hunt_group(group: &Map<String, Value>) -> Result<(), StoreError> {
    // SPEC-9C/21：条件组以原始对象保存以兼容扩展字段。只检查已知选项，不重建对象，
    // 否则坏档中的标量会到达编辑器，或在下次单独修改 Delay 时被原样写回。
    let stats = |key: &str| {
        Option::<[Option<u16>; 6]>::deserialize(group.get(key).unwrap_or(&Value::Null))
            .map(Option::unwrap_or_default)
            .map_err(|_| invalid(format!("能力值 {key} 须为六项整数或空值。")))
    };
    validate_stat_bounds(stats("statMin")?, stats("statMax")?)?;
    let ivs = |key: &str| {
        Option::<[u8; 6]>::deserialize(group.get(key).unwrap_or(&Value::Null))
            .map_err(|_| invalid(format!("个体值 {key} 须为六项整数。")))
    };
    let min = ivs("ivMin")?.unwrap_or([0; 6]);
    let max = ivs("ivMax")?.unwrap_or([31; 6]);
    if min
        .into_iter()
        .zip(max)
        .any(|(low, high)| low > high || high > 31)
    {
        return Err(invalid("个体值须为 0–31 的整数，且下限不能大于上限。"));
    }
    for key in ["height", "weight"] {
        if let Some(value) = group.get(key).filter(|value| !value.is_null()) {
            let [low, high] = <[u8; 2]>::deserialize(value)
                .map_err(|_| invalid("体型须为 0–255 的两个整数。"))?;
            if low > high {
                return Err(invalid("体型下限不能大于上限。"));
            }
        }
    }
    // SPEC-21/9C：未知的生效名称会让后续轮次无法冻结目标。读档及保存都要拦截，
    // 不能等到预检才发现旧目标已被覆盖。去除首尾空白仅用于匹配，不改写原字段。
    let names = |key: &str| match group.get(key) {
        None => Ok(Vec::new()),
        Some(value) => {
            Vec::<String>::deserialize(value).map_err(|_| invalid("性格和个性名称须为文字数组。"))
        }
    };
    for name in names("natures")? {
        if !filter_names::NATURES.contains(&name.trim()) {
            return Err(invalid(format!("未知性格：{name}")));
        }
    }
    // SPEC-21：有编号时旧译名只需是文字，编号为空才逐项解析名称。损坏的编号不能回退到名称。
    let ids = group
        .get("characteristicIds")
        .map(Vec::<u16>::deserialize)
        .transpose()
        .map_err(|_| invalid("个性编号须为 0–29 的整数数组。"))?
        .unwrap_or_default();
    filter_names::filter_characteristic_ids(&ids, &names("characteristics")?).map_err(invalid)?;
    // SPEC-9C：与账本的可选枚举一致，缺省或 null 仍为不限。特性数字不能作为字符串提交。
    if let Some(value) = group.get("ability").filter(|v| !v.is_null())
        && value != "any"
        && !matches!(value.as_u64(), Some(0..=2))
    {
        return Err(invalid("特性须为 any 或整数 0、1、2。"));
    }
    if let Some(value) = group.get("gender").filter(|v| !v.is_null())
        && !matches!(
            value.as_str(),
            Some("any" | "male" | "female" | "genderless")
        )
    {
        return Err(invalid("性别选项无效。"));
    }
    if let Some(value) = group.get("shiny").filter(|v| !v.is_null())
        && !matches!(
            value.as_str(),
            Some("any" | "none" | "star" | "square" | "either")
        )
    {
        return Err(invalid("异色选项无效。"));
    }
    Ok(())
}

impl HuntConfig {
    pub(super) fn default_true() -> bool {
        true
    }

    pub(super) fn deserialize_scripts<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, Option<String>>, D::Error> {
        let mut scripts = Map::<String, Value>::deserialize(deserializer)?;
        // SPEC-20: 内建录像不再读取旧路径，连历史无效值也直接安全丢弃。
        scripts.remove("record");
        serde_json::from_value(Value::Object(scripts)).map_err(serde::de::Error::custom)
    }

    /// 解析当前定点配置。字段损坏或已退役的本项目旧字段返回错误，保留原文件供玩家备份后重新配置。
    pub fn normalize(mut value: Value) -> Result<Self, StoreError> {
        let object = value
            .as_object_mut()
            .ok_or_else(|| invalid("定点配置必须为对象。"))?;
        // SPEC-9C: 单阈值配置无法表达御三家独立判闪阈值，退役后拒绝并提示备份重配。
        if object.get("starterAuto").and_then(Value::as_bool) == Some(true)
            && object
                .get("starterShinyThresholdSec")
                .is_none_or(Value::is_null)
        {
            return Err(invalid(
                "定点配置缺少现行御三家判闪阈值，请先备份文件后重新配置。",
            ));
        }
        // SPEC-9C: 单独 starterDelay 曾会把普通策略静默复制到御三家，退役后拒绝该文件，避免覆盖玩家原配置。
        if object.contains_key("starterDelay") {
            return Err(invalid(
                "定点配置包含已退役字段 starterDelay，请先备份文件后重新配置。",
            ));
        }
        let mut config: Self = serde_json::from_value(value).map_err(|error| {
            // SPEC-9C: 磁盘配置字段类型错误时必须保留原文件，并要求玩家备份后重新配置。
            invalid(format!(
                "定点配置字段类型或格式无效，请先备份原文件后重新配置：{error}"
            ))
        })?;
        // SPEC-9C: 先完整解析并校验每个物种，禁止用 retain 静默丢弃不支持的配置。
        // 玩家文件中的非法键必须触发备份与重新配置提示，原文件保持不变。
        config.validate().map_err(|error| {
            // SPEC-9C: 磁盘中的非法物种、策略或样本结构必须明确要求备份重配，
            // 不能把校验错误当成可过滤的扩展字段。
            invalid(format!("定点配置无效，请先备份原文件后重新配置：{error}"))
        })?;
        config.import_current_delay();
        config.attach_delay();
        Ok(config)
    }

    /// SPEC-32/9C：解析 IPC 全量草稿。必须在 Serde 补齐默认值之前核对原始结构：
    /// 非对象一律拒绝；`saved` 为已有磁盘配置时缺少任一必填字段即拒绝，
    /// 可选的后续字段缺省时沿用 `saved`。`saved` 为空（首次创建）时没有可覆盖的设置，
    /// 残缺草稿按默认值初始化，保留旧调用的建档能力。拒绝时不读写任何文件。
    pub(super) fn from_request(raw: Value, saved: Option<&Self>) -> Result<Self, StoreError> {
        let Value::Object(mut object) = raw else {
            return Err(request_error("定点配置必须是对象"));
        };
        if let Some(saved) = saved {
            let missing: Vec<_> = HUNT_REQUIRED_FIELDS
                .into_iter()
                .filter(|field| !object.contains_key(*field))
                .collect();
            if !missing.is_empty() {
                return Err(request_error(format!(
                    "定点配置不完整，缺少 {}",
                    missing.join("、")
                )));
            }
            // SPEC-32/9C：Serde 也会补齐这两个对象内部的字段。整个旧版 profile 可缺省，
            // 但已提交的档案或校正对象不能用空值/半截对象把玩家的设置重置为默认值。
            validate_hunt_members(&object, "profile", HUNT_PROFILE_FIELDS)
                .and_then(|()| validate_hunt_members(&object, "correction", HUNT_CORRECTION_FIELDS))
                .map_err(request_error)?;
            let saved = serde_json::to_value(saved).map_err(StoreError::Json)?;
            for field in HUNT_INHERITED_FIELDS {
                if !object.contains_key(field)
                    && let Some(value) = saved.get(field)
                {
                    object.insert(field.into(), value.clone());
                }
            }
        }
        serde_json::from_value(Value::Object(object))
            .map_err(|error| request_error(format!("定点配置字段类型或格式无效：{error}")))
    }

    pub(super) fn import_current_delay(&mut self) {
        // SPEC-9C：未分表的当前普通策略只初始化空槽，回显的默认 100 不是用户选择。
        if self.delay_species.is_some() || !self.delay.is_default() {
            self.delays_by_species
                .entry(self.delay_species.unwrap_or(self.target.species))
                .or_insert_with(|| self.delay.clone());
        }
    }

    pub(super) fn attach_delay(&mut self) {
        let delay = self.delays_by_species.get(&self.target.species);
        self.delay = delay.cloned().unwrap_or_default();
        self.delay_species = delay.map(|_| self.target.species);
    }

    pub(super) fn validate(&self) -> Result<(), StoreError> {
        validate_hunt_species(self.target.species, false)?;
        // SPEC-08 / SPEC-9C：连目标本身也必须符合当前托管格式，不能用下一次正常保存掩盖旧文件中的非法目标。
        if self.starter_auto && !STARTER_SPECIES.contains(&self.target.species) {
            return Err(invalid("当前物种没有可用的托管配方"));
        }
        // SPEC-9C：顶层普通设置和两张物种表分别验证，不能让合法表项遮住损坏的草稿。
        if self.extra.contains_key("starterDelay") {
            return Err(invalid("已退役的 starterDelay 不能与现行配置混用。"));
        }
        if let Some(id) = self.delay_species {
            validate_hunt_species(id, false)?;
        }
        self.delay.strategy_config()?;
        // SPEC-32: 保存无效版本会误放行跨版本独占目标，拒绝后保留已保存档案。
        if !matches!(self.profile.version.as_str(), "BD" | "SP" | "BDSP") {
            return Err(invalid("玩家档案版本须为 BD、SP 或 BDSP。"));
        }
        // SPEC-09/10/9C：错误选项不能被存成有效配置，尤其不能把未知的补救策略静默当作重开。
        if !matches!(self.sync_mode.as_str(), "off" | "sync" | "noSync") {
            return Err(invalid("同步模式无效。"));
        }
        if !matches!(self.correction.on_fail.as_str(), "nextRound" | "reseed") {
            return Err(invalid("校正失败策略须为进入下一轮或重测 Seed。"));
        }
        if self.target.groups.is_empty() {
            return Err(invalid("定点至少需要一组目标条件。"));
        }
        // SPEC-9C：逐组校验，不能用另一组的有效匹配掩盖损坏条件。
        for (index, group) in self.target.groups.iter().enumerate() {
            validate_hunt_group(group)
                .map_err(|error| invalid(format!("第 {} 组目标条件无效，{error}", index + 1)))?;
        }
        if !(0.0..=300.0).contains(&self.shiny_threshold_sec)
            || !(0.0..=300.0).contains(&self.starter_shiny_threshold_sec)
        {
            return Err(invalid("判闪阈值必须为 0–300 秒。"));
        }
        validate_loop(self.loop_mode, u32::MAX)?;
        for (&species, delay) in &self.delays_by_species {
            validate_hunt_species(species, false)?;
            delay.strategy_config()?;
        }
        for (&species, delay) in &self.starter_delays_by_species {
            validate_hunt_species(species, true)?;
            delay.strategy_config()?;
        }
        Ok(())
    }
}

impl TidConfig {
    pub(super) fn normalize(mut self) -> Result<Self, StoreError> {
        if self.targets.len() > 1_000_000 || self.targets.iter().any(|target| *target > 999_999) {
            return Err(invalid("Display TID 必须为 0–999999 的整数。"));
        }
        if self.range > 1_000_000_000
            || self.delay > 1_000_000_000
            || self.capture_retries > 99
            || self.start == StartPoint::Correction
        {
            return Err(invalid("TID 范围、Delay、重试次数或起点不合法。"));
        }
        validate_loop(self.loop_mode, 9_999)?;
        let mut seen = BTreeSet::new();
        self.targets.retain(|target| seen.insert(*target));
        for slot in ["seed", "naming"] {
            let path = self.scripts.entry(slot.into()).or_default();
            if path.as_ref().is_some_and(|path| path.trim().is_empty()) {
                *path = None;
            }
        }
        Ok(self)
    }
}

// SPEC-9C: 磁盘持久化格式必须显式保存独立御三家阈值与物种 Delay 表。
// IPC 草稿由 HuntConfig::from_request 在补默认值前核对必填字段，只有已有文件走此预检。
pub(super) fn validate_persisted_hunt_format(value: &Value) -> Result<(), StoreError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("定点配置必须是对象，请先备份原文件后重新配置。"))?;
    // SPEC-32/9C：旧文件可整项缺省。残缺对象不能由 Serde 补齐，否则只改 Delay
    // 也会把默认档案或校正失败策略永久写回原文件。
    validate_hunt_members(object, "profile", HUNT_PROFILE_FIELDS)
        .and_then(|()| validate_hunt_members(object, "correction", HUNT_CORRECTION_FIELDS))
        .map_err(|detail| invalid(format!("{detail}，请先备份原文件后重新配置。")))?;
    if object.contains_key("starterDelay") {
        return Err(invalid(
            "定点配置包含已退役字段 starterDelay，请先备份原文件后重新配置。",
        ));
    }
    if let Some(value) = object.get("starterAuto")
        && !value.is_boolean()
    {
        return Err(invalid(
            "定点配置字段 starterAuto 类型无效，请先备份原文件后重新配置。",
        ));
    }
    for field in ["shinyThresholdSec", "starterShinyThresholdSec"] {
        if let Some(value) = object.get(field)
            && value.as_f64().is_none_or(|number| !number.is_finite())
        {
            return Err(invalid(format!(
                "定点配置字段 {field} 类型无效，请先备份原文件后重新配置。"
            )));
        }
    }
    if let Some(value) = object.get("starterDelaysBySpecies")
        && !value.is_object()
    {
        return Err(invalid(
            "定点配置字段 starterDelaysBySpecies 类型无效，请先备份原文件后重新配置。",
        ));
    }
    for field in ["starterShinyThresholdSec", "starterDelaysBySpecies"] {
        if !object.contains_key(field) {
            return Err(invalid(format!(
                "定点配置缺少现行字段 {field}，请先备份原文件后重新配置。"
            )));
        }
    }
    Ok(())
}

/// SPEC-32/9C：保留整个对象缺省的兼容语义，拒绝部分对象及不合法的 JSON 形态。
fn validate_hunt_members(
    object: &Map<String, Value>,
    name: &str,
    fields: &[&str],
) -> Result<(), String> {
    let Some(value) = object.get(name) else {
        return Ok(());
    };
    let nested = value
        .as_object()
        .ok_or_else(|| format!("定点配置 {name} 必须是对象"))?;
    let missing: Vec<_> = fields
        .iter()
        .copied()
        .filter(|field| !nested.contains_key(*field))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "定点配置 {name} 不完整，缺少 {}",
            missing.join("、")
        ));
    }
    Ok(())
}

pub(super) fn request_error(detail: impl std::fmt::Display) -> StoreError {
    let detail = detail.to_string();
    invalid(format!(
        "{}，{HUNT_REQUEST_REJECTED}。请重新打开定点页面读取当前配置后再提交。",
        detail.trim_end_matches('。')
    ))
}

/// SPEC-08：校验图鉴号及模式，不支持的组合在策略提交与样本查询时均返回错误。
pub fn validate_hunt_species(species: u32, starter: bool) -> Result<(), StoreError> {
    if !(1..=493).contains(&species) || (starter && !STARTER_SPECIES.contains(&species)) {
        return Err(invalid("Delay 配置的物种图鉴号无效。"));
    }
    Ok(())
}

fn validate_loop(mode: LoopMode, max: u32) -> Result<(), StoreError> {
    if let LoopMode::Count { count } = mode
        && !(1..=max).contains(&count)
    {
        return Err(invalid("流程循环次数无效。"));
    }
    Ok(())
}

pub(super) fn validate_size(width: u32, height: u32) -> Result<(), StoreError> {
    if !(1..=3840).contains(&width) || !(1..=2160).contains(&height) {
        return Err(invalid("原始画面尺寸无效。"));
    }
    Ok(())
}

pub(super) fn validate_region(region: OcrRegion) -> Result<(), StoreError> {
    validate_size(region.width, region.height)?;
    if !region.rect.fits(region.width, region.height) {
        return Err(invalid("OCR 区域不在标定画面内。"));
    }
    Ok(())
}
