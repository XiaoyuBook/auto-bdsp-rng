//! 主角和宝可梦的眨眼评分状态机，以及主角种子与校正求解。

use crate::munchlax::MunchlaxAdvanceCounter;
use crate::prng::{SeedState32, SymbolicXorshift, Xorshift128, unpack};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// 判断单帧匹配分数是否落入 Project_Xs 闭眼区间。
/// `match_score` 与 `threshold` 为无单位 NCC 分数；仅当分数严格落在下界（主角 `0.01`、小卡比兽 `0.40`）与 `threshold` 之间时返回 `true`。
pub fn is_blink_score(mode: BlinkMode, match_score: f64, threshold: f64) -> bool {
    // SPEC-15: Project_Xs 对两类模板用不同的逐帧下界。分数严格落在两界之间才计眨，空区间不计眨。
    let low = match mode {
        BlinkMode::Player => 0.01,
        BlinkMode::Pokemon => 0.4,
    };
    match_score.is_finite() && threshold.is_finite() && low < match_score && match_score < threshold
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
        let mut progress = None;
        if is_blink_score(self.mode, match_score, self.threshold) {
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
                        // SPEC-23: 宝可梦没有双眨，末次闭眼入样即封存，停帧时也能马上求解。
                        if !player && self.done() == self.count {
                            self.finished = true;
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
    reidentify_noisy_window(seed, observation, start, window_len, None)
}

// 保留旧入口的相对窗口语义；绝对限界允许在末端使用短于最大跨度的观测。
fn reidentify_noisy_window(
    seed: SeedState32,
    observation: &BlinkObservation,
    start: u64,
    window_len: u64,
    min_adv: Option<u64>,
) -> Option<ReidentifyResult> {
    let gaps = observation_gaps(observation, 20)?;
    let pattern_len = usize::try_from(gaps.iter().sum::<u64>() + 1).ok()?;
    let possible_len = pattern_len * 4 / 3;
    let window = usize::try_from(window_len).ok()?;
    let starts = if min_adv.is_some() {
        window.checked_sub(pattern_len)? + 1
    } else {
        window.checked_sub(possible_len)?
    };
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
    let (_, end) = noisy_match(&stream, &pattern, starts, start, min_adv)?;
    let advances = start.checked_add(end as u64)?;
    Some(located(seed, advances, observation))
}

const NOISY_MATCH_CHUNK: usize = 8_192;

fn noisy_match_serial(
    stream: &[bool],
    pattern: &[bool],
    starts: usize,
    start: u64,
    min_adv: Option<u64>,
) -> Option<(usize, usize)> {
    let window = stream.len();
    let pattern_len = pattern.len();
    let possible_len = pattern_len * 4 / 3;
    let lower = min_adv.unwrap_or(start);
    let mut best: Option<(usize, usize)> = None;
    for i in 0..starts {
        // SPEC-03/25：首项必为眨眼。共用首次眨眼的起点贪心结束位置相同，最右起点
        // 跳过最少且能容纳最长后缀。首眨可能在合法起点区间外，仍须试最后一个起点。
        if !stream[i] && i + 1 < starts {
            continue;
        }
        let mut consumed = 0;
        let mut matched = 0;
        for &next in &stream[i..][..possible_len.min(window - i)] {
            consumed += 1;
            if next == pattern[matched] {
                matched += 1;
                if matched == pattern_len {
                    let skipped = consumed - pattern_len;
                    if start.checked_add((i + consumed) as u64)? >= lower
                        && best.is_none_or(|(old, _)| skipped < old)
                    {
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
    best
}

fn noisy_match_block(
    stream: &[bool],
    pattern: &[bool],
    starts: usize,
    start: u64,
    lower: u64,
    block_start: usize,
    block_end: usize,
    // 严格上界：本块只需寻找 skipped < strict_limit 的解（来自首块或本块内更早起点）。
    mut strict_limit: usize,
    shared: Option<(usize, &AtomicUsize, &AtomicUsize)>,
) -> Option<(usize, usize, usize)> {
    let window = stream.len();
    let pattern_len = pattern.len();
    let possible_len = pattern_len * 4 / 3;
    let mut best: Option<(usize, usize, usize)> = None;
    let mut global_cap = shared
        .map(|(_, best_skipped, _)| best_skipped.load(Ordering::Relaxed))
        .unwrap_or(usize::MAX);
    for i in block_start..block_end {
        if let Some((block_idx, best_skipped, zero_block)) = shared
            && (i & 255) == 0
        {
            if block_idx >= zero_block.load(Ordering::Relaxed) {
                return None;
            }
            global_cap = best_skipped.load(Ordering::Relaxed);
        }
        // SPEC-03/25：首项必为眨眼。共用首次眨眼的起点贪心结束位置相同，最右起点
        // 跳过最少且能容纳最长后缀。首眨可能在合法起点区间外，仍须试最后一个起点。
        if !stream[i] && i + 1 < starts {
            continue;
        }
        // 严格上界来自更小起点（平局必败）；全局上界可能来自更靠后块（平局需保留供归约）。
        let prune_at = strict_limit.min(global_cap.saturating_add(1));
        let mut consumed = 0;
        let mut matched = 0;
        for &next in &stream[i..][..possible_len.min(window - i)] {
            consumed += 1;
            if next == pattern[matched] {
                matched += 1;
                if matched == pattern_len {
                    let skipped = consumed - pattern_len;
                    if start + (i + consumed) as u64 >= lower && skipped < strict_limit {
                        best = Some((skipped, i, i + consumed));
                        strict_limit = skipped;
                        if let Some((_, best_skipped, _)) = shared {
                            best_skipped.fetch_min(skipped, Ordering::Relaxed);
                        }
                    }
                    break;
                }
            }
            if consumed - matched >= prune_at {
                break;
            }
        }
        if strict_limit == 0 {
            if let Some((block_idx, _, zero_block)) = shared {
                zero_block.fetch_min(block_idx, Ordering::Relaxed);
            }
            break;
        }
    }
    best
}

fn noisy_match(
    stream: &[bool],
    pattern: &[bool],
    starts: usize,
    start: u64,
    min_adv: Option<u64>,
) -> Option<(usize, usize)> {
    let window = stream.len();
    // 窗口未超过单块或 start + window 可能溢出 u64::MAX 时退回串行，保持溢出提前返回 None 的语义。
    if starts <= NOISY_MATCH_CHUNK || start.checked_add(window as u64).is_none() {
        return noisy_match_serial(stream, pattern, starts, start, min_adv);
    }
    let lower = min_adv.unwrap_or(start);
    // 先在主线程扫描首块：早命中跳过零帧可直接返回，非零早命中也能立刻提供剪枝上界。
    let first = noisy_match_block(
        stream,
        pattern,
        starts,
        start,
        lower,
        0,
        NOISY_MATCH_CHUNK,
        usize::MAX,
        None,
    );
    if let Some((0, _, end)) = first {
        return Some((0, end));
    }
    let first_limit = first.map_or(usize::MAX, |(skipped, _, _)| skipped);
    let chunks = starts.div_ceil(NOISY_MATCH_CHUNK);
    // 共享已发现的最小跳过数与零跳过最小块号，加速后续块剪枝并跳过更靠后的块。
    let best_skipped = AtomicUsize::new(first_limit);
    let zero_block = AtomicUsize::new(usize::MAX);
    // SPEC-03/25: 并行只改变求解顺序，结果按 (跳过数, 起点) 字典序与串行一致。
    let rest = (1..chunks)
        .into_par_iter()
        .map(|block_idx| {
            if block_idx >= zero_block.load(Ordering::Relaxed) {
                return None;
            }
            let block_start = block_idx * NOISY_MATCH_CHUNK;
            let block_end = (block_start + NOISY_MATCH_CHUNK).min(starts);
            noisy_match_block(
                stream,
                pattern,
                starts,
                start,
                lower,
                block_start,
                block_end,
                first_limit,
                Some((block_idx, &best_skipped, &zero_block)),
            )
        })
        .reduce(
            || None,
            |a, b| match (a, b) {
                (Some(x), Some(y)) => Some(if (x.0, x.1) <= (y.0, y.1) { x } else { y }),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            },
        );
    match (first, rest) {
        (Some(x), Some(y)) => Some(if (x.0, x.1) <= (y.0, y.1) {
            (x.0, x.2)
        } else {
            (y.0, y.2)
        }),
        (Some(x), None) | (None, Some(x)) => Some((x.0, x.2)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod noisy_tests;

/// 默认在 `0..=1_000_000` 内校正，按需先查提示窗口。未匹配返回 `None`。
pub fn reidentify(
    seed: SeedState32,
    observation: &BlinkObservation,
    expected_advances_hint: Option<u64>,
    mode: ReidentifyMode,
) -> Option<ReidentifyResult> {
    reidentify_with_limit(
        seed,
        observation,
        expected_advances_hint,
        mode,
        0,
        REGULAR_LAST_ADVANCE,
    )
}

/// 在 `[min_adv, max_adv]`（含端点，单位帧）定位。同一观测先查提示窗口，再回退全域。
/// 参数或观测无效、无匹配时返回 `None`。
pub fn reidentify_with_limit(
    seed: SeedState32,
    observation: &BlinkObservation,
    expected_advances_hint: Option<u64>,
    mode: ReidentifyMode,
    min_adv: u64,
    max_adv: u64,
) -> Option<ReidentifyResult> {
    let full = min_adv..max_adv.checked_add(1)?;
    if full.is_empty() {
        return None;
    }
    let search = |bounds: Range<u64>| match mode {
        ReidentifyMode::Regular { npc } => reidentify_regular(seed, observation, npc, bounds),
        ReidentifyMode::OnePokemonNpc => {
            // 噪声校正返回末眨调用后的帧，保留完整的前置观测跨度。
            let gaps = observation_gaps(observation, 20)?;
            let span = (gaps.iter().sum::<u64>() + 1) * 4 / 3;
            let start = bounds.start.saturating_sub(span);
            reidentify_noisy_window(
                seed,
                observation,
                start,
                bounds.end - 1 - start,
                Some(bounds.start),
            )
        }
    };
    if let Some(hint) = expected_advances_hint {
        let window =
            hint.saturating_sub(10_000).max(full.start)..hint.saturating_add(20_000).min(full.end);
        // SPEC-03: 过场噪声使提示窗口容易失准，落空后复用观测，且全域上限由调用方决定。
        if !window.is_empty()
            && window != full
            && let Some(hit) = search(window)
        {
            return Some(hit);
        }
    }
    search(full)
}

/// Adv 推算的时钟模式，时钟由调用者注入。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AdvanceMode {
    /// 常规线性走表，等价于 `Tracking`，保留旧调用方兼容。
    Player { npc: u8 },
    /// 以归档跟踪周期 1.018 秒推算主角推进，另计 `npc` 次固定推进。
    Tracking { npc: u8 },
    /// 噪声校正后直接续走的时间线，普通和宝可梦 NPC 数均为只数。
    Timeline { npc: u8, pokemon_npc: u8 },
    /// 自动过场后的时间线，含白屏等待和两次推进补偿。
    TimelineWithDelay(TimelineConfig),
    /// 按小卡比兽时间表，每次眨眼对应一次推进。
    Munchlax,
}

/// 过场 Timeline 的冻结参数。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TimelineConfig {
    /// 与主角同频推进的普通 NPC 数。
    pub npc: u8,
    /// 独立抽取随机眨眼间隔的宝可梦 NPC 数。
    pub pokemon_npc: u8,
    /// 从锚点到开始排程的白屏等待秒数。
    pub white_delay_sec: f64,
    /// 白屏结束时一次性补偿的帧数。
    pub advance_delay: u64,
    /// 第 11 个事件时一次性补偿的帧数（含同一时刻的不同 NPC 事件）。
    pub advance_delay_2: u64,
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
/// 非有限时钟或计算溢出返回 `None`。不修改锚点，不读取实际系统时钟。
pub fn project_adv(anchor: &AdvAnchor, now_sec: f64) -> Option<u64> {
    if !now_sec.is_finite() || !anchor.measured_at_sec.is_finite() {
        return None;
    }
    if now_sec < anchor.measured_at_sec {
        return Some(anchor.advances);
    }
    match anchor.mode {
        AdvanceMode::Player { npc } | AdvanceMode::Tracking { npc } => {
            // SPEC-25: 线性走表用 1.018 秒，1.017 秒保留给观测量化与 Timeline。
            fixed_adv(anchor.advances, now_sec - anchor.measured_at_sec, npc)
        }
        AdvanceMode::Timeline { .. } | AdvanceMode::TimelineWithDelay(_) => {
            TimelineClock::new(anchor)?.project(now_sec)
        }
        AdvanceMode::Munchlax => {
            let mut counter =
                MunchlaxAdvanceCounter::new(anchor.state, anchor.advances, anchor.measured_at_sec)?;
            counter.advance_to(now_sec)?;
            Some(counter.current_advances())
        }
    }
}

/// 首次达到或越过 `target_adv`（绝对帧）的单调秒时刻。已达到则返回测量时刻。
/// 不修改锚点。无效时钟、整数或浮点溢出时返回 `None`。
pub fn time_to_adv_sec(anchor: &AdvAnchor, target_adv: u64) -> Option<f64> {
    let at = anchor.measured_at_sec;
    if !at.is_finite() {
        return None;
    }
    if target_adv <= anchor.advances {
        return Some(at);
    }
    let result = match anchor.mode {
        AdvanceMode::Player { npc } | AdvanceMode::Tracking { npc } => {
            let ticks = (target_adv - anchor.advances).div_ceil(u64::from(npc) + 1);
            at + ticks as f64 * TRACKING_PERIOD_SEC
        }
        AdvanceMode::Timeline { .. } | AdvanceMode::TimelineWithDelay(_) => {
            // SPEC-03: 撞闪和实时走表复用同一事件序，等待包含野生宝可梦推进的实际时刻。
            TimelineClock::new(anchor)?
                .seek(target_adv, || Ok::<_, ()>(()))
                .ok()??
                .0
        }
        AdvanceMode::Munchlax => {
            return MunchlaxAdvanceCounter::new(anchor.state, anchor.advances, at)?
                .estimate_target_at(target_adv);
        }
    };
    (result.is_finite() && result >= at).then_some(result)
}

fn fixed_adv(base: u64, elapsed: f64, npc: u8) -> Option<u64> {
    let ticks = ((elapsed + 1e-9) / TRACKING_PERIOD_SEC).floor();
    if ticks >= u64::MAX as f64 {
        return None;
    }
    base.checked_add((ticks as u64).checked_mul(u64::from(npc) + 1)?)
}

/// 从一次测量开始按事件顺序推进的时钟。每次重新校正或从头复筛必须新建，不跨轮次复用。
pub struct TimelineClock {
    rng: Xorshift128,
    base: u64,
    advances: u64,
    start_at: f64,
    reached_at: f64,
    player_at: f64,
    pokemon_ticks: Vec<(f64, u64)>,
    sequence: u64,
    stride: u64,
    delay_2: u64,
    events_left: u64,
}

impl TimelineClock {
    /// 从校正锚点建立时钟。非时间线模式、无效秒数或补偿溢出返回 `None`。
    pub fn new(anchor: &AdvAnchor) -> Option<Self> {
        let (config, consume_entry) = match anchor.mode {
            AdvanceMode::Timeline { npc, pokemon_npc } => (
                TimelineConfig {
                    npc,
                    pokemon_npc,
                    ..TimelineConfig::default()
                },
                false,
            ),
            AdvanceMode::TimelineWithDelay(config) => (config, true),
            _ => return None,
        };
        if !config.white_delay_sec.is_finite() {
            return None;
        }
        let start_at = anchor.measured_at_sec + config.white_delay_sec.max(0.0);
        let mut rng = Xorshift128::new(anchor.state);
        // SPEC-03: 过场入口的 RNG 调用不计 Adv，白屏结束后才计第一段补偿。
        if consume_entry {
            rng.next_u32();
            rng = rng.advanced(config.advance_delay);
        }
        let pokemon_ticks = (0..config.pokemon_npc)
            .map(|seq| (start_at + rng.rangefloat(3.0, 12.0) + 0.285, u64::from(seq)))
            .collect();
        Some(Self {
            rng,
            base: anchor.advances,
            advances: anchor.advances.checked_add(config.advance_delay)?,
            start_at,
            reached_at: start_at,
            player_at: later(start_at, start_at + PLAYER_PERIOD_SEC)?,
            pokemon_ticks,
            sequence: u64::from(config.pokemon_npc),
            stride: u64::from(config.npc) + 1,
            delay_2: config.advance_delay_2,
            events_left: 11,
        })
    }

    /// 按不递减的单调秒推进至当前时刻，返回绝对 Adv。不能回拨到已消费事件之前，溢出返回 `None`。
    pub fn project(&mut self, now_sec: f64) -> Option<u64> {
        if !now_sec.is_finite() {
            return None;
        }
        if now_sec + 1e-9 < self.start_at && self.reached_at == self.start_at {
            return Some(self.base);
        }
        if now_sec + 1e-9 < self.reached_at {
            return None;
        }
        while self.next_at() <= now_sec + 1e-9 {
            self.step()?;
        }
        Some(self.advances)
    }

    /// 在递增或重复的未来绝对 Adv 中，返回首次达到或越过目标的单调秒及能否准确落帧。
    /// SPEC-06/21：长距离模拟分段调用设备与取消门禁，失败原样上交。计算溢出返回 `Ok(None)`。
    pub fn seek<E>(
        &mut self,
        target: u64,
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<Option<(f64, bool)>, E> {
        let mut steps = 0;
        while self.advances < target {
            if self.step().is_none() {
                return Ok(None);
            }
            steps += 1;
            if steps == 4096 {
                check()?;
                steps = 0;
            }
        }
        // SPEC-03/17：正推在 1 ns 容差内消费同刻的所有事件。仅查看下一拍，不提前消费，
        // 这样双表的同帧候选、被补偿跨过的目标和下一拍仍各自按原始事件时刻核对。
        let exact = self.advances == target && self.next_at() > self.reached_at + 1e-9;
        Ok(Some((self.reached_at, exact)))
    }

    fn next_pokemon(&self) -> Option<(usize, f64)> {
        self.pokemon_ticks
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(index, tick)| (index, tick.0))
    }

    fn next_at(&self) -> f64 {
        self.next_pokemon()
            .map_or(self.player_at, |(_, at)| self.player_at.min(at))
    }

    fn step(&mut self) -> Option<()> {
        // SPEC-03: 同刻固定 NPC 优先于宝可梦，后者按归档入队顺序消费随机数。
        let pokemon = self.next_pokemon().filter(|&(_, at)| at < self.player_at);
        self.reached_at = pokemon.map_or(self.player_at, |(_, at)| at);
        let count = if pokemon.is_some() { 1 } else { self.stride };
        // 同刻的固定 NPC 没有随机时间间隔，批量推进等价于逐个出队。
        let compensation = if self.events_left != 0 && count >= self.events_left {
            self.delay_2
        } else {
            0
        };
        self.events_left = self.events_left.saturating_sub(count);
        self.advances = self
            .advances
            .checked_add(count)?
            .checked_add(compensation)?;
        if compensation != 0 {
            self.rng = self.rng.advanced(compensation);
        }
        if let Some((index, at)) = pokemon {
            let next = later(at, at + self.rng.rangefloat(3.0, 12.0) + 0.285)?;
            self.pokemon_ticks[index] = (next, self.sequence);
            self.sequence = self.sequence.checked_add(1)?;
        } else {
            self.rng.advance(self.stride);
            self.player_at = later(self.player_at, self.player_at + PLAYER_PERIOD_SEC)?;
        }
        Some(())
    }
}

// 防止超出绝对时钟精度导致时间线原地循环。
fn later(at: f64, next: f64) -> Option<f64> {
    (next.is_finite() && next > at).then_some(next)
}
