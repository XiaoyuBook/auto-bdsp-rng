//! 小卡比兽眨眼求解及其非等间隔的单调时钟。

use crate::blink::{BlinkError, Equations, PokemonBlinkObservation};
use crate::prng::{SeedState32, SymbolicXorshift, Xorshift128};

// Project_Xs calc.py 在 4 位分段边界两侧排除约 ±0.1 秒的模糊观测。
const SECTIONS: [f64; 32] = [
    0.0,
    3.4333333333333336,
    3.795832327504833,
    3.995832327504833,
    4.358332394560066,
    4.558332394560066,
    4.9208324616153,
    5.120832461615299,
    5.483332528670533,
    5.683332528670532,
    6.045832595725767,
    6.2458325957257665,
    6.608332662781,
    6.808332662780999,
    7.170832729836233,
    7.370832729836232,
    7.733332796891467,
    7.933332796891467,
    8.2958328639467,
    8.4958328639467,
    8.858332931001934,
    9.058332931001933,
    9.420832998057167,
    9.620832998057166,
    9.9833330651124,
    10.1833330651124,
    10.545833132167635,
    10.745833132167634,
    11.108333199222866,
    11.308333199222865,
    11.6708332662781,
    11.8708332662781,
];
const END_SAFE_SEC: f64 = 12.233333333333334;

/// 从至少 64 次小卡比兽眨眼恢复末次观测完成后的状态。
/// 跳过首间隔与浮点分段边缘，求解低 23 位中可靠的高 4 位，并以 ±0.1 秒误差复核。
/// 缺少 36 个可靠间隔、秩不足或复核失败时返回对应错误。
pub fn recover_munchlax_seed(
    observation: &PokemonBlinkObservation,
) -> Result<SeedState32, BlinkError> {
    let intervals = &observation.intervals;
    if intervals.len() < 64
        || !observation.offset_time.is_finite()
        || intervals
            .iter()
            .any(|&seconds| !seconds.is_finite() || seconds < 0.0)
    {
        return Err(BlinkError::InvalidObservation);
    }
    let intervals = &intervals[1..];
    let mut equations = Equations::new();
    let mut symbolic = SymbolicXorshift::new();
    let mut accepted = 0;
    for &interval in intervals {
        let masks = symbolic.next();
        let seconds = interval + 0.048;
        if seconds >= END_SAFE_SEC || SECTIONS.partition_point(|&edge| edge <= seconds) % 2 == 1 {
            continue;
        }
        let high = (((370.0 - seconds * 30.0) / 270.0 * 8_388_607.0) as u32 & 0x7f_ffff) >> 19;
        for (bit, &mask) in masks[19..23].iter().enumerate() {
            equations.add(mask, high >> bit & 1 != 0)?;
        }
        accepted += 1;
        if accepted == 36 {
            break;
        }
    }
    if accepted < 36 {
        return Err(BlinkError::Underdetermined);
    }
    let mut rng = Xorshift128::new(equations.solve()?);
    for &observed in intervals {
        let expected = rng.rangefloat(100.0, 370.0) / 30.0;
        if (observed + 0.048 - expected).abs() >= 0.1 {
            return Err(BlinkError::Inconsistent);
        }
    }
    Ok(rng.state())
}

/// 依据已定位种子维护小卡比兽调度表。所有时刻与时差均为单调秒。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MunchlaxAdvanceCounter {
    rng: Xorshift128,
    current_advances: u64,
    next_tick_at: f64,
    last_tick_at: Option<f64>,
    last_tick_lag: f64,
    max_tick_lag: f64,
}

impl MunchlaxAdvanceCounter {
    /// 从已经位于 `advances` 的 `state` 开始，`measured_at_sec` 是实际测量时刻。
    /// 当前状态决定首个未来间隔。时刻非有限或无法表示下一个时刻时返回 `None`。
    pub fn new(state: SeedState32, advances: u64, measured_at_sec: f64) -> Option<Self> {
        let mut rng = Xorshift128::new(state);
        let next_tick_at = measured_at_sec + next_interval(&mut rng);
        (next_tick_at.is_finite() && next_tick_at > measured_at_sec).then_some(Self {
            rng,
            current_advances: advances,
            next_tick_at,
            last_tick_at: None,
            last_tick_lag: 0.0,
            max_tick_lag: 0.0,
        })
    }

    /// 当前已消费的绝对推进次数。
    pub const fn current_advances(&self) -> u64 {
        self.current_advances
    }

    /// 下一次计划眨眼的单调秒时刻。
    pub const fn next_tick_at(&self) -> f64 {
        self.next_tick_at
    }

    /// 最近一次已消费的计划时刻，首个 tick 之前为 `None`。
    pub const fn last_tick_at(&self) -> Option<f64> {
        self.last_tick_at
    }

    /// 最近一次 `advance_to` 消费的最后一帧的调度落后秒数，无推进时归零。
    pub const fn last_tick_lag(&self) -> f64 {
        self.last_tick_lag
    }

    /// 本计数器已消费的全部帧中的最大调度落后秒数。
    pub const fn max_tick_lag(&self) -> f64 {
        self.max_tick_lag
    }

    /// 非破坏性估算达到未来目标帧时的计划单调秒。
    /// 目标必须在当前帧之后且相距不超过 100,000 帧，否则返回 `None`。
    pub fn estimate_target_at(&self, target_advances: u64) -> Option<f64> {
        let remaining = target_advances.checked_sub(self.current_advances)?;
        if !(1..=100_000).contains(&remaining) {
            return None;
        }
        let mut tick = self.next_tick_at;
        let mut rng = self.rng;
        // `next_tick_at` 已预取首个间隔，副本从第二个间隔继续算。
        for _ in 1..remaining {
            let next = tick + next_interval(&mut rng);
            if !next.is_finite() || next <= tick {
                return None;
            }
            tick = next;
        }
        Some(tick)
    }

    /// 消费已到期的计划帧，含与 `now_sec` 相差不超过 1 纳秒的浮点边界。
    /// 返回本次消费的帧数。输入非有限或计数/时刻溢出时返回 `None`，原状态保持不变。
    pub fn advance_to(&mut self, now_sec: f64) -> Option<u64> {
        if !now_sec.is_finite() {
            return None;
        }
        let mut proposed = *self;
        proposed.last_tick_lag = 0.0;
        while now_sec + 1e-9 >= proposed.next_tick_at {
            let tick = proposed.next_tick_at;
            let next = tick + next_interval(&mut proposed.rng);
            if !next.is_finite() || next <= tick {
                return None;
            }
            proposed.current_advances = proposed.current_advances.checked_add(1)?;
            proposed.last_tick_at = Some(tick);
            proposed.last_tick_lag = (now_sec - tick).max(0.0);
            proposed.max_tick_lag = proposed.max_tick_lag.max(proposed.last_tick_lag);
            proposed.next_tick_at = next;
        }
        let advanced = proposed.current_advances - self.current_advances;
        *self = proposed;
        Some(advanced)
    }
}

fn next_interval(rng: &mut Xorshift128) -> f64 {
    rng.rangefloat(3.0, 12.0) + 0.285
}
