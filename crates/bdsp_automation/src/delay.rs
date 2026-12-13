//! 定点 Delay 适配层。只借用持久化的帧和排除标记，样本状态与估算共用 RNG 窗口。

use bdsp_config_store::{
    configs::HuntDelay,
    delay_store::{
        DelaySample, DelayStore, DelayStrategy as Stored, MultiCandidatePolicy as StoredPolicy,
    },
};
use bdsp_rng::delay::{
    DelaySampleStatus, DelayStrategy, DelayStrategyConfig, DelayWindow, MultiCandidatePolicy,
    estimate_borrowed,
};

use crate::{hunt::delay_bucket_for_species, ports::WorkflowFailure};

fn parameters(policy: &HuntDelay) -> DelayStrategyConfig {
    DelayStrategyConfig {
        strategy: match policy.strategy {
            Stored::Fixed => DelayStrategy::Fixed,
            Stored::Last => DelayStrategy::Last,
            Stored::Mode => DelayStrategy::Mode,
            Stored::Median => DelayStrategy::Median,
            Stored::Mean => DelayStrategy::Rolling,
            Stored::Ema => DelayStrategy::Ema,
            Stored::TrimmedMean => DelayStrategy::Trimmed,
            Stored::DenseInterval => DelayStrategy::Dense,
        },
        baseline_delay: u64::from(policy.base),
        multi_candidate_policy: match policy.multi_candidate_policy.unwrap_or_default() {
            StoredPolicy::Ignore => MultiCandidatePolicy::Ignore,
            StoredPolicy::Weighted => MultiCandidatePolicy::Weighted,
        },
        window_size: policy.window,
        ewma_alpha: policy.ewma_alpha.unwrap_or(0.5),
        dense_interval_width: u64::from(policy.dense_interval_width.unwrap_or(2)),
    }
}

fn history(
    store: &DelayStore,
    species: u32,
    starter_auto: bool,
) -> (usize, impl DoubleEndedIterator<Item = &DelaySample>) {
    // SPEC-9C：只读基线早于当前模式新样本，两个模式仅共享同物种基线。
    let baseline = store
        .legacy_baseline(species)
        .map_or(&[][..], |entry| entry.samples.as_slice());
    let current = store.mode_samples(species, delay_bucket_for_species(species, starter_auto));
    (
        baseline.len() + current.len(),
        baseline.iter().chain(current),
    )
}

/// 估算指定物种和模式的整数 Delay（帧）。只读库，参数非法或结果越界时返回脚本错误。
pub fn estimate_delay(
    store: &DelayStore,
    policy: &HuntDelay,
    species: u32,
    starter_auto: bool,
) -> Result<u32, WorkflowFailure> {
    let (_, rounds) = history(store, species, starter_auto);
    estimate_borrowed(
        &parameters(policy),
        rounds.map(|sample| (sample.excluded, sample.candidates.as_slice())),
        policy.recommended_base.map(u64::from),
    )
    .and_then(|result| u32::try_from(result.value).ok())
    .ok_or_else(|| WorkflowFailure::script("Delay 估算失败"))
}

/// 按已通过估算的策略返回总轮数和最新在前的样本及状态。翻页应在此迭代器上跳过行，
/// 使前页消耗的有效窗口仍计入后页。只读借用，不复制时间文本和候选帧。
pub fn delay_samples<'a>(
    store: &'a DelayStore,
    policy: &HuntDelay,
    species: u32,
    starter_auto: bool,
) -> (
    usize,
    impl Iterator<Item = (&'a DelaySample, DelaySampleStatus)> + use<'a>,
) {
    let (total, rounds) = history(store, species, starter_auto);
    let mut window = DelayWindow::new(&parameters(policy));
    (
        total,
        rounds.rev().map(move |sample| {
            let status = window.classify(sample.excluded, &sample.candidates);
            (sample, status)
        }),
    )
}
