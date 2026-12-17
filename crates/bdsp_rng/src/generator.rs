//! BDSP 静态、御三家、漫游和训练家 ID 的有序扫描。

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

pub use crate::filter::MatchedGroups;
use crate::filter::{TargetFilter, matching_groups};
use crate::iv_calc::{ObservedPanel, characteristic, compute_stats};
use crate::prng::{SeedPair64, SeedState32, Xoroshiro128Plus, Xorshift128};
use crate::species::{Encounter, GameVersion, PersonalInfo, personal, reverse_encounters};

const CHUNK_SIZE: u64 = 4096;

/// 扫描使用闭区间。`offset` 只移动 RNG 起点，输出 Adv 保持在该闭区间。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRange {
    /// 第一帧的 Adv。
    pub initial_adv: u64,
    /// 在首帧之外额外扫描的帧数，零仍扫描一帧。
    pub extra_adv: u64,
    /// RNG 起点的额外推进次数。
    pub offset: u64,
}

/// 玩家训练家 ID 与版本。默认双版本通用，并沿用桌面默认 TID/SID。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainerProfile {
    /// 普通版或限定版的游戏版本。
    pub version: GameVersion,
    /// 训练家公开 ID，区别于六位展示 ID。
    pub tid: u16,
    /// 训练家秘密 ID。
    pub sid: u16,
}
impl Default for TrainerProfile {
    fn default() -> Self {
        Self {
            version: GameVersion::Bdsp,
            tid: 12345,
            sid: 54321,
        }
    }
}

/// 领队特性及其参数，决定性格或性别相关的随机数调用。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lead {
    /// 普通领队。
    #[default]
    None,
    /// 同步性格，索引为 0–24。
    Synchronize(u8),
    /// 雌性迷人之躯，倾向生成雄性遭遇。
    CuteCharmFemale,
    /// 雄性迷人之躯，倾向生成雌性遭遇。
    CuteCharmMale,
}

/// 静态/漫游扫描输入。
#[derive(Debug, Clone, Copy)]
pub struct StaticRequest {
    /// RNG 起始种子。
    pub seed: SeedPair64,
    /// 闭区间和 RNG 偏移。
    pub range: ScanRange,
    /// 遭遇模板。御三家通过全国编号 387、390 或 393 的预设生成。
    pub encounter: Encounter,
    /// 训练家 ID、SID 与版本。
    pub profile: TrainerProfile,
    /// 扫描使用的领队特性。
    pub lead: Lead,
}

/// BDSP 生成的一行候选。计算后的特性槽、个性和能力值可直接用于筛选与反查。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticRow {
    /// 相对于起始种子的报告帧号，不含偏移。
    pub advances: u64,
    /// 加密常量。
    pub ec: u32,
    /// 本次遭遇生成的原始 TID/SID 字。
    pub sidtid: u32,
    /// 按玩家训练家 ID 调整后的 PID。
    pub pid: u32,
    /// 六维 IV，按 HP、攻击、防御、特攻、特防、速度排列。
    pub ivs: [u8; 6],
    /// 0/1 为普通特性槽，2 为隐藏特性槽。
    pub ability: u8,
    /// 0 为雄性、1 为雌性、2 为无性别。
    pub gender: u8,
    /// 遭遇等级。
    pub level: u8,
    /// 性格索引，0–24。
    pub nature: u8,
    /// 0 为普通、1 为星闪、2 为方闪。
    pub shiny: u8,
    /// 身高随机标量，0–255。
    pub height: u8,
    /// 体重随机标量，0–255。
    pub weight: u8,
    /// 与这行对应的物种图鉴编号。
    pub species: u16,
    /// PokeFinder 个性索引，0–29。
    pub characteristic: u8,
    /// 0 努力值条件下的面板能力值，顺序与 IV 相同。
    pub stats: [u16; 6],
    /// 零基命中组索引；无筛选条件时为空。
    pub matched_groups: MatchedGroups,
}

/// 轻量静态扫描产出的帧键，只保留排序、同步去重与索引所需字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticKey {
    /// 相对于起始种子的报告帧号，不含偏移。
    pub advances: u64,
    /// 加密常量。
    pub ec: u32,
    /// 按玩家训练家 ID 调整后的 PID。
    pub pid: u32,
}

/// 静态生成早期预筛：在算出最终闪光类别与调整后 PID 后立即判定，
/// 不满足时跳过该帧后续的 IV、特性、性别、性格、体型、个性与能力值计算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticPrefilter {
    /// 允许保留的闪光类别（0 普通、1 星闪、2 方闪）。
    pub accepted_shiny: [bool; 3],
    /// 若为 `Some(pid)`，仅保留调整后 PID 精确相等的帧。
    pub exact_pid: Option<u32>,
}

impl Default for StaticPrefilter {
    fn default() -> Self {
        Self {
            accepted_shiny: [true; 3],
            exact_pid: None,
        }
    }
}

/// 训练家 ID 生成的一行候选。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdRow {
    /// 报告帧号，不含偏移。
    pub advances: u64,
    /// 公开 TID。
    pub tid: u16,
    /// 秘密 SID。
    pub sid: u16,
    /// ID 闪光值 `(TID xor SID) >> 4`。
    pub tsv: u16,
    /// 展示用 TID 的整数值。
    pub display_tid: u32,
    /// 六位展示 TID 文本，保留前导零。
    #[serde(rename = "displayTidText")]
    pub display_tid_text: String,
}

/// 自动取名使用的数值行，展示文本由读取行表的一端按需生成。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericIdRow {
    /// 报告帧号，不含 RNG 偏移。
    pub advances: u64,
    /// 公开 TID。
    pub tid: u16,
    /// 秘密 SID。
    pub sid: u16,
    /// ID 闪光值 `(TID xor SID) >> 4`。
    pub tsv: u16,
    /// 六位展示 TID 的整数值，范围 0–999999。
    pub display_tid: u32,
}

/// 可选的 ID 精确筛选条件。组内字段按 AND 比较，`None` 表示不限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdFilter {
    /// 公开 TID。
    pub tid: Option<u16>,
    /// 秘密 SID。
    pub sid: Option<u16>,
    /// ID 闪光值。
    pub tsv: Option<u16>,
    /// 展示 TID 数值（范围为 0–999999）。
    pub display_tid: Option<u32>,
}

/// 扫描失败时整个结果无效，调用方可重试或区分取消。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanError {
    /// 扫描范围、偏移、遭遇或领队参数无效。
    InvalidRequest,
    /// 原子取消令牌已置位。
    Cancelled,
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), ScanError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        Err(ScanError::Cancelled)
    } else {
        Ok(())
    }
}

fn scan<T: Send>(
    seed: SeedPair64,
    range: ScanRange,
    cancel: Option<&AtomicBool>,
    draw: impl Fn(u64, Xorshift128) -> Option<T> + Sync,
) -> Result<Vec<T>, ScanError> {
    check_cancel(cancel)?;
    let count = range
        .extra_adv
        .checked_add(1)
        .ok_or(ScanError::InvalidRequest)?;
    let start = range
        .initial_adv
        .checked_add(range.offset)
        .ok_or(ScanError::InvalidRequest)?;
    start
        .checked_add(range.extra_adv)
        .ok_or(ScanError::InvalidRequest)?;
    if SeedState32::from(seed).0 == [0; 4] {
        return Err(ScanError::InvalidRequest);
    }
    let chunks =
        usize::try_from(count.div_ceil(CHUNK_SIZE)).map_err(|_| ScanError::InvalidRequest)?;
    let base = Xorshift128::new(seed).advanced(start);
    let groups: Result<Vec<_>, _> = (0..chunks)
        .into_par_iter()
        .map(|chunk| {
            check_cancel(cancel)?;
            let from = chunk as u64 * CHUNK_SIZE;
            let mut rng = base.advanced(from);
            let mut found = Vec::new();
            for i in 0..(count - from).min(CHUNK_SIZE) {
                if i % 64 == 0 {
                    check_cancel(cancel)?;
                }
                if let Some(row) = draw(range.initial_adv + from + i, rng) {
                    found.push(row);
                }
                rng.next_u32();
            }
            Ok(found)
        })
        .collect();
    let rows = groups?.into_iter().flatten().collect();
    check_cancel(cancel)?;
    Ok(rows)
}

fn static_draw(rng: &mut Xorshift128) -> u32 {
    (rng.next_u32() % u32::MAX).wrapping_add(0x8000_0000)
}
fn xor_halves(value: u32) -> u16 {
    (value as u16) ^ ((value >> 16) as u16)
}
fn shiny_code(pid: u32, tsv: u16) -> u8 {
    match xor_halves(pid) ^ tsv {
        0 => 2,
        1..=15 => 1,
        _ => 0,
    }
}
fn adjust_pid(pid: u32, tsv: u16, shiny: u8) -> u32 {
    let existing = shiny_code(pid, tsv);
    if existing == shiny {
        return pid;
    }
    if shiny == 0 {
        return pid ^ 0x1000_0000;
    }
    let low = pid as u16;
    let high = low ^ tsv ^ u16::from(2 - shiny);
    (u32::from(high) << 16) | u32::from(low)
}

fn ivs(next: &mut impl FnMut(u32) -> u32, fixed: u8) -> [u8; 6] {
    let mut result = [u8::MAX; 6];
    let mut remaining = fixed;
    while remaining > 0 {
        let item = &mut result[next(6) as usize];
        if *item == u8::MAX {
            *item = 31;
            remaining -= 1;
        }
    }
    for item in &mut result {
        if *item == u8::MAX {
            *item = next(32) as u8;
        }
    }
    result
}

fn nature(next: &mut impl FnMut(u32) -> u32, lead: Lead) -> u8 {
    match lead {
        Lead::Synchronize(nature) => nature,
        _ => next(25) as u8,
    }
}
fn gender(next: &mut impl FnMut(u32) -> u32, lead: Lead, ratio: u8) -> u8 {
    match ratio {
        0 => 0,
        254 => 1,
        255 => 2,
        _ if matches!(lead, Lead::CuteCharmFemale | Lead::CuteCharmMale) && next(3) > 0 => {
            u8::from(lead == Lead::CuteCharmMale)
        }
        _ => u8::from(next(253) + 1 < u32::from(ratio)),
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GeneratorPersonal {
    pub gender_ratio: u8,
    pub ability_slots: u8,
}

fn draw_static(
    advances: u64,
    mut rng: Xorshift128,
    request: &StaticRequest,
    info: PersonalInfo,
    sampling: GeneratorPersonal,
    prefilter: StaticPrefilter,
) -> Option<StaticRow> {
    let entry = request.encounter;
    let ec = static_draw(&mut rng);
    let mut roamer = Xoroshiro128Plus::from_bdsp_seed(u64::from(ec));
    let mut draw = || {
        if entry.roamer {
            roamer.next_high_u32()
        } else {
            static_draw(&mut rng)
        }
    };
    let sidtid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let original_pid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let mut shiny = shiny_code(original_pid, xor_halves(sidtid));
    if !entry.roamer {
        if entry.shiny == 1 {
            shiny = 0;
        } else if entry.fateful && shiny != 0 {
            shiny = 2;
        }
    }
    // SPEC-09/21：锁闪、命运相遇及漫游规则确定最终类别后，才可排除所有组均拒绝的帧。
    // 当前帧使用 RNG 副本，外层仍逐帧推进并在原分块和 64 帧边界检查取消。
    if !prefilter.accepted_shiny[usize::from(shiny)] {
        return None;
    }
    let pid = adjust_pid(
        original_pid,
        request.profile.tid ^ request.profile.sid,
        shiny,
    );
    if prefilter.exact_pid.is_some_and(|target| pid != target) {
        return None;
    }
    let mut next = |bound| {
        let value = draw();
        if bound == 0 { value } else { value % bound }
    };
    let ivs = ivs(&mut next, if entry.roamer { 3 } else { entry.iv_count });
    let ability = if entry.roamer {
        next(2) as u8
    } else {
        match entry.ability {
            fixed @ (0 | 1) => fixed,
            2 => {
                next(0);
                2
            }
            _ => next(u32::from(sampling.ability_slots)) as u8,
        }
    };
    let gender = if entry.roamer {
        if entry.species == 488 { 1 } else { 2 }
    } else {
        gender(&mut next, request.lead, sampling.gender_ratio)
    };
    let nature = nature(&mut next, request.lead);
    let height = (next(129) + next(128)) as u8;
    let weight = (next(129) + next(128)) as u8;
    Some(StaticRow {
        advances,
        ec,
        sidtid,
        pid,
        ivs,
        ability,
        gender,
        level: entry.level,
        nature,
        shiny,
        height,
        weight,
        species: entry.species,
        characteristic: characteristic(ec, ivs),
        stats: compute_stats(
            entry.species,
            info.base_stats,
            entry.level,
            nature,
            ivs,
            [0; 6],
        ),
        matched_groups: MatchedGroups::new(),
    })
}

/// 扫描静态、御三家或漫游候选。组与组之间按 OR 筛选，空组列表保留全部结果。
/// Rayon 按连续帧分块，结果严格按 Adv 升序。`cancel` 置位时整次扫描返回 `Cancelled`。
pub fn generate_static(
    request: &StaticRequest,
    filters: &[TargetFilter],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<StaticRow>, ScanError> {
    generate_static_with(request, filters, cancel, |mut row| {
        row.matched_groups = matching_groups(&row, filters);
        (filters.is_empty() || !row.matched_groups.is_empty()).then_some(row)
    })
}

#[derive(Debug, Clone, Copy)]
struct KeyScanNeeds {
    accepted_shiny: [bool; 3],
    /// 某闪光类别可直接命中（无附加条件，且空组或存在仅限闪光的组）。
    unconditional_shiny: [bool; 3],
    need_ivs: bool,
    need_ability: bool,
    need_gender: bool,
    need_nature: bool,
    need_body: bool,
    need_char: bool,
    need_stats: bool,
}

/// 轻量扫描静态、御三家或漫游候选的 `(advances, ec, pid)` 键，不构造完整 `StaticRow`。
///
/// 组间按 OR 筛选，至少一个组同时通过 `filters[i]` 与 `extra(i, ability, gender)` 时保留；
/// `filters` 为空时保留全部帧。`needs_extra` 为 `false` 时跳过 `extra` 调用及未用到的特性/性别抽取。
/// 结果严格按 Adv 升序，取消检查频率与 `generate_static` 一致（SPEC-21）。
pub fn generate_static_keys(
    request: &StaticRequest,
    filters: &[TargetFilter],
    needs_extra: bool,
    extra: impl Fn(usize, u8, u8) -> bool + Sync,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<StaticKey>, ScanError> {
    let entry = request.encounter;
    if !(1..=100).contains(&entry.level)
        || entry.iv_count > 6
        || !matches!(entry.ability, 0..=2 | 255)
        || matches!(request.lead, Lead::Synchronize(25..))
    {
        return Err(ScanError::InvalidRequest);
    }
    let info = personal(entry.species, entry.form).ok_or(ScanError::InvalidRequest)?;
    let sampling = GeneratorPersonal {
        gender_ratio: info.gender_ratio,
        ability_slots: 2,
    };
    let accepted_shiny = [0, 1, 2]
        .map(|code| filters.is_empty() || filters.iter().any(|filter| filter.shiny.matches(code)));
    let unconditional_shiny = [0, 1, 2].map(|code| {
        !needs_extra
            && (filters.is_empty()
                || filters
                    .iter()
                    .any(|filter| filter.is_shiny_only() && filter.shiny.matches(code)))
    });
    let need_stats = filters
        .iter()
        .any(|f| f.stat_min.iter().any(Option::is_some) || f.stat_max.iter().any(Option::is_some));
    let need_char = filters.iter().any(|f| !f.characteristics.is_empty());
    let need_body = filters
        .iter()
        .any(|f| f.height.is_some() || f.weight.is_some());
    let need_nature = need_stats || filters.iter().any(|f| !f.natures.is_empty());
    let need_gender = needs_extra;
    let need_ability = needs_extra;
    let need_ivs = need_stats
        || need_char
        || filters
            .iter()
            .any(|f| f.iv_min.is_some() || f.iv_max.is_some());
    let needs = KeyScanNeeds {
        accepted_shiny,
        unconditional_shiny,
        need_ivs,
        need_ability,
        need_gender,
        need_nature,
        need_body,
        need_char,
        need_stats,
    };
    scan(request.seed, request.range, cancel, |advances, rng| {
        draw_static_key(advances, rng, request, info, sampling, filters, needs, needs_extra, &extra)
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_static_key(
    advances: u64,
    mut rng: Xorshift128,
    request: &StaticRequest,
    info: PersonalInfo,
    sampling: GeneratorPersonal,
    filters: &[TargetFilter],
    needs: KeyScanNeeds,
    needs_extra: bool,
    extra: &(impl Fn(usize, u8, u8) -> bool + Sync),
) -> Option<StaticKey> {
    let entry = request.encounter;
    let ec = static_draw(&mut rng);
    let mut roamer = Xoroshiro128Plus::from_bdsp_seed(u64::from(ec));
    let mut draw = || {
        if entry.roamer {
            roamer.next_high_u32()
        } else {
            static_draw(&mut rng)
        }
    };
    let sidtid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let original_pid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let mut shiny = shiny_code(original_pid, xor_halves(sidtid));
    if !entry.roamer {
        if entry.shiny == 1 {
            shiny = 0;
        } else if entry.fateful && shiny != 0 {
            shiny = 2;
        }
    }
    if !needs.accepted_shiny[usize::from(shiny)] {
        return None;
    }
    let pid = adjust_pid(
        original_pid,
        request.profile.tid ^ request.profile.sid,
        shiny,
    );
    // SPEC-21：无附加筛选且存在仅限闪光的组命中时，当前帧必中，跳过后续抽取与能力值计算。
    if needs.unconditional_shiny[usize::from(shiny)] {
        return Some(StaticKey { advances, ec, pid });
    }
    let mut next = |bound| {
        let value = draw();
        if bound == 0 { value } else { value % bound }
    };
    let draw_after_ivs =
        needs.need_ability || needs.need_gender || needs.need_nature || needs.need_body;
    let ivs = if needs.need_ivs || draw_after_ivs {
        ivs(&mut next, if entry.roamer { 3 } else { entry.iv_count })
    } else {
        [0; 6]
    };
    let draw_after_ability = needs.need_gender || needs.need_nature || needs.need_body;
    let ability = if needs.need_ability || draw_after_ability {
        if entry.roamer {
            next(2) as u8
        } else {
            match entry.ability {
                fixed @ (0 | 1) => fixed,
                2 => {
                    next(0);
                    2
                }
                _ => next(u32::from(sampling.ability_slots)) as u8,
            }
        }
    } else {
        0
    };
    let draw_after_gender = needs.need_nature || needs.need_body;
    let gender = if needs.need_gender || draw_after_gender {
        if entry.roamer {
            if entry.species == 488 { 1 } else { 2 }
        } else {
            gender(&mut next, request.lead, sampling.gender_ratio)
        }
    } else {
        0
    };
    let nature = if needs.need_nature || needs.need_body {
        nature(&mut next, request.lead)
    } else {
        0
    };
    let (height, weight) = if needs.need_body {
        (
            (next(129) + next(128)) as u8,
            (next(129) + next(128)) as u8,
        )
    } else {
        (0, 0)
    };
    let char_id = if needs.need_char {
        characteristic(ec, ivs)
    } else {
        0
    };
    let stats = if needs.need_stats {
        compute_stats(
            entry.species,
            info.base_stats,
            entry.level,
            nature,
            ivs,
            [0; 6],
        )
    } else {
        [0; 6]
    };
    let matched = filters.iter().enumerate().any(|(i, filter)| {
        filter.matches_parts(shiny, nature, char_id, ivs, stats, height, weight)
            && (!needs_extra || extra(i, ability, gender))
    });
    matched.then_some(StaticKey { advances, ec, pid })
}

/// 按早期预筛条件扫描静态、御三家或漫游候选，不填充 `matched_groups`（始终为空）。
///
/// 仅跳过 `prefilter` 明确拒绝的帧；结果按 Adv 升序，请求校验与取消语义与 `generate_static` 一致。
pub fn generate_static_prefiltered(
    request: &StaticRequest,
    prefilter: StaticPrefilter,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<StaticRow>, ScanError> {
    generate_static_with_prefilter(request, prefilter, cancel, Some)
}

fn generate_static_with(
    request: &StaticRequest,
    filters: &[TargetFilter],
    cancel: Option<&AtomicBool>,
    accept: impl Fn(StaticRow) -> Option<StaticRow> + Sync,
) -> Result<Vec<StaticRow>, ScanError> {
    // 空组用于全表和反查，三类都要保留。命中后仍按原组序收集所有匹配下标。
    let accepted_shiny = [0, 1, 2]
        .map(|code| filters.is_empty() || filters.iter().any(|filter| filter.shiny.matches(code)));
    generate_static_with_prefilter(
        request,
        StaticPrefilter {
            accepted_shiny,
            exact_pid: None,
        },
        cancel,
        accept,
    )
}

fn generate_static_with_prefilter(
    request: &StaticRequest,
    prefilter: StaticPrefilter,
    cancel: Option<&AtomicBool>,
    accept: impl Fn(StaticRow) -> Option<StaticRow> + Sync,
) -> Result<Vec<StaticRow>, ScanError> {
    let entry = request.encounter;
    if !(1..=100).contains(&entry.level)
        || entry.iv_count > 6
        || !matches!(entry.ability, 0..=2 | 255)
        || matches!(request.lead, Lead::Synchronize(25..))
    {
        return Err(ScanError::InvalidRequest);
    }
    let info = personal(entry.species, entry.form).ok_or(ScanError::InvalidRequest)?;
    // PokeFinder 为随机特性抽取两个普通槽位，即使它们映射到同一个实际特性。
    let sampling = GeneratorPersonal {
        gender_ratio: info.gender_ratio,
        ability_slots: 2,
    };
    if prefilter.accepted_shiny == [false; 3] {
        // 仍执行范围、零种子与取消校验，保持错误语义与完整扫描一致。
        check_cancel(cancel)?;
        request
            .range
            .extra_adv
            .checked_add(1)
            .ok_or(ScanError::InvalidRequest)?;
        let start = request
            .range
            .initial_adv
            .checked_add(request.range.offset)
            .ok_or(ScanError::InvalidRequest)?;
        start
            .checked_add(request.range.extra_adv)
            .ok_or(ScanError::InvalidRequest)?;
        if SeedState32::from(request.seed).0 == [0; 4] {
            return Err(ScanError::InvalidRequest);
        }
        return Ok(Vec::new());
    }
    scan(request.seed, request.range, cancel, |advances, rng| {
        accept(draw_static(
            advances, rng, request, info, sampling, prefilter,
        )?)
    })
}

fn draw_id(advances: u64, mut rng: Xorshift128) -> NumericIdRow {
    // SPEC-22：原始字为零时在本帧的 RNG 副本内重抽，下一帧仍只推进一次。
    let mut sidtid = static_draw(&mut rng);
    while sidtid == 0 {
        sidtid = static_draw(&mut rng);
    }
    let tid = sidtid as u16;
    let sid = (sidtid >> 16) as u16;
    NumericIdRow {
        advances,
        tid,
        sid,
        tsv: (tid ^ sid) >> 4,
        display_tid: sidtid % 1_000_000,
    }
}

/// 从 `seed` 按帧扫描 `range` 闭区间，按 Adv 升序返回全量数值行，偏移仅影响 RNG。
/// 输入种子按值传入。无效范围或全零种子返回 `InvalidRequest`，取消返回 `Cancelled`，
/// 两种失败均丢弃整次扫描结果。
pub fn generate_numeric_ids(
    seed: SeedPair64,
    range: ScanRange,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<NumericIdRow>, ScanError> {
    scan(seed, range, cancel, |advances, rng| {
        Some(draw_id(advances, rng))
    })
}

/// 在闭区间内扫描训练家 ID，选择符合 `filter` 的帧。
/// 每个候选最多报告一个 ID，零原始 ID 会按游戏规则继续抽取。返回 Adv 升序结果。
/// 取消后丢弃所有部分结果。
pub fn generate_ids(
    seed: SeedPair64,
    range: ScanRange,
    filter: IdFilter,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<IdRow>, ScanError> {
    scan(seed, range, cancel, |advances, rng| {
        let NumericIdRow {
            tid,
            sid,
            tsv,
            display_tid,
            ..
        } = draw_id(advances, rng);
        if filter.tid.is_some_and(|value| value != tid)
            || filter.sid.is_some_and(|value| value != sid)
            || filter.tsv.is_some_and(|value| value != tsv)
            || filter.display_tid.is_some_and(|value| value != display_tid)
        {
            return None;
        }
        Some(IdRow {
            advances,
            tid,
            sid,
            tsv,
            display_tid,
            display_tid_text: format!("{display_tid:06}"),
        })
    })
}

/// 在指定闭区间内按实测面板反查。使用请求的领队、训练家和偏移，尝试同版本玫瑰公园同组预设。
/// 返回所有匹配帧，按 Adv 升序。同 Adv 保持预设顺序，以便调用方处理唯一性或保护停机。
/// 输入的面板无效或取消时返回错误。
pub fn reverse_lookup(
    request: &StaticRequest,
    panel: &ObservedPanel,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<StaticRow>, ScanError> {
    if !panel.is_valid() {
        return Err(ScanError::InvalidRequest);
    }
    check_cancel(cancel)?;
    let mut found = Vec::new();
    let alternatives = reverse_encounters(request.encounter.species, request.profile.version);
    if alternatives.len() <= 1 {
        return generate_static_with(request, &[], cancel, |row| {
            panel.matches(&row, request.encounter.form).then_some(row)
        });
    }
    for &&encounter in &alternatives {
        let next = StaticRequest {
            encounter,
            ..*request
        };
        found.extend(generate_static_with(&next, &[], cancel, |row| {
            panel.matches(&row, encounter.form).then_some(row)
        })?);
    }
    found.sort_by_key(|row| row.advances);
    check_cancel(cancel)?;
    Ok(found)
}

#[cfg(test)]
mod id_tests;
#[cfg(test)]
mod static_tests;

#[cfg(test)]
#[test]
#[ignore = "Release 区分短块调度与逐帧遭遇计算"]
fn bench_static_chunks() {
    use crate::{filter::ShinyFilter, species::encounter};
    use std::{hint::black_box, time::Instant};

    // SPEC-21：复现自动搜索的 611 次调用。空绘制保留起点跳转、分块、逐帧推进和并行收集。
    let seed = SeedPair64(0x123456789abcdef0, 0x1111111122222222);
    let filters = [TargetFilter {
        shiny: ShinyFilter::Either,
        ..Default::default()
    }];
    let run = |draw: bool| {
        let start = Instant::now();
        let mut hits = 0;
        for from in (0..10_000_000u64).step_by(16_384) {
            let range = ScanRange {
                initial_adv: from,
                extra_adv: (10_000_000 - from).min(16_384) - 1,
                offset: 0,
            };
            let rows = if draw {
                let request = StaticRequest {
                    seed,
                    range,
                    encounter: *encounter(493, GameVersion::Bdsp).unwrap(),
                    profile: TrainerProfile::default(),
                    lead: Lead::None,
                };
                generate_static(&request, &filters, None)
            } else {
                scan(seed, range, None, |_, rng| {
                    black_box(rng);
                    None
                })
            }
            .unwrap();
            hits += black_box(rows).len();
        }
        assert_eq!(hits, if draw { 2486 } else { 0 });
        start.elapsed()
    };
    run(true);
    let mut times = [Vec::new(), Vec::new()];
    for i in 0..9 {
        for draw in [i % 2 == 0, i % 2 != 0] {
            times[usize::from(draw)].push(run(draw));
        }
    }
    for (name, mut data) in ["scan_no_draw", "generate_static"].into_iter().zip(times) {
        data.sort_unstable();
        println!(
            "{name} chunks=611 n=9 median={:?} max={:?}",
            data[4], data[8]
        );
    }
}
