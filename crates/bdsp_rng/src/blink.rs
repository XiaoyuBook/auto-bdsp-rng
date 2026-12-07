//! 主角和宝可梦的眨眼评分状态机，以及主角种子与校正求解。

use crate::munchlax::MunchlaxAdvanceCounter;
use crate::prng::{SeedState32, SymbolicXorshift, Xorshift128, unpack};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ops::Range;

/// 主角观测量化和 Timeline 的周期，单位为秒。
pub const PLAYER_PERIOD_SEC: f64 = 1.017;
/// Project_Xs 常规跟踪的推进周期，单位为秒。
pub const TRACKING_PERIOD_SEC: f64 = 1.018;
/// 普通校正可搜索的最后一帧（含）。
pub const REGULAR_LAST_ADVANCE: u64 = 1_000_000;

/// 眨眼评分所属角色，决定有效分数下界、间隔单位与双眨判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlinkMode {
    /// 主角或普通 NPC，间隔按帧量化并区分单双眨。
    Player,
    /// 宝可梦或小卡比兽，间隔以秒表示且只有单眨。
    Pokemon,
}

/// 主角的眨眼观测。第一项间隔没有配对的上一眨，求解时不参与匹配。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlinkObservation {
    /// 0 表示单眨，1 表示双眨。
    pub blinks: Vec<u8>,
    /// 同序的帧间隔，按每帧 1.017 秒舍入。
    pub intervals: Vec<u64>,
    /// 最后一眨的起始测量时刻，单位为单调秒。
    pub offset_time: f64,
}

/// 宝可梦的眨眼观测，保留逐次间隔和最后实际测量时刻。
#[derive(Debug, Clone, PartialEq)]
pub struct PokemonBlinkObservation {
    /// 同序的间隔，单位为秒。首项相对于捕获起始或已丢弃的暖机眨眼。
    pub intervals: Vec<f64>,
    /// 最后一眨的起始测量时刻，单位为单调秒。
    pub offset_time: f64,
}

/// 评分输入的采集进度，仅成功计入一眨时发出。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlinkProgress {
    /// 本次眨眼的起始测量时刻，单位为单调秒。
    pub timestamp_sec: f64,
    /// 已计入的眨眼数，包含本次观测。
    pub done: usize,
    /// 采集目标总数。
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Single { kept: bool },
    Double,
}

/// 以时间戳和模板匹配分数驱动的 Project_Xs 采集器。
/// 调用方负责视频 ROI 去重，采集器只处理数值样本。
#[derive(Debug, Clone)]
pub struct BlinkTracker {
    mode: BlinkMode,
    phase: Phase,
    threshold: f64,
    count: usize,
    start_sec: f64,
    discard_sec: Option<f64>,
    last_sample_sec: f64,
    previous_blink_sec: f64,
    offset_time: f64,
    blinks: Vec<u8>,
    player_intervals: Vec<u64>,
    pokemon_intervals: Vec<f64>,
    finished: bool,
}

impl BlinkTracker {
    /// 构造采集器。`clock_start_sec` 为捕获入口的单调秒，`discard_sec` 指定可选首眨暖机秒数（含边界）。
    /// `count` 为入样目标数，零会返回空观测。`threshold` 的比较采用严格小于。
    pub fn new(
        mode: BlinkMode,
        threshold: f64,
        count: usize,
        clock_start_sec: f64,
        discard_sec: Option<f64>,
    ) -> Self {
        Self {
            mode,
            phase: Phase::Idle,
            threshold,
            count,
            start_sec: clock_start_sec,
            discard_sec,
            last_sample_sec: clock_start_sec,
            // 归档的主角首间隔相对时钟零点，宝可梦首间隔相对捕获入口。
            previous_blink_sec: if mode == BlinkMode::Player {
                0.0
            } else {
                clock_start_sec
            },
            offset_time: 0.0,
            blinks: Vec::new(),
            player_intervals: Vec::new(),
            pokemon_intervals: Vec::new(),
            finished: count == 0,
        }
    }

    /// 推入一帧。非有限值、倒序时间或已完成的观测会被忽略。
    /// 返回 `Some` 表示计入新眨眼，最后一眨仍可能在随后样本中升级为双眨。
    pub fn push(&mut self, timestamp_sec: f64, match_score: f64) -> Option<BlinkProgress> {
        if self.finished
            || !timestamp_sec.is_finite()
            || !match_score.is_finite()
            || timestamp_sec < self.last_sample_sec
        {
            return None;
        }
        if self.finish_player_window(timestamp_sec) {
            return None;
        }
        self.last_sample_sec = timestamp_sec;
        let player = self.mode == BlinkMode::Player;
        let low = if player { 0.01 } else { 0.4 };
        let mut progress = None;
        if low < match_score && match_score < self.threshold {
            match self.phase {
                Phase::Idle => {
                    let kept = self.done() > 0
                        || !self
                            .discard_sec
                            .is_some_and(|seconds| timestamp_sec - self.start_sec <= seconds);
                    if kept {
                        let interval = timestamp_sec - self.previous_blink_sec;
                        if player {
                            self.blinks.push(0);
                            self.player_intervals
                                .push((interval / PLAYER_PERIOD_SEC).round_ties_even() as u64);
                        } else {
                            self.pokemon_intervals.push(interval);
                        }
                        self.offset_time = timestamp_sec;
                        progress = Some(BlinkProgress {
                            timestamp_sec,
                            done: self.done(),
                            total: self.count,
                        });
                    }
                    self.previous_blink_sec = timestamp_sec;
                    self.phase = Phase::Single { kept };
                }
                Phase::Single { kept }
                    if player && timestamp_sec - self.previous_blink_sec > 0.3 =>
                {
                    if kept && let Some(last) = self.blinks.last_mut() {
                        *last = 1;
                    }
                    self.phase = Phase::Double;
                }
                _ => {}
            }
        } else if !player && self.done() == self.count {
            // 宝可梦只计间隔，主角最后一眨则可能在睁眼后再次闭眼。
            self.finished = true;
        }
        if timestamp_sec - self.previous_blink_sec > 0.7 {
            self.phase = Phase::Idle;
            self.finished = self.done() == self.count;
        }
        progress
    }

    /// 主角最后一眨开始超过 0.7 秒后封存观测；时间单位为采集单调秒。
    /// 重复 ROI 的新帧也可用于确认窗口结束，无须重新匹配或修改末眨的起始时刻。
    pub fn finish_player_window(&mut self, timestamp_sec: f64) -> bool {
        if self.mode == BlinkMode::Player
            && self.done() == self.count
            && timestamp_sec.is_finite()
            && timestamp_sec >= self.last_sample_sec
            && timestamp_sec - self.previous_blink_sec > 0.7
        {
            self.finished = true;
        }
        self.finished
    }

    /// 返回已计入的眨眼数，可用于显示采集进度。
    pub fn done(&self) -> usize {
        match self.mode {
            BlinkMode::Player => self.blinks.len(),
            BlinkMode::Pokemon => self.pokemon_intervals.len(),
        }
    }

    /// 最后一眨已完成分类，后续评分不会更改观测。
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// 复制主角观测。模式不符或最后一眨尚未完成时返回 `None`。
    pub fn player_observation(&self) -> Option<BlinkObservation> {
        (self.mode == BlinkMode::Player && self.finished).then(|| BlinkObservation {
            blinks: self.blinks.clone(),
            intervals: self.player_intervals.clone(),
            offset_time: self.offset_time,
        })
    }

    /// 复制宝可梦观测。模式不符或尚未完成时返回 `None`。
    pub fn pokemon_observation(&self) -> Option<PokemonBlinkObservation> {
        (self.mode == BlinkMode::Pokemon && self.finished).then(|| PokemonBlinkObservation {
            intervals: self.pokemon_intervals.clone(),
            offset_time: self.offset_time,
        })
    }
}

/// 求解失败类型，供调用方区分不完整输入和重新采集的提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlinkError {
    /// 观测数量、数值、间隔或输入时刻超出支持范围。
    InvalidObservation,
    /// 可用方程不满秩，观测不足以唯一确定状态。
    Underdetermined,
    /// 方程右侧互相矛盾，或复核时发现缺失/多余的眨眼。
    Inconsistent,
}

pub(crate) struct Equations([Option<(u128, bool)>; 128]);

impl Equations {
    pub(crate) fn new() -> Self {
        Self([None; 128])
    }

    pub(crate) fn add(&mut self, mut mask: u128, mut value: bool) -> Result<(), BlinkError> {
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            match self.0[i] {
                Some((row, rhs)) => {
                    mask ^= row;
                    value ^= rhs;
                }
                None => {
                    self.0[i] = Some((mask, value));
                    return Ok(());
                }
            }
        }
        if value {
            Err(BlinkError::Inconsistent)
        } else {
            Ok(())
        }
    }

    pub(crate) fn solve(&self) -> Result<SeedState32, BlinkError> {
        let mut bits = 0u128;
        for (i, equation) in self.0.iter().enumerate().rev() {
            let (row, rhs) = equation.ok_or(BlinkError::Underdetermined)?;
            if ((row & bits).count_ones() & 1 != 0) ^ rhs {
                bits |= 1 << i;
            }
        }
        Ok(unpack(bits))
    }
}

fn is_blink(value: u32) -> bool {
    value & 0x0e == 0
}

/// 从至少 40 次主角眨眼恢复末次眨眼对应 RNG 调用前的状态。
/// `npc` 是每两次玩家调用之间固定推进的 NPC 数。第一项间隔不参与求解。
/// 检查秩、矛盾与原始间隔，错误时返回具体的 `BlinkError`。
pub fn recover_player_seed(
    observation: &BlinkObservation,
    npc: u8,
) -> Result<SeedState32, BlinkError> {
    let blinks = &observation.blinks;
    let intervals = &observation.intervals;
    if blinks.len() != intervals.len()
        || blinks.len() < 40
        || blinks.iter().any(|&blink| blink > 1)
        || !observation.offset_time.is_finite()
    {
        return Err(BlinkError::InvalidObservation);
    }
    let stride = u64::from(npc) + 1;
    let gaps = observation_gaps(observation, 40).ok_or(BlinkError::InvalidObservation)?;
    // 对应归档的参考矩阵，首 39 个观测用于消元，最后一个独立复核。
    let mut symbolic = SymbolicXorshift::new();
    let mut equations = Equations::new();
    let mut masks = symbolic.next();
    for (&blink, &gap) in blinks.iter().take(39).zip(gaps) {
        for (bit, &mask) in masks[..4].iter().enumerate() {
            equations.add(mask, (blink >> bit) & 1 != 0)?;
        }
        for _ in 0..gap * stride {
            masks = symbolic.next();
        }
    }
    let mut rng = Xorshift128::new(equations.solve()?);
    for (index, &blink) in blinks.iter().enumerate() {
        let before = rng.state();
        if rng.next_u32() & 0x0f != u32::from(blink) {
            return Err(BlinkError::Inconsistent);
        }
        if index == gaps.len() {
            return Ok(before);
        }
        rng.advance(stride - 1);
        for _ in 1..gaps[index] {
            if is_blink(rng.next_u32()) {
                return Err(BlinkError::Inconsistent);
            }
            rng.advance(stride - 1);
        }
    }
    Err(BlinkError::InvalidObservation)
}

fn observation_gaps(observation: &BlinkObservation, min: usize) -> Option<&[u64]> {
    let gaps = observation.intervals.get(1..)?;
    if observation.blinks.len() != observation.intervals.len()
        || observation.blinks.len() < min
        || gaps.contains(&0)
        || !observation.offset_time.is_finite()
        || gaps
            .iter()
            .try_fold(0u64, |sum, gap| sum.checked_add(*gap))?
            > REGULAR_LAST_ADVANCE
    {
        return None;
    }
    Some(gaps)
}

/// 校正模式决定搜索窗口语义和观测要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReidentifyMode {
    /// 至少 7 眨，`npc` 为每次主角调用之间固定插入的 RNG 调用数。
    Regular { npc: u8 },
    /// 至少 20 眨，允许 1 只宝可梦造成时序上不可见的推进。
    OnePokemonNpc,
}

/// 校正结果同时保留起始 Seed 和定位后的 RNG 状态，适用于手动校正和实时投影。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReidentifyResult {
    /// 调用方提供的原始 Seed，保持为绝对 Adv 的基准。
    pub seed: SeedState32,
    /// 按 `advances` 推进后得到的状态。
    pub state: SeedState32,
    /// 相对 `seed` 的绝对推进次数。
    pub advances: u64,
    /// 最后一眨的测量时刻，单位为单调秒。
    pub measured_at_sec: f64,
}

fn located(seed: SeedState32, advances: u64, observation: &BlinkObservation) -> ReidentifyResult {
    ReidentifyResult {
        seed,
        state: Xorshift128::new(seed).advanced(advances).state(),
        advances,
        measured_at_sec: observation.offset_time,
    }
}

/// 普通校正，在 `bounds` 半开区间内搜索最后一眨所对应的帧。
/// `npc` 为固定附加推进数。无匹配或观测无效时返回 `None`。
/// 单双类型不参与校正，使用每个相邻眨眼的精确间隔匹配。
pub fn reidentify_regular(
    seed: SeedState32,
    observation: &BlinkObservation,
    npc: u8,
    bounds: Range<u64>,
) -> Option<ReidentifyResult> {
    let gaps = observation_gaps(observation, 7)?;
    let stride = u64::from(npc) + 1;
    let span = gaps.iter().sum::<u64>() * stride;
    // 每个固定步距相位按归档顺序搜索。向前包含足够的帧来覆盖命中窗口起点。
    for phase in 0..stride {
        let lower = bounds.start.saturating_sub(span);
        let first = lower.checked_add((phase + stride - lower % stride) % stride)?;
        let mut rng = Xorshift128::new(seed).advanced(first);
        let mut positions = VecDeque::with_capacity(gaps.len() + 1);
        for frame in (first..bounds.end).step_by(stride as usize) {
            if is_blink(rng.next_u32()) {
                if positions.len() == gaps.len() + 1 {
                    positions.pop_front();
                }
                positions.push_back(frame);
                if positions.len() == gaps.len() + 1
                    && frame >= bounds.start
                    && frame - positions[0] == span
                    && positions
                        .iter()
                        .zip(positions.iter().skip(1))
                        .zip(gaps)
                        .all(|((&a, &b), &gap)| b - a == gap * stride)
                {
                    return Some(located(seed, frame, observation));
                }
            }
            rng.advance(stride - 1);
        }
    }
    None
}

/// 1 PK NPC 校正，`start` 为首帧，`window_len` 为相对该帧的窗口长度。
/// 选择能容纳完整观测且跳过次数最少的匹配，同分取最早起点。返回匹配结束后的状态。
/// 输入无效、窗口转换溢出或窗口无匹配时返回 `None`。
pub fn reidentify_noisy(
    seed: SeedState32,
    observation: &BlinkObservation,
    start: u64,
    window_len: u64,
) -> Option<ReidentifyResult> {
    let gaps = observation_gaps(observation, 20)?;
    let pattern_len = usize::try_from(gaps.iter().sum::<u64>() + 1).ok()?;
    let possible_len = pattern_len * 4 / 3;
    let window = usize::try_from(window_len).ok()?;
    let starts = window.checked_sub(possible_len)?;
    let mut pattern = Vec::with_capacity(pattern_len);
    pattern.push(true);
    for &gap in gaps {
        pattern.extend(std::iter::repeat_n(false, gap as usize - 1));
        pattern.push(true);
    }
    let mut rng = Xorshift128::new(seed).advanced(start);
    let mut stream = Vec::new();
    stream.try_reserve_exact(window).ok()?;
    stream.extend((0..window).map(|_| is_blink(rng.next_u32())));
    let mut best: Option<(usize, usize)> = None;
    for i in 0..starts {
        let mut consumed = 0;
        let mut matched = 0;
        for &next in &stream[i..i + possible_len] {
            consumed += 1;
            if next == pattern[matched] {
                matched += 1;
                if matched == pattern_len {
                    let skipped = consumed - pattern_len;
                    if best.is_none_or(|(old, _)| skipped < old) {
                        best = Some((skipped, i + consumed));
                    }
                    break;
                }
            }
            if best.is_some_and(|(old, _)| consumed - matched >= old) {
                break;
            }
        }
        if best.is_some_and(|(skipped, _)| skipped == 0) {
            break;
        }
    }
    let advances = start.checked_add(best?.1 as u64)?;
    Some(located(seed, advances, observation))
}

/// 按玩家入口校正。普通模式先查提示前 10,000 帧到提示后 20,000 帧（排他），
/// 落空后直接复用原观测搜索 `0..=1_000_000`。噪声模式使用提示窗口，
/// 未提供提示时使用起点零、长度 100,000 的窗口。无匹配返回 `None`。
pub fn reidentify(
    seed: SeedState32,
    observation: &BlinkObservation,
    expected_advances_hint: Option<u64>,
    mode: ReidentifyMode,
) -> Option<ReidentifyResult> {
    let hint = expected_advances_hint
        .map(|hint| (hint.saturating_sub(10_000), hint.saturating_add(20_000)));
    match mode {
        ReidentifyMode::Regular { npc } => {
            let full = 0..REGULAR_LAST_ADVANCE + 1;
            if let Some((start, end)) = hint
                && start < full.end
            {
                let end = end.min(full.end);
                if let Some(hit) = reidentify_regular(seed, observation, npc, start..end) {
                    return Some(hit);
                }
                if start == 0 && end == full.end {
                    return None;
                }
            }
            reidentify_regular(seed, observation, npc, full)
        }
        ReidentifyMode::OnePokemonNpc => {
            let (start, end) = hint.unwrap_or((0, 100_000));
            reidentify_noisy(seed, observation, start, end - start)
        }
    }
}

/// Adv 推算的时钟模式，时钟由调用者注入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceMode {
    /// 以观测量化周期 1.017 秒推算主角推进，另计 `npc` 次固定推进。
    Player { npc: u8 },
    /// 以归档跟踪周期 1.018 秒推算主角推进，另计 `npc` 次固定推进。
    Tracking { npc: u8 },
    /// 从已进入 Timeline 的时刻重放主角、固定 NPC 和独立的宝可梦 NPC。
    /// 调用方须先计入菜单、启动延迟等 Timeline 入口转换。
    Timeline {
        /// 与主角同步推进的普通 NPC 数。
        npc: u8,
        /// 各自按 RNG 抽取间隔的宝可梦 NPC 数。
        pokemon_npc: u8,
    },
    /// 按小卡比兽时间表，每次眨眼对应一次推进。
    Munchlax,
}

/// 已定位状态及其实际测量时刻。手动测种将新 Seed 作为 `state` 并以 Adv 零为起点。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdvAnchor {
    /// 已经前进到 `advances` 的 RNG 状态。
    pub state: SeedState32,
    /// 从当前基准 Seed 开始的推进次数。
    pub advances: u64,
    /// 和 `now_sec` 同一单调时钟中的测量时刻，单位为秒。
    pub measured_at_sec: f64,
    /// 推进时序模式。
    pub mode: AdvanceMode,
}

/// 以测量时刻推算绝对 Adv。测量时刻之前返回锚点 Adv。
/// 非有限时钟或超出整数范围时返回 `None`。不修改锚点，也不读取实际系统时钟。
pub fn project_adv(anchor: &AdvAnchor, now_sec: f64) -> Option<u64> {
    if !now_sec.is_finite() || !anchor.measured_at_sec.is_finite() {
        return None;
    }
    if now_sec <= anchor.measured_at_sec {
        return Some(anchor.advances);
    }
    let elapsed = now_sec - anchor.measured_at_sec;
    match anchor.mode {
        AdvanceMode::Player { npc }
        | AdvanceMode::Timeline {
            npc,
            pokemon_npc: 0,
        } => fixed_adv(anchor.advances, elapsed, PLAYER_PERIOD_SEC, npc),
        AdvanceMode::Tracking { npc } => {
            fixed_adv(anchor.advances, elapsed, TRACKING_PERIOD_SEC, npc)
        }
        AdvanceMode::Timeline { npc, pokemon_npc } => {
            timeline_adv(anchor, elapsed, npc, pokemon_npc)
        }
        AdvanceMode::Munchlax => {
            let mut counter =
                MunchlaxAdvanceCounter::new(anchor.state, anchor.advances, anchor.measured_at_sec)?;
            counter.advance_to(now_sec)?;
            Some(counter.current_advances())
        }
    }
}

fn fixed_adv(base: u64, elapsed: f64, period: f64, npc: u8) -> Option<u64> {
    let ticks = ((elapsed + 1e-9) / period).floor();
    if ticks >= u64::MAX as f64 {
        return None;
    }
    base.checked_add((ticks as u64).checked_mul(u64::from(npc) + 1)?)
}

fn timeline_adv(anchor: &AdvAnchor, elapsed: f64, npc: u8, pokemon_npc: u8) -> Option<u64> {
    if !elapsed.is_finite() {
        return None;
    }
    let mut rng = Xorshift128::new(anchor.state);
    // 预取宝可梦时间表会使用 RNG。归档只在计划眨眼实际发生时增加显示 Adv。
    let mut pokemon_ticks: Vec<f64> = (0..pokemon_npc)
        .map(|_| rng.rangefloat(3.0, 12.0) + 0.285)
        .collect();
    let mut player_tick = PLAYER_PERIOD_SEC;
    let stride = u64::from(npc) + 1;
    let mut advances = anchor.advances;
    let deadline = elapsed + 1e-9;
    loop {
        let pokemon_tick = pokemon_ticks.iter_mut().min_by(|a, b| a.total_cmp(b))?;
        if player_tick > deadline && *pokemon_tick > deadline {
            return Some(advances);
        }
        // 同一计划时刻先消费主角及普通 NPC，再为宝可梦抽取下个间隔。
        if player_tick <= *pokemon_tick {
            rng.advance(stride);
            advances = advances.checked_add(stride)?;
            let next_tick = player_tick + PLAYER_PERIOD_SEC;
            if next_tick <= player_tick {
                return None;
            }
            player_tick = next_tick;
        } else {
            advances = advances.checked_add(1)?;
            let next_tick = *pokemon_tick + (rng.rangefloat(3.0, 12.0) + 0.285);
            if next_tick <= *pokemon_tick {
                return None;
            }
            *pokemon_tick = next_tick;
        }
    }
}
