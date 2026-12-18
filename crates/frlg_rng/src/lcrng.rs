//! 第三世代 32 位线性同余发生器（PokeRNG）。

/// 正向乘数。
pub const MULT: u32 = 0x41C6_4E6D;
/// 正向增量。
pub const ADD: u32 = 0x6073;
/// 反向乘数。
pub const REVERSE_MULT: u32 = 0xEEB9_EB65;
/// 反向增量。
pub const REVERSE_ADD: u32 = 0x0A35_61A1;

/// 第 i 项是前进 2^i 步的 `(乘数, 增量)`，与 PokeFinder / Ten Lines 的跳跃表相同。
pub const JUMP_TABLE: [(u32, u32); 32] = [
    (0x41C64E6D, 0x6073),
    (0xC2A29A69, 0xE97E7B6A),
    (0xEE067F11, 0x31B0DDE4),
    (0xCFDDDF21, 0x67DBB608),
    (0x5F748241, 0xCBA72510),
    (0x8B2E1481, 0x1D29AE20),
    (0x76006901, 0xBA84EC40),
    (0x1711D201, 0x79F01880),
    (0xBE67A401, 0x08793100),
    (0xDDDF4801, 0x6B566200),
    (0x3FFE9001, 0x803CC400),
    (0x90FD2001, 0xA6B98800),
    (0x65FA4001, 0xE6731000),
    (0xDBF48001, 0x30E62000),
    (0xF7E90001, 0xF1CC4000),
    (0xEFD20001, 0x23988000),
    (0xDFA40001, 0x47310000),
    (0xBF480001, 0x8E620000),
    (0x7E900001, 0x1CC40000),
    (0xFD200001, 0x39880000),
    (0xFA400001, 0x73100000),
    (0xF4800001, 0xE6200000),
    (0xE9000001, 0xCC400000),
    (0xD2000001, 0x98800000),
    (0xA4000001, 0x31000000),
    (0x48000001, 0x62000000),
    (0x90000001, 0xC4000000),
    (0x20000001, 0x88000000),
    (0x40000001, 0x10000000),
    (0x80000001, 0x20000000),
    (0x00000001, 0x40000000),
    (0x00000001, 0x80000000),
];

/// 前进一步后的状态。
#[inline]
pub const fn next(seed: u32) -> u32 {
    seed.wrapping_mul(MULT).wrapping_add(ADD)
}

/// 后退一步后的状态。
#[inline]
pub const fn prev(seed: u32) -> u32 {
    seed.wrapping_mul(REVERSE_MULT).wrapping_add(REVERSE_ADD)
}

/// 前进 `advances` 步（按 2^32 取模，传入 `0u32.wrapping_sub(n)` 即后退 n 步）。
pub fn jump(mut seed: u32, advances: u32) -> u32 {
    for (bit, (mult, add)) in JUMP_TABLE.iter().enumerate() {
        if advances & (1 << bit) != 0 {
            seed = seed.wrapping_mul(*mult).wrapping_add(*add);
        }
    }
    seed
}

/// 从 `start` 前进到 `end` 所需的步数（按 2^32 取模，结果唯一）。
pub fn distance(mut start: u32, end: u32) -> u32 {
    let mut steps = 0u32;
    for (bit, (mult, add)) in JUMP_TABLE.iter().enumerate() {
        if start == end {
            break;
        }
        let mask = 1u32 << bit;
        if (start ^ end) & mask != 0 {
            start = start.wrapping_mul(*mult).wrapping_add(*add);
            steps |= mask;
        }
    }
    steps
}

/// 前进一步并返回新状态的高 16 位（即游戏里的 `Random()`）。
#[inline]
pub fn next_u16(seed: &mut u32) -> u16 {
    *seed = next(*seed);
    (*seed >> 16) as u16
}

/// 后退一步并返回新状态的高 16 位，反向搜索按此读出更早的随机数。
#[inline]
pub fn prev_u16(seed: &mut u32) -> u16 {
    *seed = prev(*seed);
    (*seed >> 16) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_and_prev_are_inverse() {
        for seed in [0, 1, 0x1234_5678, u32::MAX] {
            assert_eq!(prev(next(seed)), seed);
            assert_eq!(next(prev(seed)), seed);
        }
    }

    #[test]
    fn jump_matches_repeated_next_and_distance_inverts_jump() {
        let mut seed = 0xDEAD_BEEF;
        let start = seed;
        for _ in 0..1000 {
            seed = next(seed);
        }
        assert_eq!(jump(start, 1000), seed);
        assert_eq!(distance(start, seed), 1000);
        assert_eq!(jump(seed, 0u32.wrapping_sub(1000)), start);
        assert_eq!(distance(0, jump(0, 0xFEDC_BA98)), 0xFEDC_BA98);
    }
}
