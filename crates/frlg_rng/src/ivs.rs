//! 六项个体值的类型、枚举顺序与按总和计数。

use std::ops::ControlFlow;

/// 个体值，顺序为 HP / 攻击 / 防御 / 特攻 / 特防 / 速度，每项 0..=31。
pub type Ivs = [u8; 6];

/// 全部为 0 的下限。
pub const IV_MIN: Ivs = [0; 6];
/// 全部为 31 的上限。
pub const IV_MAX: Ivs = [31; 6];

/// 依次访问 `[min, max]` 内的个体值组合，回调返回 `Break` 时立即停止并返回 `Break`。
///
/// - `total` 为 `None`：按 HP 到速度的字典序从小到大，与 `itertools.product` 相同。
/// - `total` 为 `Some(t)`：只访问总和恰为 `t` 的组合；前五项从大到小、末项由余量决定，
///   与参考实现的分层搜索顺序一致，使高个体值组合先出现。
///
/// 任一项下限大于上限时不访问任何组合。
pub fn each_iv<F>(min: Ivs, max: Ivs, total: Option<u32>, mut visit: F) -> ControlFlow<()>
where
    F: FnMut(Ivs) -> ControlFlow<()>,
{
    if min.iter().zip(max.iter()).any(|(lo, hi)| lo > hi) {
        return ControlFlow::Continue(());
    }
    match total {
        None => {
            let mut current = min;
            loop {
                visit(current)?;
                // 末项（速度）变化最快。
                let mut index = 5;
                loop {
                    if current[index] < max[index] {
                        current[index] += 1;
                        break;
                    }
                    current[index] = min[index];
                    if index == 0 {
                        return ControlFlow::Continue(());
                    }
                    index -= 1;
                }
            }
        }
        Some(total) => {
            let mut suffix_min = [0u32; 7];
            let mut suffix_max = [0u32; 7];
            for index in (0..6).rev() {
                suffix_min[index] = suffix_min[index + 1] + u32::from(min[index]);
                suffix_max[index] = suffix_max[index + 1] + u32::from(max[index]);
            }
            let mut current = [0u8; 6];
            visit_total(
                0,
                total,
                &min,
                &max,
                &suffix_min,
                &suffix_max,
                &mut current,
                &mut visit,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_total<F>(
    index: usize,
    remaining: u32,
    min: &Ivs,
    max: &Ivs,
    suffix_min: &[u32; 7],
    suffix_max: &[u32; 7],
    current: &mut Ivs,
    visit: &mut F,
) -> ControlFlow<()>
where
    F: FnMut(Ivs) -> ControlFlow<()>,
{
    if index == 5 {
        if u32::from(min[5]) <= remaining && remaining <= u32::from(max[5]) {
            current[5] = remaining as u8;
            return visit(*current);
        }
        return ControlFlow::Continue(());
    }
    // 余下各项能承担的总和区间决定本项可取的范围。
    let lower = u32::from(min[index]).max(remaining.saturating_sub(suffix_max[index + 1]));
    let Some(rest) = remaining.checked_sub(suffix_min[index + 1]) else {
        return ControlFlow::Continue(());
    };
    let upper = u32::from(max[index]).min(rest);
    let mut value = upper;
    while value >= lower {
        current[index] = value as u8;
        visit_total(
            index + 1,
            remaining - value,
            min,
            max,
            suffix_min,
            suffix_max,
            current,
            visit,
        )?;
        if value == 0 {
            break;
        }
        value -= 1;
    }
    ControlFlow::Continue(())
}

/// 第 t 项为 `[min, max]` 内总和为 t 的组合数，长度为 `sum(max) + 1`。
/// 任一项下限大于上限时返回空表。
pub fn iv_total_counts(min: Ivs, max: Ivs) -> Vec<u64> {
    let mut counts = vec![1u64];
    for (lo, hi) in min.iter().zip(max.iter()) {
        if lo > hi {
            return Vec::new();
        }
        let mut next = vec![0u64; counts.len() + usize::from(*hi)];
        for (sum, count) in counts.iter().enumerate() {
            for value in *lo..=*hi {
                next[sum + usize::from(value)] += count;
            }
        }
        counts = next;
    }
    counts
}

/// `[min, max]` 内总和恰为 `total` 的组合数，超出范围为 0。
pub fn count_iv_combinations(min: Ivs, max: Ivs, total: u32) -> u64 {
    iv_total_counts(min, max)
        .get(total as usize)
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(min: Ivs, max: Ivs, total: Option<u32>) -> Vec<Ivs> {
        let mut out = Vec::new();
        let _ = each_iv(min, max, total, |ivs| {
            out.push(ivs);
            ControlFlow::Continue(())
        });
        out
    }

    #[test]
    fn plain_enumeration_is_lexicographic() {
        let out = collect([0, 0, 0, 0, 0, 0], [0, 0, 0, 0, 1, 1], None);
        assert_eq!(
            out,
            vec![
                [0, 0, 0, 0, 0, 0],
                [0, 0, 0, 0, 0, 1],
                [0, 0, 0, 0, 1, 0],
                [0, 0, 0, 0, 1, 1]
            ]
        );
    }

    #[test]
    fn total_enumeration_matches_filtered_plain_enumeration_as_a_set() {
        let (min, max) = ([0, 1, 0, 1, 0, 1], [2; 6]);
        for total in 0..14 {
            let mut exact = collect(min, max, Some(total));
            let mut filtered: Vec<_> = collect(min, max, None)
                .into_iter()
                .filter(|ivs| ivs.iter().map(|v| u32::from(*v)).sum::<u32>() == total)
                .collect();
            assert_eq!(exact.len() as u64, count_iv_combinations(min, max, total));
            exact.sort();
            filtered.sort();
            assert_eq!(exact, filtered);
        }
    }

    #[test]
    fn empty_ranges_visit_nothing() {
        assert!(collect([5, 0, 0, 0, 0, 0], [4, 31, 31, 31, 31, 31], None).is_empty());
        assert!(collect(IV_MIN, IV_MAX, Some(187)).is_empty());
        assert!(iv_total_counts([1, 0, 0, 0, 0, 0], IV_MIN).is_empty());
    }
}
