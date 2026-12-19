//! 由目标 Seed 反查可达的初始 Seed 与启动设置（Ten Lines `frlg_seeds`）。

use std::{collections::HashSet, sync::OnceLock};

use crate::{lcrng, seed_table::SeedTable};

/// 一条启动路线：用 `key` 设置在 `seed_time` 启动，得到 `initial_seed`，再前进 `advances` 帧到达目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitialSeedRoute {
    pub advances: u32,
    pub seed_time: u32,
    /// `设置名_按住按键`，例如 `stereo_h_start_none`。
    pub key: String,
    pub initial_seed: u16,
}

/// 反查失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InitialSeedError {
    Cancelled,
    /// 在给定游戏和设置下找不到任何可达的初始 Seed。
    NoReachableSeed {
        game: String,
    },
}

impl std::fmt::Display for InitialSeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("初始 Seed 搜索已取消"),
            Self::NoReachableSeed { game } => write!(f, "{game} 在当前设置下没有可达的初始 Seed"),
        }
    }
}

impl std::error::Error for InitialSeedError {}

/// 全部 65536 个 16 位初始 Seed，按 `0 - distance(0, seed)` 升序排列。
///
/// 第一项是“从该 Seed 到 0 号状态”还差的步数，二分查找时据此找到离目标最近、
/// 且在目标之前的初始 Seed。
pub fn sorted_initial_seeds() -> &'static [(u32, u16)] {
    static TABLE: OnceLock<Vec<(u32, u16)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut data: Vec<(u32, u16)> = (0..=u16::MAX)
            .map(|seed| (0u32.wrapping_sub(lcrng::distance(0, u32::from(seed))), seed))
            .collect();
        data.sort_unstable_by_key(|entry| entry.0);
        data
    })
}

/// 第一个“距离键”大于目标的位置；没有更大的键时回到 0（环绕）。
pub fn closest_initial_seed_index(target_seed: u32) -> usize {
    let data = sorted_initial_seeds();
    let target = u32::MAX - lcrng::distance(0, target_seed);
    let index = data.partition_point(|entry| entry.0 <= target);
    if index < data.len() { index } else { 0 }
}

/// 启动时按住某按键对初始 Seed 的固定偏移：`(按键模式, 按住按键名, 偏移)`。
pub(crate) fn held_button_offsets(game: &str) -> &'static [(&'static str, &'static str, i32)] {
    const ENG_GBA: &[(&str, &str, i32)] = &[
        ("a", "startup_select", -1),
        ("a", "startup_a", -8),
        ("a", "blackout_r", -23),
        ("a", "blackout_a", -31),
        ("a", "blackout_l", 2),
        ("a", "blackout_al", -33),
        ("a", "none", 0),
        ("h", "startup_select", 7),
        ("h", "startup_a", 3),
        ("h", "blackout_r", -23),
        ("h", "blackout_a", -23),
        ("h", "none", 0),
        ("r", "startup_select", -1),
        ("r", "startup_a", -18),
        ("r", "blackout_r", -23),
        ("r", "blackout_a", -39),
        ("r", "none", 0),
    ];
    const EU: &[(&str, &str, i32)] = &[
        ("a", "startup_select", 8),
        ("a", "none", -1),
        ("h", "startup_select", 7),
        ("h", "none", 0),
        ("r", "startup_select", -9),
        ("r", "none", -8),
    ];
    const FR_JPN_1_0: &[(&str, &str, i32)] = &[
        ("a", "startup_select", -1),
        ("a", "startup_a", 1),
        ("a", "blackout_r", -10),
        ("a", "blackout_a", -18),
        ("a", "blackout_l", -3),
        ("a", "none", 0),
        ("h", "startup_select", 7),
        ("h", "startup_a", 3),
        ("h", "blackout_r", -27),
        ("h", "blackout_a", -24),
        ("h", "none", 0),
        ("r", "startup_select", 0),
        ("r", "startup_a", -18),
        ("r", "blackout_r", -23),
        ("r", "blackout_a", -40),
        ("r", "none", 0),
    ];
    const FR_JPN_1_1: &[(&str, &str, i32)] = &[
        ("a", "startup_select", 10),
        ("a", "startup_a", -9),
        ("a", "blackout_r", -23),
        ("a", "blackout_a", -31),
        ("a", "blackout_l", -6),
        ("a", "none", 0),
        ("h", "startup_select", -7),
        ("h", "startup_a", -19),
        ("h", "blackout_r", -21),
        ("h", "blackout_a", -29),
        ("h", "none", 0),
        ("r", "startup_select", -7),
        ("r", "startup_a", -4),
        ("r", "blackout_r", -29),
        ("r", "blackout_a", -38),
        ("r", "none", 0),
    ];
    const LG_JPN: &[(&str, &str, i32)] = &[
        ("a", "startup_select", -1),
        ("a", "startup_a", -9),
        ("a", "blackout_r", -22),
        ("a", "blackout_a", -40),
        ("a", "blackout_l", -7),
        ("a", "none", 0),
        ("h", "startup_select", -1),
        ("h", "startup_a", -18),
        ("h", "blackout_r", -23),
        ("h", "blackout_a", -31),
        ("h", "none", 0),
        ("r", "startup_select", -1),
        ("r", "startup_a", -23),
        ("r", "blackout_r", -23),
        ("r", "blackout_a", -39),
        ("r", "none", 0),
    ];
    const NONE_ONLY: &[(&str, &str, i32)] = &[("a", "none", 0), ("h", "none", 0), ("r", "none", 0)];
    const NX: &[(&str, &str, i32)] = &[
        ("a", "none", 0),
        ("h", "none", 0),
        ("h", "blackout_r", -36),
        ("h", "blackout_l", -36),
        ("r", "none", 0),
    ];
    const JPN_NX: &[(&str, &str, i32)] = &[("h", "none", 0)];
    match game {
        "fr" | "lg" => ENG_GBA,
        "fr_eu" | "lg_eu" => EU,
        "fr_jpn_1_0" => FR_JPN_1_0,
        "fr_jpn_1_1" => FR_JPN_1_1,
        "lg_jpn" => LG_JPN,
        "fr_nx" | "lg_nx" | "fr_nx2" | "lg_nx2" => NX,
        "fr_jpn_nx" | "lg_jpn_nx" | "fr_jpn_nx2" | "lg_jpn_nx2" => JPN_NX,
        // mGBA 与未知版本都只用不按键的路线。
        _ => NONE_ONLY,
    }
}

/// 列出能到达 `target_seed` 的启动路线，按所需帧数从少到多，最多 `result_count` 条。
///
/// - `offset`：目标 Seed 需要额外后退的帧数（可为负），对应参考实现的同名参数。
/// - `min_advances`：只保留所需帧数不少于该值的初始 Seed（参考实现的 `ttv_frames_out`）。
/// - `key_filter`：只保留 `设置名_按住按键` 在集合内的路线。
///
/// 只遍历一圈 16 位初始 Seed，所以结果不会重复。一条都没有时返回 `NoReachableSeed`。
#[allow(clippy::too_many_arguments)]
pub fn frlg_seeds(
    target_seed: u32,
    result_count: usize,
    offset: i64,
    game: &str,
    min_advances: u32,
    table: &SeedTable,
    key_filter: Option<&HashSet<String>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<InitialSeedRoute>, InitialSeedError> {
    let target_seed = lcrng::jump(target_seed, (offset as u32).wrapping_neg());
    let offsets = held_button_offsets(game);
    let base_distance = lcrng::distance(0, target_seed);
    let start = closest_initial_seed_index(target_seed);
    let data = sorted_initial_seeds();
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for i in 0..data.len() {
        if results.len() >= result_count {
            break;
        }
        if i % 256 == 0 && cancelled() {
            return Err(InitialSeedError::Cancelled);
        }
        let (offset_advances, seed) = data[(start + i) % data.len()];
        let advances = offset_advances.wrapping_add(base_distance);
        if advances < min_advances {
            continue;
        }
        'buttons: for (button_mode, held, held_offset) in offsets {
            let unoffset = (i32::from(seed) - held_offset) as u16;
            for entry in table.entries_for(unoffset) {
                if entry.button_mode != *button_mode {
                    continue;
                }
                let key = format!("{}_{held}", entry.key);
                if key_filter.is_some_and(|filter| !filter.contains(&key)) {
                    continue;
                }
                if !seen.insert((seed, advances, entry.seed_time, key.clone())) {
                    continue;
                }
                results.push(InitialSeedRoute {
                    advances,
                    seed_time: entry.seed_time,
                    key,
                    initial_seed: seed,
                });
                if results.len() >= result_count {
                    break 'buttons;
                }
            }
        }
    }
    if results.is_empty() {
        return Err(InitialSeedError::NoReachableSeed {
            game: game.to_owned(),
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_table_has_every_seed_once() {
        let data = sorted_initial_seeds();
        assert_eq!(data.len(), 65536);
        let mut seeds: Vec<u16> = data.iter().map(|e| e.1).collect();
        seeds.sort_unstable();
        seeds.dedup();
        assert_eq!(seeds.len(), 65536);
        assert!(data.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn routes_reach_the_target() {
        let table = SeedTable::bundled("fr_nx").unwrap();
        let routes = frlg_seeds(0x9559_4272, 8, 0, "fr_nx", 0, table, None, &|| false).unwrap();
        assert!(!routes.is_empty());
        for route in &routes {
            assert_eq!(
                lcrng::jump(u32::from(route.initial_seed), route.advances),
                0x9559_4272
            );
        }
        assert!(routes.windows(2).all(|w| w[0].advances <= w[1].advances));
    }
}
