use crate::{StoreError, atomic, invalid};
use num_rational::BigRational as Rational;
use num_traits::{One, ToPrimitive, Zero};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// 旧版及新校准共用的 Delay 估算策略。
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

    /// 根据按时间升序提供的样本计算 Delay 帧数。半帧向上取整，空样本回退到基准值。
    /// `reference_delay` 可覆盖众数和密集区间的平权参考（帧）。参数无效时返回错误。
    pub fn estimate<'a>(
        &self,
        samples: impl IntoIterator<Item = &'a DelaySample>,
        reference_delay: Option<u32>,
    ) -> Result<u32, StoreError> {
        self.validate()?;
        if self.strategy == DelayStrategy::Fixed {
            return Ok(self.baseline_delay);
        }
        let allow_multiple = self.strategy != DelayStrategy::Last
            && self.multi_candidate_policy == MultiCandidatePolicy::Weighted;
        let eligible: Vec<_> = samples
            .into_iter()
            .filter(|sample| {
                !sample.excluded
                    && !sample.candidates.is_empty()
                    && (allow_multiple || sample.candidates.len() == 1)
            })
            .collect();
        let Some(last) = eligible.last() else {
            return Ok(self.baseline_delay);
        };
        if self.strategy == DelayStrategy::Last {
            return Ok(last.candidates[0]);
        }
        let rounds = &eligible[eligible.len().saturating_sub(self.window_size)..];
        let reference = reference_delay.unwrap_or(self.baseline_delay);
        let mut points = BTreeMap::<u32, Rational>::new();
        for sample in rounds {
            let weight = Rational::new(1.into(), sample.candidates.len().into());
            for &candidate in &sample.candidates {
                *points.entry(candidate).or_default() += &weight;
            }
        }
        let mut points: Vec<_> = points.into_iter().collect();
        let estimate = match self.strategy {
            DelayStrategy::Fixed | DelayStrategy::Last => unreachable!(),
            DelayStrategy::Mode => rational(
                points
                    .iter()
                    .min_by(|(a, wa), (b, wb)| {
                        wb.cmp(wa).then_with(|| {
                            (a.abs_diff(reference), a).cmp(&(b.abs_diff(reference), b))
                        })
                    })
                    .unwrap()
                    .0,
            ),
            DelayStrategy::Median => median(&points),
            DelayStrategy::Mean => mean(&points),
            DelayStrategy::Ema => {
                let alpha = rational_alpha(self.ewma_alpha);
                let keep = Rational::one() - &alpha;
                rounds
                    .iter()
                    .fold(rational(self.baseline_delay), |value, sample| {
                        let round = sample
                            .candidates
                            .iter()
                            .map(|&value| rational(value))
                            .sum::<Rational>()
                            / Rational::from_integer(sample.candidates.len().into());
                        &keep * value + &alpha * round
                    })
            }
            DelayStrategy::TrimmedMean => {
                if rounds.len() >= 5 {
                    trim(points.iter_mut());
                    trim(points.iter_mut().rev());
                }
                mean(&points)
            }
            DelayStrategy::DenseInterval => {
                let mut best = None;
                let mut right = 0;
                let mut weight = Rational::zero();
                for (left, (start, start_weight)) in points.iter().enumerate() {
                    while right < points.len()
                        && points[right].0 - start <= self.dense_interval_width
                    {
                        weight += &points[right].1;
                        right += 1;
                    }
                    let center2 = u64::from(*start) + u64::from(points[right - 1].0);
                    let key = (
                        -&weight,
                        center2.abs_diff(u64::from(reference) * 2),
                        center2,
                        left,
                        right,
                    );
                    if best.as_ref().is_none_or(|best| key < *best) {
                        best = Some(key);
                    }
                    weight -= start_weight;
                }
                let (_, _, _, left, right) = best.unwrap();
                median(&points[left..right])
            }
        };
        // 旧 Python 用 Fraction 做比较和半帧取整，避免浮点误差改变平权或边界结果。
        (estimate + Rational::new(1.into(), 2.into()))
            .to_integer()
            .to_u32()
            .ok_or_else(|| invalid("估算的 Delay 超出可表示范围。"))
    }
}

fn rational(value: u32) -> Rational {
    Rational::from_integer(value.into())
}

fn rational_alpha(alpha: f64) -> Rational {
    // Python 的 Fraction(str(alpha)) 取浮点数的最短十进制表示。
    let text = alpha.to_string();
    let (digits, exponent) = text
        .split_once('e')
        .map_or((text.as_str(), 0), |(digits, exponent)| {
            (digits, exponent.parse::<i32>().expect("有限浮点指数"))
        });
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let integer = Rational::from_integer(
        format!("{whole}{fraction}")
            .parse()
            .expect("有限正数的小数位"),
    );
    integer * rational(10).pow(exponent - fraction.len() as i32)
}

fn mean(points: &[(u32, Rational)]) -> Rational {
    let weight = points.iter().map(|(_, weight)| weight).sum::<Rational>();
    points
        .iter()
        .map(|(value, weight)| rational(*value) * weight)
        .sum::<Rational>()
        / weight
}

fn median(points: &[(u32, Rational)]) -> Rational {
    let total = points.iter().map(|(_, weight)| weight).sum::<Rational>();
    let mut doubled = Rational::zero();
    for (index, (value, weight)) in points.iter().enumerate() {
        doubled += weight + weight;
        match doubled.cmp(&total) {
            std::cmp::Ordering::Greater => return rational(*value),
            std::cmp::Ordering::Equal => {
                return (rational(*value) + rational(points[index + 1].0)) / rational(2);
            }
            std::cmp::Ordering::Less => {}
        }
    }
    unreachable!("中位数至少有一个正权重点")
}

fn trim<'a>(points: impl IntoIterator<Item = &'a mut (u32, Rational)>) {
    let mut rest = Rational::one();
    for (_, weight) in points {
        let amount = weight.clone().min(rest.clone());
        *weight -= &amount;
        rest -= amount;
        if rest.is_zero() {
            break;
        }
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
}

const fn first_round() -> u64 {
    1
}

/// 导入时单个物种的诊断，不影响其他物种提交。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ImportDiagnostic {
    /// 旧 JSON 中的原始物种键，包含无法解析的值。
    pub species_key: String,
    /// 跳过原因，适合写入迁移日志。
    pub message: String,
}

/// 旧版导入回执。`imported` 与 `already_present` 保存升序的图鉴号。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ImportReport {
    /// 本次成功写入基线的图鉴号。
    pub imported: Vec<u32>,
    /// 已导入、原基线保持不变的图鉴号。
    pub already_present: Vec<u32>,
    /// 损坏或无法安全接续的物种诊断。
    pub diagnostics: Vec<ImportDiagnostic>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Document {
    version: u8,
    legacy_baselines: BTreeMap<u32, LegacyBaseline>,
    modes: BTreeMap<u32, BTreeMap<String, Vec<DelaySample>>>,
}

/// 持久化 Delay 样本仓库。宿主应在单一实例上串行提交，避免同目录多写入者覆盖快照。
/// 建议启动时先做只读迁移，再开始采样。仓库的生命周期与运行历史独立。
pub struct DelayStore {
    path: PathBuf,
    document: Document,
}

impl DelayStore {
    /// 从应用配置根目录打开 `automation/delay-samples-v1.json`。文件缺失时返回空库，未提交前不创建文件。
    /// 格式、版本或 I/O 异常返回错误，并保留已有文件。
    pub fn open(user_data: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = user_data
            .as_ref()
            .join("automation")
            .join("delay-samples-v1.json");
        let mut document = atomic::read_json::<Document>(&path)?.unwrap_or_else(|| Document {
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
                validate_mode(key)?;
                for (index, sample) in samples.iter_mut().enumerate() {
                    if first.checked_add(index as u64) != Some(sample.round_number) {
                        return Err(invalid("模式历史轮号未合法接续。"));
                    }
                    sample.normalize()?;
                }
            }
        }
        Ok(Self { path, document })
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

    /// 以旧基线加上当前模式样本计算 Delay（帧）。`config` 缺省时使用该物种旧设置或固定 100 帧默认值。
    /// 正图鉴号或模式键无效、策略参数无效时返回错误。
    pub fn estimate(
        &self,
        species: u32,
        mode: &str,
        config: Option<&DelayStrategyConfig>,
    ) -> Result<u32, StoreError> {
        validate_species(species)?;
        validate_mode(mode)?;
        let baseline = self.legacy_baseline(species);
        let fallback = DelayStrategyConfig::default();
        let config = config
            .or_else(|| baseline.map(|entry| &entry.config))
            .unwrap_or(&fallback);
        config.estimate(
            baseline
                .into_iter()
                .flat_map(|entry| &entry.samples)
                .chain(self.mode_samples(species, mode)),
            None,
        )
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
        validate_species(species)?;
        validate_mode(mode)?;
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
        };
        sample.normalize()?;
        let mut next = self.document.clone();
        next.modes
            .entry(species)
            .or_default()
            .entry(mode.to_owned())
            .or_default()
            .push(sample.clone());
        self.commit(next)?;
        Ok(sample)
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
        validate_mode(mode)?;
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
        validate_mode(mode)?;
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

    /// 导入 Windows QSettings `delay_profiles_json` 的文本值，可用于无注册表环境。
    /// 顶层 JSON 损坏时返回错误。每个物种独立校验，通过一次原子提交写入可用基线。
    pub fn import_qsettings_text(&mut self, text: &str) -> Result<ImportReport, StoreError> {
        self.import_qsettings_json(&serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
    }

    /// 导入预解析的版本 1 QSettings JSON。已存在基线不覆盖，坏物种记录诊断。
    /// 若某物种已开始新采样且尚无旧基线，跳过并报告，避免重新编号已发布的轮次。
    /// 没有新基线时不写盘。任意提交失败可安全重试相同输入。
    pub fn import_qsettings_json(&mut self, document: &Value) -> Result<ImportReport, StoreError> {
        if document.get("schema_version").and_then(Value::as_u64) != Some(1) {
            return Err(invalid("不支持此旧版 Delay 配置版本。"));
        }
        let profiles = document
            .get("profiles")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("旧版 Delay 缺少物种配置对象。"))?;
        let mut report = ImportReport::default();
        let mut next = self.document.clone();
        for (key, profile) in profiles {
            let result = decode_species(key).and_then(|species| {
                let baseline = decode_baseline(profile)?;
                match next.legacy_baselines.entry(species) {
                    std::collections::btree_map::Entry::Occupied(_) => {
                        report.already_present.push(species)
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        if next.modes.get(&species).is_some_and(|buckets| {
                            buckets.values().any(|samples| !samples.is_empty())
                        }) {
                            return Err(invalid("物种已开始新采样，无法安全接续旧版轮号。"));
                        }
                        entry.insert(baseline);
                        report.imported.push(species);
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                report.diagnostics.push(ImportDiagnostic {
                    species_key: key.clone(),
                    message: error.to_string(),
                });
            }
        }
        if !report.imported.is_empty() {
            self.commit(next)?;
        }
        report.imported.sort_unstable();
        report.already_present.sort_unstable();
        Ok(report)
    }

    fn commit(&mut self, next: Document) -> Result<(), StoreError> {
        atomic::write_json(&self.path, &next, false)?;
        self.document = next;
        Ok(())
    }

    /// 只读导入当前 Windows 用户的旧版设置。键或值缺失返回 `Ok(None)`。
    /// 权限、类型和读写失败返回错误。该入口不会修改旧版注册表。
    #[cfg(windows)]
    pub fn import_windows_qsettings(&mut self) -> Result<Option<ImportReport>, StoreError> {
        read_windows_qsettings()?
            .map(|text| self.import_qsettings_text(&text))
            .transpose()
    }
}

/// 只读获取当前 Windows 用户的原始 QSettings 值。缺失返回 `None`，权限或其他 I/O 问题返回错误。
#[cfg(windows)]
pub fn read_windows_qsettings() -> std::io::Result<Option<String>> {
    use std::io::ErrorKind;
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_READ},
    };
    let key = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Software\auto-bdsp-rng\AutoRngPanel", KEY_READ)
    {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match key.get_value("delay_profiles_json") {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn validate_species(species: u32) -> Result<(), StoreError> {
    if species == 0 {
        return Err(invalid("图鉴号必须是正整数。"));
    }
    Ok(())
}

fn validate_mode(mode: &str) -> Result<(), StoreError> {
    if mode.is_empty()
        || mode.len() > 120
        || mode.trim() != mode
        || mode.chars().any(char::is_control)
    {
        return Err(invalid("Delay 模式键为空、过长或包含非法字符。"));
    }
    Ok(())
}

fn decode_species(key: &str) -> Result<u32, StoreError> {
    let value = key
        .parse::<u32>()
        .map_err(|_| invalid("物种键不是有效图鉴号。"))?;
    validate_species(value)?;
    if key != value.to_string() {
        return Err(invalid("物种键必须为规范十进制图鉴号。"));
    }
    Ok(value)
}

fn decode_baseline(value: &Value) -> Result<LegacyBaseline, StoreError> {
    let mut value = value.clone();
    if let Some(config) = value.get_mut("config").and_then(Value::as_object_mut) {
        for name in ["strategy", "multi_candidate_policy"] {
            if let Some(field) = config.get_mut(name)
                && let Some(text) = field.as_str()
            {
                *field = Value::String(text.trim().to_ascii_lowercase());
            }
        }
        for name in ["baseline_delay", "window_size", "dense_interval_width"] {
            if let Some(field) = config.get_mut(name)
                && let Some(number) = legacy_u64(field)
            {
                *field = number.into();
            }
        }
        if let Some(field) = config.get_mut("ewma_alpha")
            && let Some(number) = field.as_str().and_then(|s| s.trim().parse::<f64>().ok())
        {
            *field = Value::from(number);
        }
    }
    if let Some(field) = value.get_mut("next_round_number")
        && let Some(number) = legacy_u64(field)
    {
        *field = number.into();
    }
    if let Some(samples) = value.get_mut("samples").and_then(Value::as_array_mut) {
        for sample in samples {
            if let Some(candidates) = sample.get_mut("candidates").and_then(Value::as_array_mut) {
                // 旧版会清洗候选，但样本的轮号和排除标记依然严格校验。
                *candidates = candidates
                    .iter()
                    .filter_map(legacy_u64)
                    .filter_map(|n| u32::try_from(n).ok())
                    .map(Value::from)
                    .collect();
            }
        }
    }
    let mut baseline = serde_json::from_value(value)?;
    normalize_baseline(&mut baseline)?;
    Ok(baseline)
}

fn legacy_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .or_else(|| {
            let number = value.as_f64()?.trunc();
            (0.0..(u64::MAX as f64))
                .contains(&number)
                .then_some(number as u64)
        })
}

fn normalize_baseline(baseline: &mut LegacyBaseline) -> Result<(), StoreError> {
    baseline.config.validate()?;
    if baseline.next_round_number == 0 {
        return Err(invalid("下一轮号必须为正整数。"));
    }
    let mut previous = 0;
    for sample in &mut baseline.samples {
        if sample.round_number <= previous {
            return Err(invalid("旧版 Delay 样本轮号必须为正整数且严格递增。"));
        }
        sample.normalize()?;
        previous = sample.round_number;
    }
    baseline.next_round_number = baseline.next_round_number.max(
        previous
            .checked_add(1)
            .ok_or_else(|| invalid("旧版 Delay 轮号已超出可表示范围。"))?,
    );
    Ok(())
}

#[cfg(test)]
mod mutation_tests {
    use super::*;

    #[test]
    fn exclude_and_clear_mode_samples_preserve_atomic_store_and_legacy_baseline() {
        let dir = std::env::temp_dir().join(format!(
            "bdsp_delay_mut_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut store = DelayStore::open(&dir).unwrap();
        let legacy = serde_json::json!({
            "schema_version": 1,
            "profiles": {
                "487": {
                    "config": { "strategy": "median", "baseline_delay": 100, "window_size": 5 },
                    "samples": [{ "round_number": 1, "candidates": [99], "excluded": false }],
                    "next_round_number": 2
                }
            }
        });
        store.import_qsettings_json(&legacy).unwrap();
        let s2 = store.append(487, "hunt", vec![104], None, false).unwrap();
        let s3 = store.append(487, "hunt", vec![106], None, false).unwrap();
        assert_eq!(s2.round_number, 2);
        assert_eq!(s3.round_number, 3);

        assert!(store.set_sample_excluded(487, "hunt", 3, true).unwrap());
        assert!(!store.set_sample_excluded(487, "hunt", 1, true).unwrap());
        let reopened = DelayStore::open(&dir).unwrap();
        assert!(reopened.mode_samples(487, "hunt")[1].excluded);
        assert!(!reopened.legacy_baseline(487).unwrap().samples[0].excluded);

        assert_eq!(store.clear_mode_samples(487, "hunt").unwrap(), 2);
        let reopened = DelayStore::open(&dir).unwrap();
        assert!(reopened.mode_samples(487, "hunt").is_empty());
        assert_eq!(reopened.legacy_baseline(487).unwrap().samples.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
