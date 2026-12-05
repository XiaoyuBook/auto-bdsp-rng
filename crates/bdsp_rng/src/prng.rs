//! BDSP 的确定性伪随机数发生器。

use std::sync::OnceLock;

/// Project_Xs 的四个状态字，按游戏中 x/y/z/w 的顺序保存。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeedState32(pub [u32; 4]);

/// PokeFinder 的两个状态字，每个字段的高 32 位对应较早的状态字。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeedPair64(pub u64, pub u64);

impl From<SeedState32> for SeedPair64 {
    fn from(SeedState32([x, y, z, w]): SeedState32) -> Self {
        Self(
            (u64::from(x) << 32) | u64::from(y),
            (u64::from(z) << 32) | u64::from(w),
        )
    }
}
impl From<SeedPair64> for SeedState32 {
    fn from(SeedPair64(first, second): SeedPair64) -> Self {
        Self([
            (first >> 32) as u32,
            first as u32,
            (second >> 32) as u32,
            second as u32,
        ])
    }
}

/// Project_Xs/PokeFinder 的 Xorshift128，可复制当前状态以独立预估未来推进。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xorshift128(SeedState32);

impl Xorshift128 {
    /// 从调用下一次随机数之前的状态构造。全零状态保持全零。
    pub fn new(seed: impl Into<SeedState32>) -> Self {
        Self(seed.into())
    }

    /// 返回当前四字状态，不推进 RNG。
    pub fn state(self) -> SeedState32 {
        self.0
    }

    /// 推进一次，返回推进后的第四个状态字。
    pub fn next_u32(&mut self) -> u32 {
        let [x, y, z, w] = self.0.0;
        let t = x ^ (x << 11);
        let next = t ^ (t >> 8) ^ w ^ (w >> 19);
        self.0 = SeedState32([y, z, w, next]);
        next
    }

    /// 撤销一次推进，返回被撤销的输出字。
    pub fn previous_u32(&mut self) -> u32 {
        let [y, z, w, next] = self.0.0;
        let t = next ^ w ^ (w >> 19);
        let t = t ^ (t >> 8) ^ (t >> 16) ^ (t >> 24);
        self.0 = SeedState32([t ^ (t << 11) ^ (t << 22), y, z, w]);
        next
    }

    /// 按 RNG 调用次数向前跳转，长距离使用 GF(2) 转移矩阵。
    pub fn advance(&mut self, count: u64) {
        self.jump(count, false);
    }

    /// 按 RNG 调用次数回退，允许回到任意先前状态。
    pub fn rewind(&mut self, count: u64) {
        self.jump(count, true);
    }

    /// 从副本向前跳转 `count` 次，保留原 RNG 不变。
    pub fn advanced(mut self, count: u64) -> Self {
        self.advance(count);
        self
    }

    /// 推进一步，按 Project_Xs 的低 23 位和反向浮点插值将输出映射到闭区间。
    /// `min`、`max` 使用调用方的单位，常用于秒。
    pub fn rangefloat(&mut self, min: f64, max: f64) -> f64 {
        let fraction = f64::from(self.next_u32() & 0x7f_ffff) / 8_388_607.0;
        fraction * min + (1.0 - fraction) * max
    }

    fn jump(&mut self, mut count: u64, backward: bool) {
        if count < 128 {
            for _ in 0..count {
                if backward {
                    self.previous_u32();
                } else {
                    self.next_u32();
                }
            }
            return;
        }
        static FORWARD: OnceLock<Vec<Matrix>> = OnceLock::new();
        static BACKWARD: OnceLock<Vec<Matrix>> = OnceLock::new();
        let powers = if backward { &BACKWARD } else { &FORWARD };
        let powers = powers.get_or_init(|| {
            let step = std::array::from_fn(|i| {
                let mut rng = Xorshift128(unpack(1 << i));
                if backward {
                    rng.previous_u32();
                } else {
                    rng.next_u32();
                }
                pack(rng.state())
            });
            let mut powers = Vec::with_capacity(64);
            powers.push(step);
            for i in 0..63 {
                let previous = &powers[i];
                powers.push(previous.map(|column| apply(previous, column)));
            }
            powers
        });
        let mut bits = pack(self.state());
        while count != 0 {
            bits = apply(&powers[count.trailing_zeros() as usize], bits);
            count &= count - 1;
        }
        self.0 = unpack(bits);
    }
}

type Matrix = [u128; 128];

fn apply(matrix: &Matrix, mut bits: u128) -> u128 {
    let mut output = 0;
    while bits != 0 {
        output ^= matrix[bits.trailing_zeros() as usize];
        bits &= bits - 1;
    }
    output
}

fn pack(SeedState32(words): SeedState32) -> u128 {
    words
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &word)| bits | (u128::from(word) << (i * 32)))
}

pub(crate) fn unpack(bits: u128) -> SeedState32 {
    SeedState32(std::array::from_fn(|i| (bits >> (i * 32)) as u32))
}

/// 低位在前的符号状态，每个状态位以 128 初始位上的线性表达式表示。
pub(crate) struct SymbolicXorshift([[u128; 32]; 4]);

impl SymbolicXorshift {
    pub(crate) fn new() -> Self {
        Self(std::array::from_fn(|word| {
            std::array::from_fn(|bit| 1 << (word * 32 + bit))
        }))
    }

    pub(crate) fn next(&mut self) -> [u128; 32] {
        let [x, y, z, w] = self.0;
        let t: [u128; 32] = std::array::from_fn(|i| x[i] ^ i.checked_sub(11).map_or(0, |j| x[j]));
        let next = std::array::from_fn(|i| {
            t[i] ^ t.get(i + 8).copied().unwrap_or(0) ^ w[i] ^ w.get(i + 19).copied().unwrap_or(0)
        });
        self.0 = [y, z, w, next];
        next
    }
}

/// 漫游生成使用的 xoroshiro128+，采用 `(24, 16, 37)` 的旋转与位移。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xoroshiro128Plus(u64, u64);

impl Xoroshiro128Plus {
    /// 直接从两个状态字构造。
    pub const fn new(first: u64, second: u64) -> Self {
        Self(first, second)
    }

    /// 以漫游的 EC 为种子，经两次 SplitMix64 混合初始化。
    pub fn from_bdsp_seed(seed: u64) -> Self {
        fn mix(mut x: u64) -> u64 {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        }
        Self(
            mix(seed.wrapping_add(0x9e37_79b9_7f4a_7c15)),
            mix(seed.wrapping_add(0x3c6e_f372_fe94_f82a)),
        )
    }

    /// 返回当前状态，不推进 RNG。
    pub const fn state(self) -> (u64, u64) {
        (self.0, self.1)
    }

    /// 返回推进前两个状态字的环绕和，并推进一次。
    pub fn next_u64(&mut self) -> u64 {
        let result = self.0.wrapping_add(self.1);
        let other = self.1 ^ self.0;
        self.0 = self.0.rotate_left(24) ^ other ^ (other << 16);
        self.1 = other.rotate_left(37);
        result
    }

    /// 推进一次，返回漫游算法使用的输出高 32 位。
    pub fn next_high_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }
}
