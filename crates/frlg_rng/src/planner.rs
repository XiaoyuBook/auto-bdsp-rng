//! 自动方案：按个体值总和从高到低分层搜索目标，在每层选所需帧数最少的启动路线
//! （原版 `automation/planner.py` 的 `search_best_plan`、`_direct_plan` 与 `support.py`）。
//!
//! 请求字段、校验顺序、错误文字和输出 JSON 与原版 `AutoSearchRequest`、`PlanSearchResult.to_dict()` 一致。

use std::ops::ControlFlow;

use serde_json::{Value, json};

use crate::{
    data::{self, NATURES, SHININESS, TYPES, python_int},
    initial_seed::InitialSeedError,
    seed_mode::{
        Console, GameSettings, InitialSeedResult, frame_to_ms, initial_seed_results,
        ms_to_time_str, seed_mode_settings, select_seed_mode_text, settings_seed_mode,
    },
    seed_table::SeedTable,
    target::{SearcherResult, TargetError, TargetQuery, each_target, python_repr, tier_plan},
};

pub const SUPPORTED_GAMES: [&str; 8] = [
    "fr_nx",
    "fr_nx2",
    "lg_nx",
    "lg_nx2",
    "fr_jpn_nx",
    "fr_jpn_nx2",
    "lg_jpn_nx",
    "lg_jpn_nx2",
];

/// 自动搜索请求。数值字段保留原版允许的整数范围，由 [`PlanRequest::validate`] 检查。
/// JSON 字段为驼峰命名，缺省项取 [`PlanRequest::default`]。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct PlanRequest {
    pub game: String,
    pub tid: i64,
    pub sid: i64,
    pub method: String,
    pub category: String,
    pub location: String,
    pub pokemon: String,
    pub max_advances: i64,
    pub min_advances: i64,
    pub iv_min: Vec<i64>,
    pub iv_max: Vec<i64>,
    pub shiny: String,
    pub nature: String,
    pub gender: String,
    pub ability: String,
    pub hidden_type: String,
    pub initial_seed_result_count: i64,
    pub max_iv_combinations: i64,
    pub seed_mode: Option<i64>,
    pub direct_mode: bool,
    pub direct_seed: Option<String>,
    pub direct_advances: Option<i64>,
    /// 只保留可进化为三节形态的土龙弟弟（PID 是 100 的倍数）。
    pub dunsparce_three_segment: bool,
}

impl Default for PlanRequest {
    fn default() -> Self {
        Self {
            game: "fr_nx".into(),
            tid: 0,
            sid: 0,
            method: "Static 1".into(),
            category: String::new(),
            location: String::new(),
            pokemon: String::new(),
            max_advances: 100_000,
            min_advances: 0,
            iv_min: vec![0; 6],
            iv_max: vec![31; 6],
            shiny: "Star/Square".into(),
            nature: "Any".into(),
            gender: "Any".into(),
            ability: "Any".into(),
            hidden_type: "Any".into(),
            initial_seed_result_count: 1,
            max_iv_combinations: 25_000_000,
            seed_mode: None,
            direct_mode: false,
            direct_seed: None,
            direct_advances: None,
            dunsparce_three_segment: false,
        }
    }
}

/// 方案失败的原因，`python_type` 为原版异常类名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    Value(String),
    NoMatchingTarget(String),
    NoReachablePlan(String),
    WorkLimit,
    Cancelled,
}

impl PlanError {
    pub fn python_type(&self) -> &'static str {
        match self {
            Self::Value(_) => "ValueError",
            Self::NoMatchingTarget(_) => "NoMatchingTargetError",
            Self::NoReachablePlan(_) => "NoReachablePlanError",
            Self::WorkLimit => "SearchWorkLimitError",
            Self::Cancelled => "SearchCancelledError",
        }
    }
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Value(m) | Self::NoMatchingTarget(m) | Self::NoReachablePlan(m) => f.write_str(m),
            Self::WorkLimit => f.write_str(crate::target::WORK_LIMIT_MESSAGE),
            Self::Cancelled => f.write_str("搜索已由用户取消"),
        }
    }
}

impl std::error::Error for PlanError {}

impl From<TargetError> for PlanError {
    fn from(error: TargetError) -> Self {
        match error {
            TargetError::Cancelled => Self::Cancelled,
            TargetError::Value(message) => Self::Value(message),
            TargetError::WorkLimit => Self::WorkLimit,
        }
    }
}

fn value_error(message: impl Into<String>) -> PlanError {
    PlanError::Value(message.into())
}

const STATIC_CATEGORIES: [&str; 8] = [
    "Starter",
    "Fossil",
    "Gift",
    "GameCorner",
    "Stationary",
    "Legend",
    "Event",
    "Roaming",
];

/// 2.0 脚本实现的定点目标（原版 `static_targets.py`）。
pub fn static_targets(game: &str, category: &str) -> &'static [&'static str] {
    let fire_red = game.to_lowercase().starts_with("fr");
    if !fire_red && !game.to_lowercase().starts_with("lg") {
        return &[];
    }
    match category {
        "Starter" => &["Bulbasaur", "Charmander", "Squirtle"],
        "Fossil" => &["Omanyte", "Kabuto", "Aerodactyl"],
        "Gift" => &[
            "Hitmonlee",
            "Hitmonchan",
            "Magikarp",
            "Lapras",
            "Eevee",
            "Togepi",
        ],
        "Stationary" => &["Hypno", "Electrode", "Snorlax"],
        "Legend" => &["Articuno", "Zapdos", "Moltres", "Mewtwo"],
        "Event" => &["Lugia", "Ho-Oh", "Deoxys"],
        "Roaming" => &["Raikou", "Entei", "Suicune"],
        "GameCorner" if fire_red => &["Abra", "Clefairy", "Scyther", "Dratini", "Porygon"],
        "GameCorner" => &["Abra", "Clefairy", "Pinsir", "Dratini", "Porygon"],
        _ => &[],
    }
}

/// 2.0 定点流程的类别列表。
pub fn static_categories() -> &'static [&'static str] {
    &STATIC_CATEGORIES
}

fn is_supported_static_target(game: &str, category: &str, pokemon: &str) -> bool {
    static_targets(game, category).contains(&pokemon)
}

/// 路线的支持程度（原版 `support.py`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteSupport {
    /// `baseline_118`、`experimental` 或 `unsupported`。
    pub level: &'static str,
    pub summary: &'static str,
    pub can_start: bool,
}

const fn support(level: &'static str, summary: &'static str, can_start: bool) -> RouteSupport {
    RouteSupport {
        level,
        summary,
        can_start,
    }
}

/// 按方法、类别和地点判定能否启动自动流程。
pub fn route_support(
    method: &str,
    category: &str,
    location: &str,
    game: Option<&str>,
    pokemon: Option<&str>,
) -> RouteSupport {
    let wild = method.trim().to_lowercase().contains("wild");
    if !wild {
        let supported = match (game, pokemon) {
            (Some(game), Some(pokemon)) if !game.is_empty() && !pokemon.is_empty() => {
                is_supported_static_target(game, category, pokemon)
            }
            _ => false,
        };
        if !supported {
            return support(
                "unsupported",
                "该游戏版本、静态类别与宝可梦组合不在 2.0 支持白名单中。",
                false,
            );
        }
        if category == "Roaming" {
            return support(
                "baseline_118",
                "2.0 游走流程；按截断 IV 规则搜索，运行前确认存档的御三家对应所选游走兽。",
                true,
            );
        }
        return support(
            "baseline_118",
            "2.0 定点流程基线；仍需按具体目标完成实机验收。",
            true,
        );
    }
    let category = category.to_lowercase();
    if category == "rocksmash" {
        return support(
            "unsupported",
            "2.0 主脚本明确暂不支持碎岩；只允许搜索，不开放自动运行。",
            false,
        );
    }
    let normalized = location.trim().to_lowercase();
    let safari = [
        "safari zone center",
        "kanto safari zone middle",
        "狩猎地带 中央区",
        "safari zone east",
        "kanto safari zone area 1 east",
        "狩猎地带 第1区东部",
        "safari zone north",
        "kanto safari zone area 2 north",
        "狩猎地带 第2区北部",
        "safari zone west",
        "kanto safari zone area 3 west",
        "狩猎地带 第3区西部",
    ]
    .contains(&normalized.as_str());
    if !safari {
        return support(
            "baseline_118",
            "2.0 普通野生流程基线；自动路线按现有支持白名单判定。",
            true,
        );
    }
    match category.as_str() {
        "grass" => support(
            "baseline_118",
            "2.0 已实现中央/东/北/西区草丛路线，可生成并启动。",
            true,
        ),
        "oldrod" | "goodrod" | "superrod" | "rod" => support(
            "baseline_118",
            "2.0 已实现狩猎区三种钓竿路线，可生成并启动。",
            true,
        ),
        "surfing" => support(
            "experimental",
            "2.0 未把狩猎区冲浪列入已声明范围；只允许生成计划，不开放运行。",
            false,
        ),
        _ => support(
            "unsupported",
            "该狩猎区地点与遭遇方式目前没有可验证的自动路线。",
            false,
        ),
    }
}

impl PlanRequest {
    fn species(&self) -> Result<u16, PlanError> {
        let id = data::species_id(&self.pokemon).map_err(PlanError::Value)?;
        Ok(u16::try_from(id).unwrap_or(0))
    }

    fn check_ids(&self) -> Result<(), PlanError> {
        if !(0..=65535).contains(&self.tid) {
            return Err(value_error("TID 必须在 0-65535 之间"));
        }
        if !(0..=65535).contains(&self.sid) {
            return Err(value_error("SID 必须在 0-65535 之间"));
        }
        Ok(())
    }

    fn check_ranges(&self) -> Result<(), PlanError> {
        if self.min_advances < 0 {
            return Err(value_error("最小 Advance 不能为负数"));
        }
        if self.max_advances < 0 {
            return Err(value_error("最大 Advance 不能为负数"));
        }
        if !self.direct_mode && self.min_advances > self.max_advances {
            return Err(value_error("最小 Advance 不能大于最大 Advance"));
        }
        // 下界与原版报错相同；上界是本应用加的硬上限（FR-33）。
        if self.initial_seed_result_count <= 0 {
            return Err(value_error("初始 Seed 候选数必须大于 0"));
        }
        if self.initial_seed_result_count > MAX_INITIAL_SEED_RESULTS {
            return Err(value_error(format!(
                "初始 Seed 候选数不能超过 {MAX_INITIAL_SEED_RESULTS}"
            )));
        }
        if self.max_iv_combinations <= 0 {
            return Err(value_error("搜索工作量上限必须大于 0"));
        }
        if self.max_iv_combinations > MAX_IV_COMBINATIONS {
            return Err(value_error(format!(
                "搜索工作量上限不能超过 {MAX_IV_COMBINATIONS}"
            )));
        }
        if self.seed_mode.is_some_and(|mode| !(0..=9).contains(&mode)) {
            return Err(value_error("Seed 模式必须在 0-9 之间"));
        }
        if self.iv_min.len() != 6 || self.iv_max.len() != 6 {
            return Err(value_error("个体值范围必须各包含 6 项"));
        }
        if self
            .iv_min
            .iter()
            .zip(&self.iv_max)
            .any(|(&lo, &hi)| !(0 <= lo && lo <= hi && hi <= 31))
        {
            return Err(value_error(
                "每项个体值必须满足 0 <= 最小值 <= 最大值 <= 31",
            ));
        }
        Ok(())
    }

    /// 与目标无关的格式与范围检查（TID/SID、帧数、候选数、Seed 模式、个体值向量），
    /// 是 [`Self::validate`] 的一部分，供保存尚未选定目标的搜索条件时使用。
    pub fn validate_basic(&self) -> Result<(), PlanError> {
        self.check_game()?;
        self.check_ids()?;
        self.check_ranges()?;
        self.check_filters()?;
        self.check_direct(self.direct_mode)
    }

    /// 原版 `AutoSearchRequest.validate()`：逐项检查，返回第一处错误。
    pub fn validate(&self) -> Result<(), PlanError> {
        self.check_game()?;
        self.check_ids()?;
        if self.game.contains("_jpn_") {
            if self.method != "Static 1"
                || self.category != "Starter"
                || !["Bulbasaur", "Charmander", "Squirtle"].contains(&self.pokemon.as_str())
            {
                return Err(value_error(
                    "日版当前只支持静态御三家（妙蛙种子/小火龙/杰尼龟）",
                ));
            }
            if !matches!(self.seed_mode, None | Some(0)) {
                return Err(value_error(
                    "日版御三家当前只有 mono_h_a Seed 表，请选择自动或模式 0",
                ));
            }
        }
        // 内置 Seed 表没有这个模式的启动设置时（如四份 Switch 表都没有模式 3 的 stereo_h_start），
        // 搜索注定落空，在跑个体值与 65536 个 Seed 之前就说明（FR-44）。
        if let Some(mode) = self.seed_mode
            && let Some(settings) = seed_mode_settings(mode as u8)
            && let Some(table) = SeedTable::bundled(&self.game)
            && !table
                .contiguous()
                .iter()
                .any(|(key, entries)| *key == settings.setting_key() && !entries.is_empty())
        {
            return Err(value_error(format!(
                "Seed 模式 {mode}（{}）在这个版本的 Seed 表里没有记录，请改选其他模式或自动",
                settings.setting_key()
            )));
        }
        self.check_ranges()?;
        let species = data::species_id(&self.pokemon).map_err(PlanError::Value)?;
        if !(1..=386).contains(&species) {
            return Err(value_error("全国图鉴编号必须在 1-386 之间"));
        }
        self.check_filters()?;
        if self.direct_mode {
            self.check_direct(true)?;
        }
        let wild = self.method.contains("Wild");
        if wild && self.location.is_empty() {
            return Err(value_error("野生搜索必须选择遭遇地点"));
        }
        if self.dunsparce_three_segment {
            if species != 206 || !wild {
                return Err(value_error("“可进化为三节形态”仅适用于野生土龙弟弟"));
            }
            if self.direct_mode {
                return Err(value_error("“可进化为三节形态”需要筛选搜索才能判定 PID"));
            }
        }
        if !wild && self.category == "Roaming" && !self.direct_mode {
            if self.method == "Static 2" {
                return Err(value_error(
                    "火红/叶绿游走兽不支持 Static 2，请使用 Static 1 或 Static 4",
                ));
            }
            if !["Star", "Square", "Star/Square"].contains(&self.shiny.as_str()) {
                return Err(value_error(
                    "游走搜索必须选择星形闪光、方形闪光或星形/方形闪光",
                ));
            }
            if self.iv_min[1] > 7 {
                return Err(value_error(
                    "游走兽的攻击个体值只能是 0-7，请降低攻击最低值",
                ));
            }
            if self.iv_min[2..].iter().any(|&v| v > 0) {
                return Err(value_error("游走兽的防御、特攻、特防和速度个体值固定为 0"));
            }
        }
        if !wild
            && !is_supported_static_target(
                &self.game,
                &self.category,
                &data::species_name(species as u16),
            )
        {
            return Err(value_error(format!(
                "2.0 不支持该版本的静态组合: {} / {}",
                self.category, self.pokemon
            )));
        }
        // 以下两项原版没有检查（FR-38）：直接指定的野生方案不经遭遇表，地点和方式会原样写进脚本；
        // 特性名不属于该物种时，搜索在枚举目标时才报错。
        if wild && self.direct_mode {
            let species = species as u16;
            if !data::encounter_species(&self.location, &self.category, &self.game)
                .contains(&species)
            {
                return Err(value_error(format!(
                    "野生遭遇不存在：{} / {} 没有 {}",
                    self.location, self.category, self.pokemon
                )));
            }
        }
        crate::target::resolve_ability(&self.ability, species as u16)
            .map_err(|error| value_error(error.to_string()))?;
        Ok(())
    }

    fn check_game(&self) -> Result<(), PlanError> {
        if !SUPPORTED_GAMES.contains(&self.game.as_str()) {
            return Err(value_error(format!(
                "首版只支持火红/叶绿 Switch 1/2，当前游戏为 {}",
                python_repr(&self.game)
            )));
        }
        Ok(())
    }

    /// 方法与各项筛选只能取原版的固定文字。
    fn check_filters(&self) -> Result<(), PlanError> {
        let methods = [
            "Static",
            "Static 1",
            "Static 2",
            "Static 4",
            "Wild",
            "Wild 1",
            "Wild 2",
            "Wild 4",
            "All Wild Methods",
        ];
        if !methods.contains(&self.method.as_str()) {
            return Err(value_error(format!(
                "不支持的 Ten Lines 方法: {}",
                self.method
            )));
        }
        if self.shiny != "Any" && !SHININESS.contains(&self.shiny.as_str()) {
            return Err(value_error(format!("不支持的闪光筛选: {}", self.shiny)));
        }
        if self.nature != "Any" && !NATURES.contains(&self.nature.as_str()) {
            return Err(value_error(format!("不支持的性格筛选: {}", self.nature)));
        }
        if !["Any", "M", "F", "-"].contains(&self.gender.as_str()) {
            return Err(value_error(format!("不支持的性别筛选: {}", self.gender)));
        }
        if self.hidden_type != "Any" && !TYPES.contains(&self.hidden_type.as_str()) {
            return Err(value_error(format!(
                "不支持的隐藏属性筛选: {}",
                self.hidden_type
            )));
        }
        Ok(())
    }

    /// 指定 Seed 与帧数。`required` 为假时只检查已填写的值（保存尚未启用的指定模式）。
    fn check_direct(&self, required: bool) -> Result<(), PlanError> {
        if required
            || self
                .direct_seed
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            let upper = self
                .direct_seed
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_uppercase();
            let raw = crate::seed_mode::strip_hex_prefix(&upper);
            if raw.is_none_or(|raw| raw.is_empty() || raw.chars().count() > 8 || !raw.is_ascii()) {
                return Err(value_error("指定 Seed 必须是十六进制数"));
            }
            let value = python_int(raw.expect("已检查"), 16)
                .ok_or_else(|| value_error("指定 Seed 必须是十六进制数"))?;
            if !(0..=0xFFFF).contains(&value) {
                return Err(value_error("指定 Seed 必须在 0000-FFFF 范围内"));
            }
        }
        if (required || self.direct_advances.is_some())
            && self.direct_advances.is_none_or(|advances| advances < 0)
        {
            return Err(value_error("指定消耗帧必须为非负整数"));
        }
        Ok(())
    }

    fn ivs(values: &[i64]) -> [u8; 6] {
        std::array::from_fn(|i| values.get(i).copied().unwrap_or(0) as u8)
    }

    fn console(&self) -> Console {
        Console::for_game(&self.game)
    }

    fn query(&self) -> TargetQuery {
        TargetQuery {
            game: self.game.clone(),
            tid: self.tid as u16,
            sid: self.sid as u16,
            method: self.method.clone(),
            category: self.category.clone(),
            location: self.location.clone(),
            pokemon: self.pokemon.clone(),
            shiny: self.shiny.clone(),
            nature: self.nature.clone(),
            gender: self.gender.clone(),
            ability: self.ability.clone(),
            hidden_type: self.hidden_type.clone(),
            iv_min: Self::ivs(&self.iv_min),
            iv_max: Self::ivs(&self.iv_max),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "game": self.game, "tid": self.tid, "sid": self.sid, "method": self.method,
            "category": self.category, "location": self.location, "pokemon": self.pokemon,
            "max_advances": self.max_advances, "min_advances": self.min_advances,
            "iv_min": self.iv_min, "iv_max": self.iv_max, "shiny": self.shiny,
            "nature": self.nature, "gender": self.gender, "ability": self.ability,
            "hidden_type": self.hidden_type,
            "initial_seed_result_count": self.initial_seed_result_count,
            "max_iv_combinations": self.max_iv_combinations, "seed_mode": self.seed_mode,
            "direct_mode": self.direct_mode, "direct_seed": self.direct_seed,
            "direct_advances": self.direct_advances,
            "dunsparce_three_segment": self.dunsparce_three_segment,
        })
    }
}

/// 选定的方案。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanResult {
    pub request: PlanRequest,
    pub target: SearcherResult,
    pub initial_seed: InitialSeedResult,
    pub iv_total: u32,
    pub route_support: RouteSupport,
    pub warnings: Vec<String>,
    pub matching_outcomes: usize,
    pub reachable_outcomes: usize,
    pub feasible_routes: usize,
}

fn settings_json(settings: &GameSettings) -> Value {
    json!({
        "sound": settings.sound, "button_mode": settings.button_mode,
        "seed_button": settings.seed_button, "extra_button": settings.extra_button,
    })
}

/// 原版 `round(x, 2)`：按十进制两位四舍六入五成双。
fn round2(value: f64) -> f64 {
    format!("{value:.2}").parse().expect("格式化的小数可以解析")
}

impl PlanResult {
    /// 路线设置对应的 2.0 Seed 模式。
    pub fn seed_mode(&self) -> Option<u8> {
        settings_seed_mode(&self.initial_seed.settings)
    }

    /// 与原版 `PlanSearchResult.to_dict()` 相同的结构。
    pub fn to_json(&self) -> Result<Value, PlanError> {
        let seed_mode = self
            .seed_mode()
            .ok_or_else(|| value_error("选中的初始 Seed 设置无法映射到 2.0 Seed 模式"))?;
        let t = &self.target;
        let r = &self.initial_seed;
        Ok(json!({
            "request": self.request.to_json(),
            "target": {
                "target_seed": t.target_seed, "method": t.method, "pokemon": t.pokemon,
                "level": t.level, "pid": t.pid, "shiny": t.shiny, "nature": t.nature,
                "ability": t.ability,
                "ivs": {
                    "hp": t.ivs[0], "attack": t.ivs[1], "defense": t.ivs[2],
                    "sp_attack": t.ivs[3], "sp_defense": t.ivs[4], "speed": t.ivs[5],
                },
                "hidden_type": t.hidden_type, "hidden_power": t.hidden_power, "gender": t.gender,
            },
            "initial_seed": {
                "seed": r.seed, "advances": r.advances, "total_frames": r.total_frames,
                "total_time": r.total_time, "seed_time": r.seed_time,
                "settings": settings_json(&r.settings),
            },
            "selection": {
                "iv_total": self.iv_total,
                "iv_average": round2(f64::from(self.iv_total) / 6.0),
                "rule": "highest_iv_total_then_lowest_advances",
            },
            "execution": {"seed_mode": seed_mode, "game_settings": settings_json(&r.settings)},
            "route_support": {
                "level": self.route_support.level, "summary": self.route_support.summary,
                "can_start": self.route_support.can_start,
            },
            "warnings": self.warnings,
            "search_summary": {
                "matching_outcomes": self.matching_outcomes,
                "reachable_outcomes": self.reachable_outcomes,
                "feasible_routes": self.feasible_routes,
            },
        }))
    }
}

fn request_support(request: &PlanRequest) -> Result<RouteSupport, PlanError> {
    let name = data::species_name(request.species()?);
    Ok(route_support(
        &request.method,
        &request.category,
        &request.location,
        Some(&request.game),
        Some(&name),
    ))
}

fn direct_plan(request: &PlanRequest) -> Result<PlanResult, PlanError> {
    let requested_mode = request.seed_mode.map(|m| m as u8);
    let selection = select_seed_mode_text(
        &request.game,
        request.direct_seed.as_deref().unwrap_or(""),
        requested_mode,
    )
    .map_err(|error| value_error(error.to_string()))?;
    let advances = request.direct_advances.unwrap_or(0);
    let frames = f64::from(selection.seed_time) / 16.0 + advances as f64;
    let initial = InitialSeedResult {
        seed: selection.seed.clone(),
        advances: advances as u64,
        total_frames: frames.round_ties_even() as i64,
        total_time: ms_to_time_str(frame_to_ms(frames, request.console())),
        seed_time: selection.seed_time,
        settings: selection.settings.clone(),
    };
    let ivs = PlanRequest::ivs(&request.iv_min);
    let target = SearcherResult {
        target_seed: selection.seed.clone(),
        method: if request.method.contains("Wild") {
            "Wild 1"
        } else {
            "Static 1"
        }
        .into(),
        pokemon: data::species_name(request.species()?),
        level: 0,
        pid: String::new(),
        shiny: request.shiny.clone(),
        nature: request.nature.clone(),
        ability: request.ability.clone(),
        ivs,
        hidden_type: request.hidden_type.clone(),
        hidden_power: 0,
        gender: request.gender.clone(),
    };
    let support = request_support(request)?;
    let mut warnings =
        vec!["指定 Seed/帧数模式未执行筛选搜索，直接使用用户输入的目标参数。".to_owned()];
    if request.seed_mode.is_none() {
        let display = if request.game.contains("_jpn_") {
            "10（日版 mono_h_a）".to_owned()
        } else {
            selection.seed_mode.to_string()
        };
        warnings.push(format!(
            "指定 Seed 在 {} 个模式中可达；已按启动等待最短选择 Seed 模式 {display}（{} ms）。",
            selection.reachable_mode_count, selection.seed_time
        ));
    }
    if !support.can_start {
        warnings.push(support.summary.to_owned());
    }
    Ok(PlanResult {
        request: request.clone(),
        target,
        initial_seed: initial,
        iv_total: request.iv_min.iter().map(|&v| v as u32).sum(),
        route_support: support,
        warnings,
        matching_outcomes: 1,
        reachable_outcomes: 1,
        feasible_routes: 1,
    })
}

type Candidate = (SearcherResult, InitialSeedResult, u32);

fn candidate_key(c: &Candidate) -> (i64, u64, u32, u16, &str, &str) {
    let (target, route, total) = c;
    (
        -i64::from(*total),
        route.advances,
        route.seed_time,
        u16::from_str_radix(&route.seed, 16).unwrap_or(0),
        &target.target_seed,
        &target.pid,
    )
}

/// 土龙弟弟的 PID 是 100 的倍数时，传到第四世代后可进化为三节形态。
pub fn is_three_segment_dunsparce_pid(pid: u32) -> bool {
    pid.is_multiple_of(100)
}

/// 搜索工作量的硬上限，与原版缺省值相同；只能调低（FR-33）。
pub const MAX_IV_COMBINATIONS: i64 = 25_000_000;
/// 每个目标取的初始 Seed 候选数上限（原版缺省 1）。
pub const MAX_INITIAL_SEED_RESULTS: i64 = 100;
/// 单层去重后的候选上限。超出时按工作量超限停止，避免内存随不可达条件无界增长（FR-33）。
pub const MAX_TIER_CANDIDATES: usize = 1_000_000;

/// 自动方案：个体值总和最高者优先，同层再选所需帧数最少的路线。
pub fn search_best_plan(
    request: &PlanRequest,
    cancelled: &dyn Fn() -> bool,
) -> Result<PlanResult, PlanError> {
    search_with_tier_limit(request, cancelled, MAX_TIER_CANDIDATES)
}

fn search_with_tier_limit(
    request: &PlanRequest,
    cancelled: &dyn Fn() -> bool,
    tier_limit: usize,
) -> Result<PlanResult, PlanError> {
    request.validate()?;
    if request.direct_mode {
        return direct_plan(request);
    }
    let query = request.query();
    let requested_settings = request
        .seed_mode
        .map(|m| seed_mode_settings(m as u8).expect("已校验"));
    let mut selected: Option<Candidate> = None;
    let (mut matching, mut reachable, mut feasible_routes) = (0usize, 0usize, 0usize);
    let mut searched_work: u64 = 0;
    for (total, work) in tier_plan(&query) {
        if cancelled() {
            return Err(PlanError::Cancelled);
        }
        if searched_work + work > request.max_iv_combinations as u64 {
            return Err(PlanError::WorkLimit);
        }
        searched_work += work;
        // 去重键用整数：Seed、PID、等级，方法与物种按本层出现顺序编号（FR-33）。
        let mut seen = std::collections::HashSet::<(u32, u32, u8, u16, u16)>::new();
        let mut names = std::collections::HashMap::<String, u16>::new();
        let mut tier_best: Option<Candidate> = None;
        let mut failure: Option<PlanError> = None;
        each_target(&query, Some(total), cancelled, |target| {
            if cancelled() {
                failure = Some(PlanError::Cancelled);
                return ControlFlow::Break(());
            }
            if request.dunsparce_three_segment
                && !u32::from_str_radix(&target.pid, 16).is_ok_and(is_three_segment_dunsparce_pid)
            {
                return ControlFlow::Continue(());
            }
            let mut id = |name: &str| {
                let next = names.len() as u16;
                *names.entry(name.to_owned()).or_insert(next)
            };
            let key = (
                u32::from_str_radix(&target.target_seed, 16).expect("目标为十六进制"),
                u32::from_str_radix(&target.pid, 16).expect("PID 为十六进制"),
                target.level,
                id(&target.method),
                id(&target.pokemon),
            );
            if !seen.insert(key) {
                return ControlFlow::Continue(());
            }
            if seen.len() > tier_limit {
                failure = Some(PlanError::WorkLimit);
                return ControlFlow::Break(());
            }
            matching += 1;
            let seed = u32::from_str_radix(&target.target_seed, 16).expect("目标为十六进制");
            let routes = match initial_seed_results(
                &request.game,
                seed,
                request.initial_seed_result_count as usize,
                0,
                requested_settings.as_ref(),
                cancelled,
            )
            .expect("已校验版本")
            {
                Ok(routes) => routes,
                Err(InitialSeedError::Cancelled) => {
                    failure = Some(PlanError::Cancelled);
                    return ControlFlow::Break(());
                }
                Err(InitialSeedError::NoReachableSeed { game }) => {
                    failure = Some(value_error(format!(
                        "No reachable initial seed for game/settings: {game}"
                    )));
                    return ControlFlow::Break(());
                }
            };
            if cancelled() {
                failure = Some(PlanError::Cancelled);
                return ControlFlow::Break(());
            }
            reachable += 1;
            let feasible: Vec<InitialSeedResult> = routes
                .into_iter()
                .filter(|r| {
                    (request.min_advances as u64) <= r.advances
                        && r.advances <= request.max_advances as u64
                })
                .filter(|r| {
                    request
                        .seed_mode
                        .is_none_or(|mode| settings_seed_mode(&r.settings) == Some(mode as u8))
                })
                .collect();
            feasible_routes += feasible.len();
            let Some(best_route) = feasible.into_iter().min_by(|a, b| {
                (a.advances, a.seed_time, &a.seed).cmp(&(b.advances, b.seed_time, &b.seed))
            }) else {
                return ControlFlow::Continue(());
            };
            let total = target.iv_total();
            let candidate = (target, best_route, total);
            if tier_best
                .as_ref()
                .is_none_or(|best| candidate_key(&candidate) < candidate_key(best))
            {
                tier_best = Some(candidate);
            }
            ControlFlow::Continue(())
        })?;
        if let Some(error) = failure {
            return Err(error);
        }
        if let Some(best) = tier_best {
            if selected
                .as_ref()
                .is_none_or(|current| candidate_key(&best) < candidate_key(current))
            {
                selected = Some(best);
            }
            // 分层按个体值总和从高到低给出，本层已有可执行路线时更低的层不可能更好。
            break;
        }
    }
    if cancelled() {
        return Err(PlanError::Cancelled);
    }
    let Some((target, route, iv_total)) = selected else {
        if matching == 0 {
            let rare = if request.dunsparce_three_segment {
                "、可进化为三节形态"
            } else {
                ""
            };
            return Err(PlanError::NoMatchingTarget(format!(
                "Ten Lines 没有找到满足宝可梦、闪光、性格、个体值{rare}条件的结果"
            )));
        }
        return Err(PlanError::NoReachablePlan(format!(
            "找到了 {matching} 个个体结果，但没有初始 Seed 方案落在 Advance {}-{}",
            request.min_advances, request.max_advances
        )));
    };
    let support = request_support(request)?;
    let mut warnings = Vec::new();
    if !support.can_start {
        warnings.push(support.summary.to_owned());
    }
    if request.seed_mode.is_none() {
        let mode = settings_seed_mode(&route.settings).map_or("None".to_owned(), |m| m.to_string());
        warnings.push(format!(
            "已自动选择 Seed 模式 {mode}；运行前必须确认游戏内 SOUND/BUTTON MODE 与该模式一致。"
        ));
    }
    if ["OldRod", "GoodRod", "SuperRod"].contains(&request.category.as_str())
        && route.advances > 14_400
    {
        warnings.push(
            "钓鱼TV路线固定由背包重要道具第一格打开Teachy TV，并用Y快捷键抛竿；启动前确认两项位置。".into(),
        );
    } else if data::location_to_en(&request.location).contains("Safari Zone")
        && route.advances > 14_400
    {
        warnings.push(
            "该狩猎区路线会进入 Teachy TV 长流程；启动前确认游戏内钓竿/道具快捷键设置。".into(),
        );
    }
    Ok(PlanResult {
        request: request.clone(),
        target,
        initial_seed: route,
        iv_total,
        route_support: support,
        warnings,
        matching_outcomes: matching,
        reachable_outcomes: reachable,
        feasible_routes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-33：两个工作量参数有硬上限，越界在搜索前就拒绝。
    #[test]
    fn work_parameters_have_hard_caps() {
        for (iv, seeds, ok) in [
            (1, 1, true),
            (MAX_IV_COMBINATIONS, MAX_INITIAL_SEED_RESULTS, true),
            (MAX_IV_COMBINATIONS + 1, 1, false),
            (i64::MAX, 1, false),
            (0, 1, false),
            (1, MAX_INITIAL_SEED_RESULTS + 1, false),
            (1, 100_000, false),
            (1, 0, false),
        ] {
            let request = PlanRequest {
                max_iv_combinations: iv,
                initial_seed_result_count: seeds,
                ..PlanRequest::default()
            };
            assert_eq!(request.validate_basic().is_ok(), ok, "{iv} {seeds}");
        }
    }

    /// FR-44：所选 Seed 模式在内置表里没有记录时，校验就拒绝并说明，不再先空跑整轮搜索。
    /// 属性：每个版本、每个模式，校验通过当且仅当表里有该模式的启动设置。
    #[test]
    fn seed_modes_missing_from_the_table_are_rejected_before_searching() {
        // 最小反例：四份内置 Switch 表都没有模式 3（stereo_h_start）。
        let request = PlanRequest {
            category: "Legend".into(),
            pokemon: "Mewtwo".into(),
            seed_mode: Some(3),
            ..PlanRequest::default()
        };
        let PlanError::Value(message) = request.validate().unwrap_err() else {
            panic!("应为校验错误");
        };
        assert!(message.contains("Seed 模式 3"), "{message}");
        for game in ["fr_nx", "lg_nx", "fr_nx2", "lg_nx2"] {
            let table = SeedTable::bundled(game).unwrap();
            for mode in 0..=9u8 {
                let key = seed_mode_settings(mode).unwrap().setting_key();
                let present = table
                    .contiguous()
                    .iter()
                    .any(|(k, e)| *k == key && !e.is_empty());
                let request = PlanRequest {
                    game: game.into(),
                    seed_mode: Some(i64::from(mode)),
                    ..request.clone()
                };
                assert_eq!(request.validate().is_ok(), present, "{game} {mode} {key}");
            }
        }
    }

    /// FR-44：指定 Seed 的 `0x` 前缀只剥一层，前缀后不能再有前缀或正负号；原版接受的其他写法不变。
    #[test]
    fn direct_seed_prefix_is_stripped_once() {
        let check = |seed: &str| {
            PlanRequest {
                direct_mode: true,
                direct_seed: Some(seed.into()),
                direct_advances: Some(5000),
                ..PlanRequest::default()
            }
            .validate_basic()
            .is_ok()
        };
        for seed in ["0x0x74", "0X0X74", "0x+74", "0x-0"] {
            assert!(!check(seed), "{seed}");
        }
        for seed in ["0x74", " 0x00aF ", "74", "+001", "-000", "00_F"] {
            assert!(check(seed), "{seed}");
        }
    }

    /// FR-33：单层去重后的候选数超过上限时按工作量超限停止，而不是无界增长。
    /// 属性：上限从 1 增大时，结果只会从超限变为与不设限相同，不会出现第三种结果。
    #[test]
    fn tier_candidates_are_bounded() {
        let request = PlanRequest {
            method: "Static 1".into(),
            category: "Legend".into(),
            pokemon: "Mewtwo".into(),
            shiny: "Any".into(),
            min_advances: 0,
            max_advances: 2000,
            ..PlanRequest::default()
        };
        let unbounded = search_with_tier_limit(&request, &|| false, usize::MAX);
        assert!(matches!(
            search_with_tier_limit(&request, &|| false, 1),
            Err(PlanError::WorkLimit)
        ));
        let mut switched = false;
        for limit in [1, 2, 4, 16, 64, 256, 1024, 4096, 1 << 16] {
            match search_with_tier_limit(&request, &|| false, limit) {
                Err(PlanError::WorkLimit) => assert!(!switched, "{limit}"),
                other => {
                    switched = true;
                    assert_eq!(format!("{other:?}"), format!("{unbounded:?}"), "{limit}");
                }
            }
        }
        assert!(switched);
    }

    /// FR-45 性质：搜索途中任一次检查时取消，结果只会是“已取消”或与不取消完全相同，不会给出半截方案。
    #[test]
    fn cancelling_at_any_check_gives_cancelled_or_the_full_result() {
        use std::cell::Cell;
        let request = PlanRequest {
            method: "Static 1".into(),
            category: "Legend".into(),
            pokemon: "Mewtwo".into(),
            shiny: "Any".into(),
            min_advances: 0,
            max_advances: 2000,
            ..PlanRequest::default()
        };
        let calls = Cell::new(0u64);
        let full = search_best_plan(&request, &|| {
            calls.set(calls.get() + 1);
            false
        });
        let total = calls.get();
        assert!(total > 2, "检查次数 {total}");
        let full = format!("{full:?}");
        let points: Vec<u64> = (0..=total)
            .step_by(((total / 40).max(1)) as usize)
            .chain([total])
            .collect();
        let mut cancelled_any = false;
        for stop_at in points {
            let seen = Cell::new(0u64);
            let result = search_best_plan(&request, &|| {
                seen.set(seen.get() + 1);
                seen.get() > stop_at
            });
            match result {
                Err(PlanError::Cancelled) => cancelled_any = true,
                other => assert_eq!(format!("{other:?}"), full, "{stop_at}"),
            }
        }
        assert!(cancelled_any);
    }
}
