use crate::{
    Rect, StoreError, atomic,
    delay_store::{DelayStrategy, DelayStrategyConfig, MultiCandidatePolicy},
    invalid,
};
use serde::{Deserialize, Serialize, de::Error as _};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

// SPEC-21/9C：只共享定点词表和解析规则，读取配置不需要加载搜索引擎。
#[path = "../../filter_names.rs"]
mod filter_names;

/// SPEC-08：现行御三家策略表和样本桶允许的全国图鉴号。
pub const STARTER_SPECIES: [u32; 3] = [387, 390, 393];
const DEFAULT_SHINY_THRESHOLD: f64 = 4.0;
const DEFAULT_STARTER_SHINY_THRESHOLD: f64 = 5.0;
const FRAME_1080P: (u32, u32) = (1920, 1080);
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

// SPEC-9C/22：Serde 的结构体可按字段顺序接收数组，包括 ["infinite"]。配置契约按名称
// 读写，flatten 只允许对象。磁盘文件在解码前检查各层重名，避免先转 Value 合并字段。
#[derive(Deserialize)]
struct JsonObject<T> {
    #[serde(flatten)]
    value: T,
}

fn named_object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    JsonObject::deserialize(deserializer).map(|object| object.value)
}

// SPEC-9C：选项只读字符串，避免把 {"script":null} 当作从脚本开始。仍由原枚举解析旧别名。
fn enum_name<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    let name = String::deserialize(deserializer)?;
    T::deserialize(serde::de::IntoDeserializer::into_deserializer(name))
}

/// OCR 区域和标定该区域所用的原始画面尺寸。单位均为像素。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrRegion {
    /// 标定帧宽度。
    pub width: u32,
    /// 标定帧高度。
    pub height: u32,
    /// 原始帧裁剪范围，保存时必须在标定画面内。
    #[serde(deserialize_with = "named_object")]
    pub rect: Rect,
}

/// 在指定视频尺寸上解析后的 OCR 区域。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedOcrRegion {
    /// 源像素位置。未设置且无默认区域时返回零尺寸。
    pub rect: Rect,
    /// 区域是否来自默认配置。
    pub is_default: bool,
}

#[derive(Serialize, Deserialize)]
struct Regions {
    version: u32,
    #[serde(deserialize_with = "deserialize_regions")]
    regions: BTreeMap<String, OcrRegion>,
}

// SPEC-24: 废弃的训练家证框连旧值也不校验，避免阻塞其他 OCR 框加载。
fn deserialize_regions<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, OcrRegion>, D::Error> {
    let mut regions = Map::<String, Value>::deserialize(deserializer)?;
    regions.remove("displayTid");
    // SPEC-24/9C：先移除已退役的字段，再校验其余框，避免错误的坐标数组在下一次编辑时被写回。
    if regions.values().any(|region| !region.is_object()) {
        return Err(D::Error::custom("OCR 区域必须为对象"));
    }
    serde_json::from_value(Value::Object(regions)).map_err(D::Error::custom)
}

/// 一种目标宝可梦和按 OR 匹配的筛选条件组。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HuntTarget {
    /// 全国图鉴编号。
    pub species: u32,
    /// 按前端格式保留条件组，组中各字段为 AND。细项由定点预检解释。
    pub groups: Vec<Map<String, Value>>,
}

impl Default for HuntTarget {
    fn default() -> Self {
        Self {
            species: 387,
            groups: vec![Map::from_iter([("shiny".into(), Value::from("either"))])],
        }
    }
}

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

/// 工作流启动方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartPoint {
    /// 从脚本开始。
    Script,
    /// 从测种开始。
    #[default]
    Capture,
    /// 从已有 Seed 校正开始，限定点模式。
    Correction,
}

/// 工作流轮次数设置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LoopMode {
    /// 运行一轮。
    #[default]
    Once,
    /// 运行指定轮数。
    Count {
        /// 计划轮数，保存时至少为 1。
        count: u32,
    },
    /// 直到停止事件。
    Infinite,
}

/// 前端定点 Delay 策略，配方中使用的默认值由流程结合校准样本决定。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HuntDelay {
    /// 估算方法，序列化时用前端策略名。
    #[serde(with = "frontend_strategy")]
    pub strategy: DelayStrategy,
    /// 基准 Delay（帧）。
    pub base: u32,
    /// 上次回显的预计 Delay（帧），下一轮由运行逻辑重新计算。
    pub next_estimate: u32,
    /// 最近有效的观测轮数。
    pub window: usize,
    /// 多候选轮的计算方式，默认为忽略。
    #[serde(
        default,
        deserialize_with = "optional_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub multi_candidate_policy: Option<MultiCandidatePolicy>,
    /// EMA 的最新一轮权重，默认 `0.5`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ewma_alpha: Option<f64>,
    /// 密集区间宽度（帧），默认 `2`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dense_interval_width: Option<u32>,
    /// 校准建议基准值（帧），仅用于显示。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_base: Option<u32>,
    /// SPEC-9C：跨版本编辑其他物种、模式和阈值时保留未知策略参数。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// SPEC-9C：省略或 null 保留缺省多候选策略，显式选择按字符串枚举读取。
fn optional_policy<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MultiCandidatePolicy>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|name| {
            MultiCandidatePolicy::deserialize(serde::de::IntoDeserializer::into_deserializer(name))
        })
        .transpose()
}

mod frontend_strategy {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        strategy: &DelayStrategy,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let name = match strategy {
            DelayStrategy::Fixed => "fixed",
            DelayStrategy::Last => "last",
            DelayStrategy::Mode => "mode",
            DelayStrategy::Median => "median",
            DelayStrategy::Mean => "rolling",
            DelayStrategy::Ema => "ema",
            DelayStrategy::TrimmedMean => "trimmed",
            DelayStrategy::DenseInterval => "dense",
        };
        serializer.serialize_str(name)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DelayStrategy, D::Error> {
        enum_name(deserializer)
    }
}

impl Default for HuntDelay {
    fn default() -> Self {
        Self {
            strategy: DelayStrategy::Fixed,
            base: 100,
            next_estimate: 100,
            window: 5,
            multi_candidate_policy: None,
            ewma_alpha: None,
            dense_interval_width: None,
            recommended_base: None,
            extra: Map::new(),
        }
    }
}

impl HuntDelay {
    /// 转换为不含前端展示字段的 Delay 策略。窗口或 EMA 参数非法时返回错误。
    pub fn strategy_config(&self) -> Result<DelayStrategyConfig, StoreError> {
        let config = DelayStrategyConfig {
            strategy: self.strategy,
            baseline_delay: self.base,
            multi_candidate_policy: self.multi_candidate_policy.unwrap_or_default(),
            window_size: self.window,
            ewma_alpha: self.ewma_alpha.unwrap_or(0.5),
            dense_interval_width: self.dense_interval_width.unwrap_or(2),
            extra: Map::new(),
        };
        config.validate()?;
        Ok(config)
    }

    /// 仅按影响估算的参数识别缺省策略，回显的估算值不代表主动编辑。
    pub fn is_default(&self) -> bool {
        self.strategy == DelayStrategy::Fixed
            && self.base == 100
            && self.window == 5
            && self.multi_candidate_policy.unwrap_or_default() == MultiCandidatePolicy::Ignore
            && self.ewma_alpha.unwrap_or(0.5) == 0.5
            && self.dense_interval_width.unwrap_or(2) == 2
    }
}

/// 本轮反查校正设置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HuntCorrection {
    /// 校正所能搜索的最大 RNG 帧数。
    pub max_adv: u32,
    /// 校正尝试次数。
    pub attempts: u32,
    /// 校正失败策略，`nextRound` 或 `reseed`。
    pub on_fail: String,
    /// 重新测种尝试次数。
    pub reseed_attempts: u32,
}

impl Default for HuntCorrection {
    fn default() -> Self {
        Self {
            max_adv: 900_000,
            attempts: 2,
            on_fail: "nextRound".into(),
            reseed_attempts: 1,
        }
    }
}

/// 玩家游戏版本与训练家 ID 档案。旧配置缺省时使用双版本通用和 `12345 / 54321`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HuntTrainerProfile {
    /// `BD` 为晶灿钻石，`SP` 为明亮珍珠，`BDSP` 为双版本通用。
    pub version: String,
    /// 玩家 16 位表 ID，范围 `0..=65535`。
    pub tid: u16,
    /// 玩家 16 位里 ID，范围 `0..=65535`。
    pub sid: u16,
}

impl Default for HuntTrainerProfile {
    fn default() -> Self {
        // SPEC-32: 缺少档案的旧配置继续使用原来的候选版本及 PID 展示规则。
        Self {
            version: "BDSP".into(),
            tid: 12345,
            sid: 54321,
        }
    }
}

/// 已规范化的定点流程设置。仓库管理 Delay 策略的物种归属，流程预检验证运行条件。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HuntConfig {
    /// 目标物种与筛选组。
    #[serde(deserialize_with = "named_object")]
    pub target: HuntTarget,
    /// 玩家版本与 ID，启动时冻结供候选搜索和反查使用。
    #[serde(deserialize_with = "named_object")]
    pub profile: HuntTrainerProfile,
    /// Seed 配置文件名。
    pub seed_config_id: String,
    /// 搜索范围（RNG 帧）。
    pub range: u32,
    /// 最大等待帧数。
    pub max_wait: u32,
    /// 起点。
    #[serde(deserialize_with = "enum_name")]
    pub start: StartPoint,
    /// 循环方式。
    #[serde(rename = "loop", deserialize_with = "named_object")]
    pub loop_mode: LoopMode,
    /// 当前物种的普通 Delay 策略，随目标切换更新。
    pub delay: HuntDelay,
    /// `delay` 的实际归属物种，无独立配置时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_species: Option<u32>,
    /// 已保存的普通 Delay 策略，以全国图鉴号为键。
    pub delays_by_species: BTreeMap<u32, HuntDelay>,
    /// 已保存的御三家 Delay 策略，以全国图鉴号 `387`/`390`/`393` 为键。
    pub starter_delays_by_species: BTreeMap<u32, HuntDelay>,
    /// 反查窗口（帧）。
    pub reverse_window: u32,
    /// 插槽到脚本路径的映射。
    #[serde(deserialize_with = "HuntConfig::deserialize_scripts")]
    pub scripts: BTreeMap<String, Option<String>>,
    /// 命中闪光时由独占手柄长按截图键 5000 毫秒。
    #[serde(default = "HuntConfig::default_true")]
    pub auto_record_on_shiny: bool,
    /// 是否使用御三家托管配方。
    pub starter_auto: bool,
    /// 普通定点判闪阈值（秒），`0` 关闭自动 OCR 判闪。
    pub shiny_threshold_sec: f64,
    /// 御三家独立判闪阈值（秒）。
    pub starter_shiny_threshold_sec: f64,
    /// 队首同步模式，`off`/`noSync`/`sync`。
    pub sync_mode: String,
    /// 队首同步性格名。
    pub sync_nature: String,
    /// 是否开启逃跑续搜。
    pub escape_continue: bool,
    /// 反查校正参数。
    #[serde(deserialize_with = "named_object")]
    pub correction: HuntCorrection,
    /// 过场预留 RNG 帧数。
    pub transition_reserve: u32,
    /// 其余前端兼容字段，例如 `transitionConfigId` 或 `existingSeed`。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for HuntConfig {
    fn default() -> Self {
        Self {
            target: HuntTarget::default(),
            profile: HuntTrainerProfile::default(),
            seed_config_id: "config_bebe.json".into(),
            range: 100_000,
            max_wait: 500,
            start: StartPoint::Capture,
            loop_mode: LoopMode::Once,
            delay: HuntDelay::default(),
            delay_species: None,
            delays_by_species: BTreeMap::new(),
            starter_delays_by_species: BTreeMap::new(),
            reverse_window: 500,
            scripts: BTreeMap::new(),
            auto_record_on_shiny: true,
            starter_auto: false,
            shiny_threshold_sec: DEFAULT_SHINY_THRESHOLD,
            starter_shiny_threshold_sec: DEFAULT_STARTER_SHINY_THRESHOLD,
            sync_mode: "off".into(),
            sync_nature: String::new(),
            escape_continue: false,
            correction: HuntCorrection::default(),
            transition_reserve: 500_000,
            extra: Map::new(),
        }
    }
}

impl HuntConfig {
    fn default_true() -> bool {
        true
    }

    fn deserialize_scripts<'de, D: serde::Deserializer<'de>>(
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
    fn from_request(raw: Value, saved: Option<&Self>) -> Result<Self, StoreError> {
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

    fn import_current_delay(&mut self) {
        // SPEC-9C：未分表的当前普通策略只初始化空槽，回显的默认 100 不是用户选择。
        if self.delay_species.is_some() || !self.delay.is_default() {
            self.delays_by_species
                .entry(self.delay_species.unwrap_or(self.target.species))
                .or_insert_with(|| self.delay.clone());
        }
    }

    fn attach_delay(&mut self) {
        let delay = self.delays_by_species.get(&self.target.species);
        self.delay = delay.cloned().unwrap_or_default();
        self.delay_species = delay.map(|_| self.target.species);
    }

    fn validate(&self) -> Result<(), StoreError> {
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

/// 修改某个物种的单个 Delay 策略，适用于运行页快捷配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HuntDelayUpdate {
    /// 目标物种全国图鉴号。
    pub species: u32,
    /// `true` 修改御三家策略，`false` 修改该物种普通定点策略。
    pub starter: bool,
    /// 完整 Delay 策略参数。
    pub delay: HuntDelay,
}

/// TID 流程持久配置。
// SPEC-24: 取名后由玩家人工核对，Serde 安全忽略旧文件的 OCR 开关。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TidConfig {
    /// Display TID 列表，单位为整数 ID，取值 `0..=999999`。
    #[serde(deserialize_with = "tid_targets")]
    pub targets: Vec<u32>,
    /// 识别用 Seed 配置文件名。
    pub seed_config_id: String,
    /// 搜索范围（RNG 帧）。
    pub range: u32,
    /// 触发 Delay（帧）。
    pub delay: u32,
    /// 起点，仅接受脚本或测种。
    #[serde(deserialize_with = "enum_name")]
    pub start: StartPoint,
    /// 循环方式。
    #[serde(rename = "loop", deserialize_with = "named_object")]
    pub loop_mode: LoopMode,
    /// TID 脚本路径映射，常用 `seed`/`naming`。
    pub scripts: BTreeMap<String, Option<String>>,
    /// 测种失败后可重试的次数（0–99）。
    pub capture_retries: u32,
}

impl Default for TidConfig {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            seed_config_id: "config_munchlax.json".into(),
            range: 300,
            delay: 0,
            start: StartPoint::Script,
            loop_mode: LoopMode::Once,
            scripts: BTreeMap::from([("seed".into(), None), ("naming".into(), None)]),
            capture_retries: 0,
        }
    }
}

impl TidConfig {
    fn normalize(mut self) -> Result<Self, StoreError> {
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

/// SPEC-22/9C：校验后的 TID 启动候选。目标去重且空白脚本槽已清空，丢弃候选不改变磁盘。
pub struct PendingTid {
    path: PathBuf,
    config: TidConfig,
}

impl PendingTid {
    /// 冻结运行参数时读取即将提交的同一份配置，范围与 Delay 的单位为 RNG 帧。
    pub fn config(&self) -> &TidConfig {
        &self.config
    }

    /// 接管及工作线程准备成功后复核原件并原子写入一次，失败时保留原文件。
    pub fn commit(self) -> Result<TidConfig, StoreError> {
        // SPEC-22/9C：接管可能阻塞，不能用接管前的检查放行后来损坏的文件或直接保存的旧草稿。
        ConfigStore::saved_tid(&self.path)?;
        atomic::write_json(&self.path, &self.config, false)?;
        Ok(self.config)
    }
}

fn tid_targets<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<u32>, D::Error> {
    Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .map(|value| {
            if let Some(number) = value.as_u64().and_then(|number| u32::try_from(number).ok()) {
                return Ok(number);
            }
            if let Some(text) = value.as_str().map(str::trim)
                && (1..=6).contains(&text.len())
                && text.bytes().all(|b| b.is_ascii_digit())
            {
                return text.parse().map_err(D::Error::custom);
            }
            Err(D::Error::custom(
                "Display TID 必须为整数或由 1–6 位数字组成。",
            ))
        })
        .collect()
}

// SPEC-9C: 磁盘持久化格式必须显式保存独立御三家阈值与物种 Delay 表。
// IPC 草稿由 HuntConfig::from_request 在补默认值前核对必填字段，只有已有文件走此预检。
fn validate_persisted_hunt_format(value: &Value) -> Result<(), StoreError> {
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

fn request_error(detail: impl std::fmt::Display) -> StoreError {
    let detail = detail.to_string();
    invalid(format!(
        "{}，{HUNT_REQUEST_REJECTED}。请重新打开定点页面读取当前配置后再提交。",
        detail.trim_end_matches('。')
    ))
}

/// 全量草稿中 Delay 表的语义，由 IPC 请求是否携带更新列表决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftDelays {
    /// 现行调用提交了 `delayUpdates`（含空列表）：玩家修改全部列在更新里。
    /// 草稿中的两张 Delay 表、顶层 `delay` 与 `delaySpecies` 只是回显，不初始化任何槽（SPEC-09）。
    Explicit,
    /// 旧调用只提交 `starterDelayUpdates`：仍可用草稿首次填入当前物种的普通空槽。
    LegacyOrdinary,
    /// 旧调用未提交任何更新表：另可在托管模式下首次填入当前物种的专属空槽。
    Legacy,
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

/// 已合并、尚未写盘的定点设置。调用方在同一编辑锁内完成估算、预检和响应构造。
pub struct PendingHunt {
    path: PathBuf,
    config: HuntConfig,
    /// 本次主动提交的（图鉴号，托管模式），含兼容调用首次初始化的槽位。
    pub updated: BTreeSet<(u32, bool)>,
}

impl PendingHunt {
    /// 返回同一次合并的候选快照，预检或估算失败时直接丢弃事务即可。
    pub fn config(&self) -> &HuntConfig {
        &self.config
    }

    /// SPEC-26/9C：按本次事务读取的托管开关应用建议阈值（秒），不改变其他字段或 Delay 槽。
    /// 复用完整配置的阈值范围。校验失败时丢弃事务，不提交原文件。
    pub fn apply_calibration(mut self, seconds: f64) -> Result<Self, StoreError> {
        if self.config.starter_auto {
            self.config.starter_shiny_threshold_sec = seconds;
        } else {
            self.config.shiny_threshold_sec = seconds;
        }
        self.config.validate().map_err(request_error)?;
        Ok(self)
    }

    /// SPEC-09：只刷新已有策略的预计帧数，不为回退新建槽。估算失败时丢弃候选，磁盘不变。
    pub fn refresh_estimates<E>(
        &mut self,
        estimate: impl Fn(u32, bool, &HuntDelay) -> Result<u32, E>,
    ) -> Result<(), E> {
        for (starter, table) in [
            (false, &mut self.config.delays_by_species),
            (true, &mut self.config.starter_delays_by_species),
        ] {
            for (&id, policy) in table {
                policy.next_estimate = estimate(id, starter, policy)?;
            }
        }
        self.config.attach_delay();
        Ok(())
    }

    /// SPEC-9C：复核原件后用一次原子替换提交全部变更，失败时原文件保持不变。
    pub fn commit(self) -> Result<HuntConfig, StoreError> {
        // SPEC-08/9C：普通定点和托管共用一个文件，接管期间损坏也要保留现场供玩家备份。
        ConfigStore::saved_hunt(&self.path)?;
        atomic::write_json(&self.path, &self.config, false)?;
        Ok(self.config)
    }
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
    fn saved_hunt(path: &Path) -> Result<Option<HuntConfig>, StoreError> {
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
        let Some(value) = value else {
            return Ok(None);
        };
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

    // SPEC-22/9C：页面可跨页缓存草稿。提交前按读取时的同一规则检查现有文件，避免
    // 完整草稿覆盖后来损坏的原件。旧版缺省字段仍可读取，只有文件不存在才按首次建档处理。
    fn saved_tid(path: &Path) -> Result<Option<TidConfig>, StoreError> {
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

    fn notification_path(&self, qq: bool) -> PathBuf {
        self.root.join(if qq {
            "qq-notifications.json"
        } else {
            "notifications.json"
        })
    }
}

fn validate_size(width: u32, height: u32) -> Result<(), StoreError> {
    if !(1..=3840).contains(&width) || !(1..=2160).contains(&height) {
        return Err(invalid("原始画面尺寸无效。"));
    }
    Ok(())
}

fn validate_region(region: OcrRegion) -> Result<(), StoreError> {
    validate_size(region.width, region.height)?;
    if !region.rect.fits(region.width, region.height) {
        return Err(invalid("OCR 区域不在标定画面内。"));
    }
    Ok(())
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
