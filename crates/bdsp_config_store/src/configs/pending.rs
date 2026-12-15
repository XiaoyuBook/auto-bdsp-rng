use super::{ConfigStore, HuntConfig, HuntDelay, TidConfig, validate::request_error};
use crate::{StoreError, atomic};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

/// 修改某个物种的单个 Delay 策略，适用于运行页快捷配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HuntDelayUpdate {
    /// 目标物种全国图鉴号。
    pub species: u32,
    /// `true` 修改御三家策略，`false` 修改该物种普通定点策略。
    pub starter: bool,
    /// 完整 Delay 策略参数。
    pub delay: HuntDelay,
}

/// SPEC-22/9C：校验后的 TID 启动候选。目标去重且空白脚本槽已清空，丢弃候选不改变磁盘。
pub struct PendingTid {
    pub(super) path: PathBuf,
    pub(super) config: TidConfig,
}

impl PendingTid {
    /// 冻结运行参数时读取即将提交的同一份配置，范围与 Delay 的单位为 RNG 帧。
    pub fn config(&self) -> &TidConfig {
        &self.config
    }

    /// 接管及工作线程准备成功后复核原件并原子写入一次，失败时保留原文件。
    pub fn commit(self) -> Result<TidConfig, StoreError> {
        // SPEC-22/9C：接管可能阻塞，不能用接管前的检查放行后来损坏的文件或直接保存的旧草稿。
        ConfigStore::saved_tid(&self.path)?;
        atomic::write_json(&self.path, &self.config, false)?;
        Ok(self.config)
    }
}

/// 全量草稿中 Delay 表的语义，由 IPC 请求是否携带更新列表决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftDelays {
    /// 现行调用提交了 `delayUpdates`（含空列表）：玩家修改全部列在更新里。
    /// 草稿中的两张 Delay 表、顶层 `delay` 与 `delaySpecies` 只是回显，不初始化任何槽（SPEC-09）。
    Explicit,
    /// 旧调用只提交 `starterDelayUpdates`：仍可用草稿首次填入当前物种的普通空槽。
    LegacyOrdinary,
    /// 旧调用未提交任何更新表：另可在托管模式下首次填入当前物种的专属空槽。
    Legacy,
}

/// 已合并、尚未写盘的定点设置。调用方在同一编辑锁内完成估算、预检和响应构造。
pub struct PendingHunt {
    pub(super) path: PathBuf,
    pub(super) config: HuntConfig,
    /// 本次主动提交的（图鉴号，托管模式），含兼容调用首次初始化的槽位。
    pub updated: BTreeSet<(u32, bool)>,
}

impl PendingHunt {
    /// 返回同一次合并的候选快照，预检或估算失败时直接丢弃事务即可。
    pub fn config(&self) -> &HuntConfig {
        &self.config
    }

    /// SPEC-26/9C：按本次事务读取的托管开关应用建议阈值（秒），不改变其他字段或 Delay 槽。
    /// 复用完整配置的阈值范围。校验失败时丢弃事务，不提交原文件。
    pub fn apply_calibration(mut self, seconds: f64) -> Result<Self, StoreError> {
        if self.config.starter_auto {
            self.config.starter_shiny_threshold_sec = seconds;
        } else {
            self.config.shiny_threshold_sec = seconds;
        }
        self.config.validate().map_err(request_error)?;
        Ok(self)
    }

    /// SPEC-09：只刷新已有策略的预计帧数，不为回退新建槽。估算失败时丢弃候选，磁盘不变。
    pub fn refresh_estimates<E>(
        &mut self,
        estimate: impl Fn(u32, bool, &HuntDelay) -> Result<u32, E>,
    ) -> Result<(), E> {
        for (starter, table) in [
            (false, &mut self.config.delays_by_species),
            (true, &mut self.config.starter_delays_by_species),
        ] {
            for (&id, policy) in table {
                policy.next_estimate = estimate(id, starter, policy)?;
            }
        }
        self.config.attach_delay();
        Ok(())
    }

    /// SPEC-9C：复核原件后用一次原子替换提交全部变更，失败时原文件保持不变。
    pub fn commit(self) -> Result<HuntConfig, StoreError> {
        // SPEC-08/9C：普通定点和托管共用一个文件，接管期间损坏也要保留现场供玩家备份。
        ConfigStore::saved_hunt(&self.path)?;
        atomic::write_json(&self.path, &self.config, false)?;
        Ok(self.config)
    }
}
