//! 等级、努力值、性格、个性与六维面板反推。

use crate::generator::StaticRow;
use crate::species::personal;
use serde::{Deserialize, Serialize};

const NATURE_ORDER: [usize; 5] = [1, 2, 5, 3, 4];
const CHARACTERISTIC_ORDER: [usize; 6] = [0, 1, 2, 5, 3, 4];

/// 按加密常量选择最高 IV 的并列优先项，返回 0–29 的 PokeFinder 个性索引。
/// `ivs` 的顺序为 HP、攻击、防御、特攻、特防、速度。
pub fn characteristic(ec: u32, ivs: [u8; 6]) -> u8 {
    let maximum = ivs.into_iter().max().unwrap_or(0);
    let start = (ec % 6) as usize;
    for offset in 0..6 {
        let i = (start + offset) % 6;
        if ivs[CHARACTERISTIC_ORDER[i]] == maximum {
            return i as u8 * 5 + maximum % 5;
        }
    }
    unreachable!("六维 IV 至少有一项最大值")
}

fn modifier(stat: usize, nature: u8) -> u16 {
    let (up, down) = (nature as usize / 5, nature as usize % 5);
    if up == down {
        return 100;
    }
    if NATURE_ORDER.get(up) == Some(&stat) {
        110
    } else if NATURE_ORDER.get(down) == Some(&stat) {
        90
    } else {
        100
    }
}

fn value(species: u16, stat: usize, base: u8, iv: u8, level: u8, ev: u8, nature: u8) -> u16 {
    if species == 292 && stat == 0 {
        return 1;
    }
    let scaled = (u32::from(base) * 2 + u32::from(iv) + u32::from(ev / 4)) * u32::from(level) / 100;
    if stat == 0 {
        (scaled + u32::from(level) + 10) as u16
    } else {
        ((scaled + 5) * u32::from(modifier(stat, nature)) / 100) as u16
    }
}

pub(crate) fn compute_stats(
    species: u16,
    base: [u8; 6],
    level: u8,
    nature: u8,
    ivs: [u8; 6],
    evs: [u8; 6],
) -> [u16; 6] {
    std::array::from_fn(|i| value(species, i, base[i], ivs[i], level, evs[i], nature))
}

/// 计算真实六维能力值。数组顺序为 HP、攻击、防御、特攻、特防、速度。
/// 等级须为 1–100，性格 0–24，IV 0–31，努力值单项 0–252、总和最多 510。
/// 物种/形态或参数无效时返回 `None`。
pub fn calculate_stats(
    species: u16,
    form: u8,
    level: u8,
    nature: u8,
    ivs: [u8; 6],
    evs: [u8; 6],
) -> Option<[u16; 6]> {
    if !(1..=100).contains(&level) || nature >= 25 || ivs.iter().any(|&x| x > 31) || !valid_evs(evs)
    {
        return None;
    }
    Some(compute_stats(
        species,
        personal(species, form)?.base_stats,
        level,
        nature,
        ivs,
        evs,
    ))
}

fn valid_evs(evs: [u8; 6]) -> bool {
    evs.iter().all(|&ev| ev <= 252) && evs.into_iter().map(u16::from).sum::<u16>() <= 510
}

/// 一组实际能力值观测。六维顺序为 HP、攻击、防御、特攻、特防、速度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatObservation {
    /// 测量时等级，范围 1–100。
    pub level: u8,
    /// 测量时面板能力值，范围 1–9999。
    pub stats: [u16; 6],
    /// 测量时努力值，缺省为 0。
    #[serde(default)]
    pub evs: [u8; 6],
}
impl StatObservation {
    fn is_valid(self) -> bool {
        (1..=100).contains(&self.level)
            && valid_evs(self.evs)
            && self.stats.iter().all(|&n| (1..=9999).contains(&n))
    }
}

/// 反查命中帧时使用的实际面板证据。未读到的性格、个性与闪光状态可省略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservedPanel {
    /// 观测等级、六维能力及努力值。
    pub observation: StatObservation,
    /// 已知性格索引（0–24）。
    pub nature: Option<u8>,
    /// 已知个性索引（0–29）。
    pub characteristic: Option<u8>,
    /// 已知闪光编码。0 为普通，1 为星闪，2 为方闪。
    pub shiny: Option<u8>,
}
impl ObservedPanel {
    pub(crate) fn is_valid(&self) -> bool {
        self.observation.is_valid()
            && self.nature.is_none_or(|n| n < 25)
            && self.characteristic.is_none_or(|n| n < 30)
            && self.shiny.is_none_or(|n| n < 3)
    }
    pub(crate) fn matches(&self, row: &StaticRow, form: u8) -> bool {
        let obs = self.observation;
        self.nature.is_none_or(|n| n == row.nature)
            && self.characteristic.is_none_or(|n| n == row.characteristic)
            && self.shiny.is_none_or(|n| n == row.shiny)
            && calculate_stats(row.species, form, obs.level, row.nature, row.ivs, obs.evs)
                == Some(obs.stats)
    }
}

/// 一种可能的性格及每项 IV 的投影。区间可能含空隙，精确值见 `values`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IvResult {
    /// 性格索引，0–24。
    pub nature: u8,
    /// 全部可能值的闭区间，六维顺序与输入相同。
    pub ranges: [[u8; 2]; 6],
    /// 按升序排列的确切可能值。
    pub values: [Vec<u8>; 6],
    /// 保持最新观测努力值时能首次区分该项上下界的等级，无法区分为 `None`。
    pub next_levels: [Option<u8>; 6],
}

/// 根据同一个体的 1–100 组面板反推 IV。可指定性格（0–24）、个性（0–29）和觉醒力量属性（0–15）。
/// 未知 EC 时接受个性指向与最高 IV 并列的任一项。输入无效返回 `None`，无解返回空数组。
pub fn calculate_ivs(
    species: u16,
    form: u8,
    observations: &[StatObservation],
    nature: Option<u8>,
    characteristic: Option<u8>,
    hidden_power: Option<u8>,
) -> Option<Vec<IvResult>> {
    let base = personal(species, form)?.base_stats;
    if !(1..=100).contains(&observations.len())
        || observations.iter().any(|o| !o.is_valid())
        || nature.is_some_and(|n| n >= 25)
        || characteristic.is_some_and(|n| n >= 30)
        || hidden_power.is_some_and(|n| n >= 16)
    {
        return None;
    }
    let latest = *observations.iter().max_by_key(|o| o.level)?;
    let mut results = Vec::new();
    for n in (0..25).filter(|&n| nature.is_none_or(|requested| n == requested)) {
        let possible: [Vec<u8>; 6] = std::array::from_fn(|i| {
            (0..=31)
                .filter(|&iv| {
                    observations.iter().all(|obs| {
                        value(species, i, base[i], iv, obs.level, obs.evs[i], n) == obs.stats[i]
                    })
                })
                .collect()
        });
        if possible.iter().any(Vec::is_empty) {
            continue;
        }
        let values = constrained_values(&possible, characteristic, hidden_power);
        if values.iter().any(Vec::is_empty) {
            continue;
        }
        let ranges = std::array::from_fn(|i| [values[i][0], values[i][values[i].len() - 1]]);
        let next_levels = std::array::from_fn(|i| {
            let [lo, hi] = ranges[i];
            ((latest.level + 1)..=100).find(|&level| {
                value(species, i, base[i], lo, level, latest.evs[i], n)
                    != value(species, i, base[i], hi, level, latest.evs[i], n)
            })
        });
        results.push(IvResult {
            nature: n,
            ranges,
            values,
            next_levels,
        });
    }
    Some(results)
}

fn constrained_values(
    possible: &[Vec<u8>; 6],
    characteristic: Option<u8>,
    hidden_power: Option<u8>,
) -> [Vec<u8>; 6] {
    if characteristic.is_none() && hidden_power.is_none() {
        return possible.clone();
    }
    let top_stat = characteristic.map(|c| CHARACTERISTIC_ORDER[usize::from(c / 5)]);
    let maxima = top_stat.map_or_else(
        || vec![31],
        |i| {
            possible[i]
                .iter()
                .copied()
                .filter(|iv| iv % 5 == characteristic.unwrap_or(0) % 5)
                .collect()
        },
    );
    let mut union = [0u32; 6];
    for maximum in maxima {
        for pattern in 0..64u8 {
            if hidden_power.map_or(pattern != 0, |power| {
                u16::from(pattern) * 15 / 63 != u16::from(power)
            }) {
                continue;
            }
            let masks: [u32; 6] = std::array::from_fn(|stat| {
                possible[stat]
                    .iter()
                    .copied()
                    .filter(|&iv| {
                        let compatible = if top_stat == Some(stat) {
                            iv == maximum
                        } else {
                            iv <= maximum
                        };
                        let bit = [0, 1, 2, 4, 5, 3][stat];
                        compatible && (hidden_power.is_none() || (pattern >> bit) & 1 == iv & 1)
                    })
                    .fold(0, |mask, iv| mask | (1 << iv))
            });
            if !masks.contains(&0) {
                for (merged, mask) in union.iter_mut().zip(masks) {
                    *merged |= mask;
                }
            }
        }
    }
    std::array::from_fn(|i| (0..=31).filter(|&iv| union[i] & (1 << iv) != 0).collect())
}
