//! 定点、野生和游走目标的反向搜索（Ten Lines 的 StaticSearcher3 / WildSearcher3 移植）。
//!
//! 搜索从个体值出发反推 Seed，再向前读出 PID 和遭遇信息。结果顺序、字段和筛选时机
//! 与冻结的参考实现逐项一致，黄金用例见 `tests/compute_reference.rs`。

use std::{collections::HashSet, ops::ControlFlow};

use crate::{
    ivs::{IV_MAX, IV_MIN, Ivs, each_iv},
    lcrng,
    pokemon::{EncounterType, encounter_slot, gender, hidden_power, shiny},
    reverse::{Method, recover_iv_seeds},
};

/// 一个候选的遭遇结果。`seed` 是遭遇开始前、由初始 Seed 前进若干帧得到的状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchState {
    pub seed: u32,
    pub pid: u32,
    pub ivs: Ivs,
    /// 特性位（PID 最低位）。
    pub ability: u8,
    pub gender: u8,
    /// 性格编号 0..=24（PID 对 25 取模）。
    pub nature: u8,
    pub shiny: u8,
    pub hidden_type: u8,
    pub hidden_power: u8,
    /// 野生搜索的额外字段；定点和游走为 `None`。
    pub wild: Option<WildInfo>,
}

/// 野生遭遇的槽位、物种和等级。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WildInfo {
    pub level: u8,
    pub encounter_slot: usize,
    pub species: u16,
    pub form: u8,
}

/// 遭遇表的一个槽位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncounterSlot {
    pub species: u16,
    pub form: u8,
    pub gender_ratio: u8,
    pub min_level: u8,
    pub max_level: u8,
}

/// 结果筛选条件。各项为 `None` 表示不限制；`Default` 等同不筛选。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearcherFilter {
    /// 允许的性格编号。
    pub natures: Option<Vec<u8>>,
    /// 0 不闪、1 星闪、2 方闪、3 星闪或方闪、255 不限。
    pub shiny: Option<u8>,
    /// 0 雄、1 雌、2 无性别、255 不限。
    pub gender: Option<u8>,
    pub hp_type: Option<u8>,
    pub iv_min: Ivs,
    pub iv_max: Ivs,
    /// 允许的野生槽位序号；只对野生搜索生效。
    pub slots: Option<Vec<usize>>,
    /// 0 或 1。
    pub ability: Option<u8>,
}

impl Default for SearcherFilter {
    fn default() -> Self {
        Self {
            natures: None,
            shiny: None,
            gender: None,
            hp_type: None,
            iv_min: IV_MIN,
            iv_max: IV_MAX,
            slots: None,
            ability: None,
        }
    }
}

impl SearcherFilter {
    fn nature_ok(&self, nature: u8) -> bool {
        self.natures
            .as_ref()
            .is_none_or(|natures| natures.contains(&nature))
    }

    pub(crate) fn shiny_ok(&self, value: u8) -> bool {
        match self.shiny {
            None | Some(255) => true,
            Some(3) => value == 1 || value == 2,
            Some(wanted) => value == wanted,
        }
    }

    /// 只检查与野生槽位无关、由 PID 决定的条件，用于尽早剪枝。
    fn pid_ok(&self, nature: u8, shiny_value: u8, ability: u8) -> bool {
        self.nature_ok(nature)
            && self.shiny_ok(shiny_value)
            && self.ability.is_none_or(|a| a == ability)
    }

    /// 完整检查。`slot` 只在野生搜索中传入。
    fn state_ok(&self, state: &SearchState, slot: Option<usize>) -> bool {
        (0..6).all(|i| self.iv_min[i] <= state.ivs[i] && state.ivs[i] <= self.iv_max[i])
            && self.nature_ok(state.nature)
            && self.shiny_ok(state.shiny)
            && self.gender.is_none_or(|g| g == 255 || g == state.gender)
            && self.hp_type.is_none_or(|t| t == state.hidden_type)
            && slot.is_none_or(|slot| self.slot_ok(slot))
            && self.ability.is_none_or(|a| a == state.ability)
    }

    fn slot_ok(&self, slot: usize) -> bool {
        self.slots
            .as_ref()
            .is_none_or(|slots| slots.contains(&slot))
    }
}

/// 搜索参数中与具体方式无关的部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IvRange {
    pub min: Ivs,
    pub max: Ivs,
    /// 只搜索个体值总和恰为该值的组合。
    pub total: Option<u32>,
}

impl IvRange {
    pub const fn new(min: Ivs, max: Ivs) -> Self {
        Self {
            min,
            max,
            total: None,
        }
    }
}

/// 搜索提前结束的原因。回调返回 `Break` 属于正常结束，不算错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// `cancelled` 回调返回了真。
    Cancelled,
    /// 火叶游走兽只能用 Method 1 或 Method 4 生成。
    RoamerMethodTwo,
    /// 游走搜索按闪光 PID 枚举，必须指定星闪、方闪或二者之一。
    RoamerNeedsShinyFilter,
    /// 遭遇表中某槽位的最低等级高于最高等级。
    InvalidLevelRange { slot: usize },
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("搜索已取消"),
            Self::RoamerMethodTwo => f.write_str("火叶游走兽不支持 Method 2"),
            Self::RoamerNeedsShinyFilter => f.write_str("游走搜索需要指定闪光条件"),
            Self::InvalidLevelRange { slot } => write!(f, "遭遇槽位 {slot} 的等级范围无效"),
        }
    }
}

impl std::error::Error for SearchError {}

fn base_state(pid: u32, ivs: Ivs, tsv: u16, gender_ratio: u8) -> SearchState {
    let (hidden_type, hidden_power) = hidden_power(&ivs);
    SearchState {
        seed: 0,
        pid,
        ivs,
        ability: (pid & 1) as u8,
        gender: gender(pid, gender_ratio),
        nature: (pid % 25) as u8,
        shiny: shiny(pid, tsv),
        hidden_type,
        hidden_power,
        wild: None,
    }
}

/// 从个体值字状态向前（时间上更早）读出 PID，返回 `(pid, 读完 PID 低位后的状态)`。
fn read_pid_backwards(iv_seed: u32, method: Method) -> (u32, u32) {
    let mut rng = iv_seed;
    if method == Method::Two {
        rng = lcrng::prev(rng);
    }
    let high = u32::from(lcrng::prev_u16(&mut rng));
    let low = u32::from(lcrng::prev_u16(&mut rng));
    ((high << 16) | low, rng)
}

/// 定点遭遇搜索。`bugged_roamer` 为真时按游走兽只保留 HP 与攻击低 3 位的个体值计算属性。
///
/// 结果按个体值组合的枚举顺序、再按反推 Seed 的顺序交给 `sink`。
#[allow(clippy::too_many_arguments)]
pub fn search_static(
    range: IvRange,
    method: Method,
    tsv: u16,
    gender_ratio: u8,
    bugged_roamer: bool,
    filter: &SearcherFilter,
    cancelled: &dyn Fn() -> bool,
    mut sink: impl FnMut(SearchState) -> ControlFlow<()>,
) -> Result<(), SearchError> {
    let mut was_cancelled = false;
    let _ = each_iv(range.min, range.max, range.total, |source| {
        if cancelled() {
            was_cancelled = true;
            return ControlFlow::Break(());
        }
        let ivs = if bugged_roamer {
            [source[0], source[1] & 7, 0, 0, 0, 0]
        } else {
            source
        };
        let (hidden_type, _) = hidden_power(&ivs);
        if filter.hp_type.is_some_and(|t| t != hidden_type) {
            return ControlFlow::Continue(());
        }
        for iv_seed in recover_iv_seeds(&source, method) {
            let (pid, rng) = read_pid_backwards(iv_seed, method);
            let mut state = base_state(pid, ivs, tsv, gender_ratio);
            if !filter.pid_ok(state.nature, state.shiny, state.ability)
                || !filter.state_ok(&state, None)
            {
                continue;
            }
            state.seed = lcrng::prev(rng);
            sink(state)?;
        }
        ControlFlow::Continue(())
    });
    if was_cancelled {
        Err(SearchError::Cancelled)
    } else {
        Ok(())
    }
}

/// 野生遭遇搜索（无特性领头）。`slots` 是该地点该遭遇方式的槽位表。
///
/// 对每个 PID 向更早的帧回溯性格判定循环，每一处能产生该性格的位置都是一个候选。
#[allow(clippy::too_many_arguments)]
pub fn search_wild(
    range: IvRange,
    method: Method,
    tsv: u16,
    slots: &[EncounterSlot],
    encounter: EncounterType,
    filter: &SearcherFilter,
    cancelled: &dyn Fn() -> bool,
    mut sink: impl FnMut(SearchState) -> ControlFlow<()>,
) -> Result<(), SearchError> {
    if let Some(slot) = slots.iter().position(|s| s.min_level > s.max_level) {
        return Err(SearchError::InvalidLevelRange { slot });
    }
    let mut was_cancelled = false;
    let _ = each_iv(range.min, range.max, range.total, |ivs| {
        if cancelled() {
            was_cancelled = true;
            return ControlFlow::Break(());
        }
        let (hidden_type, _) = hidden_power(&ivs);
        if filter.hp_type.is_some_and(|t| t != hidden_type) {
            return ControlFlow::Continue(());
        }
        for iv_seed in recover_iv_seeds(&ivs, method) {
            let (pid, mut rng) = read_pid_backwards(iv_seed, method);
            let base = base_state(pid, ivs, tsv, 127);
            if !filter.pid_ok(base.nature, base.shiny, base.ability) {
                continue;
            }
            let nature = u32::from(base.nature);
            let mut next = u32::from(lcrng::prev_u16(&mut rng));
            let mut next2 = u32::from(lcrng::prev_u16(&mut rng));
            loop {
                // 该位置的性格随机数命中目标性格：这里可能就是遭遇判定的起点。
                if next % 25 == nature {
                    let mut test = rng;
                    let slot_rand = u32::from(lcrng::prev_u16(&mut test));
                    let slot = encounter_slot(slot_rand % 100, encounter);
                    if filter.slot_ok(slot) && slot < slots.len() {
                        let info = slots[slot];
                        let span = u32::from(info.max_level - info.min_level) + 1;
                        let mut state = base.clone();
                        state.gender = gender(pid, info.gender_ratio);
                        state.wild = Some(WildInfo {
                            level: info.min_level + (next2 % span) as u8,
                            encounter_slot: slot,
                            species: info.species,
                            form: info.form,
                        });
                        if filter.state_ok(&state, Some(slot)) {
                            state.seed = lcrng::prev(test);
                            sink(state)?;
                        }
                    }
                }
                // 更早一次 PID 抽取若已得到同一性格，游戏不会再往前重抽，回溯到此为止。
                if ((next << 16) | next2) % 25 == nature {
                    break;
                }
                next = u32::from(lcrng::prev_u16(&mut rng));
                next2 = u32::from(lcrng::prev_u16(&mut rng));
            }
        }
        ControlFlow::Continue(())
    });
    if was_cancelled {
        Err(SearchError::Cancelled)
    } else {
        Ok(())
    }
}

/// 火叶游走兽搜索。游戏只保存第一个个体值字的低 8 位（HP 与攻击低 3 位），
/// 因此按闪光 PID 精确枚举：65536 个 PID 低位 × 允许的闪光异或值，再反推 Seed。
///
/// `filter.shiny` 必须为 1、2 或 3；防御到速度的范围必须包含 0，否则没有结果。
pub fn search_roamer(
    range: IvRange,
    method: Method,
    tsv: u16,
    gender_ratio: u8,
    filter: &SearcherFilter,
    cancelled: &dyn Fn() -> bool,
    mut sink: impl FnMut(SearchState) -> ControlFlow<()>,
) -> Result<(), SearchError> {
    if method == Method::Two {
        return Err(SearchError::RoamerMethodTwo);
    }
    let xors = match filter.shiny {
        Some(2) => 0..1u32,
        Some(1) => 1..8,
        Some(3) => 0..8,
        _ => return Err(SearchError::RoamerNeedsShinyFilter),
    };
    if (2..6).any(|i| range.min[i] > 0) {
        return Ok(());
    }
    let (hp_min, hp_max) = (range.min[0], range.max[0].min(31));
    let (atk_min, atk_max) = (range.min[1], range.max[1].min(7));
    if hp_min > hp_max || atk_min > atk_max {
        return Ok(());
    }
    let mut seen = HashSet::new();
    for pid_low in 0..0x1_0000u32 {
        if pid_low % 256 == 0 && cancelled() {
            return Err(SearchError::Cancelled);
        }
        for xor in xors.clone() {
            let pid_high = (u32::from(tsv) ^ pid_low ^ xor) & 0xFFFF;
            let pid = pid_low | (pid_high << 16);
            if !filter.nature_ok((pid % 25) as u8) {
                continue;
            }
            // 把两个 PID 半字无损打包成六项“个体值”，复用 Method 1 的连续两字反推。
            let packed = [
                (pid_high & 31) as u8,
                ((pid_high >> 5) & 31) as u8,
                ((pid_high >> 10) & 31) as u8,
                ((pid_low >> 5) & 31) as u8,
                ((pid_low >> 10) & 31) as u8,
                (pid_low & 31) as u8,
            ];
            for after_high in recover_iv_seeds(&packed, Method::One) {
                if after_high >> 16 != pid_high {
                    continue;
                }
                let after_low = lcrng::next(after_high);
                if after_low >> 16 != pid_low {
                    continue;
                }
                let mut iv_rng = after_low;
                if method == Method::Four {
                    iv_rng = lcrng::next(iv_rng);
                }
                let byte = (lcrng::next(iv_rng) >> 16) & 0xFF;
                let (hp, atk) = ((byte & 31) as u8, ((byte >> 5) & 7) as u8);
                if !(hp_min..=hp_max).contains(&hp) || !(atk_min..=atk_max).contains(&atk) {
                    continue;
                }
                if range
                    .total
                    .is_some_and(|total| u32::from(hp + atk) != total)
                {
                    continue;
                }
                let start = lcrng::prev(after_high);
                if seen.contains(&start) {
                    continue;
                }
                let mut state = base_state(pid, [hp, atk, 0, 0, 0, 0], tsv, gender_ratio);
                if !filter.state_ok(&state, None) {
                    continue;
                }
                seen.insert(start);
                state.seed = start;
                if sink(state).is_break() {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}
