use crate::{StoreError, atomic, invalid};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// 当前 Delay 校准共用的估算策略。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelayStrategy {
    /// 始终使用基准值。
    #[default]
    Fixed,
    /// 最近一次只有一个候选的观测。
    Last,
    /// 加权众数，同权时优先选最接近参考值的较小候选。
    Mode,
    /// 加权中位数。
    Median,
    /// 最近若干有效轮的加权均值。
    #[serde(alias = "rolling_mean", alias = "rolling")]
    Mean,
    /// 从基准值开始的指数移动均值。
    #[serde(alias = "ewma")]
    Ema,
    /// 去掉两端各一轮的权重后计算均值，有效轮不足五轮则使用均值。
    #[serde(alias = "trimmed")]
    TrimmedMean,
    /// 取权重最大的闭区间的加权中位数。
    #[serde(alias = "dense")]
    DenseInterval,
}

/// 一轮包含多个候选时的估算规则。`Last` 总是要求唯一候选。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiCandidatePolicy {
    /// 忽略多候选轮。
    #[default]
    Ignore,
    /// 同轮总权重为 1，平分给该轮各候选。
    Weighted,
}

/// Delay 参数与旧 QSettings 字段兼容。Delay 和区间宽度的单位均为帧。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DelayStrategyConfig {
    /// 估算策略。
    pub strategy: DelayStrategy,
    /// 无可用样本或固定策略时所用的基准值（帧）。
    pub baseline_delay: u32,
    /// 多候选处理规则。
    pub multi_candidate_policy: MultiCandidatePolicy,
    /// 最近有效观测轮数，至少为 1。
    pub window_size: usize,
    /// 最新一轮在 EMA 中的权重，取值 `(0, 1]`。
    pub ewma_alpha: f64,
    /// 密集闭区间允许的最大端点差（帧）。
    pub dense_interval_width: u32,
    /// SPEC-9C：只读旧基线可带有当前估算器不使用的扩展参数。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for DelayStrategyConfig {
    fn default() -> Self {
        Self {
            strategy: DelayStrategy::Fixed,
            baseline_delay: 100,
            multi_candidate_policy: MultiCandidatePolicy::Ignore,
            window_size: 5,
            ewma_alpha: 0.5,
            dense_interval_width: 2,
            extra: Default::default(),
        }
    }
}

impl DelayStrategyConfig {
    pub(crate) fn validate(&self) -> Result<(), StoreError> {
        if self.window_size == 0 || !(self.ewma_alpha > 0.0 && self.ewma_alpha <= 1.0) {
            return Err(invalid("Delay 窗口至少为 1 轮，EMA 系数须在 (0, 1] 内。"));
        }
        Ok(())
    }
}

/// 一轮反查的 Delay 校准观测。库中样本按轮号升序保存，候选去重后升序排列。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DelaySample {
    /// 反查出的非负 Delay 候选（帧），空列表表示未找到。
    pub candidates: Vec<u32>,
    /// 桶内的正整数轮号，从 1 开始或接续导入的轮号。
    pub round_number: u64,
    /// ISO 8601 观测时间，可缺省。保留旧版文本及其时区表示。
    pub observed_at: Option<String>,
    /// 是否从 Delay 估算排除该轮。
    pub excluded: bool,
    /// SPEC-9C：划除其他轮次时原样保留样本附加信息。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl DelaySample {
    fn normalize(&mut self) -> Result<(), StoreError> {
        self.candidates.sort_unstable();
        self.candidates.dedup();
        self.observed_at = self.observed_at.take().and_then(|value| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        });
        if self
            .observed_at
            .as_deref()
            .is_some_and(|time| !valid_timestamp(time))
        {
            return Err(invalid("观测时间必须是 ISO 8601 日期或日期时间。"));
        }
        Ok(())
    }
}

fn valid_timestamp(time: &str) -> bool {
    use chrono::{DateTime, NaiveDate, NaiveDateTime};
    DateTime::parse_from_rfc3339(time).is_ok()
        || NaiveDate::parse_from_str(time, "%Y-%m-%d").is_ok()
        || ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
            .iter()
            .any(|fmt| NaiveDateTime::parse_from_str(time, fmt).is_ok())
        || ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M:%S%.f%:z"]
            .iter()
            .any(|fmt| DateTime::parse_from_str(time, fmt).is_ok())
}

/// 一个物种从旧版取得的未分模式校准历史。通过仓库只读访问，所有模式共用。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegacyBaseline {
    /// 旧版 Delay 策略参数。
    pub config: DelayStrategyConfig,
    /// 按原轮号排列的旧观测。
    pub samples: Vec<DelaySample>,
    /// 旧版计划分配的下一轮号（也可包含清理历史后留下的跨度）。
    #[serde(default = "first_round")]
    pub next_round_number: u64,
    /// SPEC-9C：清空新样本时不能裁剪旧基线的扩展字段。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

const fn first_round() -> u64 {
    1
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Document {
    version: u8,
    // SPEC-9C：排除与清空只更新历史，不丢弃现行库的扩展字段。
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
    legacy_baselines: BTreeMap<u32, LegacyBaseline>,
    modes: BTreeMap<u32, BTreeMap<String, Vec<DelaySample>>>,
}

// SPEC-9C：备份工具可恢复 LastWriteTime，且 Windows NTFS ChangeTime 受系统时钟 tick 粒度（约 15.6ms）限制；
// 仅靠元数据无法可靠识别同长度、同时间窗口内的原地替换，直接比对文件字节以杜绝漏检，同时在未变更时跳过 JSON 解析与全量校验。
type FileStamp = Vec<u8>;

/// 持久化 Delay 样本仓库。宿主应在单一实例上串行提交，避免同目录多写入者覆盖快照。
pub struct DelayStore {
    path: PathBuf,
    document: Document,
    stamp: Option<FileStamp>,
    // SPEC-09：仅当前网关进程内使用，防止把冻结后才提交的 Delay 估算当成旧值。
    revision: u64,
}

impl DelayStore {
    /// 从应用配置根目录打开 `automation/delay-samples-v1.json`。文件缺失时返回空库，未提交前不创建文件。
    /// 格式、版本或 I/O 异常返回错误，并保留已有文件。
    pub fn open(user_data: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = user_data
            .as_ref()
            .join("automation")
            .join("delay-samples-v1.json");
        Self::load(path)
    }

    fn stamp(path: &Path) -> Result<Option<FileStamp>, StoreError> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// SPEC-9C：长驻网关只在文件发生变化时重读。新文件校验失败保留旧快照并拒绝本次操作。
    pub fn refresh(&mut self) -> Result<(), StoreError> {
        if self.stamp.is_none() || Self::stamp(&self.path)? != self.stamp {
            let mut loaded = Self::load(self.path.clone())?;
            loaded.revision = self.revision;
            *self = loaded;
        }
        Ok(())
    }

    fn load(path: PathBuf) -> Result<Self, StoreError> {
        let stamp = Self::stamp(&path)?;
        let document = Self::read_document(&path)
            .map_err(|e| invalid(format!("Delay 校准库无效，请先备份原文件后重新配置：{e}")))?;
        Ok(Self {
            path,
            document,
            stamp,
            revision: 0,
        })
    }

    fn read_document(path: &Path) -> Result<Document, StoreError> {
        let mut document = atomic::read_with_keys::<Document>(path, Some(atomic::Keys::All))?
            .unwrap_or_else(|| Document {
                version: 1,
                ..Document::default()
            });
        if document.version != 1 {
            return Err(invalid("不支持此 Delay 校准库版本。"));
        }
        for (&species, baseline) in &mut document.legacy_baselines {
            validate_species(species)?;
            normalize_baseline(baseline)?;
        }
        for (&species, buckets) in &mut document.modes {
            validate_species(species)?;
            let first = document
                .legacy_baselines
                .get(&species)
                .map_or(1, |baseline| baseline.next_round_number);
            for (key, samples) in buckets {
                validate_mode(species, key)?;
                for (index, sample) in samples.iter_mut().enumerate() {
                    if first.checked_add(index as u64) != Some(sample.round_number) {
                        return Err(invalid("模式历史轮号未合法接续。"));
                    }
                    sample.normalize()?;
                }
            }
        }
        Ok(document)
    }

    /// 取得图鉴号对应的只读基线。物种在旧版不存在或被跳过时返回 `None`。
    pub fn legacy_baseline(&self, species: u32) -> Option<&LegacyBaseline> {
        self.document.legacy_baselines.get(&species)
    }

    /// 只读查看指定物种和模式的新样本。缺省桶返回空切片，旧样本通过 `legacy_baseline` 读取。
    pub fn mode_samples(&self, species: u32, mode: &str) -> &[DelaySample] {
        self.document
            .modes
            .get(&species)
            .and_then(|buckets| buckets.get(mode))
            .map_or(&[], Vec::as_slice)
    }

    /// 追加一轮校准观测。`candidates` 的单位是帧，`observed_at` 使用 ISO 8601（可空）。
    /// 返回已保存样本和轮号。校验、溢出或写入失败时内存库及先前快照保持原状。
    pub fn append(
        &mut self,
        species: u32,
        mode: &str,
        candidates: Vec<u32>,
        observed_at: Option<String>,
        excluded: bool,
    ) -> Result<DelaySample, StoreError> {
        self.append_checked(
            species,
            mode,
            candidates,
            observed_at,
            excluded,
            |_, sample| Ok(sample.clone()),
        )
    }

    /// SPEC-9C：用归一化后的候选帧和轮号预计算本轮回执。校验器只读候选库，
    /// 回执或原子替换失败均不发布新历史。普通追加和反查估算共用同一提交点。
    pub fn append_checked<T>(
        &mut self,
        species: u32,
        mode: &str,
        candidates: Vec<u32>,
        observed_at: Option<String>,
        excluded: bool,
        check: impl FnOnce(&Self, &DelaySample) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        validate_species(species)?;
        validate_mode(species, mode)?;
        self.refresh()?;
        let first = self
            .legacy_baseline(species)
            .map_or(1, |baseline| baseline.next_round_number);
        let round_number = first
            .checked_add(self.mode_samples(species, mode).len() as u64)
            .ok_or_else(|| invalid("Delay 校准轮号已超出可表示范围。"))?;
        let mut sample = DelaySample {
            candidates,
            observed_at,
            excluded,
            round_number,
            extra: Default::default(),
        };
        sample.normalize()?;

        // SPEC-9C：仓库只由本次追加独占。回执读取含本轮的候选库，回执、复核或写入
        // 失败以及栈展开时精确恢复原桶结构，已有的空桶也属于磁盘原件。
        struct PendingAppend<'a> {
            store: &'a mut DelayStore,
            species: u32,
            mode: &'a str,
            new_species: bool,
            new_mode: bool,
            committed: bool,
        }
        impl Drop for PendingAppend<'_> {
            fn drop(&mut self) {
                if self.committed {
                    return;
                }
                let modes = &mut self.store.document.modes;
                if self.new_species {
                    modes.remove(&self.species);
                } else {
                    let buckets = modes.get_mut(&self.species).expect("追加的物种桶");
                    if self.new_mode {
                        buckets.remove(self.mode);
                    } else {
                        buckets.get_mut(self.mode).expect("追加的模式桶").pop();
                    }
                }
            }
        }

        let new_species = !self.document.modes.contains_key(&species);
        let buckets = self.document.modes.entry(species).or_default();
        let new_mode = !buckets.contains_key(mode);
        buckets
            .entry(mode.to_owned())
            .or_default()
            .push(sample.clone());
        let mut pending = PendingAppend {
            store: self,
            species,
            mode,
            new_species,
            new_mode,
            committed: false,
        };
        let result = check(pending.store, &sample)?;
        pending.store.persist(&pending.store.document)?;
        pending.committed = true;
        pending.store.record_commit();
        Ok(result)
    }

    /// 更新指定物种与模式桶内某轮新样本的排除标记并原子落盘。
    /// 不修改只读旧版基线。找到并更新目标轮返回 `Ok(true)`，不存在返回 `Ok(false)`。
    pub fn set_sample_excluded(
        &mut self,
        species: u32,
        mode: &str,
        round_number: u64,
        excluded: bool,
    ) -> Result<bool, StoreError> {
        validate_species(species)?;
        validate_mode(species, mode)?;
        self.refresh()?;
        let Some(existing) = self
            .document
            .modes
            .get(&species)
            .and_then(|buckets| buckets.get(mode))
            .and_then(|samples| samples.iter().find(|s| s.round_number == round_number))
        else {
            return Ok(false);
        };
        if existing.excluded == excluded {
            return Ok(true);
        }
        let mut next = self.document.clone();
        if let Some(sample) = next
            .modes
            .get_mut(&species)
            .and_then(|buckets| buckets.get_mut(mode))
            .and_then(|samples| samples.iter_mut().find(|s| s.round_number == round_number))
        {
            sample.excluded = excluded;
        }
        self.commit(next)?;
        Ok(true)
    }

    /// 清空指定物种在某模式下的全部新观测样本并原子落盘，保留旧版只读基线。
    /// 返回清除的样本条数；原本为空时不写盘并返回 `Ok(0)`。
    pub fn clear_mode_samples(&mut self, species: u32, mode: &str) -> Result<usize, StoreError> {
        validate_species(species)?;
        validate_mode(species, mode)?;
        self.refresh()?;
        let removed = self.mode_samples(species, mode).len();
        if removed == 0 {
            return Ok(0);
        }
        let mut next = self.document.clone();
        if let Some(buckets) = next.modes.get_mut(&species) {
            buckets.remove(mode);
            if buckets.is_empty() {
                next.modes.remove(&species);
            }
        }
        self.commit(next)?;
        Ok(removed)
    }

    /// 清空指定物种在全部模式下的新观测样本并原子落盘，保留旧版只读基线。
    /// 返回清除的样本总条数；原本为空时不写盘并返回 `Ok(0)`。
    pub fn clear_species_samples(&mut self, species: u32) -> Result<usize, StoreError> {
        validate_species(species)?;
        self.refresh()?;
        let removed: usize = self
            .document
            .modes
            .get(&species)
            .map_or(0, |buckets| buckets.values().map(Vec::len).sum());
        if removed == 0 {
            return Ok(0);
        }
        let mut next = self.document.clone();
        next.modes.remove(&species);
        self.commit(next)?;
        Ok(removed)
    }

    /// SPEC-09：同一会话下最新提交序号。持有仓库锁时与样本/配置估算一起读取。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// SPEC-09：调用方在相同仓库锁内成功保存 Delay 策略后推进序号，不写入样本文件。
    pub fn note_strategy_commit(&mut self) -> u64 {
        self.advance_revision()
    }

    fn advance_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }

    fn commit(&mut self, next: Document) -> Result<(), StoreError> {
        self.persist(&next)?;
        self.document = next;
        self.record_commit();
        Ok(())
    }

    fn persist(&self, next: &Document) -> Result<(), StoreError> {
        // SPEC-9C：计算回执期间原件可能损坏。戳记变化时只复核原件，
        // 保持回执与候选库一致，校验或发布失败时保留旧缓存和修订号。
        if Self::stamp(&self.path)? != self.stamp {
            Self::load(self.path.clone())?;
        }
        atomic::write_json(&self.path, next, false)
    }

    fn record_commit(&mut self) {
        // 替换已经完成，无法获取元数据时只标记下次重读，不把成功报告成失败。
        self.stamp = Self::stamp(&self.path).ok().flatten();
        self.advance_revision();
    }
}

fn validate_species(species: u32) -> Result<(), StoreError> {
    if !(1..=493).contains(&species) {
        return Err(invalid("图鉴号须在 1–493 内。"));
    }
    Ok(())
}

fn validate_mode(species: u32, mode: &str) -> Result<(), StoreError> {
    // SPEC-08：仅限制已定义的御三家桶，其余合法模式名称仍兼容。
    if mode == "starter" && !crate::configs::STARTER_SPECIES.contains(&species) {
        return Err(invalid("御三家校准桶的物种无效。"));
    }
    if mode.is_empty()
        || mode.len() > 120
        || mode.trim() != mode
        || mode.chars().any(char::is_control)
    {
        return Err(invalid("Delay 模式键为空、过长或包含非法字符。"));
    }
    Ok(())
}

fn normalize_baseline(baseline: &mut LegacyBaseline) -> Result<(), StoreError> {
    baseline.config.validate()?;
    if baseline.next_round_number == 0 {
        return Err(invalid("下一轮号必须为正整数。"));
    }
    let mut previous = 0;
    for sample in &mut baseline.samples {
        if sample.round_number <= previous {
            return Err(invalid("存量 Delay 样本轮号必须为正整数且严格递增。"));
        }
        sample.normalize()?;
        previous = sample.round_number;
    }
    baseline.next_round_number = baseline.next_round_number.max(
        previous
            .checked_add(1)
            .ok_or_else(|| invalid("存量 Delay 轮号已超出可表示范围。"))?,
    );
    Ok(())
}

#[cfg(test)]
mod append_tests;

#[cfg(test)]
mod mutation_tests {
    use super::*;

    #[test]
    fn append_checked_revalidates_changed_original_before_commit() {
        // SPEC-9C：回执计算期间原件可能被外部改写，首例保留单字节损坏反例。
        for (replacement, valid) in [
            (Some("{"), false),
            (None, true),
            (
                Some(r#"{"version":1,"legacy_baselines":{},"modes":{},"modes":{}}"#),
                false,
            ),
            (
                Some(r#"{"version":2,"legacy_baselines":{},"modes":{}}"#),
                false,
            ),
            (
                Some(r#"{"version":1,"legacy_baselines":{},"modes":{}}"#),
                true,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut store = DelayStore::open(dir.path()).unwrap();
            store.append(487, "hunt", vec![104], None, false).unwrap();
            let revision = store.revision();
            let samples = store.mode_samples(487, "hunt").to_vec();
            let result =
                store.append_checked(487, "hunt", vec![106], None, false, |pending, sample| {
                    if let Some(bytes) = replacement {
                        std::fs::write(&pending.path, bytes)?;
                    }
                    Ok(sample.round_number)
                });
            if valid {
                assert_eq!(result.unwrap(), 2);
                assert_eq!(store.revision(), revision + 1);
                let reopened = DelayStore::open(dir.path()).unwrap();
                let saved = reopened.mode_samples(487, "hunt");
                assert_eq!(saved, store.mode_samples(487, "hunt"));
                assert_eq!(saved.len(), 2);
                assert_eq!(saved[0], samples[0]);
                assert_eq!(saved[1].candidates, [106]);
            } else {
                let bytes = std::fs::read(&store.path).unwrap();
                assert_eq!(
                    bytes,
                    replacement.unwrap().as_bytes(),
                    "提交结果 {result:?}"
                );
                assert!(result.unwrap_err().to_string().contains("备份原文件"));
                assert_eq!(store.mode_samples(487, "hunt"), samples);
                assert_eq!(store.revision(), revision);
            }
        }
    }

    #[test]
    fn current_format_round_trip_preserves_samples_and_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = DelayStore::open(dir.path()).unwrap();
        let first = store
            .append(487, "hunt", vec![104, 104], None, false)
            .unwrap();
        let second = store.append(487, "hunt", vec![106], None, true).unwrap();
        assert_eq!((first.round_number, second.round_number), (1, 2));
        assert!(store.set_sample_excluded(487, "hunt", 1, true).unwrap());
        drop(store);
        let reopened = DelayStore::open(dir.path()).unwrap();
        let samples = reopened.mode_samples(487, "hunt");
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].candidates, [104]);
        assert!(samples.iter().all(|sample| sample.excluded));
    }

    #[test]
    fn append_round_trip_property_for_small_candidate_sequences() {
        let dir = tempfile::tempdir().unwrap();
        for length in 0..=4 {
            let mut store = DelayStore::open(dir.path()).unwrap();
            let candidates = (0..length).map(|value| value * 7).collect();
            let sample = store
                .append(487, "property", candidates, None, false)
                .unwrap();
            assert_eq!(sample.round_number, 1);
            drop(store);
            let reopened = DelayStore::open(dir.path()).unwrap();
            assert_eq!(reopened.mode_samples(487, "property")[0], sample);
            std::fs::remove_file(dir.path().join("automation/delay-samples-v1.json")).unwrap();
        }
    }

    #[test]
    fn same_tick_in_place_replacement_with_restored_mtime_is_never_hidden() {
        // SPEC-9C：同一系统时钟 tick 内原地覆写同长度内容并恢复 LastWriteTime 时，
        // refresh 也必须识别文件内容变化并拒绝损坏版本，不能复用旧缓存。
        let dir = tempfile::tempdir().unwrap();
        let mut store = DelayStore::open(dir.path()).unwrap();
        store.append(387, "normal", vec![72], None, false).unwrap();
        let path = dir.path().join("automation/delay-samples-v1.json");
        let original = std::fs::read_to_string(&path).unwrap();

        for version in 2..=9u32 {
            // 先恢复为合法原件并刷新缓存，再紧邻原地覆写为同长度非法版本并恢复 mtime，
            // 连续执行以覆盖 Windows NTFS ChangeTime 处于同一 15.6ms 时钟 tick 的场景。
            std::fs::write(&path, &original).unwrap();
            store.refresh().unwrap();
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            let broken = original.replacen("\"version\": 1", &format!("\"version\": {version}"), 1);
            assert_eq!(broken.len(), original.len());
            std::fs::write(&path, &broken).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();

            let err = store
                .refresh()
                .expect_err("同长度且恢复 mtime 的损坏替换必须被 refresh 拒绝");
            assert!(err.to_string().contains("备份原文件"), "{err}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        }
    }
}
