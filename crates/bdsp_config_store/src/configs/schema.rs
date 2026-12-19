use super::compat::{enum_name, frontend_strategy, named_object, optional_policy, tid_targets};
use crate::{
    Rect, StoreError,
    delay_store::{DelayStrategy, DelayStrategyConfig, MultiCandidatePolicy},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

const DEFAULT_SHINY_THRESHOLD: f64 = 4.0;
const DEFAULT_STARTER_SHINY_THRESHOLD: f64 = 5.0;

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

/// 玩家游戏版本与训练家 ID 档案。缺省时使用晶灿钻石和 `12345 / 54321`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HuntTrainerProfile {
    /// `BD` 为晶灿钻石，`SP` 为明亮珍珠。
    pub version: String,
    /// 玩家 16 位表 ID，范围 `0..=65535`。
    pub tid: u16,
    /// 玩家 16 位里 ID，范围 `0..=65535`。
    pub sid: u16,
}

/// 快捷道具方向。方向值按游戏手柄的上、右、下、左编码保存。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SaveLayoutDirection {
    /// 上方向，注入值为 1。
    Up,
    /// 右方向，注入值为 2。
    Right,
    /// 下方向，注入值为 3。
    Down,
    /// 左方向，注入值为 4。
    Left,
}

/// 玩家存档中的快捷道具布局。省略字段表示沿用脚本默认值。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SaveLayout {
    /// 钓竿方向，按上、右、下、左编码为 1–4。
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_optional"
    )]
    pub rod: Option<SaveLayoutDirection>,
    /// 单车方向，按上、右、下、左编码为 1–4。
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_optional"
    )]
    pub bike: Option<SaveLayoutDirection>,
    /// 大师球在扔球界面中的位置，范围为 1–30。
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_optional"
    )]
    pub master_ball: Option<u8>,
}

fn deserialize_save_layout<'de, D>(deserializer: D) -> Result<SaveLayout, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let object = Map::<String, Value>::deserialize(deserializer)?;
    serde_json::from_value(Value::Object(object)).map_err(serde::de::Error::custom)
}

fn deserialize_non_null_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Err(serde::de::Error::custom("布局字段不能为 null"));
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

impl Default for HuntTrainerProfile {
    fn default() -> Self {
        // SPEC-32: 缺少档案时使用 BD，候选版本和 PID 展示规则保持确定。
        Self {
            version: "BD".into(),
            tid: 12345,
            sid: 54321,
        }
    }
}

/// BDSP 模块共享的玩家存档条目。`tid` 与 `sid` 的单位为 16 位游戏 ID。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TrainerSave {
    /// 存档标识，保存时会去除首尾空白。
    pub id: String,
    /// 玩家可见的存档名称，保存时会去除首尾空白。
    pub name: String,
    /// 游戏版本，只接受 `BD` 或 `SP`。
    pub version: String,
    /// 玩家表 ID，范围为 `0..=65535`。
    pub tid: u16,
    /// 玩家里 ID，范围为 `0..=65535`。
    pub sid: u16,
    /// 玩家快捷道具布局。旧版文件缺少此字段时视为空布局。
    #[serde(default, deserialize_with = "deserialize_save_layout")]
    pub layout: SaveLayout,
}

/// BDSP 模块共享的存档列表及当前活动存档。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TrainerSaves {
    /// 当前活动存档的 `id`。
    pub active: String,
    /// 共享存档列表，保存时校验为 1–20 项。
    pub saves: Vec<TrainerSave>,
}

impl Default for TrainerSaves {
    fn default() -> Self {
        Self {
            active: "1".into(),
            saves: vec![TrainerSave {
                id: "1".into(),
                name: "存档 1".into(),
                version: "BD".into(),
                tid: 12345,
                sid: 54321,
                layout: SaveLayout::default(),
            }],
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
    /// 自动测种与校正前先按 L 唤醒暗屏，等画面恢复后再开始识别眼睛。
    #[serde(default = "HuntConfig::default_true")]
    pub wake_before_capture: bool,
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
            wake_before_capture: true,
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
    /// 自动测种前先按 L 唤醒暗屏，等画面恢复后再开始识别眼睛。缺省为开启。
    pub wake_before_capture: bool,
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
            wake_before_capture: true,
        }
    }
}
