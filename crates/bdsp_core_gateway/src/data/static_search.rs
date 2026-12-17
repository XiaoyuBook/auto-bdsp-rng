use super::{
    CHUNK, PAGE_LIMIT, PageRequest, check_prefix, direction, job_admission, label_index, seed_pair,
    wire, with_index,
};
use crate::{CoreGateway, GatewayError, encode};
use arbiter::{JobPermit, JobProgress};
use bdsp_config_store::configs::{ConfigStore, validate_stat_bounds};
use bdsp_ledger::TableSource;
use bdsp_rng::{
    filter::{self, TargetFilter},
    generator::{self, Lead, ScanRange, StaticRequest, StaticRow, TrainerProfile},
    iv_calc,
    species::{self, CHARACTERISTICS, GameVersion, NATURES},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};
use table_and_logs::{ColumnStore, ColumnarTable, SortDirection, SortKey};

const STATIC_LIMIT: usize = 5_000_000;

#[derive(Default)]
pub(super) struct StaticJobs {
    pub(super) active: Option<(u64, u64)>,
    pub(super) completed: Option<StaticCompleted>,
    sorted: Option<(String, StaticSort, SortDirection, StaticTable)>,
}

#[derive(Clone)]
pub(super) struct StaticCompleted {
    pub(super) id: String,
    scanned: u64,
    pub(super) profile: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StaticQuery {
    seed0: String,
    seed1: String,
    initial_adv: u64,
    extra_adv: u64,
    offset: u64,
    species: u16,
    #[serde(default)]
    profile: StaticProfile,
    pid: Option<String>,
    lead: String,
    lead_gender: Option<String>,
    sync_nature: Option<String>,
    #[serde(default)]
    filter: bdsp_ledger::TargetFilter,
    #[serde(default)]
    groups: Vec<bdsp_ledger::TargetFilter>,
}

#[derive(Default, Deserialize)]
struct StaticProfile {
    version: Option<GameVersion>,
    tid: Option<u16>,
    sid: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct StaticPreset {
    name: String,
    filter: bdsp_ledger::TargetFilter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<bdsp_ledger::TargetFilter>,
}

impl StaticPreset {
    // SPEC-21/9C：读写预设都按独立表的生成规则检查公共条件和全部附加组。
    // 只验证，不用解析后的编号替换旧译名，避免保存另一项时改变原筛选。
    fn validate(&self) -> Result<(), GatewayError> {
        if self.name.trim().is_empty() || self.name.chars().count() > 80 || self.groups.len() > 32 {
            return Err(GatewayError::new("预设名称或筛选组无效"));
        }
        StaticFilter::new(&self.filter)?;
        for group in &self.groups {
            StaticFilter::new(group)?;
        }
        Ok(())
    }
}

// SPEC-21/9C：生成、预设提交和磁盘回读必须逐组验证同一种结构。允许 IV、能力值和体型数组，
// 不允许将数组本身当作筛选条件，或将嵌套对象当作异色、性别、特性选项。
pub(super) fn check_static_filters(value: &Value) -> Result<(), GatewayError> {
    crate::gateway::check_object(value, &[], &[])?;
    let groups = value.get("groups").and_then(Value::as_array);
    for filter in value
        .get("filter")
        .into_iter()
        .chain(groups.into_iter().flatten())
    {
        crate::gateway::check_object(filter, &[], &["shiny", "gender", "ability"])?;
    }
    Ok(())
}

struct StaticFilter(TargetFilter, Option<u8>, Option<u8>);

impl StaticFilter {
    fn new(filter: &bdsp_ledger::TargetFilter) -> Result<Self, GatewayError> {
        use bdsp_ledger::{AbilityFilter, GenderFilter, ShinyFilter};
        let shiny = match filter.shiny.unwrap_or(ShinyFilter::Any) {
            ShinyFilter::Any => filter::ShinyFilter::Any,
            ShinyFilter::None => filter::ShinyFilter::None,
            ShinyFilter::Star => filter::ShinyFilter::Star,
            ShinyFilter::Square => filter::ShinyFilter::Square,
            ShinyFilter::Either => filter::ShinyFilter::Either,
        };
        let natures = filter
            .natures
            .iter()
            .map(|name| label_index(name, &NATURES))
            .collect::<Result<_, _>>()?;
        // SPEC-21：独立表、预设和自动定点使用同一套个性编号及旧名称。
        let characteristics =
            species::filter_characteristic_ids(&filter.characteristic_ids, &filter.characteristics)
                .map_err(GatewayError::new)?;
        let ability = match filter.ability {
            Some(AbilityFilter::Index(index @ 0..=2)) => Some(index),
            Some(AbilityFilter::Index(_)) => return Err(GatewayError::new("特性槽超出范围")),
            _ => None,
        };
        let gender = match filter.gender.unwrap_or(GenderFilter::Any) {
            GenderFilter::Any => None,
            GenderFilter::Male => Some(0),
            GenderFilter::Female => Some(1),
            GenderFilter::Genderless => Some(2),
        };
        let iv_min = filter.iv_min.unwrap_or([0; 6]);
        let iv_max = filter.iv_max.unwrap_or([31; 6]);
        let stat_min = filter.stat_min.unwrap_or_default();
        let stat_max = filter.stat_max.unwrap_or_default();
        // SPEC-21/9C：独立表和预设也要拒绝越界条件，不能将其视作不限或无命中。
        validate_stat_bounds(stat_min, stat_max).map_err(GatewayError::from_error)?;
        if (0..6).any(|i| iv_min[i] > iv_max[i] || iv_max[i] > 31)
            || [filter.height, filter.weight]
                .into_iter()
                .flatten()
                .any(|[min, max]| min > max)
        {
            return Err(GatewayError::new("筛选上下限无效"));
        }
        Ok(Self(
            TargetFilter {
                shiny,
                natures,
                characteristics,
                iv_min: filter.iv_min,
                iv_max: filter.iv_max,
                stat_min,
                stat_max,
                height: filter.height,
                weight: filter.weight,
            },
            ability,
            gender,
        ))
    }

    fn matches(&self, row: &StaticRow) -> bool {
        self.1.is_none_or(|ability| row.ability == ability)
            && self.2.is_none_or(|gender| row.gender == gender)
            && self.0.matches(row)
    }
}

struct StaticScan {
    request: StaticRequest,
    common: StaticFilter,
    groups: Vec<StaticFilter>,
    pid: Option<u32>,
    profile: Value,
}

impl StaticScan {
    fn new(query: StaticQuery) -> Result<Self, GatewayError> {
        if query.initial_adv > 10_000_000
            || query.extra_adv > 1_000_000_000
            || query.offset > 1_000_000
            || query.groups.len() > 32
        {
            return Err(GatewayError::new("定点范围、Offset 或筛选组数超出上限"));
        }
        let seed = seed_pair(&query.seed0, &query.seed1)?;
        let version = match query.profile.version {
            Some(GameVersion::Bdsp) => return Err(GatewayError::new("游戏版本必须为 BD 或 SP")),
            Some(version) => version,
            None if species::encounter(query.species, GameVersion::Bd).is_some() => GameVersion::Bd,
            None => GameVersion::Sp,
        };
        let encounter = *species::encounter(query.species, version)
            .ok_or_else(|| GatewayError::new("当前游戏版本不包含该定点目标"))?;
        let profile = TrainerProfile {
            version,
            tid: query.profile.tid.unwrap_or(12345),
            sid: query.profile.sid.unwrap_or(54321),
        };
        let mut profile_wire = wire(&profile);
        let pid = query
            .pid
            .map(|text| {
                let text = text.trim();
                if text.len() != 8 || !text.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                    return Err(GatewayError::new("精确 PID 必须为 8 位十六进制字符"));
                }
                let pid = u32::from_str_radix(text, 16).map_err(GatewayError::from_error)?;
                profile_wire["pid"] = json!(format!("{pid:08X}"));
                Ok(pid)
            })
            .transpose()?;
        let lead = match query.lead.as_str() {
            "none" => Lead::None,
            "synchronize" => Lead::Synchronize(label_index(
                query.sync_nature.as_deref().unwrap_or_default(),
                &NATURES,
            )?),
            "cuteCharm" => match query.lead_gender.as_deref().unwrap_or("female") {
                "male" => Lead::CuteCharmMale,
                "female" => Lead::CuteCharmFemale,
                _ => return Err(GatewayError::new("迷人之躯领队性别无效")),
            },
            _ => return Err(GatewayError::new("定点领队选项无效")),
        };
        let common = StaticFilter::new(&query.filter)?;
        let groups = query
            .groups
            .iter()
            .map(StaticFilter::new)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            request: StaticRequest {
                seed,
                range: ScanRange {
                    initial_adv: query.initial_adv,
                    extra_adv: query.extra_adv,
                    offset: query.offset,
                },
                encounter,
                profile,
                lead,
            },
            common,
            groups,
            pid,
            profile: profile_wire,
        })
    }

    fn prefilter(&self) -> generator::StaticPrefilter {
        // 仅当公共条件和全部附加组都否定某闪光类别时才在生成早期跳过，保证不漏行。
        let accepted_shiny = [0u8, 1, 2].map(|code| {
            self.common.0.shiny.matches(code)
                && (self.groups.is_empty()
                    || self.groups.iter().any(|group| group.0.shiny.matches(code)))
        });
        generator::StaticPrefilter {
            accepted_shiny,
            exact_pid: self.pid,
        }
    }

    fn group_mask(&self, row: &StaticRow) -> Option<u32> {
        if self.pid.is_some_and(|pid| row.pid != pid) || !self.common.matches(row) {
            return None;
        }
        let matched = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, filter)| filter.matches(row))
            .fold(0, |mask, (index, _)| mask | (1 << index));
        (self.groups.is_empty() || matched != 0).then_some(matched)
    }
}

#[derive(Default)]
pub(super) struct StaticColumns {
    pub(super) adv: Vec<u32>,
    ec: Vec<u32>,
    pid: Vec<u32>,
    ivs: Vec<[u8; 6]>,
    stats: Vec<[u16; 6]>,
    attributes: Vec<[u8; 6]>,
    groups: Vec<u32>,
    species: u16,
}

pub(super) type StaticTable = ColumnarTable<StaticColumns>;

impl StaticColumns {
    fn push(&mut self, row: StaticRow, groups: u32) {
        // 前端允许的最大 Adv 小于 u32::MAX，组上限为 32。
        self.adv.push(row.advances as u32);
        self.ec.push(row.ec);
        self.pid.push(row.pid);
        self.ivs.push(row.ivs);
        self.stats.push(row.stats);
        self.attributes.push([
            row.ability,
            row.gender,
            row.nature,
            row.shiny,
            row.height,
            row.weight,
        ]);
        self.groups.push(groups);
    }

    fn matches_prefix(&self, index: usize, prefix: &str) -> bool {
        let decimal = prefix.len() <= 10
            && prefix.bytes().all(|ch| ch.is_ascii_digit())
            && (prefix == "0" || !prefix.starts_with('0'));
        let hex = prefix.len() <= 8 && prefix.bytes().all(|ch| ch.is_ascii_hexdigit());
        (decimal && self.adv[index].to_string().starts_with(prefix))
            || (hex
                && (format!("{:08X}", self.ec[index]).starts_with(prefix)
                    || format!("{:08X}", self.pid[index]).starts_with(prefix)))
    }
}

impl ColumnStore for StaticColumns {
    type Row = StaticRow;
    fn len(&self) -> usize {
        self.adv.len()
    }
    fn row(&self, index: usize) -> StaticRow {
        let [ability, gender, nature, shiny, height, weight] = self.attributes[index];
        let ec = self.ec[index];
        let ivs = self.ivs[index];
        StaticRow {
            advances: u64::from(self.adv[index]),
            ec,
            pid: self.pid[index],
            sidtid: 0,
            ivs,
            stats: self.stats[index],
            ability,
            gender,
            level: 0,
            nature,
            shiny,
            height,
            weight,
            species: self.species,
            characteristic: iv_calc::characteristic(ec, ivs),
            matched_groups: (0..32)
                .filter(|i| self.groups[index] & (1 << i) != 0)
                .collect(),
        }
    }
}

pub(super) fn static_wire(row: &StaticRow) -> Value {
    json!({"adv": row.advances, "ec": format!("{:08X}", row.ec), "pid": format!("{:08X}", row.pid),
        "shiny": (["none", "star", "square"][row.shiny as usize]), "nature": NATURES[row.nature as usize],
        "characteristic": CHARACTERISTICS[row.characteristic as usize], "characteristicId": row.characteristic,
        "gender": (["male", "female", "genderless"][row.gender as usize]), "ability": row.ability, "species": row.species,
        "ivs": row.ivs, "stats": row.stats, "height": row.height, "weight": row.weight, "matchedGroups": row.matched_groups})
}

#[derive(Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum StaticSort {
    Adv,
    Shiny,
    Nature,
    Ivsum,
    Iv0,
    Iv1,
    Iv2,
    Iv3,
    Iv4,
    Iv5,
    Height,
    Weight,
}

impl StaticSort {
    fn key(self, direction: SortDirection) -> SortKey<StaticColumns> {
        let compare: fn(&StaticColumns, usize, usize) -> std::cmp::Ordering = match self {
            Self::Adv => |c, a, b| c.adv[a].cmp(&c.adv[b]),
            Self::Shiny => |c, a, b| c.attributes[a][3].cmp(&c.attributes[b][3]),
            Self::Nature => |c, a, b| {
                NATURES[c.attributes[a][2] as usize].cmp(NATURES[c.attributes[b][2] as usize])
            },
            Self::Ivsum => |c, a, b| {
                c.ivs[a]
                    .iter()
                    .sum::<u8>()
                    .cmp(&c.ivs[b].iter().sum::<u8>())
            },
            Self::Iv0 => |c, a, b| c.ivs[a][0].cmp(&c.ivs[b][0]),
            Self::Iv1 => |c, a, b| c.ivs[a][1].cmp(&c.ivs[b][1]),
            Self::Iv2 => |c, a, b| c.ivs[a][2].cmp(&c.ivs[b][2]),
            Self::Iv3 => |c, a, b| c.ivs[a][3].cmp(&c.ivs[b][3]),
            Self::Iv4 => |c, a, b| c.ivs[a][4].cmp(&c.ivs[b][4]),
            Self::Iv5 => |c, a, b| c.ivs[a][5].cmp(&c.ivs[b][5]),
            Self::Height => |c, a, b| c.attributes[a][4].cmp(&c.attributes[b][4]),
            Self::Weight => |c, a, b| c.attributes[a][5].cmp(&c.attributes[b][5]),
        };
        SortKey { direction, compare }
    }
}

impl CoreGateway {
    // SPEC-21/9C：名称是覆盖和删除的唯一依据。重名时无法知道玩家选了哪项，必须保留整份原件。
    // 已验证的条目同时保留原始对象，供写回未操作的方案。对外仍只返回现行接口字段。
    fn read_presets(&self) -> Result<Vec<(StaticPreset, Value)>, GatewayError> {
        let Some(value) = self
            .config
            .static_presets()
            .map_err(GatewayError::from_error)?
        else {
            return Ok(Vec::new());
        };
        let damaged = || {
            GatewayError::coded(
                "CONFIG_INVALID",
                "定点预设格式无效或名称重复，请先备份原文件后重新配置。",
            )
        };
        let Value::Array(items) = value else {
            return Err(damaged());
        };
        let mut names = HashSet::new();
        let mut presets = Vec::with_capacity(items.len());
        for item in items {
            check_static_filters(&item).map_err(|_| damaged())?;
            let preset = StaticPreset::deserialize(&item).map_err(|_| damaged())?;
            preset.validate().map_err(|_| damaged())?;
            if !names.insert(preset.name.clone()) {
                return Err(damaged());
            }
            presets.push((preset, item));
        }
        Ok(presets)
    }

    pub(super) fn presets(
        &self,
        upsert: Option<StaticPreset>,
        delete: Option<String>,
    ) -> Result<Value, GatewayError> {
        let _serial = self.data.presets.lock().unwrap();
        let mut entries = self.read_presets()?;
        let writing = upsert.is_some() || delete.is_some();
        if let Some(mut preset) = upsert {
            preset.name = preset.name.trim().to_owned();
            preset.validate()?;
            let raw = encode(&preset)?;
            if let Some(entry) = entries
                .iter_mut()
                .find(|(item, _)| item.name == preset.name)
            {
                *entry = (preset, raw);
            } else {
                entries.push((preset, raw));
            }
        }
        if let Some(name) = delete {
            entries.retain(|(item, _)| item.name != name);
        }
        let (presets, originals): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        let view = encode(presets)?;
        if writing {
            ConfigStore::new(&self.config_dir)
                .save_static_presets(&Value::Array(originals))
                .map_err(GatewayError::from_error)?;
        }
        Ok(view)
    }

    pub(super) fn generate_static(&self, query: StaticQuery) -> Result<Value, GatewayError> {
        let scan = StaticScan::new(query)?;
        let registry = self.arbiter.background_jobs();
        let permit = {
            let mut state = self.data.static_jobs.lock().unwrap();
            let permit = registry
                .register("static.generate")
                .map_err(job_admission)?;
            if let Some((id, _)) = state.active.replace((permit.job_id(), 0)) {
                registry.cancel(id);
            }
            permit
        };
        let id = permit.job_id();
        let gateway = self.clone();
        if let Err(error) = self.spawn("static-generate", move || gateway.scan_static(scan, permit))
        {
            let mut state = self.data.static_jobs.lock().unwrap();
            if state.active.is_some_and(|(active, _)| active == id) {
                state.active = None;
            }
            return Err(error);
        }
        self.sync_activity();
        Ok(json!({"jobId": id.to_string()}))
    }

    fn scan_static(&self, scan: StaticScan, permit: JobPermit) {
        use std::time::{Duration, Instant};
        let cancel = permit.cancel_token();
        let id = permit.job_id();
        let job_id = id.to_string();
        let range = scan.request.range.extra_adv + 1;
        let mut columns = StaticColumns {
            species: scan.request.encounter.species,
            ..Default::default()
        };
        let prefilter = scan.prefilter();
        let mut scanned = 0;
        let mut last_progress = Instant::now();
        let mut failure = None;
        let mut overflow = false;
        self.emit(json!({"type": "static.progress", "jobId": job_id, "scanned": 0, "range": range, "matched": 0, "done": false}));
        while scanned < range && !cancel.is_cancelled() {
            let count = (range - scanned).min(CHUNK);
            let request = StaticRequest {
                range: ScanRange {
                    initial_adv: scan.request.range.initial_adv + scanned,
                    extra_adv: count - 1,
                    offset: scan.request.range.offset,
                },
                ..scan.request
            };
            let rows = match generator::generate_static_prefiltered(&request, prefilter, None) {
                Ok(rows) => rows,
                Err(error) => {
                    failure = Some(format!("定点查询失败：{error:?}"));
                    break;
                }
            };
            for row in rows {
                let steps = row.advances - scan.request.range.initial_adv + 1;
                if let Some(groups) = scan.group_mask(&row) {
                    if columns.len() == STATIC_LIMIT {
                        overflow = true;
                        scanned = steps;
                        break;
                    }
                    columns.push(row, groups);
                }
            }
            if overflow {
                break;
            }
            scanned += count;
            permit.set_progress(JobProgress {
                completed: scanned,
                total: Some(range),
            });
            if last_progress.elapsed() >= Duration::from_millis(75) {
                if let Some((_, progress)) = self
                    .data
                    .static_jobs
                    .lock()
                    .unwrap()
                    .active
                    .as_mut()
                    .filter(|(active, _)| *active == id)
                {
                    *progress = scanned;
                }
                self.emit(json!({"type": "static.progress", "jobId": job_id, "scanned": scanned, "range": range, "matched": columns.len(), "done": false}));
                last_progress = Instant::now();
            }
        }
        let matched = columns.len();
        let final_event = {
            let mut state = self.data.static_jobs.lock().unwrap();
            let current = state.active.is_some_and(|(active, _)| active == id);
            if current {
                state.active = None;
            }
            let mut event = json!({"type": "static.progress", "jobId": job_id, "scanned": scanned, "range": range, "matched": matched, "done": true});
            if cancel.is_cancelled() || !current {
                event["cancelled"] = json!(true);
            } else if overflow {
                let guidance = "请缩小范围或收紧筛选条件。";
                event["error"] = json!(format!(
                    "匹配结果超过 5,000,000 条，本次查询未保留结果。{guidance}"
                ));
                event["errorDetails"] = json!({"code": "STATIC_RESULT_CAP_EXCEEDED", "limit": STATIC_LIMIT, "guidance": guidance});
            } else if let Some(error) = failure {
                event["error"] = json!(error);
            } else {
                let table = StaticTable::new(columns).expect("定点表容量小于列式索引上限");
                self.data
                    .static_tables
                    .insert(TableSource::Manual(job_id.clone()), Arc::new(table));
                if let Some(old) = state.completed.replace(StaticCompleted {
                    id: job_id,
                    scanned,
                    profile: scan.profile.clone(),
                }) {
                    self.data.static_tables.remove(&TableSource::Manual(old.id));
                }
                state.sorted = None;
                event["appliedProfile"] = scan.profile;
            }
            event
        };
        drop(permit);
        self.emit(final_event);
        self.sync_activity();
    }

    pub(super) fn page_static(
        &self,
        request: PageRequest<StaticSort>,
    ) -> Result<Value, GatewayError> {
        let id = request
            .scope
            .job_id
            .ok_or_else(|| GatewayError::new("缺少定点作业编号"))?;
        let sort = request
            .sort
            .map(|sort| direction(sort.dir).map(|dir| (sort.key, dir)))
            .transpose()?;
        let prefix = check_prefix(request.find_prefix)?
            .unwrap_or_default()
            .to_ascii_uppercase();
        let (job, table) = {
            let state = self.data.static_jobs.lock().unwrap();
            let job = state.completed.as_ref().filter(|job| job.id == id).cloned();
            let table = self
                .data
                .static_tables
                .get(&TableSource::Manual(id.clone()));
            if job.is_none() || table.is_none() {
                let scanned = state
                    .active
                    .filter(|(active, _)| active.to_string() == id)
                    .map_or(0, |(_, n)| n);
                return Ok(
                    json!({"jobId": id, "offset": request.offset, "scanned": scanned, "total": 0, "rows": []}),
                );
            }
            (job.unwrap(), table.unwrap())
        };
        let descending = matches!(sort, Some((StaticSort::Adv, SortDirection::Descending)));
        let view = if let Some((key, dir)) = sort.filter(|(key, _)| *key != StaticSort::Adv) {
            let cached = self
                .data
                .static_jobs
                .lock()
                .unwrap()
                .sorted
                .as_ref()
                .filter(|(job, cached_key, cached_dir, _)| {
                    job == &id && *cached_key == key && *cached_dir == dir
                })
                .map(|(_, _, _, table)| table.clone());
            if let Some(cached) = cached {
                cached
            } else {
                // 对百万行排序时释放作业锁，允许新结果正常发布。
                let sorted = table.sorted(&[key.key(dir)]);
                let mut state = self.data.static_jobs.lock().unwrap();
                if state.completed.as_ref().is_some_and(|job| job.id == id) {
                    state.sorted = Some((id.clone(), key, dir, sorted.clone()));
                }
                sorted
            }
        } else {
            (*table).clone()
        };
        let limit = request
            .limit
            .min(PAGE_LIMIT)
            .min(view.len().saturating_sub(request.offset));
        let physical = |offset| {
            if descending {
                view.len() - 1 - offset
            } else {
                offset
            }
        };
        let rows: Vec<_> = (request.offset..request.offset.saturating_add(limit))
            .filter_map(|index| view.row(physical(index)))
            .map(|row| static_wire(&row))
            .collect();
        let index = (!prefix.is_empty())
            .then(|| {
                (0..view.len()).find(|&index| {
                    view.physical_index(physical(index))
                        .is_some_and(|index| view.columns().matches_prefix(index, &prefix))
                })
            })
            .flatten();
        Ok(with_index(
            json!({"jobId": id, "offset": request.offset, "scanned": job.scanned, "total": view.len(), "rows": rows, "appliedProfile": job.profile}),
            index,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;

    #[test]
    fn static_filters_use_common_predicate_and_report_all_groups() {
        let query = json!({"seed0":"1","seed1":"2","initialAdv":0,"extraAdv":0,"offset":0,"species":387,
            "lead":"none","filter":{},"groups":[{},{}]});
        let scan = StaticScan::new(decode(query.clone()).unwrap()).unwrap();
        let row = generator::generate_static(&scan.request, &[], None)
            .unwrap()
            .remove(0);
        assert_eq!(scan.group_mask(&row), Some(3));
        // SPEC-21：独立定点表使用 u32 位掩码，与自动定点的命中序号列表分别检查。
        let mut boundary = query.clone();
        boundary["groups"] = json!(vec![json!({}); 32]);
        let full = StaticScan::new(decode(boundary.clone()).unwrap()).unwrap();
        assert_eq!(full.group_mask(&row), Some(u32::MAX));
        boundary["groups"].as_array_mut().unwrap().push(json!({}));
        assert!(StaticScan::new(decode(boundary).unwrap()).is_err());
        let mut reject = query;
        reject["filter"]["ability"] = json!((row.ability + 1) % 3);
        assert_eq!(
            StaticScan::new(decode(reject).unwrap())
                .unwrap()
                .group_mask(&row),
            None
        );
        let mut columns = StaticColumns {
            species: row.species,
            ..Default::default()
        };
        columns.push(row.clone(), 3);
        let output = static_wire(&columns.row(0));
        assert_eq!(output["ec"], format!("{:08X}", row.ec));
        assert_eq!(output["nature"], NATURES[row.nature as usize]);
        assert_eq!(output["matchedGroups"], json!([0, 1]));
    }

    #[test]
    fn static_prefilter_matches_unfiltered_scan_row_for_row() {
        use bdsp_rng::{SeedPair64, Xorshift128};

        const SHINY_OPTIONS: [&str; 5] = ["any", "none", "star", "square", "either"];
        let mut rng = Xorshift128::new(SeedPair64(0xabcd_1234_5678_ef01, 0x10fe_dcba_9876_5432));
        let species_pool = [387u16, 483, 488, 493];

        for case in 0..32 {
            let seed0 = u64::from(rng.next_u32()) << 32 | u64::from(rng.next_u32());
            let seed1 = u64::from(rng.next_u32()) << 32 | u64::from(rng.next_u32());
            let species = species_pool[case % species_pool.len()];
            let initial_adv = u64::from(rng.next_u32() % 500);
            let extra_adv = [0u64, 15, 127, 511][case % 4];
            let offset = u64::from(rng.next_u32() % 32);

            let common_shiny = SHINY_OPTIONS[(rng.next_u32() % 5) as usize];
            let group_count = (rng.next_u32() % 5) as usize;
            let mut groups = Vec::with_capacity(group_count);
            for _ in 0..group_count {
                let mut g = json!({"shiny": SHINY_OPTIONS[(rng.next_u32() % 5) as usize]});
                if rng.next_u32() % 3 == 0 {
                    g["natures"] = json!([NATURES[(rng.next_u32() % 25) as usize]]);
                }
                if rng.next_u32() % 3 == 0 {
                    g["ability"] = json!(rng.next_u32() % 2);
                }
                groups.push(g);
            }

            let mut query = json!({
                "seed0": format!("{seed0:016X}"),
                "seed1": format!("{seed1:016X}"),
                "initialAdv": initial_adv,
                "extraAdv": extra_adv,
                "offset": offset,
                "species": species,
                "lead": match case % 3 {
                    0 => "none",
                    1 => "synchronize",
                    _ => "cuteCharm",
                },
                "syncNature": NATURES[case % 25],
                "leadGender": if case % 2 == 0 { "female" } else { "male" },
                "filter": {"shiny": common_shiny},
                "groups": groups,
            });

            // 每 4 组取一条真实 PID 做精确 PID 筛选，另测不存在的精确 PID。
            let base_scan = StaticScan::new(decode(query.clone()).unwrap()).unwrap();
            let all_rows = generator::generate_static(&base_scan.request, &[], None).unwrap();
            if case % 4 == 0 && !all_rows.is_empty() {
                let target_pid = all_rows[case % all_rows.len()].pid;
                query["pid"] = json!(format!("{target_pid:08X}"));
            } else if case % 4 == 1 {
                query["pid"] = json!("DEADBEEF");
            }

            let scan = StaticScan::new(decode(query).unwrap()).unwrap();
            let expected: Vec<_> = all_rows
                .into_iter()
                .filter_map(|row| scan.group_mask(&row).map(|mask| (row, mask)))
                .collect();
            let actual: Vec<_> =
                generator::generate_static_prefiltered(&scan.request, scan.prefilter(), None)
                    .unwrap()
                    .into_iter()
                    .filter_map(|row| scan.group_mask(&row).map(|mask| (row, mask)))
                    .collect();
            assert_eq!(actual, expected, "case={case}");
        }
    }

    #[test]
    #[ignore = "Release 手动定点 500 万帧仅闪光预筛前后对比基准"]
    fn bench_static_search_prefilter() {
        use std::{hint::black_box, time::Instant};

        let query = json!({
            "seed0": "123456789ABCDEF0",
            "seed1": "1111111122222222",
            "initialAdv": 0,
            "extraAdv": 4_999_999,
            "offset": 0,
            "species": 493,
            "lead": "none",
            "filter": {"shiny": "either"},
            "groups": []
        });
        let scan = StaticScan::new(decode(query).unwrap()).unwrap();
        let prefilter = scan.prefilter();
        let range = scan.request.range.extra_adv + 1;

        let run = |use_prefilter: bool| {
            let start = Instant::now();
            let mut matched = Vec::new();
            let mut scanned = 0u64;
            while scanned < range {
                let count = (range - scanned).min(CHUNK);
                let request = StaticRequest {
                    range: ScanRange {
                        initial_adv: scan.request.range.initial_adv + scanned,
                        extra_adv: count - 1,
                        offset: scan.request.range.offset,
                    },
                    ..scan.request
                };
                let rows = if use_prefilter {
                    generator::generate_static_prefiltered(&request, prefilter, None).unwrap()
                } else {
                    generator::generate_static(&request, &[], None).unwrap()
                };
                for row in rows {
                    if let Some(mask) = scan.group_mask(&row) {
                        matched.push((row.advances, row.pid, mask));
                    }
                }
                scanned += count;
            }
            (start.elapsed(), black_box(matched))
        };

        let (_, expected) = run(false);
        let (_, actual) = run(true);
        assert_eq!(actual, expected);

        let mut old_times = Vec::new();
        let mut new_times = Vec::new();
        for i in 0..3 {
            if i % 2 == 0 {
                let (t_old, r_old) = run(false);
                let (t_new, r_new) = run(true);
                assert_eq!(r_old.len(), expected.len());
                assert_eq!(r_new.len(), expected.len());
                old_times.push(t_old);
                new_times.push(t_new);
            } else {
                let (t_new, r_new) = run(true);
                let (t_old, r_old) = run(false);
                assert_eq!(r_old.len(), expected.len());
                assert_eq!(r_new.len(), expected.len());
                old_times.push(t_old);
                new_times.push(t_new);
            }
        }
        old_times.sort_unstable();
        new_times.sort_unstable();
        println!(
            "static_search_prefilter frames=5000000 hits={} n=3 old_median={:?} new_median={:?} speedup={:.2}x",
            expected.len(),
            old_times[1],
            new_times[1],
            old_times[1].as_secs_f64() / new_times[1].as_secs_f64()
        );
    }
}
