use bdsp_config_store::configs::LoopMode;

/// 判断当前轮结束后是否允许开启下一轮。
///
/// SPEC-LOOP：轮号从 1 开始，顺延、原地重测、逃跑续搜和多段过帧都不会调用此函数。
/// 在 `u32::MAX` 轮号处禁止递增，避免轮号回绕后暗增轮次上限。
pub(crate) fn allows_next(mode: LoopMode, round: u32) -> bool {
    if round == u32::MAX {
        return false;
    }
    match mode {
        LoopMode::Once => false,
        LoopMode::Count { count } => round < count,
        // SPEC-LOOP：无限模式只受可表示轮号边界保护，不人为增加轮次上限。
        LoopMode::Infinite => true,
    }
}

#[cfg(test)]
mod tests {
    use super::allows_next;
    use bdsp_config_store::configs::LoopMode;

    #[test]
    fn spec_loop_boundary_property_holds_for_representative_modes_and_rounds() {
        // 属性：once 永远只有首轮，count(N) 恰好允许 1..N-1，MAX 轮绝不回绕，
        // infinite 在所有可表示的非 MAX 轮号都允许继续。
        let rounds = [0, 1, 2, 3, 9_999, u32::MAX - 1, u32::MAX];
        for round in rounds {
            assert!(!allows_next(LoopMode::Once, round));
            assert_eq!(
                allows_next(LoopMode::Count { count: 3 }, round),
                round < 3 && round < u32::MAX,
                "count(3) 在轮号 {round} 的边界行为不一致"
            );
            assert_eq!(
                allows_next(LoopMode::Infinite, round),
                round < u32::MAX,
                "infinite 在轮号 {round} 不应回绕或暗增上限"
            );
        }

        // 属性：任意有限 N 的总轮数上限不超过 N，覆盖最大可表示配置。
        for count in [1, 2, 3, 9_999, u32::MAX] {
            let mut started = 0u64;
            for round in 1..=u32::min(count, 64) {
                started += 1;
                assert_eq!(
                    allows_next(LoopMode::Count { count }, round),
                    round < count && round < u32::MAX
                );
            }
            assert!(started <= u64::from(count));
            assert!(!allows_next(LoopMode::Count { count }, u32::MAX));
        }
    }
}
