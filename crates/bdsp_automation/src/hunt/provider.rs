use super::{HuntRecipe, estimate_delay};
use crate::{ports::WorkflowFailure, preflight::decode_target, starter::ManagedRecipe};
use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntDelay},
    delay_store::{DelayStore, DelayStrategy as StoreStrategy},
};
use bdsp_ledger::{DelayStrategy, RoundFrozen};
use std::sync::Mutex;

/// 下一轮参数和 Delay 样本持久化端口。实现应在调用返回前完成写入，供下一轮估算读取。
pub trait RoundConfigProvider: Send + Sync {
    /// 读出指定运行物种与模式的筛选、判闪阈值及估算 Delay。
    /// `script_wait_frames` 由运行器覆盖为本次预编译脚本的声明值。
    fn latest_round_params(
        &self,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure>;

    /// SPEC-09：记录一轮非负的候选 Delay（帧），返回下一次估算（帧）及同一提交的会话修订号。
    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<(u32, u64), WorkflowFailure>;
}

/// 使用 ConfigStore 的已保存配置和同会话共享的 DelayStore 实现轮次参数端口。
pub struct StoreRoundConfigProvider<'a> {
    config: &'a ConfigStore,
    delay: &'a Mutex<DelayStore>,
}

impl<'a> StoreRoundConfigProvider<'a> {
    pub fn new(config: &'a ConfigStore, delay: &'a Mutex<DelayStore>) -> Self {
        Self { config, delay }
    }

    /// 以启动提交返回的配置计算首轮参数，避免启动后保存的配置越过首轮冻结边界。
    pub fn freeze_first_round(
        &self,
        committed: &HuntConfig,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        let species = u16::try_from(committed.target.species).map_err(WorkflowFailure::script)?;
        let store = self.delay.lock().map_err(WorkflowFailure::script)?;
        self.freeze(
            committed,
            &store,
            species,
            HuntRecipe::resolve(committed)?.is_managed(),
        )
    }

    fn freeze(
        &self,
        config: &HuntConfig,
        store: &DelayStore,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        let policy = delay_policy(config, u32::from(species), starter_auto);
        let delay = estimate_delay(store, &policy, u32::from(species), starter_auto)?;
        let target = decode_target(&config.target)?;
        Ok(RoundFrozen {
            delay: i64::from(delay),
            delay_revision: Some(store.revision()),
            strategy: ledger_strategy(policy.strategy),
            species,
            target: Some(target),
            script_wait_frames: 0,
            shiny_threshold_sec: Some(if starter_auto {
                config.starter_shiny_threshold_sec
            } else {
                config.shiny_threshold_sec
            }),
        })
    }
}

impl RoundConfigProvider for StoreRoundConfigProvider<'_> {
    fn latest_round_params(
        &self,
        species: u16,
        starter_auto: bool,
    ) -> Result<RoundFrozen, WorkflowFailure> {
        // SPEC-09：读配置、估算和读取修订号放在同一仓库锁内，不能把先读的旧策略
        // 标为后提交的修订号。策略落盘及样本提交也使用这把锁。
        let store = self.delay.lock().map_err(WorkflowFailure::script)?;
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        // UI 可以切换至另一物种。只有同物种的筛选属于当前运行，Delay 仍单独按物种分桶。
        if config.target.species != u32::from(species) {
            let policy = delay_policy(&config, u32::from(species), starter_auto);
            return Ok(RoundFrozen {
                delay: i64::from(estimate_delay(
                    &store,
                    &policy,
                    u32::from(species),
                    starter_auto,
                )?),
                delay_revision: Some(store.revision()),
                strategy: ledger_strategy(policy.strategy),
                species,
                target: None,
                script_wait_frames: 0,
                shiny_threshold_sec: Some(if starter_auto {
                    config.starter_shiny_threshold_sec
                } else {
                    config.shiny_threshold_sec
                }),
            });
        }
        self.freeze(&config, &store, species, starter_auto)
    }

    fn record_delay_sample(
        &self,
        species: u16,
        starter_auto: bool,
        candidates: Vec<u32>,
    ) -> Result<(u32, u64), WorkflowFailure> {
        let mut store = self.delay.lock().map_err(WorkflowFailure::script)?;
        // SPEC-9C：反查完成时玩家可能已替换配置文件。先校验最新设置，再用未提交的样本估算。
        let config = self.config.hunt().map_err(WorkflowFailure::script)?;
        let species = u32::from(species);
        let policy = delay_policy(&config, species, starter_auto);
        let estimate = store
            .append_checked(
                species,
                delay_bucket_for_species(species, starter_auto),
                candidates,
                None,
                false,
                |pending, _| {
                    estimate_delay(pending, &policy, species, starter_auto)
                        .map_err(|e| bdsp_config_store::StoreError::Invalid(e.message))
                },
            )
            .map_err(WorkflowFailure::script)?;
        Ok((estimate, store.revision()))
    }
}

/// 返回独立持久化桶，确保 normal/starter 的样本不会互相污染。
pub fn delay_bucket(starter_auto: bool) -> &'static str {
    if starter_auto { "starter" } else { "normal" }
}

/// 按已注册托管配方选择样本桶。未来配方可在注册表中提供不同桶名，公共运行器无需物种分支。
pub fn delay_bucket_for_species(species: u32, starter_auto: bool) -> &'static str {
    if starter_auto {
        ManagedRecipe::from_species(species)
            .map(|recipe| recipe.spec().delay_bucket)
            .unwrap_or_else(|| delay_bucket(true))
    } else {
        delay_bucket(false)
    }
}

/// 选择物种与运行模式对应的 Delay 配方。御三家托管模式缺省回退 66 帧。
pub fn delay_policy(config: &HuntConfig, species: u32, starter_auto: bool) -> HuntDelay {
    // 旧版首次启用托管配方时沿用同物种显式保存的普通设置；两种模式仍各自写样本。
    let ordinary = config.delays_by_species.get(&species).or_else(|| {
        (config.delay_species == Some(species)
            || (config.target.species == species
                && config.delay_species.is_none()
                && !config.delay.is_default()))
        .then_some(&config.delay)
    });
    if starter_auto && let Some(recipe) = ManagedRecipe::from_species(species) {
        return recipe.policy(config, ordinary);
    }
    ordinary.cloned().unwrap_or_default()
}

fn ledger_strategy(strategy: StoreStrategy) -> DelayStrategy {
    match strategy {
        StoreStrategy::Fixed => DelayStrategy::Fixed,
        StoreStrategy::Last => DelayStrategy::Last,
        StoreStrategy::Mode => DelayStrategy::Mode,
        StoreStrategy::Median => DelayStrategy::Median,
        StoreStrategy::Mean => DelayStrategy::Rolling,
        StoreStrategy::Ema => DelayStrategy::Ema,
        StoreStrategy::TrimmedMean => DelayStrategy::Trimmed,
        StoreStrategy::DenseInterval => DelayStrategy::Dense,
    }
}
