//! 自动定点运行器。运行参数、视觉模板与脚本在准入时冻结，筛选和 Delay 在轮次边界冻结。

mod candidate;
mod capture;
mod frozen;
mod judgment;
mod provider;
mod reverse;
mod round;
mod search;
mod timing;

#[cfg(test)]
mod tests;

use crate::ports::AutomationContext;
use bdsp_ledger::{
    Candidate, CandidateRef, EvidenceItem, Phase, RoundFrozen, RoundKey, RoundOutcome, StopCode,
    Suggestion, SyncSource,
};
use bdsp_rng::{SeedPair64, blink::AdvAnchor};
use search::SearchBatch;

// SPEC-09：保留运行器的估算入口，样本状态与估算共用借用历史的适配层。
pub use crate::delay::estimate_delay;

pub use frozen::{HuntOcrRegions, HuntPreparation, HuntRecipe, HuntRunFrozen, HuntSeedTemplate};
pub use provider::{
    RoundConfigProvider, StoreRoundConfigProvider, delay_bucket, delay_bucket_for_species,
    delay_policy,
};

const OCR_MIN_CONFIDENCE: f64 = 0.6;

/// 同步驱动一次定点自动化。调用者为该运行提供独占准入令牌和设备代数。
pub struct HuntRunner<'a> {
    frozen: HuntRunFrozen,
    provider: &'a dyn RoundConfigProvider,
}

#[derive(Default)]
struct HuntGuard {
    consecutive_capture_failures: u32,
    same_seed_empty_streak: Option<(SeedPair64, u32)>,
    rescued_this_round: bool,
    // SPEC-21: 重开若测回同一 Seed 和筛选，复用上一张原表数据，轮次状态独立。
    batch: Option<SearchBatch>,
}

struct HuntRound<'a, 'run, 'ctx> {
    runner: &'a HuntRunner<'run>,
    ctx: &'a AutomationContext<'ctx>,
    key: &'a RoundKey,
    frozen: &'a RoundFrozen,
    phase: Phase,
    search_count: u32,
    snapshot_id: Option<String>,
    parent_snapshot_id: Option<String>,
    sync_active: bool,
    locked_target: Option<(u64, SyncSource)>,
}

#[derive(Clone, Copy)]
struct Position {
    seed: SeedPair64,
    anchor: AdvAnchor,
}

struct Selection {
    candidate: Candidate,
    trigger: u64,
}

#[allow(clippy::large_enum_variant)]
enum RoundFlow {
    Next(Terminal),
    Stop(Terminal),
}

struct Terminal {
    code: StopCode,
    outcome: RoundOutcome,
    title: &'static str,
    detail: String,
    evidence: Vec<EvidenceItem>,
    candidate_ids: Vec<String>,
    candidate_refs: Vec<CandidateRef>,
    suggestions: Vec<Suggestion>,
    frame_preserved: Option<bool>,
}
