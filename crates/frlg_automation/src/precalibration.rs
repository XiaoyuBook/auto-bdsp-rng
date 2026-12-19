//! 命中后更新的预校准（原版 `automation/precalibration.py` 与 `easycon118.py` 的
//! `_apply_regular_precalibration_runtime_text`）。
//!
//! 开启后，生成工程时读出同一上下文（版本、机型、Seed 模式、启动方案、入口、流程类型）上次完整命中时的
//! Seed 累计修正索引，以及同一帧作用域（有效帧奇偶方案、神秘礼物状态）下的消耗帧修正，写进脚本；
//! 脚本在完整命中目标时输出 `PRECALIBRATION_UPDATE|…`，宿主在运行正常结束后把它存回记录。
//!
//! 记录文件与原版 frlg-auto-rng `c99cba4` 的 schema 2 相同：Seed 值按上下文共享，帧值按作用域分开存放
//! （FR-05）。schema 1 文件可读；其中的帧值作用域未知，只作为历史保留、不再自动沿用。首次写入时先把
//! schema 1 原件逐字节备份到不覆盖的 `*.schema1-*.bak`，再整体升级为 schema 2。

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::project::{Entry, PlanSummary, RunOptions};

pub const SCHEMA_VERSION: i64 = 2;
pub const LEGACY_SCHEMA_VERSION: i64 = 1;
pub const MARKER_PREFIX: &str = "PRECALIBRATION_UPDATE";
const RUNTIME_MARKER: &str = "# GUI_PRECALIBRATION_V1";
const SEED_FIELDS: [&str; 2] = ["seed_ns1", "seed_ns2"];
const FRAME_FIELDS: [&str; 4] = ["frame_ns1", "frame_ns2", "held_pre", "pickup_pre"];

/// 流程类型。普通运行只有定点与野生，御三家和孵蛋由各自流程使用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Static,
    Wild,
    Egg,
    Starter,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Static => "STATIC",
            Self::Wild => "WILD",
            Self::Egg => "EGG",
            Self::Starter => "STARTER",
        }
    }

    /// 原版 `normalize_kind` 接受的写法。
    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_uppercase().as_str() {
            "STATIC" | "定点" => Some(Self::Static),
            "WILD" | "野生" => Some(Self::Wild),
            "EGG" | "孵蛋" => Some(Self::Egg),
            "STARTER" | "御三家" => Some(Self::Starter),
            _ => None,
        }
    }
}

fn entry_str(entry: Entry) -> &'static str {
    match entry {
        Entry::Formal => "FORMAL",
        Entry::Timeline => "TIMELINE",
    }
}

/// 原版 `normalize_entry`。
fn parse_entry(text: &str) -> Option<Entry> {
    match text.trim().to_uppercase().as_str() {
        "FORMAL" | "正式" | "正式版" | "WAIT" => Some(Entry::Formal),
        "TIMELINE" | "时间轴" | "时间轴版" | "TV" => Some(Entry::Timeline),
        _ => None,
    }
}

/// 原版 `normalize_game`。
fn parse_game(text: &str) -> Option<&'static str> {
    let text = text.trim().to_lowercase();
    if ["fr", "火红", "firered", "fire red", "fire_red"].contains(&text.as_str())
        || text.starts_with("fr_")
    {
        Some("fr")
    } else if ["lg", "叶绿", "leafgreen", "leaf green", "leaf_green"].contains(&text.as_str())
        || text.starts_with("lg_")
    {
        Some("lg")
    } else {
        None
    }
}

/// 帧值的作用域：有效帧奇偶方案与神秘礼物状态（原版 `PrecalibrationFrameScope`）。
/// 两种方案的帧修正含义不同，只能在相同作用域内沿用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameScope {
    pub effective_parity_scheme: u8,
    pub mystery_gift_enabled: bool,
}

impl FrameScope {
    /// 普通运行的作用域（原版 `resolve_frame_parity`，非孵蛋）。神秘礼物开启时只能用方案 1。
    pub fn for_run(options: &RunOptions) -> Result<Self, String> {
        let requested = match options.frame_parity_scheme {
            n @ (0 | 1) => n as u8,
            _ => return Err("帧奇偶方案必须是整数 0 或 1".into()),
        };
        if options.mystery_gift_enabled && requested != 1 {
            return Err("当前存档开启神秘礼物，生成计划的有效帧奇偶必须为方案 1".into());
        }
        Ok(Self {
            effective_parity_scheme: requested,
            mystery_gift_enabled: options.mystery_gift_enabled,
        })
    }

    /// 原版 `frame_scope_key`。
    pub fn key(&self) -> String {
        format!(
            "parity={};gift={}",
            self.effective_parity_scheme,
            u8::from(self.mystery_gift_enabled)
        )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "effective_parity_scheme": self.effective_parity_scheme,
            "mystery_gift_enabled": self.mystery_gift_enabled,
        })
    }
}

/// 预校准值只能在完全相同的上下文间沿用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    /// `fr` 或 `lg`。
    pub game: &'static str,
    pub nx_model: u8,
    pub seed_mode: u8,
    pub entry: Entry,
    pub kind: Kind,
    pub seed_startup_scheme: u8,
}

impl Context {
    /// 普通 2.0 运行的上下文（原版 `_plan_precalibration_context`）。
    pub fn for_run(plan: &PlanSummary, options: &RunOptions, entry: Entry) -> Result<Self, String> {
        let game = parse_game(&plan.game)
            .ok_or_else(|| format!("预校准上下文的游戏无效: {:?}", plan.game))?;
        let nx_model = match options.nx_model {
            Some(n @ (1 | 2)) => n as u8,
            Some(_) => return Err("预校准上下文的NX机型必须是1或2".into()),
            None if plan.game.ends_with("nx2") => 2,
            None => 1,
        };
        let seed_startup_scheme = match options.seed_startup_scheme {
            n @ (0 | 1) => n as u8,
            _ => return Err("预校准上下文的Seed启动方案必须是0或1".into()),
        };
        Ok(Self {
            game,
            nx_model,
            seed_mode: if options.japanese_starter {
                10
            } else {
                plan.seed_mode
            },
            entry,
            kind: if plan.is_wild() {
                Kind::Wild
            } else {
                Kind::Static
            },
            seed_startup_scheme,
        })
    }

    /// 原版 `normalize_context`：记录中的上下文对象。缺 `seed_startup_scheme` 视为 0。
    fn from_json(value: &Value) -> Result<Self, String> {
        let map = value.as_object().ok_or("预校准上下文必须是对象")?;
        let field = |key: &str| {
            map.get(key)
                .ok_or_else(|| format!("预校准上下文缺少字段: {key}"))
        };
        let text = |key: &str| -> Result<String, String> {
            Ok(match field(key)? {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        };
        let int = |value: &Value| -> Option<i64> {
            match value {
                Value::Number(n) => n.as_i64(),
                Value::Bool(b) => Some(i64::from(*b)),
                Value::String(s) => s.trim().parse().ok(),
                _ => None,
            }
        };
        let game = parse_game(&text("game")?).ok_or("预校准上下文的游戏无效")?;
        let nx_model = int(field("nx_model")?)
            .filter(|n| matches!(n, 1 | 2))
            .ok_or("预校准上下文的NX机型必须是1或2")?;
        let seed_mode = int(field("seed_mode")?)
            .filter(|n| (0..=10).contains(n))
            .ok_or("预校准上下文的Seed模式必须在0-10之间")?;
        let startup = match map.get("seed_startup_scheme") {
            None => 0,
            Some(value) => int(value)
                .filter(|n| matches!(n, 0 | 1))
                .ok_or("预校准上下文的Seed启动方案必须是0或1")?,
        };
        Ok(Self {
            game,
            nx_model: nx_model as u8,
            seed_mode: seed_mode as u8,
            entry: parse_entry(&text("entry")?).ok_or("预校准上下文的脚本入口无效")?,
            kind: Kind::parse(&text("kind")?).ok_or("预校准上下文的流程类型无效")?,
            seed_startup_scheme: startup as u8,
        })
    }

    /// 正式版的普通定点流程有目标专属的准备步骤，帧修正不能跨目标沿用，只记 Seed。
    pub fn frame_enabled(&self) -> bool {
        self.entry == Entry::Timeline || matches!(self.kind, Kind::Wild | Kind::Egg | Kind::Starter)
    }

    fn to_json(&self) -> Value {
        json!({
            "game": self.game,
            "nx_model": self.nx_model,
            "seed_mode": self.seed_mode,
            "entry": entry_str(self.entry),
            "kind": self.kind.as_str(),
            "seed_startup_scheme": self.seed_startup_scheme,
        })
    }

    /// 原版记录键：上下文按键名排序的紧凑 JSON 的 SHA-256。
    pub fn key(&self) -> String {
        sha_hex(&format!(
            r#"{{"entry":"{}","game":"{}","kind":"{}","nx_model":{},"seed_mode":{},"seed_startup_scheme":{}}}"#,
            entry_str(self.entry),
            self.game,
            self.kind.as_str(),
            self.nx_model,
            self.seed_mode,
            self.seed_startup_scheme
        ))
    }

    /// 启动方案分开记录之前的键，只对方案 0 有效。
    fn legacy_key(&self) -> String {
        sha_hex(&format!(
            r#"{{"entry":"{}","game":"{}","kind":"{}","nx_model":{},"seed_mode":{}}}"#,
            entry_str(self.entry),
            self.game,
            self.kind.as_str(),
            self.nx_model,
            self.seed_mode
        ))
    }

    fn seed_field(&self) -> &'static str {
        if self.nx_model == 1 {
            "seed_ns1"
        } else {
            "seed_ns2"
        }
    }

    fn frame_field(&self) -> &'static str {
        if self.nx_model == 1 {
            "frame_ns1"
        } else {
            "frame_ns2"
        }
    }
}

fn sha_hex(text: &str) -> String {
    crate::sha256_hex(text)
}

fn check_value(name: &str, value: i64) -> Result<(), String> {
    let limit = if name.starts_with("seed_") {
        10_000
    } else {
        1_000_000
    };
    if (-limit..=limit).contains(&value) {
        Ok(())
    } else {
        Err(format!("预校准值{name}超出允许范围"))
    }
}

/// 解析一个可为空的整数值（原版只接受真正的整数，布尔值不算）。
fn optional_int(name: &str, value: Option<&Value>) -> Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) if n.is_i64() => {
            let value = n.as_i64().expect("已检查");
            check_value(name, value)?;
            Ok(Some(value))
        }
        Some(_) => Err(format!("预校准值{name}必须是整数")),
    }
}

/// 按作用域取出的、可直接用于本次运行的值。帧值只来自当前作用域。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub seed_ns1: Option<i64>,
    pub seed_ns2: Option<i64>,
    pub frame_ns1: Option<i64>,
    pub frame_ns2: Option<i64>,
    pub held_pre: Option<i64>,
    pub pickup_pre: Option<i64>,
    pub updated_at: Option<String>,
}

impl Record {
    fn get(&self, name: &str) -> Option<i64> {
        match name {
            "seed_ns1" => self.seed_ns1,
            "seed_ns2" => self.seed_ns2,
            "frame_ns1" => self.frame_ns1,
            "frame_ns2" => self.frame_ns2,
            "held_pre" => self.held_pre,
            "pickup_pre" => self.pickup_pre,
            _ => None,
        }
    }

    fn set(&mut self, name: &str, value: Option<i64>) {
        let slot = match name {
            "seed_ns1" => &mut self.seed_ns1,
            "seed_ns2" => &mut self.seed_ns2,
            "frame_ns1" => &mut self.frame_ns1,
            "frame_ns2" => &mut self.frame_ns2,
            "held_pre" => &mut self.held_pre,
            _ => &mut self.pickup_pre,
        };
        *slot = value;
    }
}

/// 文件中的一条记录（schema 2 形式）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stored {
    context: Context,
    seeds: BTreeMap<&'static str, Option<i64>>,
    /// 作用域键 → 帧字段 → 值。
    frames: BTreeMap<String, BTreeMap<String, Option<i64>>>,
    /// schema 1 留下的、作用域未知的帧值。只保留，不沿用。
    legacy_frames: BTreeMap<String, Option<i64>>,
    updated_at: Option<String>,
}

impl Stored {
    fn empty(context: &Context) -> Self {
        Self {
            context: context.clone(),
            seeds: SEED_FIELDS.iter().map(|name| (*name, None)).collect(),
            frames: BTreeMap::new(),
            legacy_frames: BTreeMap::new(),
            updated_at: None,
        }
    }

    /// 原版 `_normalize_storage_record` 加 `_validate_storage_record`。
    fn parse(value: &Value, schema: i64) -> Result<Self, String> {
        let map = value.as_object().ok_or("预校准记录不是对象，原文件保留")?;
        let context = Context::from_json(map.get("context").unwrap_or(&Value::Null))?;
        let mut stored = Self::empty(&context);
        for name in SEED_FIELDS {
            stored
                .seeds
                .insert(name, optional_int(name, map.get(name))?);
        }
        let frame_values =
            |values: &Map<String, Value>| -> Result<BTreeMap<String, Option<i64>>, String> {
                values
                    .iter()
                    .map(|(name, value)| {
                        if !FRAME_FIELDS.contains(&name.as_str()) {
                            return Err(format!("预校准帧作用域包含未知字段{name}"));
                        }
                        Ok((name.clone(), optional_int(name, Some(value))?))
                    })
                    .collect()
            };
        if schema == LEGACY_SCHEMA_VERSION {
            for name in FRAME_FIELDS {
                if let Some(value) = map.get(name) {
                    stored
                        .legacy_frames
                        .insert(name.to_owned(), optional_int(name, Some(value))?);
                }
            }
        } else {
            let empty = Map::new();
            let frames = match map.get("frames") {
                None => &empty,
                Some(Value::Object(frames)) => frames,
                Some(_) => return Err("预校准记录帧作用域格式无效，原文件保留".into()),
            };
            for (scope, values) in frames {
                let values = values.as_object().ok_or("预校准帧作用域记录格式无效")?;
                stored.frames.insert(scope.clone(), frame_values(values)?);
            }
            match map.get("legacy_frames") {
                None => {}
                Some(Value::Object(values)) => stored.legacy_frames = frame_values(values)?,
                Some(_) => return Err("预校准记录帧作用域格式无效，原文件保留".into()),
            }
        }
        match map.get("updated_at") {
            None => {}
            Some(Value::String(at)) => stored.updated_at = Some(at.clone()),
            Some(_) => return Err("预校准记录更新时间格式无效".into()),
        }
        Ok(stored)
    }

    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("context".into(), self.context.to_json());
        for (name, value) in &self.seeds {
            map.insert((*name).into(), value.map_or(Value::Null, Value::from));
        }
        let values = |values: &BTreeMap<String, Option<i64>>| -> Value {
            Value::Object(
                values
                    .iter()
                    .map(|(name, value)| (name.clone(), value.map_or(Value::Null, Value::from)))
                    .collect(),
            )
        };
        map.insert(
            "frames".into(),
            Value::Object(
                self.frames
                    .iter()
                    .map(|(scope, entries)| (scope.clone(), values(entries)))
                    .collect(),
            ),
        );
        map.insert("legacy_frames".into(), values(&self.legacy_frames));
        if let Some(at) = &self.updated_at {
            map.insert("updated_at".into(), Value::String(at.clone()));
        }
        Value::Object(map)
    }

    /// 本次运行可用的值：Seed 按上下文，帧值只取 `scope` 下的。
    fn view(&self, scope: Option<&FrameScope>) -> Record {
        let mut record = Record {
            updated_at: self.updated_at.clone(),
            ..Record::default()
        };
        for (name, value) in &self.seeds {
            record.set(name, *value);
        }
        if let Some(values) = scope.and_then(|scope| self.frames.get(&scope.key())) {
            for (name, value) in values {
                if value.is_some() {
                    record.set(name, *value);
                }
            }
        }
        record
    }
}

/// 原件的 schema、按键解析的记录、原件对象（写回时保留未触及的内容）。
type Loaded = (Option<i64>, BTreeMap<String, Stored>, Map<String, Value>);

/// 把记录的已知字段写到原记录对象上，保留其中的扩展字段（FR-22）。
/// schema 1 原件的帧字段已转进 `legacy_frames`，旧位置的同名字段去掉。
fn merge_record(original: Option<&Value>, stored: &Stored, schema: Option<i64>) -> Value {
    let mut merged = original
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if schema == Some(LEGACY_SCHEMA_VERSION) {
        for name in FRAME_FIELDS {
            merged.remove(name);
        }
    }
    if let Value::Object(known) = stored.to_json() {
        merged.extend(known);
    }
    Value::Object(merged)
}

/// 记录文件。读写都不会覆盖无法解析的原文件。
#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 读取全部记录并逐条校验（原版 `load_store`）。返回原件的 schema、按键的记录与原件对象。
    ///
    /// 重复字段在原始字节上拒绝（与设置共用检查，FR-22）：原版 Python 取最后一项，
    /// 后面的校验看不到被覆盖的值，这里不猜哪一项有效，整份文件保留不动。
    fn load(&self) -> Result<Loaded, String> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((None, BTreeMap::new(), Map::new()));
            }
            Err(error) => return Err(format!("预校准记录读取失败，原文件保留: {error}")),
        };
        // 记事本另存的 UTF-8 带 BOM，JSON 解析前去掉。
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        crate::json::reject_duplicate_keys(bytes)
            .map_err(|error| format!("预校准记录读取失败，原文件保留: {error}"))?;
        let payload: Value = serde_json::from_slice(bytes)
            .map_err(|error| format!("预校准记录读取失败，原文件保留: {error}"))?;
        let schema = payload
            .get("schema")
            .and_then(Value::as_i64)
            .filter(|schema| [LEGACY_SCHEMA_VERSION, SCHEMA_VERSION].contains(schema))
            .ok_or("预校准记录格式或版本不支持，原文件保留")?;
        let records = payload
            .get("records")
            .and_then(Value::as_object)
            .ok_or("预校准记录缺少records对象，原文件保留")?;
        let mut parsed = BTreeMap::new();
        for (key, record) in records {
            let stored = Stored::parse(record, schema)
                .map_err(|error| format!("预校准记录格式无效，原文件保留: {error}"))?;
            parsed.insert(key.clone(), stored);
        }
        let Value::Object(raw) = payload else {
            unreachable!("已读出 schema 与 records")
        };
        Ok((Some(schema), parsed, raw))
    }

    fn find<'a>(
        records: &'a BTreeMap<String, Stored>,
        context: &Context,
    ) -> Option<(String, &'a Stored)> {
        let key = context.key();
        if let Some(stored) = records.get(&key) {
            return Some((key, stored));
        }
        // 启动方案分开记录之前的旧键只能当作方案 0 读取。
        (context.seed_startup_scheme == 0)
            .then(|| context.legacy_key())
            .and_then(|key| records.get(&key).map(|stored| (key, stored)))
    }

    /// 读取上下文对应的记录，帧值只取 `scope` 下的（原版 `read_record`）。
    pub fn read(&self, context: &Context, scope: &FrameScope) -> Result<Option<Record>, String> {
        let (_, records, _) = self.load()?;
        match Self::find(&records, context) {
            None => Ok(None),
            Some((_, stored)) if stored.context == *context => Ok(Some(stored.view(Some(scope)))),
            Some(_) => Err("预校准记录与当前上下文不一致".into()),
        }
    }

    /// 合并 Seed 值和一个明确作用域下的帧值，原子写回（原版 `update_record`）。
    /// 写帧值必须给出作用域；schema 1 原件先逐字节备份再升级。
    pub fn update(
        &self,
        context: &Context,
        scope: Option<&FrameScope>,
        updates: &[(&str, i64)],
    ) -> Result<Record, String> {
        for (name, value) in updates {
            if !SEED_FIELDS.contains(name) && !FRAME_FIELDS.contains(name) {
                return Err(format!("预校准更新包含未知字段: {name}"));
            }
            check_value(name, *value)?;
        }
        let has_frames = updates.iter().any(|(name, _)| FRAME_FIELDS.contains(name));
        if has_frames && scope.is_none() {
            return Err("写入预校准帧值必须明确提供奇偶/礼物作用域".into());
        }
        let (schema, mut records, mut raw) = self.load()?;
        let key = context.key();
        let found = Self::find(&records, context).map(|(key, stored)| (key, stored.clone()));
        let found_key = found.as_ref().map(|(old, _)| old.clone());
        let mut stored = match found {
            Some((_, stored)) if stored.context != *context => {
                return Err("预校准记录与当前上下文不一致".into());
            }
            Some((old_key, stored)) => {
                if old_key != key {
                    records.remove(&old_key);
                }
                stored
            }
            None => Stored::empty(context),
        };
        for (name, value) in updates {
            if let Some(seed) = SEED_FIELDS.iter().find(|seed| *seed == name) {
                stored.seeds.insert(seed, Some(*value));
            } else if let Some(scope) = scope {
                stored
                    .frames
                    .entry(scope.key())
                    .or_default()
                    .insert((*name).to_owned(), Some(*value));
            }
        }
        stored.updated_at = Some(utc_now_iso());
        let view = stored.view(scope);
        if schema == Some(LEGACY_SCHEMA_VERSION) {
            backup_legacy(&self.path)
                .map_err(|error| format!("预校准旧记录备份失败，原文件保留: {error}"))?;
        }
        // 只改本上下文的那条记录；其他记录与顶层扩展字段原样保留。schema 1 升级时逐条转换。
        let mut out = match raw.remove("records") {
            Some(Value::Object(records)) => records,
            _ => Map::new(),
        };
        if schema == Some(LEGACY_SCHEMA_VERSION) {
            for (other, record) in &records {
                let merged = merge_record(out.get(other), record, schema);
                out.insert(other.clone(), merged);
            }
        }
        let original = found_key
            .as_ref()
            .and_then(|old| out.remove(old))
            .or_else(|| out.remove(&key));
        out.insert(key, merge_record(original.as_ref(), &stored, schema));
        raw.insert("schema".into(), Value::from(SCHEMA_VERSION));
        raw.insert("records".into(), Value::Object(out));
        let payload = Value::Object(raw);
        let mut text = serde_json::to_string_pretty(&payload).expect("JSON 可序列化");
        text.push('\n');
        // 只给了文件名时父目录为空串，不必创建。
        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|error| format!("预校准记录写入失败: {error}"))?;
        }
        ecs_assets::atomic_write_bytes(&self.path, text.as_bytes())
            .map_err(|error| format!("预校准记录写入失败: {error}"))?;
        Ok(view)
    }

    /// 从一次运行的输出中取完整命中标记并保存。没有标记返回 `Ok(None)`。
    /// `scope` 是生成时写进脚本的帧作用域；V=2 标记的作用域必须与之相同（原版 `update_from_manifest`）。
    /// `target_shiny` 是生成时冻结的目标出闪保存目标；为 `None` 时拒绝目标出闪证据，
    /// 有值时证据的目标与帧开关都必须与本次生成一致。
    pub fn update_from_output(
        &self,
        context: &Context,
        scope: &FrameScope,
        target_shiny: Option<u16>,
        output: &str,
    ) -> Result<Option<Record>, String> {
        if !output.contains(MARKER_PREFIX) {
            return Ok(None);
        }
        let marker = parse_marker(output).ok_or("预校准成功标记不完整或格式无效，未更新记录")?;
        if let Some(evidence) = marker.evidence
            && (target_shiny != Some(evidence.target_dex)
                || marker.frame_enabled != i64::from(context.frame_enabled()))
        {
            return Err("目标出闪预校准标记与本次配置目标或保存范围不一致，未更新记录".into());
        }
        // FR-39：普通 V=2 命中也须与生成时的帧开关一致；否则帧修正会写进不该保存帧值的上下文。
        if marker.version == SCHEMA_VERSION
            && marker.frame_enabled != i64::from(context.frame_enabled())
        {
            return Err("预校准成功标记的帧开关与本次生成上下文不一致，未更新记录".into());
        }
        if marker.scope.is_some_and(|marked| marked != *scope) {
            return Err("预校准成功标记的帧作用域与生成清单不一致，未更新记录".into());
        }
        let updates = marker
            .updates(context)
            .ok_or("预校准成功标记与本次生成上下文不一致，未更新记录")?;
        let pairs: Vec<(&str, i64)> = updates.iter().map(|(k, v)| (*k, *v)).collect();
        self.update(context, marker.scope.as_ref(), &pairs)
            .map(Some)
    }
}

/// 把 schema 1 原件逐字节复制到不覆盖已有文件的唯一备份名。
fn backup_legacy(path: &Path) -> io::Result<PathBuf> {
    use std::io::Write;
    let bytes = fs::read(path)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0u32.. {
        let backup = path.with_file_name(format!(
            "{name}.schema1-{stamp:x}{:04x}{attempt:x}.bak",
            std::process::id() & 0xFFFF
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(mut file) => {
                file.write_all(&bytes)?;
                file.sync_all()?;
                return Ok(backup);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!("序号不会耗尽")
}

/// 与 Python `datetime.now(timezone.utc).isoformat()` 相同的格式。
fn utc_now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // 由 1970-01-01 起的天数换算公历日期（Howard Hinnant 的 civil_from_days）。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}+00:00",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        now.subsec_micros()
    )
}

/// 脚本输出的完整命中标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    version: i64,
    game: String,
    nx: i64,
    mode: i64,
    startup: i64,
    entry: String,
    kind: String,
    seed_index: i64,
    frame_pre: Option<i64>,
    frame_enabled: i64,
    held_pre: Option<i64>,
    pickup_pre: Option<i64>,
    /// V=2 标记携带的帧作用域。
    scope: Option<FrameScope>,
    /// 目标出闪证据（原版 c99cba4 `EVIDENCE=TARGET_SHINY`，FR-20）。
    evidence: Option<TargetShiny>,
}

/// 确认配置目标出闪后提前结束时，脚本输出的证据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetShiny {
    /// 生成时冻结的配置目标图鉴编号。
    pub target_dex: u16,
    /// 出闪所在轮次，大于 0（第 0 轮是固定延迟检测）。
    pub round: i64,
    /// 0 = 战斗中判闪后停止，1 = 能力页判闪后停止。
    pub stage: u8,
}

/// 解析输出中第一个完整标记（原版 `parse_marker`）。V=1 与 V=2 都接受；
/// V=2 必须带 `PARITY`、`GIFT`。带 `EVIDENCE` 时必须是 V=2 的野生／定点目标出闪证据，
/// 并带合法的 `TARGET_DEX`、`ROUND`、`SHINY_STAGE` 与 `SHINY_END=1`（原版 c99cba4）。
pub fn parse_marker(text: &str) -> Option<Marker> {
    let start = text.find(MARKER_PREFIX)?;
    let line = text[start..].lines().next()?;
    let mut parts = line.split('|');
    if parts.next()? != MARKER_PREFIX {
        return None;
    }
    let mut fields = Map::new();
    for part in parts {
        let (key, value) = part.split_once('=')?;
        if key.is_empty() || fields.contains_key(key) {
            return None;
        }
        let int_field = matches!(
            key,
            "V" | "NX"
                | "MODE"
                | "STARTUP"
                | "SEED_INDEX"
                | "FRAME_PRE"
                | "FRAME_ENABLED"
                | "HELD_PRE"
                | "PICKUP_PRE"
                | "PARITY"
                | "GIFT"
                | "TARGET_DEX"
                | "ROUND"
                | "SHINY_STAGE"
                | "SHINY_END"
        );
        let value = if int_field {
            Value::from(python_int(value)?)
        } else {
            Value::from(value.trim())
        };
        fields.insert(key.to_owned(), value);
    }
    let int = |key: &str| fields.get(key).and_then(Value::as_i64);
    let text = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_owned);
    let version = int("V").filter(|v| [LEGACY_SCHEMA_VERSION, SCHEMA_VERSION].contains(v))?;
    let evidence = match fields.get("EVIDENCE") {
        None => None,
        Some(value)
            if value.as_str() == Some("TARGET_SHINY")
                && version == SCHEMA_VERSION
                && int("SHINY_END") == Some(1)
                && matches!(text("KIND").as_deref(), Some("WILD" | "STATIC")) =>
        {
            Some(TargetShiny {
                target_dex: int("TARGET_DEX")
                    .filter(|n| (1..=386).contains(n))
                    .and_then(|n| u16::try_from(n).ok())?,
                round: int("ROUND").filter(|n| *n > 0)?,
                stage: int("SHINY_STAGE")
                    .filter(|n| matches!(n, 0 | 1))
                    .and_then(|n| u8::try_from(n).ok())?,
            })
        }
        Some(_) => return None,
    };
    if fields.contains_key("EVIDENCE") && evidence.is_none() {
        return None;
    }
    let scope = if version == SCHEMA_VERSION {
        Some(FrameScope {
            effective_parity_scheme: int("PARITY").filter(|n| matches!(n, 0 | 1))? as u8,
            mystery_gift_enabled: int("GIFT").filter(|n| matches!(n, 0 | 1))? == 1,
        })
    } else {
        None
    };
    let marker = Marker {
        version,
        game: text("GAME")?,
        nx: int("NX").filter(|n| matches!(n, 1 | 2))?,
        mode: int("MODE").filter(|n| (0..=10).contains(n))?,
        startup: int("STARTUP").unwrap_or(0),
        entry: text("ENTRY")?,
        kind: text("KIND")?,
        seed_index: int("SEED_INDEX")?,
        frame_pre: int("FRAME_PRE"),
        frame_enabled: int("FRAME_ENABLED").filter(|n| matches!(n, 0 | 1))?,
        held_pre: int("HELD_PRE"),
        pickup_pre: int("PICKUP_PRE"),
        scope,
        evidence,
    };
    if !matches!(marker.startup, 0 | 1) {
        return None;
    }
    if marker.kind == "EGG" {
        marker.held_pre?;
        marker.pickup_pre?;
    } else {
        marker.frame_pre?;
    }
    Some(marker)
}

/// Python `int()` 对十进制文本的解析：允许首尾空白、正负号和数字间的下划线。
fn python_int(text: &str) -> Option<i64> {
    frlg_rng::data::python_int(text, 10).and_then(|n| i64::try_from(n).ok())
}

impl Marker {
    /// 与上下文完全一致时返回要保存的字段（原版 `marker_updates`）。
    /// V=1 标记没有帧作用域，只保存 Seed。
    pub fn updates(&self, context: &Context) -> Option<Vec<(&'static str, i64)>> {
        if parse_game(&self.game) != Some(context.game)
            || self.nx != i64::from(context.nx_model)
            || self.mode != i64::from(context.seed_mode)
            || self.startup != i64::from(context.seed_startup_scheme)
            || parse_entry(&self.entry) != Some(context.entry)
            || Kind::parse(&self.kind) != Some(context.kind)
        {
            return None;
        }
        check_value(context.seed_field(), self.seed_index).ok()?;
        let mut updates = vec![(context.seed_field(), self.seed_index)];
        if context.kind == Kind::Egg {
            let (held, pickup) = (self.held_pre?, self.pickup_pre?);
            check_value("held_pre", held).ok()?;
            check_value("pickup_pre", pickup).ok()?;
            if self.version == SCHEMA_VERSION {
                updates.extend([("held_pre", held), ("pickup_pre", pickup)]);
            }
            return Some(updates);
        }
        let frame = self.frame_pre?;
        check_value(context.frame_field(), frame).ok()?;
        if self.version == SCHEMA_VERSION && self.frame_enabled == 1 {
            updates.push((context.frame_field(), frame));
        }
        Some(updates)
    }
}

fn function_block(text: &str, signature: &str) -> Result<(usize, usize), String> {
    if text.matches(signature).count() != 1 {
        return Err(format!("2.0 模板缺少唯一函数: {signature}"));
    }
    let start = text.find(signature).expect("已计数");
    let end_marker = "\nENDFUNC";
    let end = text[start..]
        .find(end_marker)
        .map(|i| start + i + end_marker.len())
        .ok_or_else(|| format!("2.0 模板缺少唯一函数: {signature}"))?;
    Ok((start, end))
}

fn insert_in_function(
    text: &str,
    signature: &str,
    anchor: &str,
    insert_before: &str,
    error: &str,
) -> Result<String, String> {
    let (start, end) = function_block(text, signature)?;
    let block = &text[start..end];
    if block.matches(anchor).count() != 1 {
        return Err(error.into());
    }
    let block = block.replacen(anchor, &format!("{insert_before}{anchor}"), 1);
    Ok(format!("{}{}{}", &text[..start], block, &text[end..]))
}

/// 原版 c99cba4 `_precalibration_marker_head`：V=2，带帧作用域，到 `SEED_INDEX=` 为止。
fn marker_head(context: &Context, scope: &FrameScope) -> String {
    format!(
        "{MARKER_PREFIX}|V={SCHEMA_VERSION}|GAME={}|NX={}|MODE={}|STARTUP={}|ENTRY={}|KIND={}|PARITY={}|GIFT={}|SEED_INDEX=",
        context.game.to_uppercase(),
        context.nx_model,
        context.seed_mode,
        context.seed_startup_scheme,
        entry_str(context.entry),
        context.kind.as_str(),
        scope.effective_parity_scheme,
        u8::from(scope.mystery_gift_enabled),
    )
}

/// 目标出闪也保存本轮预校准的条件（原版 c99cba4 `target_shiny_success.enabled`）：
/// 已开启更新预校准、野生或定点目标、未开道具乱数模式。原版另要求没有 SID/PID 身份验证，0.0.3 没有该功能。
pub fn target_shiny_enabled(context: &Context, item_rng_mode: bool) -> bool {
    matches!(context.kind, Kind::Wild | Kind::Static) && !item_rng_mode
}

/// 能力页确认目标出闪时在 `处理能力页出闪` 末尾调用的语句。
pub const TARGET_SHINY_SUMMARY_CALL: &str = "$预校准目标出闪写回结果 = 记录目标出闪预校准(1)";

/// 确认配置目标出闪后提前结束时也输出本轮实际使用的修正（FR-20）。须在 [`apply_runtime_text`] 之后调用。
///
/// 证据格式、条件与原版 c99cba4 `_apply_regular_precalibration_runtime_text` 相同：
/// `V=2|EVIDENCE=TARGET_SHINY|…|TARGET_DEX|ROUND|SHINY_STAGE|SHINY_END=1`，只在第 1 轮起、
/// 未开道具乱数模式、本轮出闪图鉴等于冻结的配置目标时输出。
/// 位置不同：c99cba4 的轮次起点与能力页停止锚点在 0.0.3 中不存在，战斗停止处用 c99cba4 的锚点
/// （0.0.3 中唯一），能力页改在归档版 8bf1096 的 `处理能力页出闪` 末尾调用 [`TARGET_SHINY_SUMMARY_CALL`]。
/// 0.0.3 的 17 号库没有 `读取获取结果识图失败`，这项检查省略；仍检查获取结果的图鉴编号。
pub fn apply_target_shiny_text(
    text: &str,
    context: &Context,
    scope: &FrameScope,
    species_id: u16,
) -> Result<String, String> {
    if !text.contains(RUNTIME_MARKER) {
        return Err("目标出闪预校准须在预校准运行时覆盖之后注入".into());
    }
    if !(1..=386).contains(&species_id) {
        return Err(format!("目标出闪预校准的图鉴编号无效: {species_id}"));
    }
    let battle_stop = "        IF $本轮流程结果 == -1\n            PRINT \"\"\n            PRINT 目标获取流程结束，停止脚本";
    if text.matches(battle_stop).count() != 1 {
        return Err("2.0 目标出闪预校准缺少唯一的当轮停止分支".into());
    }
    if text.contains("\nFUNC 记录目标出闪预校准(") {
        return Err("生成脚本已经包含目标出闪预校准，拒绝重复注入".into());
    }
    let text = text.replacen(
        battle_stop,
        &battle_stop.replacen(
            "            PRINT \"\"",
            "            $预校准目标出闪写回结果 = 记录目标出闪预校准(0)\n            PRINT \"\"",
            1,
        ),
        1,
    );
    let head = marker_head(context, scope).replacen("|V=2|", "|V=2|EVIDENCE=TARGET_SHINY|", 1);
    let frame = u8::from(context.frame_enabled());
    Ok(format!(
        "{}\n
# GUI_TARGET_SHINY_PRECALIBRATION_V1
FUNC 记录目标出闪预校准($来源: INT): INT
    IF $更新预校准 != 1 or $道具乱数模式 != 0 or $循环计数 <= 0
        RETURN 0
    ENDIF
    IF $来源 == 0
        IF 读取最近出闪检测结果() != 1 or 读取最近出闪检测图鉴编号() != {species_id}
            RETURN 0
        ENDIF
    ELIF $来源 == 1
        IF $本轮物种命中 != 1 or $目标全国图鉴编号 != {species_id}
            RETURN 0
        ENDIF
    ELSE
        RETURN 0
    ENDIF
    IF 读取获取结果图鉴编号() > 0 and 读取获取结果图鉴编号() != {species_id}
        RETURN 0
    ENDIF
    PRINT \"{head}\" & $Seed累计修正索引 & \"|FRAME_PRE=\" & $消耗帧实际执行修正量 & \"|FRAME_ENABLED={frame}|TARGET_DEX={species_id}|ROUND=\" & $循环计数 & \"|SHINY_STAGE=\" & $来源 & \"|SHINY_END=1\"
    PRINT 已确认配置目标出闪，记录本轮实际使用的预校准修正
    RETURN 1
ENDFUNC
",
        text.trim_end()
    ))
}

/// 把预校准写进已配置的入口脚本（原版 `_apply_regular_precalibration_runtime_text`，开启时调用）。
pub fn apply_runtime_text(
    text: &str,
    context: &Context,
    scope: &FrameScope,
    loaded: Option<&Record>,
) -> Result<String, String> {
    let mut text = text.to_owned();
    let seed = loaded.and_then(|r| r.get(context.seed_field()));
    let seeds = [
        (
            "Seed预校准索引_NS1",
            (context.nx_model == 1).then_some(seed).flatten(),
        ),
        (
            "Seed预校准索引_NS2",
            (context.nx_model == 2).then_some(seed).flatten(),
        ),
    ];
    for (name, value) in seeds {
        let Some(value) = value else { continue };
        let pattern = Regex::new(&format!(r"(?m)^\${}\s*=\s*[^\r\n]*$", regex::escape(name)))
            .expect("正则有效");
        let count = pattern.find_iter(&text).count();
        if count != 1 {
            return Err(format!(
                "2.0 模板字段 ${name} 应出现 1 次，实际为 {count} 次"
            ));
        }
        text = pattern
            .replace(&text, regex::NoExpand(&format!("${name} = {value}")))
            .into_owned();
    }
    let frame = if context.frame_enabled() {
        loaded
            .and_then(|r| r.get(context.frame_field()))
            .unwrap_or(0)
    } else {
        0
    };
    let (frame_ns1, frame_ns2) = if context.nx_model == 1 {
        (frame, 0)
    } else {
        (0, frame)
    };
    if text.contains(RUNTIME_MARKER) {
        return Err("生成脚本已经包含预校准运行时覆盖，拒绝重复注入".into());
    }
    let ns2 = Regex::new(r"(?m)^(\$Seed预校准索引_NS2\s*=\s*[^\r\n]*)$").expect("正则有效");
    // FR-39：只在唯一的一处插入，重复字段说明模板不是已审计的版本。
    let mut found = ns2.find_iter(&text);
    let (Some(found), None) = (found.next(), found.next()) else {
        return Err("2.0 模板缺少唯一的 NS2 Seed 预校准字段".into());
    };
    let globals = format!(
        "\n{RUNTIME_MARKER}\n$更新预校准 = 1\n$消耗帧预校准修正_NS1 = {frame_ns1}\n$消耗帧预校准修正_NS2 = {frame_ns2}\n$消耗帧预校准修正 = 0"
    );
    text.insert_str(found.end(), &globals);

    for suffix in ["NS1", "NS2"] {
        let anchor = format!("    $Seed预校准索引 = $Seed预校准索引_{suffix}");
        if text.matches(&anchor).count() != 1 {
            return Err("2.0 模板的 NX Seed 预校准选择分支数量异常".into());
        }
        text = text.replacen(
            &anchor,
            &format!("{anchor}\n    $消耗帧预校准修正 = $消耗帧预校准修正_{suffix}"),
            1,
        );
    }
    text = insert_in_function(
        &text,
        "FUNC 记录固定延迟并开始自动乱数(): INT",
        "    $校准成功 = 重新计算等待参数()",
        "    $消耗帧实际执行修正量 += $消耗帧预校准修正\n    $消耗帧本次新增修正量 += $消耗帧预校准修正\n",
        "2.0 固定延迟函数缺少唯一的等待参数重算入口",
    )?;
    let marker = format!(
        "        PRINT \"{}\" & $Seed累计修正索引 & \"|FRAME_PRE=\" & $消耗帧实际执行修正量 & \"|FRAME_ENABLED={}\"\n",
        marker_head(context, scope),
        u8::from(context.frame_enabled()),
    );
    insert_in_function(
        &text,
        "FUNC 执行自动校准与等待更新(): INT",
        "        PRINT 已命中目标，脚本停止",
        &marker,
        "2.0 自动校准函数缺少唯一的完整目标命中分支",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> Context {
        Context {
            game: "fr",
            nx_model: 1,
            seed_mode: 0,
            entry: Entry::Formal,
            kind: Kind::Wild,
            seed_startup_scheme: 0,
        }
    }

    const MENU: FrameScope = FrameScope {
        effective_parity_scheme: 1,
        mystery_gift_enabled: false,
    };
    const F1F2: FrameScope = FrameScope {
        effective_parity_scheme: 0,
        mystery_gift_enabled: false,
    };

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("frlg-precal-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn key_matches_the_original_store() {
        // 原版 update_record 为该上下文写入的键。
        assert_eq!(
            context().key(),
            "8c574fc4eeb71cac3ebcc1ba56c132590cf51dde2dd141ad6fa4302c3cb7e812"
        );
        assert_eq!(MENU.key(), "parity=1;gift=0");
    }

    /// FR-20：原版 c99cba4 `update_from_manifest` 对这两条正式版证据都保存 Seed −3、帧 +12（本地已用原版模块核对），
    /// 配置目标不一致时拒绝；这里结果相同。
    #[test]
    fn target_shiny_evidence_matches_the_original_validation() {
        let evidence = |stage: u8, tail: &str| {
            format!(
                "{MARKER_PREFIX}|V=2|EVIDENCE=TARGET_SHINY|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|PARITY=1|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1|TARGET_DEX=132|ROUND=1|SHINY_STAGE={stage}{tail}"
            )
        };
        let dir = temp("evidence");
        let store = Store::new(dir.join("store.json"));
        for stage in [0, 1] {
            let marker = evidence(stage, "|SHINY_END=1");
            assert_eq!(
                parse_marker(&marker).unwrap().evidence,
                Some(TargetShiny {
                    target_dex: 132,
                    round: 1,
                    stage,
                })
            );
            for expected in [None, Some(42)] {
                assert!(
                    store
                        .update_from_output(&context(), &MENU, expected, &marker)
                        .is_err()
                );
                assert!(!dir.join("store.json").exists(), "拒绝时不写文件");
            }
            let saved = store
                .update_from_output(&context(), &MENU, Some(132), &marker)
                .unwrap()
                .unwrap();
            assert_eq!((saved.seed_ns1, saved.frame_ns1), (Some(-3), Some(12)));
            fs::remove_file(dir.join("store.json")).unwrap();
        }
        // 证据字段不全或越界都按格式无效拒绝，与原版 parse_marker 相同。
        let bad = [
            evidence(0, ""),
            evidence(0, "|SHINY_END=0"),
            evidence(2, "|SHINY_END=1"),
            evidence(0, "|SHINY_END=1").replace("ROUND=1", "ROUND=0"),
            evidence(0, "|SHINY_END=1").replace("TARGET_DEX=132", "TARGET_DEX=387"),
            evidence(0, "|SHINY_END=1").replace("TARGET_DEX=132|", ""),
            evidence(0, "|SHINY_END=1").replace("EVIDENCE=TARGET_SHINY", "EVIDENCE=OTHER"),
            evidence(0, "|SHINY_END=1").replace("V=2", "V=1"),
            evidence(0, "|SHINY_END=1").replace("KIND=WILD", "KIND=EGG"),
        ];
        for marker in bad {
            assert_eq!(parse_marker(&marker), None, "{marker}");
        }
        // 帧开关与本次上下文不一致：拒绝。
        let frame_off = evidence(0, "|SHINY_END=1").replace("FRAME_ENABLED=1", "FRAME_ENABLED=0");
        assert!(
            store
                .update_from_output(&context(), &MENU, Some(132), &frame_off)
                .is_err()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// FR-22：重复字段在原始字节上拒绝，读取和更新都不改原件；未知扩展字段与其他记录在更新后保留。
    #[test]
    fn duplicate_keys_are_rejected_and_extensions_survive_updates() {
        let dir = temp("dup");
        let path = dir.join("store.json");
        let store = Store::new(&path);
        let other = Context {
            nx_model: 2,
            ..context()
        };
        store
            .update(
                &context(),
                Some(&MENU),
                &[("seed_ns1", 4), ("frame_ns1", 7)],
            )
            .unwrap();
        store.update(&other, None, &[("seed_ns2", 9)]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let key = context().key();
        // 同一记录里两个 seed_ns1（5000000 与 −3），或顶层两个 records。
        let in_record = text.replacen(
            "\"seed_ns1\": 4,",
            "\"seed_ns1\": 5000000,\n      \"seed_ns1\": -3,",
            1,
        );
        assert_ne!(in_record, text);
        let top = text.replacen("\"records\": {", "\"records\": {},\n  \"records\": {", 1);
        for broken in [in_record, top] {
            fs::write(&path, &broken).unwrap();
            assert!(store.read(&context(), &MENU).is_err());
            assert!(
                store
                    .update(&context(), Some(&MENU), &[("seed_ns1", 1)])
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), broken, "原件逐字节不变");
        }

        // 记录与顶层的扩展字段：只更新 Seed 后仍在，另一条记录原样保留。
        let mut payload: Value = serde_json::from_str(&text).unwrap();
        payload["future"] = json!({"keep": [1, 2]});
        payload["records"][&key]["note"] = json!("用户备注");
        payload["records"][&key]["frames"][MENU.key()]["frame_ns1"] = json!(7);
        let other_record = payload["records"][other.key()].clone();
        fs::write(&path, serde_json::to_string_pretty(&payload).unwrap()).unwrap();
        store.update(&context(), None, &[("seed_ns1", -2)]).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["future"], json!({"keep": [1, 2]}));
        assert_eq!(saved["records"][&key]["note"], "用户备注");
        assert_eq!(saved["records"][&key]["seed_ns1"], -2);
        assert_eq!(saved["records"][&key]["frames"][MENU.key()]["frame_ns1"], 7);
        assert_eq!(saved["records"][other.key()], other_record);
        let _ = fs::remove_dir_all(&dir);
    }

    /// P3：记事本另存带 BOM 的记录照常读取；只给文件名（父目录为空）时也能写入。
    #[test]
    fn bom_files_are_read_and_bare_file_names_can_be_written() {
        let dir = temp("bom");
        let path = dir.join("store.json");
        let store = Store::new(&path);
        store
            .update(&context(), Some(&MENU), &[("seed_ns1", 4)])
            .unwrap();
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend(fs::read(&path).unwrap());
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            store.read(&context(), &MENU).unwrap().unwrap().seed_ns1,
            Some(4)
        );
        store
            .update(&context(), Some(&MENU), &[("seed_ns1", 5)])
            .unwrap();

        let bare = format!("frlg-bare-{}.json", std::process::id());
        let _ = fs::remove_file(&bare);
        Store::new(&bare)
            .update(&context(), Some(&MENU), &[("seed_ns1", 1)])
            .unwrap();
        assert!(Path::new(&bare).is_file());
        let _ = fs::remove_file(&bare);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn marker_versions_decide_what_is_saved() {
        let v2 = "PRECALIBRATION_UPDATE|V=2|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|PARITY=0|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";
        let marker = parse_marker(&format!("前文\n{v2}\n已命中目标")).unwrap();
        assert_eq!(marker.scope, Some(F1F2));
        assert_eq!(
            marker.updates(&context()),
            Some(vec![("seed_ns1", -3), ("frame_ns1", 12)])
        );
        let mut other = context();
        other.nx_model = 2;
        assert_eq!(marker.updates(&other), None);
        // V=1 没有作用域，只保存 Seed。
        let v1 = "PRECALIBRATION_UPDATE|V=1|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";
        assert_eq!(
            parse_marker(v1).unwrap().updates(&context()),
            Some(vec![("seed_ns1", -3)])
        );
        // V=2 缺作用域、作用域越界、未知版本或带出闪证据都不接受。
        for bad in [
            v2.replace("|PARITY=0|GIFT=0", ""),
            v2.replace("PARITY=0", "PARITY=2"),
            v2.replace("V=2", "V=3"),
            format!("{v2}|EVIDENCE=TARGET_SHINY"),
            "PRECALIBRATION_UPDATE|V=1|GAME=FR|NX=1|MODE=0|ENTRY=FORMAL|KIND=WILD|SEED_INDEX=1|FRAME_ENABLED=1".into(),
        ] {
            assert!(parse_marker(&bad).is_none(), "{bad}");
        }
    }

    /// FR-39：普通 V=2 命中也核对帧开关。正式版定点不保存帧值，标记却称帧已启用时拒绝；
    /// 属性：四种入口与路线组合下，只有标记的帧开关与上下文一致才更新。
    #[test]
    fn plain_v2_markers_must_match_the_frame_switch() {
        let dir = temp("frame-switch");
        let store = Store::new(dir.join("precalibration.json"));
        for (entry, kind, word) in [
            (Entry::Formal, Kind::Static, "FORMAL|KIND=STATIC"),
            (Entry::Formal, Kind::Wild, "FORMAL|KIND=WILD"),
            (Entry::Timeline, Kind::Static, "TIMELINE|KIND=STATIC"),
            (Entry::Timeline, Kind::Wild, "TIMELINE|KIND=WILD"),
        ] {
            let context = Context {
                entry,
                kind,
                ..context()
            };
            for flag in [0, 1] {
                let marker = format!(
                    "PRECALIBRATION_UPDATE|V=2|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY={word}|PARITY=1|GIFT=0|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED={flag}"
                );
                let _ = fs::remove_file(dir.join("precalibration.json"));
                let result = store.update_from_output(&context, &MENU, None, &marker);
                let matches = flag == i64::from(context.frame_enabled());
                assert_eq!(
                    result.is_ok(),
                    matches,
                    "{entry:?} {kind:?} {flag}: {result:?}"
                );
                if !matches {
                    assert!(!dir.join("precalibration.json").exists());
                }
            }
        }
    }

    /// FR-39：NS2 Seed 预校准字段必须唯一，重复时不猜插入位置。
    #[test]
    fn duplicate_ns2_fields_are_rejected() {
        let text = "$Seed预校准索引_NS1 = 0\n$Seed预校准索引_NS2 = 0\n$Seed预校准索引_NS2 = 0\n";
        let error = apply_runtime_text(text, &context(), &MENU, None).unwrap_err();
        assert!(error.contains("NS2"), "{error}");
    }

    /// FR-05：Seed 按上下文共享，帧值按奇偶方案与神秘礼物分开；方案 0 写的帧不会被方案 1 读到。
    #[test]
    fn frame_values_are_isolated_by_scope_while_seed_is_shared() {
        let dir = temp("scope");
        let store = Store::new(dir.join("precalibration.json"));
        assert_eq!(store.read(&context(), &MENU).unwrap(), None);
        store
            .update(
                &context(),
                Some(&F1F2),
                &[("seed_ns1", -3), ("frame_ns1", 12)],
            )
            .unwrap();
        let f1f2 = store.read(&context(), &F1F2).unwrap().unwrap();
        assert_eq!((f1f2.seed_ns1, f1f2.frame_ns1), (Some(-3), Some(12)));
        let menu = store.read(&context(), &MENU).unwrap().unwrap();
        assert_eq!((menu.seed_ns1, menu.frame_ns1), (Some(-3), None));
        let gift = FrameScope {
            effective_parity_scheme: 1,
            mystery_gift_enabled: true,
        };
        store
            .update(&context(), Some(&gift), &[("frame_ns1", -5)])
            .unwrap();
        assert_eq!(
            store.read(&context(), &gift).unwrap().unwrap().frame_ns1,
            Some(-5)
        );
        assert_eq!(
            store.read(&context(), &MENU).unwrap().unwrap().frame_ns1,
            None
        );
        assert_eq!(
            store.read(&context(), &F1F2).unwrap().unwrap().frame_ns1,
            Some(12)
        );
        // 不给作用域不能写帧值。
        assert!(store.update(&context(), None, &[("frame_ns1", 1)]).is_err());
        let mut timeline = context();
        timeline.entry = Entry::Timeline;
        assert_eq!(store.read(&timeline, &MENU).unwrap(), None);
        assert!(
            store
                .update(&context(), None, &[("seed_ns1", 10_001)])
                .is_err()
        );
        fs::write(dir.join("precalibration.json"), "{").unwrap();
        assert!(
            store
                .read(&context(), &MENU)
                .unwrap_err()
                .contains("原文件保留")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// schema 1 原件：Seed 照常沿用，作用域未知的帧值不沿用；首次写入先逐字节备份再升级。
    #[test]
    fn schema_one_files_are_read_backed_up_and_upgraded() {
        let dir = temp("legacy");
        let path = dir.join("precalibration.json");
        let legacy = format!(
            r#"{{"schema":1,"records":{{"{}":{{"context":{{"game":"fr","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD","seed_startup_scheme":0}},"seed_ns1":-4,"seed_ns2":null,"frame_ns1":20,"frame_ns2":null,"held_pre":null,"pickup_pre":null}}}}}}"#,
            context().key()
        );
        fs::write(&path, &legacy).unwrap();
        let store = Store::new(&path);
        for scope in [MENU, F1F2] {
            let record = store.read(&context(), &scope).unwrap().unwrap();
            assert_eq!((record.seed_ns1, record.frame_ns1), (Some(-4), None));
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy, "读取不改原件");
        store
            .update(&context(), Some(&MENU), &[("frame_ns1", 7)])
            .unwrap();
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".schema1-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), legacy);
        let upgraded: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(upgraded["schema"], 2);
        let record = &upgraded["records"][context().key()];
        assert_eq!(record["seed_ns1"], -4);
        assert_eq!(record["frames"]["parity=1;gift=0"]["frame_ns1"], 7);
        assert_eq!(record["legacy_frames"]["frame_ns1"], 20);
        // 已是 schema 2，不再备份。
        store
            .update(&context(), Some(&MENU), &[("seed_ns1", 1)])
            .unwrap();
        assert_eq!(
            fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".schema1-"))
                .count(),
            1
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 任何一条记录无效时整份拒绝，原件不变（原版 load_store 的逐条校验）。
    #[test]
    fn any_invalid_record_rejects_the_whole_file() {
        let dir = temp("invalid");
        let path = dir.join("precalibration.json");
        let valid = r#"{"context":{"game":"fr","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD"},"seed_ns1":1,"frames":{},"legacy_frames":{}}"#;
        for bad in [
            r#"{"schema":3,"records":{}}"#.to_owned(),
            r#"{"schema":2}"#.to_owned(),
            format!(r#"{{"schema":2,"records":{{"a":{valid},"b":{{"context":{{"game":"emerald","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD"}}}}}}}}"#),
            r#"{"schema":2,"records":{"a":{"context":{"game":"fr","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD"},"frames":{"parity=1;gift=0":{"frame_ns9":1}}}}}"#.to_owned(),
            r#"{"schema":2,"records":{"a":{"context":{"game":"fr","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD"},"seed_ns1":"1"}}}"#.to_owned(),
            r#"{"schema":2,"records":{"a":{"context":{"game":"fr","nx_model":1,"seed_mode":0,"entry":"FORMAL","kind":"WILD"},"seed_ns1":10001}}}"#.to_owned(),
        ] {
            fs::write(&path, &bad).unwrap();
            let store = Store::new(&path);
            assert!(store.read(&context(), &MENU).is_err(), "{bad}");
            assert!(store.update(&context(), Some(&MENU), &[("seed_ns1", 1)]).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
