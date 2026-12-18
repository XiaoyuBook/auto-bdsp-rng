//! 由个体值反推产生它们的 LCRNG 状态（PokeFinder `LCRNGReverse::recoverPokeRNGIV`）。

use crate::ivs::Ivs;

/// 第三世代生成方式。Method 1 与 Method 2 的个体值是连续两次随机数，
/// Method 2 在 PID 与个体值之间多消耗一次；Method 4 在两次个体值之间多消耗一次。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    One,
    Two,
    Four,
}

impl Method {
    /// 参考实现使用的枚举值：Method 1 = 1、Method 2 = 3、Method 4 = 4。
    pub const fn code(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Two => 3,
            Self::Four => 4,
        }
    }

    /// 由参考实现的枚举值解析；2（Method 1 Reverse）和其他值不受支持。
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::One),
            3 => Some(Self::Two),
            4 => Some(Self::Four),
            _ => None,
        }
    }
}

/// 返回高 16 位恰为第一个个体值字的状态（即刚产生第一个个体值字后的状态），可能为 0、2、4… 个。
///
/// 顺序与参考实现相同：先扫第一组起点，再扫翻转最高位的第二组起点，
/// 每个命中的状态后紧跟它翻转第 31 位的孪生状态。
pub fn recover_iv_seeds(ivs: &Ivs, method: Method) -> Vec<u32> {
    let (add, mult, modulus, pattern, increment): (u32, u32, u64, u64, u64) = match method {
        Method::One | Method::Two => (0x6073, 0x41C6_4E6D, 0x67D3, 0x0D3E, 0x4034),
        Method::Four => (0xE97E_7B6A, 0xC2A2_9A69, 0x3A89, 0x2E4C, 0x5831),
    };
    let [hp, atk, def, spa, spd, spe] = ivs.map(u32::from);
    let first = (hp | (atk << 5) | (def << 10)) << 16;
    let second = (spe | (spa << 5) | (spd << 10)) << 16;
    // Method 1 的差值不含增量，Method 4 包含，与上游常数推导一致。
    let predicted = match method {
        Method::One | Method::Two => first.wrapping_mul(mult),
        Method::Four => first.wrapping_mul(mult).wrapping_add(add),
    };
    let diff = u64::from((second.wrapping_sub(predicted) >> 16) & 0xFFFF);
    let starts = [
        (((diff * modulus + increment) >> 16) * pattern) % modulus,
        ((((diff ^ 0x8000) * modulus + increment) >> 16) * pattern) % modulus,
    ];
    let mut seeds = Vec::new();
    for start in starts {
        let mut low = start;
        while low < 0x1_0000 {
            let seed = first | low as u32;
            if seed.wrapping_mul(mult).wrapping_add(add) & 0x7FFF_0000 == second {
                seeds.push(seed);
                seeds.push(seed ^ 0x8000_0000);
            }
            low += modulus;
        }
    }
    seeds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcrng;

    /// `seed` 的高 16 位是第一个个体值字，按生成方式向后读出第二个。
    fn ivs_of(seed: u32, method: Method) -> Ivs {
        let mut state = seed;
        let first = (seed >> 16) as u16;
        if method == Method::Four {
            lcrng::next_u16(&mut state);
        }
        let second = lcrng::next_u16(&mut state);
        let pick = |word: u16, shift: u16| ((word >> shift) & 31) as u8;
        [
            pick(first, 0),
            pick(first, 5),
            pick(first, 10),
            pick(second, 5),
            pick(second, 10),
            pick(second, 0),
        ]
    }

    #[test]
    fn recovered_seeds_regenerate_the_ivs_and_include_the_source() {
        for method in [Method::One, Method::Four] {
            for seed in [0x1234_5678u32, 0x8000_0001, 0xFFFF_FFFF, 7] {
                let ivs = ivs_of(seed, method);
                let found = recover_iv_seeds(&ivs, method);
                assert!(found.contains(&seed), "{method:?} {seed:08X}");
                for candidate in found {
                    assert_eq!(ivs_of(candidate, method), ivs);
                }
            }
        }
    }
}
