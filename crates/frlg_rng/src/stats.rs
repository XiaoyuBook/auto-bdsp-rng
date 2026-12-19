//! 由能力值反推个体值范围（原版 `tenlines_utils.iv_calculator`）。
//!
//! 多次观察取交集；某项观察在 0–31 内没有任何个体值能得到读数时，该项交集为空，
//! 结果以下限 32、上限 0 表示不可能（原版 `c99cba4` 的行为；归档版会忽略这种读数）。

use crate::data::NATURES;

/// 一次能力值读数：性格英文名、等级和六项能力值（HP / 攻击 / 防御 / 特攻 / 特防 / 速度）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatObservation {
    pub nature: String,
    pub level: u8,
    pub stats: [u16; 6],
}

/// 努力值：所有观察共用一组，或每次观察各一组。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffortValues {
    Constant([u16; 6]),
    PerObservation(Vec<[u16; 6]>),
}

/// 性格加成项（1 攻击、2 防御、3 特攻、4 特防、5 速度；-1 无）。
const NATURE_BOOST: [i8; 25] = [
    -1, 1, 1, 1, 1, 2, -1, 2, 2, 2, 5, 5, -1, 5, 5, 3, 3, 3, -1, 3, 4, 4, 4, 4, -1,
];
const NATURE_REDUCE: [i8; 25] = [
    -1, 2, 5, 3, 4, 1, -1, 5, 3, 4, 1, 2, -1, 3, 4, 1, 2, 5, -1, 4, 1, 2, 5, 3, -1,
];

fn check_effort(values: &[u16; 6], per_observation: bool) -> Result<(), String> {
    if values.iter().any(|&v| v > 255) {
        return Err(if per_observation {
            "each observation requires six effort values in 0-255".into()
        } else {
            "each effort value must be in 0-255".into()
        });
    }
    if values.iter().map(|&v| u32::from(v)).sum::<u32>() > 510 {
        return Err("the six effort values must total no more than 510".into());
    }
    Ok(())
}

/// 第三世代能力值公式，浮点运算与原版相同。
pub fn stat_value(
    stat: usize,
    base: u8,
    iv: u8,
    effort: u16,
    level: u8,
    nature: Option<usize>,
) -> u16 {
    let level = f64::from(level);
    let core =
        ((2.0 * f64::from(base) + f64::from(iv) + f64::from(effort / 4)) * level / 100.0).floor();
    if stat == 0 {
        return (core + level + 10.0) as u16;
    }
    let mut value = core + 5.0;
    // 性格编号超出 0–24 时按无修正处理，与认不出性格名时相同，不越界（FR-44）。
    if let Some((boost, reduce)) =
        nature.and_then(|n| Some((*NATURE_BOOST.get(n)?, *NATURE_REDUCE.get(n)?)))
    {
        if boost == stat as i8 {
            value = (value * 1.1).floor();
        } else if reduce == stat as i8 {
            value = (value * 0.9).floor();
        }
    }
    value as u16
}

/// 返回每项个体值的 `(下限, 上限)`；不可能的项为 `(32, 0)`。没有观察时为 0–31。
pub fn iv_range_from_stats(
    observations: &[StatObservation],
    base_stats: [u8; 6],
    effort: &EffortValues,
) -> Result<([u8; 6], [u8; 6]), String> {
    if let EffortValues::PerObservation(list) = effort {
        if list.len() != observations.len() {
            return Err("one effort vector is required for each observation".into());
        }
        for values in list {
            check_effort(values, true)?;
        }
    }
    if observations.is_empty() {
        return Ok(([0; 6], [31; 6]));
    }
    if let EffortValues::Constant(values) = effort {
        check_effort(values, false)?;
    }
    let mut possible = [u32::MAX; 6];
    for (index, obs) in observations.iter().enumerate() {
        let terms = match effort {
            EffortValues::Constant(values) => *values,
            EffortValues::PerObservation(list) => list[index],
        };
        let title = {
            let mut chars = obs.nature.trim().chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase()
                    .chain(chars.flat_map(char::to_lowercase))
                    .collect()
            })
        };
        let nature = NATURES.iter().position(|n| *n == title);
        for stat in 0..6 {
            let mut mask = 0u32;
            for iv in 0..32u8 {
                if stat_value(stat, base_stats[stat], iv, terms[stat], obs.level, nature)
                    == obs.stats[stat]
                {
                    mask |= 1 << iv;
                }
            }
            possible[stat] &= mask;
        }
    }
    let mut lower = [32u8; 6];
    let mut upper = [0u8; 6];
    for stat in 0..6 {
        if possible[stat] != 0 {
            lower[stat] = possible[stat].trailing_zeros() as u8;
            upper[stat] = 31 - possible[stat].leading_zeros() as u8;
        }
    }
    Ok((lower, upper))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-44：性格编号超出 0–24 不再越界，按无修正计算（与认不出性格名时相同）。
    #[test]
    fn out_of_range_natures_count_as_neutral() {
        for stat in 0..6 {
            let neutral = stat_value(stat, 100, 31, 0, 50, None);
            for nature in [25, 26, 1000, usize::MAX] {
                assert_eq!(stat_value(stat, 100, 31, 0, 50, Some(nature)), neutral);
            }
        }
    }
}
