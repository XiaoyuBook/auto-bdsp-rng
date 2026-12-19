//! 第三世代个体数据、英文名称和火红／叶绿野生遭遇表。
//!
//! 数据文件取自 Ten Lines（经 frlg-auto-rng 的 `rng/resources/`），原样内置。
//! 查询规则对齐原版 `tenlines_utils` 的 `get_personal`、`get_species_id`、
//! `get_ability_name` 与 `load_frlg_encounters`。

use std::{collections::HashMap, sync::OnceLock};

use crate::search::EncounterSlot;

pub const NATURES: [&str; 25] = [
    "Hardy", "Lonely", "Brave", "Adamant", "Naughty", "Bold", "Docile", "Relaxed", "Impish", "Lax",
    "Timid", "Hasty", "Serious", "Jolly", "Naive", "Modest", "Mild", "Quiet", "Bashful", "Rash",
    "Calm", "Gentle", "Sassy", "Careful", "Quirky",
];
pub const SHININESS: [&str; 4] = ["None", "Star", "Square", "Star/Square"];
pub const GENDERS: [&str; 3] = ["M", "F", "-"];
pub const TYPES: [&str; 16] = [
    "Fighting", "Flying", "Poison", "Ground", "Rock", "Bug", "Ghost", "Steel", "Fire", "Water",
    "Grass", "Electric", "Psychic", "Ice", "Dragon", "Dark",
];

/// 一个物种的个体数据：种族值（HP / 攻击 / 防御 / 特攻 / 特防 / 速度）、性别比例和两个特性编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Personal {
    pub stats: [u8; 6],
    pub gender_ratio: u8,
    pub abilities: [u8; 2],
}

const DEOXYS: u16 = 386;
/// 代欧奇希斯在火红为攻击形态、在叶绿为防御形态，个体数据文件只存一种。
const DEOXYS_ATTACK_STATS: [u8; 6] = [50, 180, 20, 180, 20, 150];
const DEOXYS_DEFENSE_STATS: [u8; 6] = [50, 70, 160, 70, 160, 90];

fn personal_table() -> &'static [Personal] {
    static TABLE: OnceLock<Vec<Personal>> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_bytes!("../resources/data/personal_rsefrlg.bin")
            .chunks(0x1c)
            .map(|e| Personal {
                stats: [e[0], e[1], e[2], e[4], e[5], e[3]],
                gender_ratio: e[0x10],
                abilities: [e[0x16], e[0x17]],
            })
            .collect()
    })
}

/// 物种的个体数据。超出范围时返回全零种族值、性别比例 127。
///
/// 给出 `game` 时，代欧奇希斯按版本换成对应形态的种族值（火红攻击形态、叶绿防御形态）。
pub fn personal(species: u16, game: Option<&str>) -> Personal {
    let mut entry = personal_table()
        .get(usize::from(species))
        .copied()
        .unwrap_or(Personal {
            stats: [0; 6],
            gender_ratio: 127,
            abilities: [0, 0],
        });
    if species == DEOXYS
        && let Some(game) = game
    {
        entry.stats = if game.starts_with("fr") {
            DEOXYS_ATTACK_STATS
        } else {
            DEOXYS_DEFENSE_STATS
        };
    }
    entry
}

fn lines(text: &'static str) -> Vec<&'static str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// 英文物种名，下标为全国图鉴编号，0 为 `Egg`。
pub fn species_names() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = vec!["Egg"];
        names.extend(lines(include_str!("../resources/data/species_en.txt")));
        names
    })
}

fn ability_names() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| lines(include_str!("../resources/data/abilities_en.txt")))
}

/// 物种英文名；超出范围时为编号本身。
pub fn species_name(species: u16) -> String {
    species_names()
        .get(usize::from(species))
        .map_or_else(|| species.to_string(), |name| (*name).to_owned())
}

/// 特性英文名（特性编号从 1 开始）；超出范围时为编号本身。
pub fn ability_name(ability: u8) -> String {
    usize::from(ability)
        .checked_sub(1)
        .and_then(|i| ability_names().get(i))
        .map_or_else(|| ability.to_string(), |name| (*name).to_owned())
}

/// 按 Python `int()` 的规则解析整数文本：忽略首尾空白，可带正负号、单个下划线分隔，
/// 十六进制可带 `0x` 前缀（其后也可接一个下划线）。
pub fn python_int(text: &str, radix: u32) -> Option<i128> {
    let text = text.trim();
    let (negative, body) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut digits = body;
    let mut after_prefix = false;
    if radix == 16 && (digits.starts_with("0x") || digits.starts_with("0X")) {
        digits = &digits[2..];
        after_prefix = true;
    }
    if after_prefix && let Some(rest) = digits.strip_prefix('_') {
        digits = rest;
    }
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i128 = 0;
    for ch in digits.chars().filter(|&c| c != '_') {
        value = value
            .checked_mul(i128::from(radix))?
            .checked_add(i128::from(ch.to_digit(radix)?))?;
    }
    Some(if negative { -value } else { value })
}

/// 物种参数转图鉴编号：先按整数解析，否则不区分大小写匹配英文名。
pub fn species_id(name_or_id: &str) -> Result<i128, String> {
    if let Some(value) = python_int(name_or_id, 10) {
        return Ok(value);
    }
    let lower = name_or_id.to_lowercase();
    species_names()
        .iter()
        .position(|name| name.to_lowercase() == lower)
        .map(|index| index as i128)
        .ok_or_else(|| format!("Unknown species: {name_or_id}"))
}

/// 一个地点某种遭遇方式的槽位表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encounter {
    pub rate: u8,
    pub slots: Vec<EncounterSlot>,
}

/// 遭遇方式名：`Grass`、`Surfing`、`OldRod`、`GoodRod`、`SuperRod`、`RockSmash`。
pub const ENCOUNTER_CATEGORIES: [&str; 6] = [
    "Grass",
    "Surfing",
    "OldRod",
    "GoodRod",
    "SuperRod",
    "RockSmash",
];

/// 地图常量到 Ten Lines 地点名。同一地点名的多张地图共用先出现的那张表。
const MAP_TO_LOCATION: &[(&str, &str)] = &[
    ("MAP_ROUTE1", "Route 1"),
    ("MAP_ROUTE2", "Route 2"),
    ("MAP_ROUTE3", "Route 3"),
    ("MAP_ROUTE4", "Route 4"),
    ("MAP_ROUTE5", "Route 5"),
    ("MAP_ROUTE6", "Route 6"),
    ("MAP_ROUTE7", "Route 7"),
    ("MAP_ROUTE8", "Route 8"),
    ("MAP_ROUTE9", "Route 9"),
    ("MAP_ROUTE10", "Route 10"),
    ("MAP_ROUTE11", "Route 11"),
    ("MAP_ROUTE12", "Route 12"),
    ("MAP_ROUTE13", "Route 13"),
    ("MAP_ROUTE14", "Route 14"),
    ("MAP_ROUTE15", "Route 15"),
    ("MAP_ROUTE16", "Route 16"),
    ("MAP_ROUTE17", "Route 17"),
    ("MAP_ROUTE18", "Route 18"),
    ("MAP_ROUTE19", "Route 19"),
    ("MAP_ROUTE20", "Route 20"),
    ("MAP_ROUTE21", "Route 21"),
    ("MAP_ROUTE21_NORTH", "Route 21"),
    ("MAP_ROUTE21_SOUTH", "Route 21"),
    ("MAP_ROUTE22", "Route 22"),
    ("MAP_ROUTE23", "Route 23"),
    ("MAP_ROUTE24", "Route 24"),
    ("MAP_ROUTE25", "Route 25"),
    ("MAP_VIRIDIAN_FOREST", "Viridian Forest"),
    ("MAP_MT_MOON_1F", "Mt Moon 1F"),
    ("MAP_MT_MOON_B1F", "Mt Moon B1F"),
    ("MAP_MT_MOON_B2F", "Mt Moon B2F"),
    ("MAP_DIGLETTS_CAVE_B1F", "Digletts Cave B1F"),
    ("MAP_VICTORY_ROAD_1F", "Victory Road 1F/3F"),
    ("MAP_VICTORY_ROAD_2F", "Victory Road 2F"),
    ("MAP_VICTORY_ROAD_3F", "Victory Road 1F/3F"),
    ("MAP_POKEMON_MANSION_1F", "Pokemon Mansion 1F-3F"),
    ("MAP_POKEMON_MANSION_2F", "Pokemon Mansion 1F-3F"),
    ("MAP_POKEMON_MANSION_3F", "Pokemon Mansion 1F-3F"),
    ("MAP_POKEMON_MANSION_B1F", "Pokemon Mansion B1F"),
    ("MAP_SAFARI_ZONE_CENTER", "Safari Zone Center"),
    ("MAP_SAFARI_ZONE_EAST", "Safari Zone East"),
    ("MAP_SAFARI_ZONE_NORTH", "Safari Zone North"),
    ("MAP_SAFARI_ZONE_WEST", "Safari Zone West"),
    ("MAP_CERULEAN_CAVE_1F", "Cerulean Cave 1F"),
    ("MAP_CERULEAN_CAVE_2F", "Cerulean Cave 2F"),
    ("MAP_CERULEAN_CAVE_B1F", "Cerulean Cave B1F"),
    ("MAP_ROCK_TUNNEL_1F", "Rock Tunnel 1F"),
    ("MAP_ROCK_TUNNEL_B1F", "Rock Tunnel B1F"),
    ("MAP_SEAFOAM_ISLANDS_1F", "Seafoam Islands 1F"),
    ("MAP_SEAFOAM_ISLANDS_B1F", "Seafoam Islands B1F"),
    ("MAP_SEAFOAM_ISLANDS_B2F", "Seafoam Islands B2F"),
    ("MAP_SEAFOAM_ISLANDS_B3F", "Seafoam Islands B3F"),
    ("MAP_SEAFOAM_ISLANDS_B4F", "Seafoam Islands B4F"),
    ("MAP_POKEMON_TOWER_3F", "Pokemon Tower 3F"),
    ("MAP_POKEMON_TOWER_4F", "Pokemon Tower 4F-5F"),
    ("MAP_POKEMON_TOWER_5F", "Pokemon Tower 4F-5F"),
    ("MAP_POKEMON_TOWER_6F", "Pokemon Tower 6F"),
    ("MAP_POKEMON_TOWER_7F", "Pokemon Tower 7F"),
    ("MAP_POWER_PLANT", "Power Plant"),
    ("MAP_MT_EMBER_EXTERIOR", "Mt Ember Exterior"),
    ("MAP_MT_EMBER_SUMMIT_PATH_1F", "Mt Ember Summit Path 1F/3F"),
    ("MAP_MT_EMBER_SUMMIT_PATH_3F", "Mt Ember Summit Path 1F/3F"),
    ("MAP_MT_EMBER_SUMMIT_PATH_2F", "Mt Ember Summit Path 2F"),
    ("MAP_MT_EMBER_RUBY_PATH_1F", "Mt Ember Ruby Path 1F"),
    ("MAP_MT_EMBER_RUBY_PATH_B1F", "Mt Ember Ruby Path B1F"),
    ("MAP_MT_EMBER_RUBY_PATH_B2F", "Mt Ember Ruby Path B2F"),
    ("MAP_MT_EMBER_RUBY_PATH_B3F", "Mt Ember Ruby Path B3F"),
    (
        "MAP_MT_EMBER_RUBY_PATH_B1F_STAIRS",
        "Mt Ember Ruby Path B1F Stairs",
    ),
    (
        "MAP_MT_EMBER_RUBY_PATH_B2F_STAIRS",
        "Mt Ember Ruby Path B2F Stairs",
    ),
    ("MAP_THREE_ISLAND_BERRY_FOREST", "Three Island Berry Forest"),
    (
        "MAP_FOUR_ISLAND_ICEFALL_CAVE_ENTRANCE",
        "Four Island Icefall Cave Entrance",
    ),
    (
        "MAP_FOUR_ISLAND_ICEFALL_CAVE_1F",
        "Four Island Icefall Cave 1F/B1F",
    ),
    (
        "MAP_FOUR_ISLAND_ICEFALL_CAVE_B1F",
        "Four Island Icefall Cave 1F/B1F",
    ),
    (
        "MAP_FOUR_ISLAND_ICEFALL_CAVE_BACK",
        "Four Island Icefall Cave Back",
    ),
    ("MAP_SIX_ISLAND_PATTERN_BUSH", "Six Island Pattern Bush"),
    ("MAP_FIVE_ISLAND_LOST_CAVE", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM1", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM2", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM3", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM4", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM5", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM6", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM7", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM8", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM9", "Five Island Lost Cave"),
    ("MAP_FIVE_ISLAND_LOST_CAVE_ROOM10", "Five Island Lost Cave"),
    (
        "MAP_FIVE_ISLAND_LOST_CAVE_ROOM11",
        "Five Island Lost Cave Item Room",
    ),
    (
        "MAP_FIVE_ISLAND_LOST_CAVE_ROOM12",
        "Five Island Lost Cave Item Room",
    ),
    (
        "MAP_FIVE_ISLAND_LOST_CAVE_ROOM13",
        "Five Island Lost Cave Item Room",
    ),
    (
        "MAP_FIVE_ISLAND_LOST_CAVE_ROOM14",
        "Five Island Lost Cave Item Room",
    ),
    ("MAP_ONE_ISLAND_KINDLE_ROAD", "One Island Kindle Road"),
    ("MAP_ONE_ISLAND_TREASURE_BEACH", "One Island Treasure Beach"),
    ("MAP_TWO_ISLAND_CAPE_BRINK", "Two Island Cape Brink"),
    ("MAP_THREE_ISLAND_BOND_BRIDGE", "Three Island Bond Bridge"),
    (
        "MAP_FIVE_ISLAND_RESORT_GORGEOUS",
        "Five Island Resort Gorgeous",
    ),
    (
        "MAP_FIVE_ISLAND_WATER_LABYRINTH",
        "Five Island Water Labyrinth",
    ),
    ("MAP_FIVE_ISLAND_MEADOW", "Five Island Meadow"),
    (
        "MAP_FIVE_ISLAND_MEMORIAL_PILLAR",
        "Five Island Memorial Pillar",
    ),
    ("MAP_SIX_ISLAND_OUTCAST_ISLAND", "Six Island Outcast Island"),
    ("MAP_SIX_ISLAND_GREEN_PATH", "Six Island Green Path"),
    ("MAP_SIX_ISLAND_WATER_PATH", "Six Island Water Path"),
    ("MAP_SIX_ISLAND_RUIN_VALLEY", "Six Island Ruin Valley"),
    (
        "MAP_SEVEN_ISLAND_TRAINER_TOWER",
        "Seven Island Trainer Tower",
    ),
    (
        "MAP_SEVEN_ISLAND_SEVAULT_CANYON_ENTRANCE",
        "Seven Island Sevault Canyon Entrance",
    ),
    (
        "MAP_SEVEN_ISLAND_SEVAULT_CANYON",
        "Seven Island Sevault Canyon",
    ),
    ("MAP_SEVEN_ISLAND_TANOBY_RUINS", "Seven Island Tanoby Ruins"),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_DILFORD_CHAMBER",
        "Seven Island Tanoby Ruins Dilford Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_LIPTOO_CHAMBER",
        "Seven Island Tanoby Ruins Liptoo Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_MONEAN_CHAMBER",
        "Seven Island Tanoby Ruins Monean Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_RIXY_CHAMBER",
        "Seven Island Tanoby Ruins Rixy Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_SCUFIB_CHAMBER",
        "Seven Island Tanoby Ruins Scufib Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_VIAPOIS_CHAMBER",
        "Seven Island Tanoby Ruins Viapois Chamber",
    ),
    (
        "MAP_SEVEN_ISLAND_TANOBY_RUINS_WEEPTH_CHAMBER",
        "Seven Island Tanoby Ruins Weepth Chamber",
    ),
    ("MAP_PALLET_TOWN", "Pallet Town"),
    ("MAP_VIRIDIAN_CITY", "Viridian City"),
    ("MAP_CERULEAN_CITY", "Cerulean City"),
    ("MAP_VERMILION_CITY", "Vermilion City"),
    ("MAP_CELADON_CITY", "Celadon City"),
    ("MAP_FUCHSIA_CITY", "Fuchsia City"),
    ("MAP_CINNABAR_ISLAND", "Cinnabar Island"),
    ("MAP_ONE_ISLAND", "One Island"),
    ("MAP_FOUR_ISLAND", "Four Island"),
    ("MAP_FIVE_ISLAND", "Five Island"),
    ("MAP_SIX_ISLAND_ALTERING_CAVE", "Six Island Altering Cave"),
    ("MAP_SSANNE_EXTERIOR", "S.S Anne Exterior"),
    ("MAP_THREE_ISLAND_PORT", "Three Island Port"),
    (
        "MAP_FIVE_ISLAND_LOST_CAVE_ITEM_ROOM",
        "Five Island Lost Cave Item Room",
    ),
];

/// 原版界面公共文本（中英文物种名、地点名等），来自 frlg-auto-rng `assets/game_text.json`。
pub fn game_text() -> &'static serde_json::Value {
    static TEXT: OnceLock<serde_json::Value> = OnceLock::new();
    TEXT.get_or_init(|| {
        serde_json::from_str(include_str!("../resources/data/game_text.json"))
            .expect("内置 game_text.json 必须是合法 JSON")
    })
}

/// 特性的中文名，来自 frlg-auto-rng `assets/game_text.py` 的 `ABILITY_EN_TO_ZH`（原版界面的特性筛选文字）。
pub fn ability_text() -> &'static serde_json::Value {
    static TEXT: OnceLock<serde_json::Value> = OnceLock::new();
    TEXT.get_or_init(|| {
        serde_json::from_str(include_str!("../resources/data/ability_en_to_zh.json"))
            .expect("内置 ability_en_to_zh.json 必须是合法 JSON")
    })
}

/// 物种可有的特性英文名（去重，按特性槽顺序）。原版界面的特性筛选按这个列表给选项。
pub fn species_abilities(species: u16) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for slot in personal(species, None).abilities {
        let name = ability_name(slot);
        if slot != 0 && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// 中文或英文地点名转为 Ten Lines 规范英文名，不区分大小写；不认识的名称原样（去首尾空白）返回。
pub fn location_to_en(name: &str) -> String {
    static INPUTS: OnceLock<HashMap<String, String>> = OnceLock::new();
    let inputs = INPUTS.get_or_init(|| {
        let mut map = HashMap::new();
        if let Some(locations) = game_text()["location_en_to_zh"].as_object() {
            for en in locations.keys() {
                map.insert(en.to_lowercase(), en.clone());
            }
            for (en, zh) in locations {
                if let Some(zh) = zh.as_str() {
                    map.insert(zh.to_lowercase(), en.clone());
                }
            }
        }
        map
    });
    let trimmed = name.trim();
    inputs
        .get(&trimmed.to_lowercase())
        .cloned()
        .unwrap_or_else(|| trimmed.to_owned())
}

fn json_u16(value: &serde_json::Value) -> u16 {
    value.as_u64().unwrap_or(0) as u16
}

fn json_slots(
    mons: &[serde_json::Value],
    range: std::ops::Range<usize>,
    mask: bool,
) -> Vec<EncounterSlot> {
    mons.get(range.start..range.end.min(mons.len()))
        .unwrap_or(&[])
        .iter()
        .map(|mon| {
            let species = json_u16(&mon["species"]);
            let species = if mask { species & 0x7ff } else { species };
            EncounterSlot {
                species,
                form: 0,
                gender_ratio: personal(species, None).gender_ratio,
                min_level: json_u16(&mon["min_level"]) as u8,
                max_level: json_u16(&mon["max_level"]) as u8,
            }
        })
        .collect()
}

type EncounterMap = HashMap<(String, String), Encounter>;

fn build_encounters(version: &str) -> EncounterMap {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("../resources/data/wild_encounters.json"))
            .expect("内置遭遇表必须是合法 JSON");
    let mut result = EncounterMap::new();
    let mut insert = |location: &str, category: &str, rate: u8, slots: Vec<EncounterSlot>| {
        // 同一地点名的多张地图在 Ten Lines 中是同一张表，先出现的为准。
        result
            .entry((location.to_owned(), category.to_owned()))
            .or_insert(Encounter { rate, slots });
    };
    for entry in all.as_array().into_iter().flatten() {
        let base = entry["base_label"].as_str().unwrap_or("");
        if !base.contains(version) {
            continue;
        }
        let map = entry["map"].as_str().unwrap_or("");
        // 变幻洞窟后面的几张表是替换表，不是默认表的额外槽位。
        if map == "MAP_SIX_ISLAND_ALTERING_CAVE"
            && base != format!("sSixIslandAlteringCave_{version}")
        {
            continue;
        }
        let Some(&(_, location)) = MAP_TO_LOCATION.iter().find(|(m, _)| *m == map) else {
            continue;
        };
        let rate_of =
            |section: &serde_json::Value| section["encounter_rate"].as_u64().unwrap_or(0) as u8;
        for (key, category) in [("land_mons", "Grass"), ("water_mons", "Surfing")] {
            let section = &entry[key];
            if section.is_object() && rate_of(section) > 0 {
                let mons = section["mons"].as_array().map_or(&[][..], Vec::as_slice);
                insert(
                    location,
                    category,
                    rate_of(section),
                    json_slots(mons, 0..mons.len(), true),
                );
            }
        }
        let fish = &entry["fishing_mons"];
        if fish.is_object() && rate_of(fish) > 0 {
            let mons = fish["mons"].as_array().map_or(&[][..], Vec::as_slice);
            for (category, range) in [("OldRod", 0..2), ("GoodRod", 2..5), ("SuperRod", 5..10)] {
                insert(
                    location,
                    category,
                    rate_of(fish),
                    json_slots(mons, range, false),
                );
            }
        }
        let rock = &entry["rock_smash_mons"];
        if rock.is_object() && rate_of(rock) > 0 {
            let mons = rock["mons"].as_array().map_or(&[][..], Vec::as_slice);
            insert(
                location,
                "RockSmash",
                rate_of(rock),
                json_slots(mons, 0..mons.len(), false),
            );
        }
    }
    result
}

fn encounters(game: &str) -> &'static EncounterMap {
    static FIRE_RED: OnceLock<EncounterMap> = OnceLock::new();
    static LEAF_GREEN: OnceLock<EncounterMap> = OnceLock::new();
    if game.starts_with("fr") {
        FIRE_RED.get_or_init(|| build_encounters("FireRed"))
    } else {
        LEAF_GREEN.get_or_init(|| build_encounters("LeafGreen"))
    }
}

/// 某版本某地点某遭遇方式的槽位表。地点可用中文或英文名；`game` 以 `fr` 开头为火红，否则为叶绿。
pub fn encounter(location: &str, category: &str, game: &str) -> Option<&'static Encounter> {
    encounters(game).get(&(location_to_en(location), category.to_owned()))
}

/// 全部 `(地点, 遭遇方式)`，按名称排序。
pub fn encounter_keys(game: &str) -> Vec<(String, String)> {
    let mut keys: Vec<_> = encounters(game).keys().cloned().collect();
    keys.sort();
    keys
}

/// 某地点某遭遇方式出现的物种编号（去重、升序）。
pub fn encounter_species(location: &str, category: &str, game: &str) -> Vec<u16> {
    let mut species: Vec<u16> = encounter(location, category, game)
        .map(|e| e.slots.iter().map(|s| s.species).collect())
        .unwrap_or_default();
    species.sort_unstable();
    species.dedup();
    species
}
