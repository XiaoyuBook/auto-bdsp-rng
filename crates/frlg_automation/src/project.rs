//! 由自动方案生成可运行的 2.0 工程（原版 frlg-auto-rng `automation/easycon118.py` 的
//! `plan_to_user_values`、`configure_template_text` 与 `write_configured_project`）。
//!
//! 脚本包由用户安装，本仓库不附带原脚本。原版 `5a5383f` 物化后的脚本包已经包含原版补丁，
//! 生成时只改写入口文件顶部的用户参数与几项进阶参数，`lib/` 和标签原样复制。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use frlg_rng::{data, planner::PlanResult};

use crate::precalibration::{
    Context, FrameScope, Record, TARGET_SHINY_SUMMARY_CALL, apply_runtime_text,
    apply_target_shiny_text, target_shiny_enabled,
};
use crate::shiny_policy;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// 原版的两个 2.0 入口。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Entry {
    #[default]
    /// `NS火叶全自动一键乱数2.0.ecs`，按等待执行。
    Formal,
    /// `NS火叶全自动一键乱数2.0-时间轴.ecs`，按绝对时间轴执行。
    Timeline,
}

impl Entry {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Formal => "NS火叶全自动一键乱数2.0.ecs",
            Self::Timeline => "NS火叶全自动一键乱数2.0-时间轴.ecs",
        }
    }
}

/// 反查扩窗：层数与三层的 Seed 容差、帧半宽。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReverseExpansion {
    pub layers: i64,
    pub seed_tolerances: [i64; 3],
    pub frame_half_widths: [i64; 3],
}

/// 运行选项（原版 `EasyCon118Options` 中静态／野生入口用到的部分）。
/// JSON 字段为驼峰命名，缺省项取 [`RunOptions::default`]。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RunOptions {
    /// 1 = Switch，2 = Switch 2；`None` 按游戏版本名推断。
    pub nx_model: Option<i64>,
    pub paralysis: bool,
    pub false_swipe: bool,
    pub continue_capture_after_shiny: bool,
    pub home_buffer_adaptive_threshold: bool,
    /// 0 = HOME_BUFFER，1 = 固定用户界面 HOME。
    pub seed_startup_scheme: i64,
    /// 日版御三家临时分支，只在 ROM 为日文时开启。
    pub japanese_starter: bool,
    /// 0 = 原始 12 轮众数，1 = 实验锁定细调。
    pub seed_calibration_scheme: i64,
    pub item_rng_mode: bool,
    pub party_empty_slots: i64,
    pub update_precalibration: bool,
    /// 0 = 精简，1 = 完整调试。
    pub debug_log_output: i64,
    /// 0 = F1/F2，1 = 菜单。
    pub frame_parity_scheme: i64,
    /// 当前存档已开启神秘礼物。开启时帧奇偶只能用方案 1，预校准帧值按此分开记录
    /// （原版 c99cba4 `mystery_gift_enabled`）。
    pub mystery_gift_enabled: bool,
    pub reverse_expansion: Option<ReverseExpansion>,
    pub togepi_seed_reverse_frame_half_width: Option<i64>,
    pub record_shiny_video: bool,
    pub stop_on_non_target_shiny: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            nx_model: None,
            paralysis: false,
            false_swipe: false,
            continue_capture_after_shiny: false,
            home_buffer_adaptive_threshold: false,
            seed_startup_scheme: 0,
            japanese_starter: false,
            seed_calibration_scheme: 0,
            item_rng_mode: false,
            party_empty_slots: 1,
            update_precalibration: false,
            debug_log_output: 1,
            frame_parity_scheme: 1,
            mystery_gift_enabled: false,
            reverse_expansion: None,
            togepi_seed_reverse_frame_half_width: None,
            record_shiny_video: false,
            stop_on_non_target_shiny: true,
        }
    }
}

/// 生成工程需要的方案要点，可由 [`PlanResult`] 得到，也可由已保存的方案还原。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSummary {
    pub game: String,
    pub method: String,
    pub category: String,
    pub location: String,
    pub species_id: u16,
    /// 四位十六进制初始 Seed。
    pub seed: String,
    pub advances: u64,
    pub seed_mode: u8,
    pub can_start: bool,
    pub route_summary: String,
}

impl PlanSummary {
    pub fn from_plan(plan: &PlanResult) -> Result<Self, String> {
        let species = data::species_id(&plan.request.pokemon)?;
        Ok(Self {
            game: plan.request.game.clone(),
            method: if plan.request.method.is_empty() {
                plan.target.method.clone()
            } else {
                plan.request.method.clone()
            },
            category: plan.request.category.clone(),
            location: plan.request.location.clone(),
            species_id: u16::try_from(species).map_err(|_| "图鉴编号超出范围".to_owned())?,
            seed: plan.initial_seed.seed.clone(),
            advances: plan.initial_seed.advances,
            seed_mode: plan
                .seed_mode()
                .ok_or("选中的初始 Seed 设置无法映射到 2.0 Seed 模式")?,
            can_start: plan.route_support.can_start,
            route_summary: plan.route_support.summary.to_owned(),
        })
    }

    pub fn is_wild(&self) -> bool {
        self.method.to_lowercase().contains("wild")
    }
}

/// 定点目标中需要捕捉准备（麻痹、点到为止）的物种，同原版界面 `_CAPTURE_REQUIREMENT_SPECIES`。
pub const CAPTURE_REQUIREMENT_SPECIES: [u16; 11] =
    [97, 101, 143, 150, 175, 243, 244, 245, 249, 250, 386];

/// 某个方案能否运行、哪些运行选项对它有效（FR-11）。界面按它显示选项，生成前按它清掉无效项。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSupport {
    pub can_run: bool,
    /// 不能运行的原因。
    pub reason: Option<String>,
    /// 麻痹、点到为止：野生目标，或需要捕捉准备的定点目标。
    pub capture_options: bool,
    /// 道具乱数模式与队伍空位：仅野生目标。
    pub item_rng_mode: bool,
}

/// 按方案判断能否运行与有效选项。日版御三家的模式 10 尚未接入，日版方案只开放搜索。
pub fn run_support(plan: &PlanSummary) -> RunSupport {
    let wild = plan.is_wild();
    let reason = if plan.game.contains("_jpn_") {
        Some("日版目前只支持搜索方案，自动运行（日版御三家模式 10）尚未接入".to_owned())
    } else if !plan.can_start {
        Some(plan.route_summary.clone())
    } else {
        None
    };
    RunSupport {
        can_run: reason.is_none(),
        reason,
        capture_options: wild || CAPTURE_REQUIREMENT_SPECIES.contains(&plan.species_id),
        item_rng_mode: wild,
    }
}

impl RunOptions {
    /// 与方案无关的取值范围检查，生成工程（[`user_values`]）与保存设置共用。
    pub fn validate(&self) -> Result<(), String> {
        if self.nx_model.is_some_and(|n| !(1..=2).contains(&n)) {
            return Err("NX 机型必须是 1 (Switch1) 或 2 (Switch2)".into());
        }
        if !(0..=1).contains(&self.seed_startup_scheme) {
            return Err("Seed启动方案只能是0（当前HOME_BUFFER）或1（固定用户界面HOME）".into());
        }
        if !(0..=1).contains(&self.seed_calibration_scheme) {
            return Err("正式版 Seed校准方案只能是0（原始12轮众数）或1（实验锁定细调）".into());
        }
        if !(0..=1).contains(&self.debug_log_output) {
            return Err("输出日志模式只能是0（精简）或1（完整调试）".into());
        }
        if !(0..=1).contains(&self.frame_parity_scheme) {
            return Err("奇偶调整方案只能是0（F1/F2）或1（菜单）".into());
        }
        if self.mystery_gift_enabled && self.frame_parity_scheme != 1 {
            return Err("当前存档开启神秘礼物，生成计划的有效帧奇偶必须为方案 1".into());
        }
        reverse_expansion_values(self)?;
        // 关闭道具乱数时该值不写进脚本，但保存后会在重新开启时生效，所以同样检查（FR-38）。
        if !(1..=5).contains(&self.party_empty_slots) {
            return Err("队伍空位数量必须在 1-5 之间".into());
        }
        Ok(())
    }

    /// 去掉对该方案无效的选项，避免界面隐藏的旧值仍写进脚本。
    pub fn applicable(&self, support: &RunSupport) -> Self {
        let mut options = self.clone();
        if !support.capture_options {
            options.paralysis = false;
            options.false_swipe = false;
        }
        if !support.item_rng_mode {
            options.item_rng_mode = false;
        }
        if !options.item_rng_mode {
            options.party_empty_slots = 1;
        }
        options
    }
}

/// 写入 ECS 的字面值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EcsLiteral {
    Int(i64),
    Text(String),
}

impl EcsLiteral {
    /// 能否原样写进 ECS 的一行赋值（FR-36）：整数须在脚本整数范围内（运行时按 32 位有符号数解析，
    /// 更大的值会回绕成负数），字符串不能含换行等控制字符（否则会断开赋值、注入新语句）。
    pub fn check(&self, name: &str) -> Result<(), String> {
        match self {
            Self::Int(n) if n.unsigned_abs() > i32::MAX as u64 => Err(format!(
                "参数 ${name} 的值 {n} 超出脚本整数范围（绝对值不超过 {}）",
                i32::MAX
            )),
            Self::Text(text) if text.chars().any(char::is_control) => {
                Err(format!("参数 ${name} 的文字含换行或其他控制字符"))
            }
            _ => Ok(()),
        }
    }

    /// 原版 `_ecs_literal`：字符串加双引号并转义反斜杠和双引号。
    pub fn render(&self) -> String {
        match self {
            Self::Int(n) => n.to_string(),
            Self::Text(text) => format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Int(n) => json!(n),
            Self::Text(text) => json!(text),
        }
    }
}

type Values = Vec<(&'static str, EcsLiteral)>;

fn int(value: impl Into<i64>) -> EcsLiteral {
    EcsLiteral::Int(value.into())
}

fn text(value: impl Into<String>) -> EcsLiteral {
    EcsLiteral::Text(value.into())
}

fn category_to_zh(category: &str) -> String {
    data::game_text()["category_zh_to_en"]
        .as_object()
        .and_then(|map| {
            map.iter()
                .find(|(_, en)| en.as_str() == Some(category))
                .map(|(zh, _)| zh.clone())
        })
        .unwrap_or_else(|| category.to_owned())
}

fn location_to_zh(location: &str) -> String {
    data::game_text()["location_en_to_zh"][location]
        .as_str()
        .map_or_else(|| location.to_owned(), str::to_owned)
}

fn game_text(game: &str) -> Result<&'static str, String> {
    if game.starts_with("fr") {
        Ok("火红")
    } else if game.starts_with("lg") {
        Ok("叶绿")
    } else {
        Err(format!("2.0 只支持火红/叶绿，当前游戏为 '{game}'"))
    }
}

/// 反查扩窗与波克比窗口的进阶参数（原版 `reverse_expansion_to_ecs_values`）。
pub fn reverse_expansion_values(options: &RunOptions) -> Result<Values, String> {
    let mut values = Values::new();
    if let Some(expansion) = options.reverse_expansion {
        if !(0..=3).contains(&expansion.layers) {
            return Err("反查扩窗层数必须在0-3之间".into());
        }
        if expansion.seed_tolerances.iter().any(|&v| v < 0) {
            return Err("反查扩窗 Seed 容差不能为负数".into());
        }
        if expansion.frame_half_widths.iter().any(|&v| v < 0) {
            return Err("反查扩窗帧半宽不能为负数".into());
        }
        values.push(("扩窗层数上限", int(expansion.layers)));
        const SEED: [&str; 3] = [
            "扩窗第1层Seed容差",
            "扩窗第2层Seed容差",
            "扩窗第3层Seed容差",
        ];
        const FRAME: [&str; 3] = ["扩窗第1层帧半宽", "扩窗第2层帧半宽", "扩窗第3层帧半宽"];
        for i in 0..3 {
            values.push((SEED[i], int(expansion.seed_tolerances[i])));
            values.push((FRAME[i], int(expansion.frame_half_widths[i])));
        }
    }
    if let Some(width) = options.togepi_seed_reverse_frame_half_width {
        if width < 0 {
            return Err("波克比 Seed 反查帧半宽不能为负数".into());
        }
        values.push(("波克比野生反查帧半宽", int(width)));
    }
    Ok(values)
}

/// 入口顶部的用户参数（原版 `plan_to_user_values`），按原版顺序。
pub fn user_values(plan: &PlanSummary, options: &RunOptions) -> Result<Values, String> {
    options.validate()?;
    let expected_nx = if plan.game.ends_with("nx2") { 2 } else { 1 };
    let nx_model = options.nx_model.unwrap_or(expected_nx);
    if !(1..=2).contains(&nx_model) {
        return Err("NX 机型必须是 1 (Switch1) 或 2 (Switch2)".into());
    }
    if nx_model != expected_nx {
        return Err(format!(
            "搜索游戏 {} 必须使用 NX 机型 {expected_nx}，不能写入 {nx_model}",
            plan.game
        ));
    }
    if plan.game.contains("_jpn_") != options.japanese_starter {
        return Err(
            "日版御三家生成标志与搜索使用的 ROM 语言不一致；拒绝生成可能调用英文 Seed 表或英文标签的脚本"
                .into(),
        );
    }
    if !(0..=1).contains(&options.seed_startup_scheme) {
        return Err("Seed启动方案只能是0（当前HOME_BUFFER）或1（固定用户界面HOME）".into());
    }
    if !(0..=1).contains(&options.seed_calibration_scheme) {
        return Err("正式版 Seed校准方案只能是0（原始12轮众数）或1（实验锁定细调）".into());
    }
    if !(0..=1).contains(&options.debug_log_output) {
        return Err("输出日志模式只能是0（精简）或1（完整调试）".into());
    }
    if !(0..=1).contains(&options.frame_parity_scheme) {
        return Err("奇偶调整方案只能是0（F1/F2）或1（菜单）".into());
    }
    if options.mystery_gift_enabled && options.frame_parity_scheme != 1 {
        return Err("当前存档开启神秘礼物，生成计划的有效帧奇偶必须为方案 1".into());
    }
    reverse_expansion_values(options)?;
    let wild = plan.is_wild();
    if options.item_rng_mode && !wild {
        return Err("道具乱数模式当前仅支持野生目标".into());
    }
    let item = options.item_rng_mode && wild;
    let party_empty_slots = if item {
        if !(1..=5).contains(&options.party_empty_slots) {
            return Err("队伍空位数量必须在 1-5 之间".into());
        }
        options.party_empty_slots
    } else {
        1
    };
    if options.japanese_starter
        && (plan.category != "Starter" || ![1, 4, 7].contains(&plan.species_id))
    {
        return Err("日版御三家临时分支仅支持静态图鉴1/4/7".into());
    }
    // 日版 NX 表只有 mono_h_a：方案保持模式 0，生成工程写成专用的模式 10。
    let seed_mode = if options.japanese_starter {
        10
    } else {
        i64::from(plan.seed_mode)
    };
    checked(vec![
        ("游戏版本文本", text(game_text(&plan.game)?)),
        ("Seed模式", int(seed_mode)),
        ("NX机型", int(nx_model)),
        ("Seed校准方案", int(options.seed_calibration_scheme)),
        ("Seed启动方案", int(options.seed_startup_scheme)),
        ("调试日志输出", int(options.debug_log_output)),
        ("帧奇偶修正方案", int(options.frame_parity_scheme)),
        ("目标Seed", text(plan.seed.to_uppercase())),
        ("目标消耗帧", int(plan.advances as i64)),
        // 生成的方案以图鉴编号为准，清空模板里可能残留的名称。
        ("目标宝可梦名称", text("")),
        ("目标全国图鉴编号", int(plan.species_id)),
        ("静态或野生", text(if wild { "野生" } else { "静态" })),
        (
            "宝可梦遭遇方法",
            text(if wild {
                category_to_zh(&plan.category)
            } else {
                "草丛".into()
            }),
        ),
        (
            "宝可梦遭遇地点",
            text(if wild {
                location_to_zh(&plan.location)
            } else {
                String::new()
            }),
        ),
        ("麻痹", int(options.paralysis)),
        ("点到为止", int(options.false_swipe)),
        ("出闪后继续抓捕", int(options.continue_capture_after_shiny)),
        ("道具乱数模式", int(item)),
        ("队伍空位数量", int(party_empty_slots)),
    ])
}

/// 写进脚本前逐项复核（FR-36）：生成、`frlg.eligibility` 与清单都经过这里，结论一致。
fn checked(values: Values) -> Result<Values, String> {
    for (name, value) in &values {
        value.check(name)?;
    }
    Ok(values)
}

/// 进阶设置区的参数：反查扩窗、出闪录像与非目标闪光停止。
pub fn advanced_values(plan: &PlanSummary, options: &RunOptions) -> Result<Values, String> {
    let mut values = reverse_expansion_values(options)?;
    values.push(("出闪录像", int(options.record_shiny_video)));
    values.push((
        "非目标闪光停止",
        int(plan.is_wild() && options.stop_on_non_target_shiny),
    ));
    checked(values)
}

const ADVANCED_MARKER: &str = "# ============================进阶设置";
/// 原版 `HOME_BUFFER_ADAPTIVE_SWITCH`：HOME_BUFFER 稳定低分自适应开关。
const HOME_BUFFER_ADAPTIVE_SWITCH: &str = "HOME_BUFFER稳定低分自适应";
const OPTIONAL_USER_VALUES: [&str; 3] = ["Seed校准方案", "调试日志输出", "帧奇偶修正方案"];

/// 按原版正则替换唯一一处赋值。原版 `^\s*` 会吞掉前面的空行，这里保持一致。
fn replace_assignment(
    text: &str,
    name: &str,
    literal: &EcsLiteral,
    optional: bool,
) -> Result<String, String> {
    let pattern = Regex::new(&format!(
        r"(?m)^\s*\${}\s*=\s*[^\r\n]*$",
        regex::escape(name)
    ))
    .expect("变量名已转义");
    literal.check(name)?;
    let count = pattern.find_iter(text).count();
    if count == 0 && optional {
        return Ok(text.to_owned());
    }
    if count != 1 {
        return Err(format!(
            "2.0 模板字段 ${name} 应出现 1 次，实际为 {count} 次"
        ));
    }
    let replacement = format!("${name} = {}", literal.render());
    Ok(pattern
        .replace(text, regex::NoExpand(&replacement))
        .into_owned())
}

/// 原版 `_apply_seed_mode3_help_start_text`：模式 3 改为 STEREO/HELP/START（手柄 X）。
fn apply_seed_mode3_help_start(text: &str) -> String {
    let header = Regex::new(r"(?m)^(#\s+3\s*=\s*)stereo_r_a\b").expect("固定正则");
    let mut text = header.replace_all(text, "${1}stereo_h_start").into_owned();
    text = text.replace(
        "# Seed模式名称中的mono/stereo和h/r分别对应Sound与Button Mode。",
        "# 模式0-9均使用HELP；mono/stereo决定Sound，模式3为STEREO/HELP/START。",
    );
    for variable in ["游戏设置目标按键", "孵蛋库_目标按键"] {
        let block = Regex::new(&format!(
            r"(?m)^    IF \$Seed模式 == 3\r?\n        \${variable} = 1\r?\n    ENDIF\r?\n"
        ))
        .expect("固定正则");
        text = block.replace_all(&text, "").into_owned();
    }
    text = text.replace(
        "$Seed模式 == 0 or $Seed模式 == 1 or $Seed模式 == 3 or $Seed模式 == 4",
        "$Seed模式 == 0 or $Seed模式 == 1 or $Seed模式 == 4",
    );
    text.replace(
        "$Seed模式 == 2 or $Seed模式 == 8 or $Seed模式 == 9",
        "$Seed模式 == 2 or $Seed模式 == 3 or $Seed模式 == 8 or $Seed模式 == 9",
    )
}

/// 写入用户参数与进阶参数（原版 `configure_template_text`）。换行统一为 LF。
pub fn configure_template(
    template: &str,
    plan: &PlanSummary,
    options: &RunOptions,
) -> Result<String, String> {
    if !plan.can_start {
        return Err(format!(
            "该路线只允许搜索/生成计划，不能生成可启动的 2.0 正式脚本: {}",
            plan.route_summary
        ));
    }
    let users = user_values(plan, options)?;
    let template = apply_seed_mode3_help_start(&template.replace("\r\n", "\n"));
    let Some((user_section, remainder)) = template.split_once(ADVANCED_MARKER) else {
        return Err("2.0 模板缺少进阶设置分界标记，拒绝在未知版本中替换参数".into());
    };
    let mut configured = user_section.to_owned();
    for (name, value) in &users {
        configured = replace_assignment(
            &configured,
            name,
            value,
            OPTIONAL_USER_VALUES.contains(name),
        )?;
    }
    let mut configured = format!("{configured}{ADVANCED_MARKER}{remainder}");
    for (name, value) in advanced_values(plan, options)? {
        configured = replace_assignment(&configured, name, &value, false)?;
    }
    let configured = set_home_buffer_adaptive(&configured, options.home_buffer_adaptive_threshold)?;
    check_search_window(&configured, plan.advances)?;
    Ok(configured)
}

/// 2.0 脚本以 `$目标消耗帧 - N` 作为消耗帧搜索下界（0.0.3 为 100，TV 路线为 1000），
/// 下界为负时会在唤醒游戏之后才报错退出。这里按所选脚本自己的写法在生成时拒绝，
/// 不把界面默认值当作强制下限。脚本改用其他写法时不做此项检查。
pub fn check_search_window(configured: &str, advances: u64) -> Result<(), String> {
    let margin = |name: &str| -> Option<u64> {
        let pattern = Regex::new(&format!(
            r"(?m)^\${}\s*=\s*\$目标消耗帧\s*-\s*(\d+)\s*$",
            regex::escape(name)
        ))
        .expect("变量名已转义");
        pattern.captures(configured)?[1].parse().ok()
    };
    let threshold = Regex::new(r"(?m)^\$TV进入阈值\s*=\s*(\d+)\s*$")
        .expect("固定正则")
        .captures(configured)
        .and_then(|caps| caps[1].parse::<u64>().ok());
    let tv = threshold.is_some_and(|threshold| advances > threshold);
    let (name, label) = if tv {
        ("最小TV消耗帧", "TV 路线")
    } else {
        ("最小消耗帧", "普通路线")
    };
    if let Some(margin) = margin(name)
        && advances < margin
    {
        return Err(format!(
            "目标帧数 {advances} 小于 {margin}：2.0 脚本{label}以“目标帧数 − {margin}”作为搜索下界，\
             下界为负会在唤醒游戏后拒绝运行。请把最小帧数调到 {margin} 以上（原版界面默认 3000）后重新搜索"
        ));
    }
    Ok(())
}

/// 原版 `_apply_home_buffer_adaptive_classifier_text` 的开关部分：0.0.3 母本已内置分类器，
/// 只需把唯一一处 `$HOME_BUFFER稳定低分自适应` 显式写成 0 或 1，不沿用母本里的值。
/// 原版这里的正则没有 `^\s*`，不会吞掉前面的空行。
fn set_home_buffer_adaptive(text: &str, enabled: bool) -> Result<String, String> {
    let pattern = Regex::new(&format!(
        r"(?m)^\${}\s*=\s*[^\r\n]*$",
        regex::escape(HOME_BUFFER_ADAPTIVE_SWITCH)
    ))
    .expect("变量名已转义");
    let count = pattern.find_iter(text).count();
    if count != 1 {
        return Err(format!(
            "HOME_BUFFER 稳定低分自适应开关应出现 1 次，实际为 {count} 次"
        ));
    }
    let replacement = format!("${HOME_BUFFER_ADAPTIVE_SWITCH} = {}", u8::from(enabled));
    Ok(pattern
        .replace(text, regex::NoExpand(&replacement))
        .into_owned())
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists() {
        fs::remove_dir_all(to)?;
    }
    fs::create_dir_all(to)?;
    crate::package::no_link(from)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        // 不跟随链接：链接会把包外文件复制成普通文件，绕过脚本包校验（FR-29）。
        let meta = crate::package::no_link(&entry.path())?;
        if meta.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// 运行工程的位置与清单。
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub dir: PathBuf,
    pub main: PathBuf,
    pub manifest: Value,
}

/// 生成独立运行工程：`main.ecs`、`lib/`、`ImgLabel/` 与 `plan.json`。
///
/// `package_dir` 是用户安装的 2.0 脚本包目录；`out_dir` 若已存在会先清空其中的 `lib` 与 `ImgLabel`。
pub fn write_project(
    package_dir: &Path,
    out_dir: &Path,
    entry: Entry,
    plan: &PlanSummary,
    options: &RunOptions,
    plan_json: Value,
) -> Result<Project, String> {
    write_project_with(package_dir, out_dir, entry, plan, options, plan_json, None)
}

/// 入口脚本中与原版 `5a5383f` 生成器逐字节相同的部分：写入参数，开启预校准时再写入已存值与
/// V=2 命中标记。[`write_project_with`] 随后加上本应用的出闪处理（见 [`shiny_policy`]）。
pub fn configured_main(
    package_dir: &Path,
    entry: Entry,
    plan: &PlanSummary,
    options: &RunOptions,
    precalibration: Option<(&Context, &FrameScope, Option<&Record>)>,
) -> Result<String, String> {
    if options.japanese_starter {
        return Err("日版御三家临时模式 10 尚未接入，请关闭该选项".into());
    }
    let template_path = package_dir.join(entry.file_name());
    let template = fs::read_to_string(&template_path)
        .map_err(|e| format!("2.0 脚本包缺少所选入口 {}: {e}", template_path.display()))?;
    let mut configured =
        configure_template(template.trim_start_matches('\u{feff}'), plan, options)?;
    if let Some((context, scope, loaded)) = precalibration {
        configured = apply_runtime_text(&configured, context, scope, loaded)?;
    }
    Ok(configured)
}

/// 生成工程的全部文字，未写盘：入口与本应用改写的库（FR-37 的包检与运行资格也用它）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTexts {
    pub main: String,
    /// 改写过的库文件（相对工程目录）与全文。
    pub overrides: Vec<(&'static str, String)>,
    /// 开启目标出闪证据时的图鉴编号。
    pub target_shiny: Option<u16>,
    /// 闪光策略适用的路线：`wild` 或 `static_capture`。
    pub policy_routes: Option<&'static str>,
}

/// 按 [`write_project_with`] 的顺序得到入口与改写后的库，不写盘。
///
/// 入口脚本先由 [`configured_main`] 生成，再按顺序加上：开启预校准且为野生／定点、非道具模式时的
/// 目标出闪证据（FR-20），能力页出闪处理，野生路线的闪光策略（同时改写 17、18、20 号库，FR-14、FR-19），
/// 定点可抓捕目标的抓捕时差判闪与选球补丁（改写 18、20 号库，FR-26）。
pub fn project_texts(
    package_dir: &Path,
    entry: Entry,
    plan: &PlanSummary,
    options: &RunOptions,
    precalibration: Option<(&Context, &FrameScope, Option<&Record>)>,
) -> Result<ProjectTexts, String> {
    let mut configured = configured_main(package_dir, entry, plan, options, precalibration)?;
    let mut after_summary = Vec::new();
    let mut target_shiny = None;
    if let Some((context, scope, _)) = precalibration
        && target_shiny_enabled(context, options.item_rng_mode)
    {
        configured = apply_target_shiny_text(&configured, context, scope, plan.species_id)?;
        after_summary.push(TARGET_SHINY_SUMMARY_CALL.to_owned());
        target_shiny = Some(plan.species_id);
    }
    configured = shiny_policy::add_summary_shiny_actions(&configured, &after_summary)?;
    // 野生路线：三处出闪证据共用 20 号库的闪光策略（FR-14、FR-19）。
    // 定点可抓捕目标同样经 18 号库投球，时差判闪与选球补丁一并生效（FR-26）。
    let read_lib = |name: &str| {
        crate::package::no_link(&package_dir.join(name))
            .and_then(|_| ecs_assets::TextDocument::read(package_dir.join(name)))
            .map(|doc| doc.text().to_owned())
            .map_err(|e| format!("2.0 脚本包缺少 {name}: {e}"))
    };
    let mut overrides = Vec::new();
    let mut policy_routes = None;
    if plan.is_wild() {
        let libs = shiny_policy::LIB_FILES.map(read_lib);
        let [wild, capture, detector] = libs;
        let patched = shiny_policy::configure_wild(&configured, [&wild?, &capture?, &detector?])?;
        configured = patched.main;
        overrides = shiny_policy::LIB_FILES
            .into_iter()
            .zip(patched.libs)
            .collect();
        policy_routes = Some("wild");
    } else if CAPTURE_REQUIREMENT_SPECIES.contains(&plan.species_id) {
        let [capture, detector] = shiny_policy::CAPTURE_LIB_FILES.map(read_lib);
        let patched = shiny_policy::configure_capture([&capture?, &detector?])?;
        overrides = shiny_policy::CAPTURE_LIB_FILES
            .into_iter()
            .zip(patched)
            .collect();
        policy_routes = Some("static_capture");
    }
    Ok(ProjectTexts {
        main: configured,
        overrides,
        target_shiny,
        policy_routes,
    })
}

/// 同 [`write_project`]，`precalibration` 为开启“命中后更新预校准”时的上下文与已存记录。
/// 文字由 [`project_texts`] 生成。
pub fn write_project_with(
    package_dir: &Path,
    out_dir: &Path,
    entry: Entry,
    plan: &PlanSummary,
    options: &RunOptions,
    plan_json: Value,
    precalibration: Option<(&Context, &FrameScope, Option<&Record>)>,
) -> Result<Project, String> {
    let ProjectTexts {
        main: configured,
        overrides,
        target_shiny,
        policy_routes,
    } = project_texts(package_dir, entry, plan, options, precalibration)?;
    fs::create_dir_all(out_dir).map_err(|e| format!("无法创建运行工程目录: {e}"))?;
    let main = out_dir.join("main.ecs");
    fs::write(&main, &configured).map_err(|e| format!("无法写入 main.ecs: {e}"))?;
    for directory in ["lib", "ImgLabel"] {
        let source = package_dir.join(directory);
        if !source.is_dir() {
            return Err(format!("2.0 脚本包缺少 {directory} 目录"));
        }
        copy_tree(&source, &out_dir.join(directory))
            .map_err(|e| format!("复制 {directory} 失败: {e}"))?;
    }
    for (name, text) in &overrides {
        fs::write(out_dir.join(name), text).map_err(|e| format!("无法写入 {name}: {e}"))?;
    }
    let sha = |text: &str| -> String {
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let non_target_shiny = (!overrides.is_empty()).then(|| {
        let mut files = serde_json::Map::new();
        files.insert("main.ecs".into(), json!(sha(&configured)));
        for (name, text) in &overrides {
            files.insert((*name).into(), json!(sha(text)));
        }
        json!({
            "policy": shiny_policy::POLICY,
            "routes": policy_routes,
            "origin": "application_authored",
            "files": files,
        })
    });
    let users = user_values(plan, options)?;
    let advanced = advanced_values(plan, options)?;
    let manifest = json!({
        "schema": "frlg-run-project/v1",
        "source": package_dir.display().to_string(),
        "template": entry.file_name(),
        "plan": plan_json,
        "user_values": users.iter().map(|(k, v)| (k.to_string(), v.to_json())).collect::<serde_json::Map<_, _>>(),
        "advanced_values": advanced.iter().map(|(k, v)| (k.to_string(), v.to_json())).collect::<serde_json::Map<_, _>>(),
        "precalibration": {
            "enabled": precalibration.is_some(),
            "context_key": precalibration.map(|(context, _, _)| context.key()),
            "frame_scope": precalibration.map(|(_, scope, _)| scope.to_json()),
            "frame_enabled": precalibration.map(|(context, _, _)| context.frame_enabled()),
            "loaded": precalibration.and_then(|(_, _, loaded)| loaded).map(|r| json!({
                "seed_ns1": r.seed_ns1, "seed_ns2": r.seed_ns2, "frame_ns1": r.frame_ns1, "frame_ns2": r.frame_ns2,
            })),
            "target_shiny_success": {
                "enabled": target_shiny.is_some(),
                "species_id": plan.species_id,
            },
        },
        "runtime_overrides": {"non_target_shiny": non_target_shiny},
    });
    fs::write(
        out_dir.join("plan.json"),
        serde_json::to_string_pretty(&manifest).expect("JSON 可序列化"),
    )
    .map_err(|e| format!("无法写入 plan.json: {e}"))?;
    Ok(Project {
        dir: out_dir.to_owned(),
        main,
        manifest,
    })
}
