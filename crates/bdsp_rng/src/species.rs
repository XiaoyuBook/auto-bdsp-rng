//! BDSP 物种资料与定点预设。能力顺序为 HP、攻击、防御、特攻、特防、速度。

use serde::{Deserialize, Serialize};

/// 查询使用的游戏版本。`Bdsp` 预设在两个版本均可用。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum GameVersion {
    /// 晶灿钻石。
    Bd,
    /// 明亮珍珠。
    Sp,
    /// 双版本通用。
    #[default]
    Bdsp,
}

/// 给定形态的种族值、性别阈值和三个原始特性槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersonalInfo {
    /// HP、攻击、防御、特攻、特防、速度。
    pub base_stats: [u8; 6],
    /// 雌性阈值。0 为仅雄性、254 为仅雌性、255 为无性别。
    pub gender_ratio: u8,
    /// 两个普通特性和一个隐藏特性的图鉴编号。未区分的槽可重复。
    pub abilities: [u16; 3],
}

/// 定点生成预设。`form` 为 0 时是图鉴基础形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encounter {
    /// 用于归档与 PokeFinder 互操作的英文键。
    pub key: &'static str,
    /// 物种全国图鉴编号，范围为 1–493。
    pub species: u16,
    /// 形态编号。
    pub form: u8,
    /// 可用游戏版本。
    pub version: GameVersion,
    /// 遭遇等级，范围为 1–100。
    pub level: u8,
    /// 特性槽位规则，0/1 固定、2 为隐藏、255 为随机。
    pub ability: u8,
    /// PokeFinder 模板的闪光编码。1 表示锁闪。
    pub shiny: u8,
    /// 归档性别预设编码。生成按物种性别阈值读取随机数。
    pub gender: u8,
    /// 保底 31 IV 的槽位数量，范围为 0–6。
    pub iv_count: u8,
    /// 命运相遇时将闪光强制为方闪。
    pub fateful: bool,
    /// 使用漫游 Xoroshiro 初始化与抽样顺序。
    pub roamer: bool,
}

const PERSONAL_DATA: &[u8] = include_bytes!("personal_bdsp.bin");
const RECORD_SIZE: usize = 0x44;

fn record(index: usize) -> Option<&'static [u8]> {
    PERSONAL_DATA.get(index * RECORD_SIZE..(index + 1) * RECORD_SIZE)
}

/// 查询 1–493 的物种资料及形态。无效编号或不存在的形态返回 `None`。
/// 有形态但共享基础种族值的物种采用表中的基础行。
#[must_use]
pub fn personal(species: u16, form: u8) -> Option<PersonalInfo> {
    if !(1..=493).contains(&species) {
        return None;
    }
    let base = record(usize::from(species))?;
    let word = |bytes: &[u8], i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let form_index = word(base, 0x1e);
    let data = if form == 0 {
        base
    } else if form >= base[0x20] {
        return None;
    } else if form_index == 0 {
        base
    } else {
        record(usize::from(form_index) + usize::from(form) - 1)?
    };
    Some(PersonalInfo {
        base_stats: [data[0], data[1], data[2], data[4], data[5], data[3]],
        gender_ratio: data[0x12],
        abilities: [word(data, 0x18), word(data, 0x1a), word(data, 0x1c)],
    })
}

include!("species_data.rs");

/// 查询物种在指定版本的第一条内置定点预设。未录入或版本不符时返回 `None`。
#[must_use]
pub fn encounter(species: u16, version: GameVersion) -> Option<&'static Encounter> {
    ENCOUNTERS
        .iter()
        .find(|entry| entry.species == species && compatible(entry.version, version))
}

/// 用英文键定位预设。版本不符或键不存在时返回 `None`。
#[must_use]
pub fn encounter_by_key(key: &str, version: GameVersion) -> Option<&'static Encounter> {
    ENCOUNTERS
        .iter()
        .find(|entry| entry.key == key && compatible(entry.version, version))
}

fn compatible(entry: GameVersion, game: GameVersion) -> bool {
    game == GameVersion::Bdsp || entry == GameVersion::Bdsp || entry == game
}

/// 返回反查预设。玫瑰公园同组物种按固定顺序展开，并按游戏版本限制可选目标。
/// 未收录的物种或在该版本不可获得的整个同组返回空列表。
#[must_use]
pub fn reverse_encounters(species: u16, version: GameVersion) -> Vec<&'static Encounter> {
    const GROUPS: &[&[u16]] = &[
        &[144, 145, 146],
        &[243, 244, 245],
        &[377, 378, 379],
        &[380, 381],
    ];
    let singleton = [species];
    let group = GROUPS
        .iter()
        .copied()
        .find(|group| group.contains(&species))
        .unwrap_or(&singleton);
    group
        .iter()
        .filter_map(|&species| encounter(species, version))
        .collect()
}

/// 查找 1–493 对应的简体中文物种名。无效编号返回 `None`。
#[must_use]
pub fn species_name(species: u16) -> Option<&'static str> {
    SPECIES_NAMES
        .get(usize::from(species.checked_sub(1)?))
        .copied()
}

/// 按 PokeFinder 原始编号解析个性筛选。`ids` 非空时只用编号，否则解析 `names` 中的新旧名称。
/// 空列表表示不限。任一生效编号或名称未知时返回错误，不能退化为不限。
pub fn filter_characteristic_ids(ids: &[u16], names: &[String]) -> Result<Vec<u8>, String> {
    // SPEC-21/32：旧档可能残留与界面所选编号不一致的文字。静态表和自动搜索都以编号为准，
    // 取并集会在玩家并未选择的帧撞闪。非法编号也不能回退到旧文字。
    if !ids.is_empty() {
        if ids
            .iter()
            .any(|&id| usize::from(id) >= CHARACTERISTICS.len())
        {
            return Err("个性索引超出范围".into());
        }
        return Ok(ids.iter().map(|&id| id as u8).collect());
    }
    names
        .iter()
        .map(|name| {
            // SPEC-21：仅有名称时沿用旧客户端的八个别名。速度编号 15–19，不能按页面展示顺序编号。
            Ok(match name.trim() {
                "喜欢跑步" => 15,
                "冒失" => 17,
                "有点轻浮" => 18,
                "非常讲究" => 24,
                "意志坚强" => 25,
                "讨厌输" => 27,
                "有一点点爱逞强" => 28,
                "很爱面子" => 29,
                text => CHARACTERISTICS
                    .iter()
                    .position(|&known| known == text)
                    .ok_or_else(|| format!("未知个性：{name}"))? as u8,
            })
        })
        .collect()
}
