//! 按界面参数搜索目标个体（原版 `tenlines_utils.iter_search_targets`、`search_target_tiers`）。
//!
//! 参数沿用原版的英文字符串（方法 `Static 1`、遭遇方式 `Grass`、闪光 `Star/Square` 等），
//! 结果字段也按原版 `SearcherResult` 格式化，便于直接对拍和显示。

use std::ops::ControlFlow;

use crate::{
    Method,
    data::{self, GENDERS, NATURES, SHININESS, TYPES},
    ivs::{Ivs, count_iv_combinations},
    pokemon::EncounterType,
    search::{
        IvRange, SearchError, SearchState, SearcherFilter, search_roamer, search_static,
        search_wild,
    },
};

/// 目标搜索条件。`"Any"` 或空字符串表示不限。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetQuery {
    pub game: String,
    pub tid: u16,
    pub sid: u16,
    pub method: String,
    pub category: String,
    pub location: String,
    pub pokemon: String,
    pub shiny: String,
    pub nature: String,
    pub gender: String,
    pub ability: String,
    pub hidden_type: String,
    pub iv_min: Ivs,
    pub iv_max: Ivs,
}

/// 一个符合条件的个体，字段格式与原版 `SearcherResult` 相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearcherResult {
    /// 8 位大写十六进制的目标状态。
    pub target_seed: String,
    /// `Static 1` / `Wild 2` 等。
    pub method: String,
    pub pokemon: String,
    /// 野生为遭遇等级，定点为 0。
    pub level: u8,
    pub pid: String,
    pub shiny: String,
    pub nature: String,
    pub ability: String,
    pub ivs: Ivs,
    pub hidden_type: String,
    pub hidden_power: u8,
    pub gender: String,
}

impl SearcherResult {
    pub fn iv_total(&self) -> u32 {
        self.ivs.iter().map(|&v| u32::from(v)).sum()
    }
}

/// 搜索失败。`Value` 的文字与原版 `ValueError` 相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetError {
    Cancelled,
    Value(String),
    /// 分层搜索超过工作量上限，搜索尚未完成，不能判定为无结果。
    WorkLimit,
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("搜索已由用户取消"),
            Self::Value(message) => f.write_str(message),
            Self::WorkLimit => f.write_str(WORK_LIMIT_MESSAGE),
        }
    }
}

impl std::error::Error for TargetError {}

pub const WORK_LIMIT_MESSAGE: &str = "搜索已达到首版安全工作量上限，搜索尚未完成，不能判定为无结果。请收紧 IV 范围、选择单一 RNG 方法、提高最大 Advance，或通过命令行显式提高搜索上限。";

/// 方法名解析为生成方法和是否野生；不认识的名称按 `Static 1` 处理，与原版一致。
pub fn parse_method(method: &str) -> (Vec<Method>, bool) {
    let code = match method {
        "Static" | "Static 1" => 1,
        "Static 2" => 3,
        "Static 4" => 4,
        "Wild 1" => 5,
        "Wild 2" => 7,
        "Wild 4" => 8,
        "Wild" | "All Wild Methods" => 11,
        other => match other.trim().to_lowercase().replace('_', " ").as_str() {
            "static 2" => 3,
            "static 4" => 4,
            "wild 1" => 5,
            "wild 2" => 7,
            "wild 4" => 8,
            "wild" | "all wild methods" => 11,
            _ => 1,
        },
    };
    let from_code = |code| Method::from_code(code).expect("方法编号固定");
    match code {
        11 => (vec![Method::One, Method::Two, Method::Four], true),
        5.. => (vec![from_code(code - 4)], true),
        _ => (vec![from_code(code)], false),
    }
}

fn method_name(method: Method, wild: bool) -> &'static str {
    match (method, wild) {
        (Method::One, false) => "Static 1",
        (Method::Two, false) => "Static 2",
        (Method::Four, false) => "Static 4",
        (Method::One, true) => "Wild 1",
        (Method::Two, true) => "Wild 2",
        (Method::Four, true) => "Wild 4",
    }
}

fn is_any(value: &str) -> bool {
    value.is_empty() || value == "Any"
}

fn title_case(value: &str) -> String {
    let mut chars = value.trim().chars();
    chars.next().map_or_else(String::new, |first| {
        first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect()
    })
}

fn index_of(list: &[&str], value: &str) -> Option<u8> {
    list.iter().position(|item| *item == value).map(|i| i as u8)
}

/// 闪光筛选文字转筛选值。`Any` 不筛选；`None` 只要非闪；其余按结果分类（`Star/Square` 为任一闪光）。
/// 原版界面只提供 `Any`、`Star`、`Square`、`Star/Square`。
pub(crate) fn shiny_filter(text: &str) -> Option<u8> {
    (!is_any(text))
        .then(|| index_of(&SHININESS, text))
        .flatten()
}

/// 特性名转 PID 特性位。两个特性位同名或未指定时不筛选；名称不属于该物种时报错。
pub fn resolve_ability(ability: &str, species: u16) -> Result<Option<u8>, TargetError> {
    let trimmed = ability.trim();
    if ability.is_empty() || trimmed.eq_ignore_ascii_case("any") || trimmed == "不限" {
        return Ok(None);
    }
    let abilities = data::personal(species, None).abilities;
    let matching: Vec<u8> = (0..2u8)
        .filter(|&slot| {
            data::ability_name(abilities[usize::from(slot)]).to_lowercase()
                == trimmed.to_lowercase()
        })
        .collect();
    match matching.as_slice() {
        [] => Err(TargetError::Value(format!(
            "Unknown ability {} for species {species}",
            python_repr(ability)
        ))),
        [slot] => Ok(Some(*slot)),
        _ => Ok(None),
    }
}

/// Python `repr()` 对普通字符串的写法：优先单引号。
pub fn python_repr(text: &str) -> String {
    if text.contains('\'') && !text.contains('"') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// 逐个列出符合条件的个体；`iv_total` 为 `Some` 时只搜该个体值总和。
///
/// 野生按遭遇表槽位搜索，指定物种不在该表时没有结果；`Roaming` 类别按游走兽截断个体值规则搜索。
pub fn each_target(
    query: &TargetQuery,
    iv_total: Option<u32>,
    cancelled: &dyn Fn() -> bool,
    mut sink: impl FnMut(SearcherResult) -> ControlFlow<()>,
) -> Result<(), TargetError> {
    let tsv = query.tid ^ query.sid;
    let (methods, wild) = parse_method(&query.method);
    let species = if query.pokemon.is_empty() {
        None
    } else {
        let id = data::species_id(&query.pokemon).map_err(TargetError::Value)?;
        Some(u16::try_from(id).unwrap_or(u16::MAX))
    };
    let mut ability = None;
    if !query.ability.is_empty() && query.ability.to_lowercase() != "any" {
        let Some(species) = species else {
            return Err(TargetError::Value(
                "pokemon is required when filtering by ability".into(),
            ));
        };
        ability = resolve_ability(&query.ability, species)?;
    }
    let mut filter = SearcherFilter {
        natures: (!is_any(&query.nature))
            .then(|| index_of(&NATURES, &title_case(&query.nature)))
            .flatten()
            .map(|n| vec![n]),
        shiny: shiny_filter(&query.shiny),
        gender: (!is_any(&query.gender))
            .then(|| index_of(&GENDERS, &query.gender))
            .flatten(),
        hp_type: (!is_any(&query.hidden_type))
            .then(|| index_of(&TYPES, &query.hidden_type))
            .flatten(),
        iv_min: query.iv_min,
        iv_max: query.iv_max,
        slots: None,
        ability,
    };
    let range = IvRange {
        min: query.iv_min,
        max: query.iv_max,
        total: iv_total,
    };
    let mut encounter = None;
    if wild {
        let found =
            data::encounter(&query.location, &query.category, &query.game).ok_or_else(|| {
                TargetError::Value(format!(
                    "No encounter data for location={} category={}",
                    query.location, query.category
                ))
            })?;
        if let Some(species) = species {
            let slots: Vec<usize> = found
                .slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.species == species)
                .map(|(i, _)| i)
                .collect();
            if slots.is_empty() {
                return Ok(());
            }
            filter.slots = Some(slots);
        }
        encounter = Some(found);
    }
    let encounter_type = EncounterType::from_name(&query.category);
    let format = |state: SearchState, method: Method| {
        let species_of_state = state.wild.map_or(species.unwrap_or(0), |w| w.species);
        let personal = data::personal(species_of_state, None);
        SearcherResult {
            target_seed: format!("{:08X}", state.seed),
            method: method_name(method, wild).to_owned(),
            pokemon: if species_of_state == 0 {
                String::new()
            } else {
                data::species_name(species_of_state)
            },
            level: state.wild.map_or(0, |w| w.level),
            pid: format!("{:08X}", state.pid),
            shiny: SHININESS[usize::from(state.shiny)].to_owned(),
            nature: NATURES[usize::from(state.nature)].to_owned(),
            ability: data::ability_name(personal.abilities[usize::from(state.ability)]),
            ivs: state.ivs,
            hidden_type: TYPES[usize::from(state.hidden_type)].to_owned(),
            hidden_power: state.hidden_power,
            gender: GENDERS[usize::from(state.gender)].to_owned(),
        }
    };
    let mut stopped = false;
    for method in methods {
        if cancelled() {
            return Err(TargetError::Cancelled);
        }
        let mut forward = |state: SearchState| {
            let flow = sink(format(state, method));
            if flow.is_break() {
                stopped = true;
            }
            flow
        };
        let outcome = if let Some(encounter) = encounter {
            search_wild(
                range,
                method,
                tsv,
                &encounter.slots,
                encounter_type,
                &filter,
                cancelled,
                &mut forward,
            )
        } else {
            let ratio = species.map_or(127, |s| data::personal(s, Some(&query.game)).gender_ratio);
            if query.category == "Roaming" {
                search_roamer(range, method, tsv, ratio, &filter, cancelled, &mut forward)
            } else {
                search_static(
                    range,
                    method,
                    tsv,
                    ratio,
                    false,
                    &filter,
                    cancelled,
                    &mut forward,
                )
            }
        };
        match outcome {
            Ok(()) => {}
            Err(SearchError::Cancelled) => return Err(TargetError::Cancelled),
            Err(error) => return Err(TargetError::Value(error.to_string())),
        }
        if stopped {
            break;
        }
    }
    Ok(())
}

/// 个体值总和分层的上下界与每层工作量（原版 `search_target_tiers` 的计数规则）。
///
/// 游走兽只保存 HP 和攻击低 3 位，层数按这两项计算，每层工作量是闪光 PID 数；
/// 防御到速度下限大于 0 时没有任何层。
pub fn tier_plan(query: &TargetQuery) -> Vec<(u32, u64)> {
    let (methods, wild) = parse_method(&query.method);
    let method_count = methods.len() as u64;
    let (lo, hi) = (query.iv_min, query.iv_max);
    let roamer = !wild && query.category == "Roaming";
    let (minimum, maximum) = if roamer {
        if lo[2..].iter().any(|&v| v > 0) {
            return Vec::new();
        }
        let (atk_min, atk_max) = (lo[1], hi[1].min(7));
        if atk_min > atk_max {
            return Vec::new();
        }
        (
            u32::from(lo[0]) + u32::from(atk_min),
            u32::from(hi[0]) + u32::from(atk_max),
        )
    } else {
        (
            lo.iter().map(|&v| u32::from(v)).sum(),
            hi.iter().map(|&v| u32::from(v)).sum(),
        )
    };
    let roamer_work: u64 = match query.shiny.as_str() {
        "Square" => 0x10000,
        "Star" => 7 * 0x10000,
        "Star/Square" => 8 * 0x10000,
        _ => 0,
    };
    (minimum..=maximum)
        .rev()
        .map(|total| {
            let work = if roamer {
                roamer_work
            } else {
                count_iv_combinations(lo, hi, total)
            };
            (total, work * method_count)
        })
        .collect()
}

#[cfg(test)]
mod shiny_filter_tests {
    use super::*;
    use crate::search::SearcherFilter;

    /// FR-12：固定的三种个体结果（非闪、星闪、方闪）。“不限”包含全部，`None` 只要非闪。
    #[test]
    fn any_keeps_every_result_and_none_keeps_only_non_shiny() {
        let results = [(0u8, "None"), (1, "Star"), (2, "Square")];
        for (filter, expected) in [
            ("Any", vec!["None", "Star", "Square"]),
            ("", vec!["None", "Star", "Square"]),
            ("None", vec!["None"]),
            ("Star", vec!["Star"]),
            ("Square", vec!["Square"]),
            ("Star/Square", vec!["Star", "Square"]),
        ] {
            let searcher = SearcherFilter {
                shiny: shiny_filter(filter),
                ..SearcherFilter::default()
            };
            let kept: Vec<&str> = results
                .iter()
                .filter(|(value, _)| searcher.shiny_ok(*value))
                .map(|(_, name)| *name)
                .collect();
            assert_eq!(kept, expected, "{filter:?}");
        }
    }
}
