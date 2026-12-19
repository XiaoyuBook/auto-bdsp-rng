//! 命中后更新的预校准（原版 `automation/precalibration.py` 与 `easycon118.py` 的
//! `_apply_regular_precalibration_runtime_text`）。
//!
//! 开启后，生成工程时读出同一上下文（版本、机型、Seed 模式、启动方案、入口、流程类型）上次完整命中时的
//! Seed 累计修正索引与消耗帧修正，写进脚本；脚本在完整命中目标时输出 `PRECALIBRATION_UPDATE|…`，
//! 宿主在运行正常结束后把它存回记录。记录文件格式与原版相同，可直接沿用原版的 `precalibration.json`。

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::project::{Entry, PlanSummary, RunOptions};

pub const SCHEMA_VERSION: i64 = 1;
pub const MARKER_PREFIX: &str = "PRECALIBRATION_UPDATE";
const RUNTIME_MARKER: &str = "# GUI_PRECALIBRATION_V1";
const RECORD_FIELDS: [&str; 6] = [
    "seed_ns1",
    "seed_ns2",
    "frame_ns1",
    "frame_ns2",
    "held_pre",
    "pickup_pre",
];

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
}

fn entry_str(entry: Entry) -> &'static str {
    match entry {
        Entry::Formal => "FORMAL",
        Entry::Timeline => "TIMELINE",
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
        let game = plan.game.to_lowercase();
        let game = if game.starts_with("fr") {
            "fr"
        } else if game.starts_with("lg") {
            "lg"
        } else {
            return Err(format!("预校准上下文的游戏无效: {:?}", plan.game));
        };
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

    fn matches(&self, value: &Value) -> bool {
        let Some(map) = value.as_object() else {
            return false;
        };
        let text = |key: &str| map.get(key).and_then(Value::as_str);
        let int = |key: &str| map.get(key).and_then(Value::as_i64);
        text("game") == Some(self.game)
            && int("nx_model") == Some(i64::from(self.nx_model))
            && int("seed_mode") == Some(i64::from(self.seed_mode))
            && text("entry") == Some(entry_str(self.entry))
            && text("kind") == Some(self.kind.as_str())
            && int("seed_startup_scheme").unwrap_or(0) == i64::from(self.seed_startup_scheme)
    }
}

fn sha_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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

/// 一条记录中已保存的值。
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

    fn set(&mut self, name: &str, value: i64) {
        let slot = match name {
            "seed_ns1" => &mut self.seed_ns1,
            "seed_ns2" => &mut self.seed_ns2,
            "frame_ns1" => &mut self.frame_ns1,
            "frame_ns2" => &mut self.frame_ns2,
            "held_pre" => &mut self.held_pre,
            _ => &mut self.pickup_pre,
        };
        *slot = Some(value);
    }

    fn from_json(value: &Value, context: &Context) -> Result<Self, String> {
        let map = value.as_object().ok_or("预校准记录与当前上下文不一致")?;
        if !map.get("context").is_some_and(|c| context.matches(c)) {
            return Err("预校准记录与当前上下文不一致".into());
        }
        let mut record = Self::default();
        for name in RECORD_FIELDS {
            match map.get(name) {
                None | Some(Value::Null) => {}
                Some(Value::Number(n)) if n.is_i64() => {
                    let v = n.as_i64().expect("已检查");
                    check_value(name, v)?;
                    record.set(name, v);
                }
                Some(_) => return Err(format!("预校准记录字段{name}必须是整数")),
            }
        }
        match map.get("updated_at") {
            None => {}
            Some(Value::String(s)) => record.updated_at = Some(s.clone()),
            Some(_) => return Err("预校准记录更新时间格式无效".into()),
        }
        Ok(record)
    }

    fn to_json(&self, context: &Context) -> Value {
        let mut map = Map::new();
        map.insert("context".into(), context.to_json());
        for name in RECORD_FIELDS {
            map.insert(name.into(), self.get(name).map_or(Value::Null, Value::from));
        }
        if let Some(at) = &self.updated_at {
            map.insert("updated_at".into(), Value::String(at.clone()));
        }
        Value::Object(map)
    }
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

    fn load(&self) -> Result<Map<String, Value>, String> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(format!("预校准记录读取失败，原文件保留: {error}")),
        };
        let payload: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("预校准记录读取失败，原文件保留: {error}"))?;
        if payload.get("schema").and_then(Value::as_i64) != Some(SCHEMA_VERSION) {
            return Err("预校准记录格式或版本不支持，原文件保留".into());
        }
        payload
            .get("records")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| "预校准记录缺少records对象，原文件保留".into())
    }

    /// 读取上下文对应的记录。方案 0 兼容启动方案分开前的旧键。
    pub fn read(&self, context: &Context) -> Result<Option<Record>, String> {
        let records = self.load()?;
        let raw = records.get(&context.key()).or_else(|| {
            (context.seed_startup_scheme == 0)
                .then(|| records.get(&context.legacy_key()))
                .flatten()
        });
        raw.map(|raw| Record::from_json(raw, context)).transpose()
    }

    /// 合并新值并原子写回。
    pub fn update(&self, context: &Context, updates: &[(&str, i64)]) -> Result<Record, String> {
        let mut records = self.load()?;
        let key = context.key();
        let mut legacy = None;
        let mut old = records.get(&key).cloned();
        if old.is_none() && context.seed_startup_scheme == 0 {
            let legacy_key = context.legacy_key();
            old = records.get(&legacy_key).cloned();
            legacy = Some(legacy_key);
        }
        let mut record = match old {
            Some(old) => Record::from_json(&old, context)?,
            None => Record::default(),
        };
        for (name, value) in updates {
            if !RECORD_FIELDS.contains(name) {
                return Err(format!("预校准更新包含未知字段: {name}"));
            }
            check_value(name, *value)?;
            record.set(name, *value);
        }
        record.updated_at = Some(utc_now_iso());
        records.insert(key.clone(), record.to_json(context));
        if let Some(legacy) = legacy.filter(|legacy| *legacy != key) {
            records.remove(&legacy);
        }
        let payload = json!({"schema": SCHEMA_VERSION, "records": records});
        write_atomic(&self.path, &payload)
            .map_err(|error| format!("预校准记录写入失败: {error}"))?;
        Ok(record)
    }

    /// 从一次运行的输出中取完整命中标记并保存。没有标记返回 `Ok(None)`。
    pub fn update_from_output(
        &self,
        context: &Context,
        output: &str,
    ) -> Result<Option<Record>, String> {
        if !output.contains(MARKER_PREFIX) {
            return Ok(None);
        }
        let marker = parse_marker(output).ok_or("预校准成功标记不完整或格式无效，未更新记录")?;
        let updates = marker
            .updates(context)
            .ok_or("预校准成功标记与本次生成上下文不一致，未更新记录")?;
        let pairs: Vec<(&str, i64)> = updates.iter().map(|(k, v)| (*k, *v)).collect();
        self.update(context, &pairs).map(Some)
    }
}

fn write_atomic(path: &Path, payload: &Value) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("json.tmp");
    let mut text = serde_json::to_string_pretty(payload).map_err(io::Error::other)?;
    text.push('\n');
    fs::write(&temp, text)?;
    fs::rename(&temp, path)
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
}

/// 解析输出中第一个完整标记（原版 `parse_marker`）。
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
    if int("V")? != SCHEMA_VERSION {
        return None;
    }
    let marker = Marker {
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
    pub fn updates(&self, context: &Context) -> Option<Vec<(&'static str, i64)>> {
        let game = self.game.to_lowercase();
        let game_ok = (game == "fr" || game == "火红" || game.starts_with("fr_"))
            && context.game == "fr"
            || (game == "lg" || game == "叶绿" || game.starts_with("lg_")) && context.game == "lg";
        if !game_ok
            || self.nx != i64::from(context.nx_model)
            || self.mode != i64::from(context.seed_mode)
            || self.startup != i64::from(context.seed_startup_scheme)
            || self.entry.to_uppercase() != entry_str(context.entry)
            || self.kind.to_uppercase() != context.kind.as_str()
        {
            return None;
        }
        check_value(context.seed_field(), self.seed_index).ok()?;
        let mut updates = vec![(context.seed_field(), self.seed_index)];
        if context.kind == Kind::Egg {
            let (held, pickup) = (self.held_pre?, self.pickup_pre?);
            check_value("held_pre", held).ok()?;
            check_value("pickup_pre", pickup).ok()?;
            updates.extend([("held_pre", held), ("pickup_pre", pickup)]);
            return Some(updates);
        }
        let frame = self.frame_pre?;
        check_value(context.frame_field(), frame).ok()?;
        if self.frame_enabled == 1 {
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

/// 把预校准写进已配置的入口脚本（原版 `_apply_regular_precalibration_runtime_text`，开启时调用）。
pub fn apply_runtime_text(
    text: &str,
    context: &Context,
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
    let Some(found) = ns2.find(&text) else {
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
        "        PRINT \"{MARKER_PREFIX}|V=1|GAME={}|NX={}|MODE={}|STARTUP={}|ENTRY={}|KIND={}|SEED_INDEX=\" & $Seed累计修正索引 & \"|FRAME_PRE=\" & $消耗帧实际执行修正量 & \"|FRAME_ENABLED={}\"\n",
        context.game.to_uppercase(),
        context.nx_model,
        context.seed_mode,
        context.seed_startup_scheme,
        entry_str(context.entry),
        context.kind.as_str(),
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

    #[test]
    fn key_matches_the_original_store() {
        // 原版 update_record 为该上下文写入的键。
        assert_eq!(
            context().key(),
            "8c574fc4eeb71cac3ebcc1ba56c132590cf51dde2dd141ad6fa4302c3cb7e812"
        );
    }

    #[test]
    fn marker_round_trip_updates_only_the_running_console() {
        let line = "PRECALIBRATION_UPDATE|V=1|GAME=FR|NX=1|MODE=0|STARTUP=0|ENTRY=FORMAL|KIND=WILD|SEED_INDEX=-3|FRAME_PRE=12|FRAME_ENABLED=1";
        let marker = parse_marker(&format!("前文\n{line}\n已命中目标")).unwrap();
        assert_eq!(
            marker.updates(&context()),
            Some(vec![("seed_ns1", -3), ("frame_ns1", 12)])
        );
        let mut other = context();
        other.nx_model = 2;
        assert_eq!(marker.updates(&other), None);
        assert!(parse_marker("PRECALIBRATION_UPDATE|V=2|GAME=FR").is_none());
        assert!(parse_marker("PRECALIBRATION_UPDATE|V=1|GAME=FR|NX=1|MODE=0|ENTRY=FORMAL|KIND=WILD|SEED_INDEX=1|FRAME_ENABLED=1").is_none());
    }

    #[test]
    fn store_keeps_values_per_context_and_refuses_bad_files() {
        let dir = std::env::temp_dir().join(format!("frlg-precal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::new(dir.join("precalibration.json"));
        assert_eq!(store.read(&context()).unwrap(), None);
        store
            .update(&context(), &[("seed_ns1", -2), ("frame_ns1", 15)])
            .unwrap();
        let saved = store.read(&context()).unwrap().unwrap();
        assert_eq!(
            (saved.seed_ns1, saved.frame_ns1, saved.seed_ns2),
            (Some(-2), Some(15), None)
        );
        assert!(saved.updated_at.unwrap().ends_with("+00:00"));
        let mut timeline = context();
        timeline.entry = Entry::Timeline;
        assert_eq!(store.read(&timeline).unwrap(), None);
        assert!(store.update(&context(), &[("seed_ns1", 10_001)]).is_err());
        fs::write(dir.join("precalibration.json"), "{").unwrap();
        assert!(store.read(&context()).unwrap_err().contains("原文件保留"));
        let _ = fs::remove_dir_all(&dir);
    }
}
