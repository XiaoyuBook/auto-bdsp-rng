//! 自动定点和 TID 的只读预检与原子准入。

use arbiter::{
    AutomationRunSlot, ReadinessCheckItem, ReadinessCheckStatus, ReadinessChecker,
    ReadinessDecision, StopPlan,
};
use bdsp_actions::blink::{BlinkCaptureConfig, EyeTemplate};
use bdsp_config_store::{
    configs::{HuntConfig, LoopMode, StartPoint, TidConfig, validate_stat_bounds},
    seed_config::SeedKind,
};
use bdsp_ledger::{AbilityFilter, HuntTarget, TargetFilter};
use bdsp_rng::{
    SeedPair64,
    species::{GameVersion, NATURES, encounter, filter_characteristic_ids},
};
use serde_json::Value;

use crate::{
    hunt::HuntRecipe,
    ports::WorkflowFailure,
    scripts::{ADVANCE_PARAMETER, FrozenScript, FrozenScripts, SWITCH_LOCAL, TELEPORT_PARAMETER},
};

/// SPEC-09: 与原版 `auto_rng_panel.py` 及前端摘要口径一致，仅当至少一组条件
/// 真正收窄了身高或体重（非全范围 `[0, 255]`）时才视为启用体型筛选；
/// 避免配置中残留 `[0, 255]` 时误触发双表搜索和 `$精灵切换开关` 预检。
pub(crate) fn has_body_filters(target: &HuntTarget) -> bool {
    let narrows_size =
        |range: Option<[u8; 2]>| range.is_some_and(|[lo, hi]| lo > 0 || hi < u8::MAX);
    target
        .groups
        .iter()
        .any(|group| narrows_size(group.height) || narrows_size(group.weight))
}

pub(crate) fn uses_teleport_slot(species: u32) -> bool {
    matches!(species, 481 | 488)
}

/// SPEC-02/05：已启用过场时，按本轮冻结的 Delay 和脚本内等待（均为帧）检查最晚触发点。
/// 触发点恰好在预留边界时会直接过场。无有效触发点时无需额外过帧。
pub(crate) fn needs_transition_advance(config: &HuntConfig, delay: i64, flash: u64) -> bool {
    config.transition_reserve > 0
        && u64::from(config.range)
            .saturating_sub(delay.max(0) as u64)
            .saturating_sub(flash)
            > u64::from(config.transition_reserve)
}

/// 请求方所观察到的设备代数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceGeneration {
    pub video: u64,
    pub controller: u64,
}

/// 可选关联字段，预检原样回显，供前端丢弃旧响应。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreflightRequest {
    pub request_id: Option<String>,
    pub config_revision: Option<u64>,
    pub device_generation: Option<DeviceGeneration>,
}

/// 已按显示顺序排列的检查结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreflightResult {
    pub request_id: Option<String>,
    pub config_revision: Option<u64>,
    pub device_generation: Option<DeviceGeneration>,
    pub items: Vec<ReadinessCheckItem>,
}

impl PreflightResult {
    /// 仅必需项缺失时阻塞运行。真正签发时还要竞争运行槽位。
    pub fn ready(&self) -> bool {
        !self
            .items
            .iter()
            .any(|item| item.required && item.status == ReadinessCheckStatus::Missing)
    }
}

/// 宿主采样的只读设备状态。`video_size` 为已就绪画面的原始像素尺寸。
#[derive(Clone, Copy, Debug)]
pub struct PreflightDevices {
    pub generation: DeviceGeneration,
    pub video_size: Option<(u32, u32)>,
    pub controller_ready: bool,
    pub ocr_ready: bool,
}

/// 已投影到源像素且预编译为 NCC 的测种模板。
#[derive(Clone, Copy, Debug)]
pub struct TemplateReadiness<'a> {
    pub kind: SeedKind,
    pub template: &'a EyeTemplate,
    pub capture: BlinkCaptureConfig,
}

/// 定点预检使用提交的配置和与该版本匹配的准备结果，不会再次读取磁盘资产。
pub struct HuntPreflight<'a> {
    pub request: &'a PreflightRequest,
    pub devices: PreflightDevices,
    pub config: &'a HuntConfig,
    pub version: GameVersion,
    pub template: Option<TemplateReadiness<'a>>,
    pub transition_template: Option<TemplateReadiness<'a>>,
    pub scripts: &'a FrozenScripts,
    /// 由该物种和配方对应的样本估算，单位为帧。
    pub estimated_delay: Option<i64>,
    /// SPEC-08：本次显式提交的 Delay 更新中首个非法项的说明（可能属于其他物种），
    /// 由网关按保存与启动相同的校验求得。存在时 Delay 检查项判为缺失。
    pub delay_update_issue: Option<String>,
    /// `Correction` 起点要求非全零 Seed，推进量单位为帧。
    pub existing_seed: Option<(SeedPair64, u64)>,
}

/// SPEC-24：取名结果由玩家核对。只有脚本自身的文字标签才需要 OCR 引擎。
pub struct TidPreflight<'a> {
    pub request: &'a PreflightRequest,
    pub devices: PreflightDevices,
    pub config: &'a TidConfig,
    pub template: Option<TemplateReadiness<'a>>,
    pub scripts: &'a FrozenScripts,
}

/// 生成定点预检结果，不竞争槽位且不发设备报文。
pub fn hunt_preflight(ctx: &HuntPreflight<'_>) -> PreflightResult {
    response(ctx.request, hunt_checker(ctx.config).check(ctx))
}

/// 生成 TID 预检结果，不竞争槽位且不发设备报文。
pub fn tid_preflight(ctx: &TidPreflight<'_>) -> PreflightResult {
    response(ctx.request, tid_checker().check(ctx))
}

/// 对即将进入 `Preparing` 的定点配置再次执行预检，并原子竞争运行槽位。
pub fn prepare_hunt(
    ctx: &HuntPreflight<'_>,
    slot: &AutomationRunSlot,
    plan: StopPlan,
) -> ReadinessDecision {
    hunt_checker(ctx.config).check_and_prepare(ctx, slot, plan)
}

/// 对即将进入 `Preparing` 的 TID 配置再次执行预检，并原子竞争运行槽位。
pub fn prepare_tid(
    ctx: &TidPreflight<'_>,
    slot: &AutomationRunSlot,
    plan: StopPlan,
) -> ReadinessDecision {
    tid_checker().check_and_prepare(ctx, slot, plan)
}

fn response(request: &PreflightRequest, items: Vec<ReadinessCheckItem>) -> PreflightResult {
    PreflightResult {
        request_id: request.request_id.clone(),
        config_revision: request.config_revision,
        device_generation: request.device_generation,
        items,
    }
}

/// 将 DTO 筛选转换为可冻结的账本目标，拒绝无效物种、空条件列表、越界值和倒置区间。
pub fn decode_target(
    config: &bdsp_config_store::configs::HuntTarget,
) -> Result<HuntTarget, WorkflowFailure> {
    let species = u16::try_from(config.species)
        .ok()
        .filter(|species| *species != 0)
        .ok_or_else(|| WorkflowFailure::script("请选择有效的定点物种"))?;
    // SPEC-08/21：普通定点与托管按列表冻结并记录所有命中组。原版的展示行数和
    // 独立定点表的 32 位掩码均不限制自动任务，非空时须逐组校验至最后一组。
    if config.groups.is_empty() {
        return Err(WorkflowFailure::script("请至少设置一组目标条件"));
    }
    let groups = config
        .groups
        .iter()
        .map(|group| {
            let filter: TargetFilter = serde_json::from_value(Value::Object(group.clone()))
                .map_err(WorkflowFailure::script)?;
            // SPEC-21：只核对本轮真正生效的编号或名称，不能用失效的旧译名阻止有效编号。
            filter_characteristic_ids(&filter.characteristic_ids, &filter.characteristics)
                .map_err(WorkflowFailure::script)?;
            let min = filter.iv_min.unwrap_or([0; 6]);
            let max = filter.iv_max.unwrap_or([31; 6]);
            // SPEC-21：直接构造或下一轮冻结的目标也要遵守保存时的能力值范围。
            validate_stat_bounds(
                filter.stat_min.unwrap_or_default(),
                filter.stat_max.unwrap_or_default(),
            )
            .map_err(WorkflowFailure::script)?;
            if min
                .into_iter()
                .zip(max)
                .any(|(low, high)| low > high || high > 31)
                || [filter.height, filter.weight]
                    .into_iter()
                    .flatten()
                    .any(|[low, high]| low > high)
                || filter
                    .natures
                    .iter()
                    .any(|name| !NATURES.contains(&name.trim()))
                || matches!(filter.ability, Some(AbilityFilter::Index(3..)))
            {
                return Err(WorkflowFailure::script("目标条件包含无效索引或区间"));
            }
            Ok(filter)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(HuntTarget { species, groups })
}

fn hunt_checker<'a>(config: &HuntConfig) -> ReadinessChecker<HuntPreflight<'a>> {
    // SPEC-08：一次解析绑定所有检查。未注册物种由目标项明确拒绝，不能按普通脚本放行。
    let resolved = HuntRecipe::resolve(config);
    let custom = matches!(resolved, Ok(HuntRecipe::Custom));
    let valid_recipe = resolved.is_ok();
    let managed = resolved.ok().and_then(HuntRecipe::managed);
    let spec = managed.map(|r| r.spec());
    let mut checker = ReadinessChecker::<HuntPreflight<'a>>::default();
    checker.register(move |ctx| {
        let target = decode_target(&ctx.config.target).and_then(|target| {
            let found = encounter(target.species, ctx.version).is_some();
            if found && valid_recipe {
                Ok(())
            } else {
                Err(WorkflowFailure::script("所选版本或配方不支持该物种"))
            }
        });
        let issue = target.err().map(|error| error.message);
        Some(check_item(
            "target",
            "目标精灵",
            true,
            issue,
            "添加目标条件",
        ))
    });
    checker.register(move |ctx| {
        let config = ctx.config;
        let threshold = if managed.is_some() {
            config.starter_shiny_threshold_sec
        } else {
            config.shiny_threshold_sec
        };
        // SPEC-12/19：启动检查与后续轮次冻结使用同一判闪边界。
        let valid = managed
            .map_or(HuntRecipe::Custom, HuntRecipe::Managed)
            .valid_threshold(threshold, config.escape_continue)
            && managed.is_none_or(|r| r.allows_start(config.start))
            && config.range <= 1_000_000_000
            && config.max_wait <= 1_000_000_000
            && config.reverse_window <= 10_000
            && !matches!(config.loop_mode, LoopMode::Count { count: 0 });
        Some(condition(
            "parameters",
            "运行参数",
            true,
            valid,
            "请检查起点、范围、循环次数或判闪阈值",
            "调整运行参数",
        ))
    });
    checker.register(move |ctx| {
        let issue = ctx
            .delay_update_issue
            .clone()
            .or_else(|| match ctx.estimated_delay {
                Some(delay) if delay >= 0 => managed
                    .and_then(|r| r.validate_delay(delay).err())
                    .map(|e| e.message),
                _ => Some("Delay 估算不可用".to_owned()),
            });
        Some(check_item(
            "delay",
            "Delay 策略",
            true,
            issue,
            "调整 Delay 策略",
        ))
    });
    checker.register(move |ctx| Some(video_item(ctx.request, ctx.devices)));
    checker.register(move |ctx| Some(controller_item(ctx.request, ctx.devices)));
    checker.register(move |ctx| {
        (ctx.config.start == StartPoint::Correction).then(|| {
            condition(
                "existingSeed",
                "已有 Seed",
                true,
                ctx.existing_seed
                    .is_some_and(|(seed, _)| seed != SeedPair64(0, 0)),
                "校正需要非全零的已有 Seed",
                "输入已有 Seed",
            )
        })
    });
    checker.register(move |ctx| {
        Some(template_item(
            "seedConfig",
            "Seed 配置",
            ctx.template,
            ctx.devices,
            spec.map_or(SeedKind::Normal, |spec| spec.seed.1),
        ))
    });
    checker.register(move |ctx| {
        transition_configured(ctx, custom).then(|| {
            template_item(
                "transitionConfig",
                "过场 Seed 配置",
                ctx.transition_template,
                ctx.devices,
                SeedKind::Transition,
            )
        })
    });
    checker.register(move |ctx| {
        // SPEC-10: 从玩家现场起步可完成首轮，未配脚本时只禁止重开。
        let required = ctx.config.start == StartPoint::Script;
        Some(script_item(
            ctx.scripts.get("seed"),
            ctx.devices,
            "seed",
            "测种脚本",
            required,
        ))
    });
    checker.register(move |ctx| {
        custom.then(|| {
            let issue = match ctx.scripts.get("shiny") {
                None => Some("撞闪脚本未选择或编译失败".into()),
                Some(script)
                    if sync_enabled(ctx.config)
                        && uses_teleport_slot(ctx.config.target.species)
                        && !script.has_integer_teleport_parameter =>
                {
                    // SPEC-09: 同一撞闪脚本按实际队首选择瞬移手；只有两种游走精灵会注入槽位。
                    Some(format!("撞闪脚本须声明固定整数参数 {TELEPORT_PARAMETER}"))
                }
                Some(script) => script.missing_ocr(ctx.devices.ocr_ready),
            };
            check_item(
                "shiny",
                "撞闪脚本",
                true,
                issue,
                "选择可编译且参数齐全的撞闪脚本",
            )
        })
    });
    checker.register(move |ctx| {
        custom.then(|| {
            let script = ctx.scripts.get("advance");
            // SPEC-05/21：首轮测种前还不知道目标，最大等待须覆盖从 0 到搜索上限的整个区间
            // 才允许原地等待。等于上限足够，已选的脚本仍须验证可编译且能注入推进量。
            let chosen = selected(ctx, "advance") || script.is_some();
            let transition = transition_configured(ctx, custom);
            let transition_advance = transition
                && needs_transition_advance(
                    ctx.config,
                    ctx.estimated_delay.unwrap_or_default(),
                    ctx.scripts.get("shiny").map_or(0, |s| s.script_wait_frames),
                );
            let required = chosen || ctx.config.max_wait < ctx.config.range || transition_advance;
            let issue = match script {
                None if chosen => Some("过帧脚本文件不存在或编译失败".into()),
                None if transition_advance => Some("最晚触发帧超过过场预留，请选择过帧脚本".into()),
                None if required => Some(format!(
                    "请选择过帧脚本，或将最大等待调至不低于搜索上限（{} 帧）",
                    ctx.config.range
                )),
                None => Some("最大等待已覆盖搜索上限，可原地等待".into()),
                Some(script) => {
                    // SPEC-05/09：体型筛选才可能锁定另一表。只有实际会被改写的开关参与准入，
                    // 预留为零时不能因残留过场路径误拒普通脚本。
                    let switch = sync_enabled(ctx.config)
                        && decode_target(&ctx.config.target)
                            .is_ok_and(|target| has_body_filters(&target));
                    script.missing_advance_input(transition, switch).map(|name| {
                        if name == SWITCH_LOCAL {
                            format!("过帧脚本须声明整数开关 {SWITCH_LOCAL}")
                        } else {
                            format!("过帧脚本须在主流程中声明一次可注入的整数参数 {ADVANCE_PARAMETER}")
                        }
                    }).or_else(|| script.missing_ocr(ctx.devices.ocr_ready))
                }
            };
            check_item(
                "advance",
                "过帧脚本",
                required,
                issue,
                "选择可编译且参数齐全的过帧脚本",
            )
        })
    });
    checker.register(move |ctx| {
        Some(script_item(
            ctx.scripts.get("reverse"),
            ctx.devices,
            "reverse",
            "捕捉反查脚本",
            spec.map_or_else(|| selected(ctx, "reverse"), |spec| spec.requires_summary),
        ))
    });
    checker.register(move |ctx| {
        transition_configured(ctx, custom).then(|| {
            script_item(
                ctx.scripts.get("transition"),
                ctx.devices,
                "transition",
                "过场脚本",
                true,
            )
        })
    });
    checker.register(move |ctx| {
        // SPEC-19: 未选逃跑脚本时允许正常收尾，反查槽独立生效。
        (custom && ctx.config.escape_continue && selected(ctx, "escape")).then(|| {
            script_item(
                ctx.scripts.get("escape"),
                ctx.devices,
                "escape",
                "逃跑脚本",
                true,
            )
        })
    });
    checker.register(move |ctx| {
        if !custom {
            return None;
        }
        let mode = ctx.config.sync_mode.as_str();
        let valid = mode == "off"
            || (matches!(mode, "sync" | "noSync")
                && NATURES.contains(&ctx.config.sync_nature.trim()));
        // SPEC-09: 两种初始队首状态都要验证同步性格，曾保存的独立同步槽不参与准入。
        Some(condition(
            "syncMode",
            "同步模式",
            true,
            valid,
            "请选择有效的同步模式和性格",
            "调整同步设置",
        ))
    });
    checker.register(move |ctx| {
        let needs_ocr = spec.map_or(ctx.config.shiny_threshold_sec > 0.0, |s| s.requires_ocr)
            || ctx.scripts.contains_key("reverse");
        needs_ocr.then(|| {
            condition(
                "ocr",
                "OCR 引擎",
                true,
                ctx.devices.ocr_ready,
                "判闪、反查或御三家对话需要 OCR",
                "配置 OCR 引擎",
            )
        })
    });
    checker.register(move |ctx| {
        let spec = spec?;
        let (id, label) = spec.script_check;
        let ready = spec
            .scripts
            .iter()
            // SPEC-10：直接从当前画面捕获时，测种脚本只在重开才需要。
            .all(|(slot, _)| {
                !spec.requires_slot(slot, ctx.config.start) || ctx.scripts.contains_key(*slot)
            });
        Some(condition(
            id,
            label,
            true,
            ready,
            "内置测种或反查脚本编译失败",
            "检查内置脚本资源",
        ))
    });
    checker
}

fn tid_checker<'a>() -> ReadinessChecker<TidPreflight<'a>> {
    let mut checker = ReadinessChecker::<TidPreflight<'a>>::default();
    checker.register(|ctx| {
        Some(condition(
            "targets",
            "目标 Display TID",
            true,
            !ctx.config.targets.is_empty() && ctx.config.targets.iter().all(|tid| *tid <= 999_999),
            "至少需要一个 0 至 999999 的目标号码",
            "添加目标号码",
        ))
    });
    checker.register(|ctx| {
        Some(condition(
            "parameters",
            "运行参数",
            true,
            ctx.config.start != StartPoint::Correction
                && ctx.config.capture_retries <= 99
                // SPEC-22: 启动门禁和运行器接受同一上限，避免拦住大范围目标搜索。
                && ctx.config.range <= crate::tid::TID_SEARCH_LIMIT
                && ctx.config.delay <= 1_000_000_000
                && !matches!(ctx.config.loop_mode, LoopMode::Count { count } if !(1..=9_999).contains(&count)),
            "请检查起点、范围（最多 10 亿帧）、循环次数或重试次数",
            "调整运行参数",
        ))
    });
    checker.register(|ctx| Some(video_item(ctx.request, ctx.devices)));
    checker.register(|ctx| Some(controller_item(ctx.request, ctx.devices)));
    checker.register(|ctx| {
        Some(template_item(
            "seedConfig",
            "TID Seed 配置",
            ctx.template,
            ctx.devices,
            SeedKind::Tid,
        ))
    });
    checker.register(|ctx| {
        Some(script_item(
            ctx.scripts.get("seed"),
            ctx.devices,
            "tidSeed",
            "TID 测种脚本",
            // SPEC-13: 直接捕获可先完成首轮；未配测种脚本时只禁止启动下一轮。
            ctx.config.start == StartPoint::Script,
        ))
    });
    checker.register(|ctx| {
        Some(script_item(
            ctx.scripts.get("naming"),
            ctx.devices,
            "tidNaming",
            "取名脚本",
            true,
        ))
    });
    checker
}

fn sync_enabled(config: &HuntConfig) -> bool {
    matches!(config.sync_mode.as_str(), "sync" | "noSync")
}

fn selected(ctx: &HuntPreflight<'_>, slot: &str) -> bool {
    ctx.config
        .scripts
        .get(slot)
        .and_then(Option::as_ref)
        .is_some_and(|path| !path.trim().is_empty())
}

fn transition_configured(ctx: &HuntPreflight<'_>, custom: bool) -> bool {
    // SPEC-02: 预留为零不进过场，残留的路径或模板不应阻塞普通过帧。
    ctx.config.transition_reserve > 0
        && custom
        && (selected(ctx, "transition") || ctx.scripts.contains_key("transition"))
}

fn video_item(request: &PreflightRequest, devices: PreflightDevices) -> ReadinessCheckItem {
    let same_gen = request
        .device_generation
        .is_none_or(|expected| expected.video == devices.generation.video);
    condition(
        "video",
        "视频源",
        true,
        same_gen && devices.video_size.is_some_and(|(w, h)| w >= 2 && h >= 2),
        "视频未就绪或已经换代",
        "连接视频源并等待画面",
    )
}

fn controller_item(request: &PreflightRequest, devices: PreflightDevices) -> ReadinessCheckItem {
    let same_gen = request
        .device_generation
        .is_none_or(|expected| expected.controller == devices.generation.controller);
    condition(
        "easycon",
        "伊机控",
        true,
        same_gen && devices.controller_ready,
        "伊机控未就绪或已换代",
        "连接伊机控并停止占用手柄的任务",
    )
}

fn template_item(
    id: &str,
    label: &str,
    seed: Option<TemplateReadiness<'_>>,
    devices: PreflightDevices,
    kind: SeedKind,
) -> ReadinessCheckItem {
    let issue = match (seed, devices.video_size) {
        (Some(seed), Some(size)) => {
            let cfg = seed.capture;
            // SPEC-15: 预检与手动采集同用闭区间及源像素边界，避免发键后才发现无法匹配。
            if seed.kind != kind || !(0.0..=1.0).contains(&cfg.threshold) || cfg.timeout_ms == 0 {
                Some("模板类型、阈值或采集超时无效".into())
            } else {
                seed.template
                    .validate_region(cfg.region, size)
                    .err()
                    .map(|error| error.to_string())
            }
        }
        _ => Some("模板或当前视频尺寸不可用".into()),
    };
    check_item(id, label, true, issue, "编辑当前用途的 Seed 配置")
}

fn script_item(
    script: Option<&FrozenScript>,
    devices: PreflightDevices,
    id: &str,
    label: &str,
    required: bool,
) -> ReadinessCheckItem {
    // SPEC-10/13/24/30：缺少文字识别能力沿用该槽的必选或可选规则。直接捕获时
    // 测种槽只警告，不能因为下一轮重开的资源不足而拒绝玩家当前画面。
    let issue = match script {
        None => Some("脚本未选择或编译失败".into()),
        Some(script) => script
            .missing_ocr(devices.ocr_ready)
            .map(|reason| match (required, id) {
                (false, "seed" | "tidSeed") => format!("{reason}，本次只能运行首轮"),
                _ => reason,
            }),
    };
    check_item(id, label, required, issue, "选择可编译的脚本")
}

fn condition(
    id: &str,
    label: &str,
    required: bool,
    valid: bool,
    why: &str,
    fix: &str,
) -> ReadinessCheckItem {
    check_item(id, label, required, (!valid).then(|| why.to_string()), fix)
}

fn check_item(
    id: &str,
    label: &str,
    required: bool,
    issue: Option<String>,
    fix: &str,
) -> ReadinessCheckItem {
    let status = match (issue.is_some(), required) {
        (false, _) => ReadinessCheckStatus::Ok,
        (true, true) => ReadinessCheckStatus::Missing,
        (true, false) => ReadinessCheckStatus::Warn,
    };
    ReadinessCheckItem {
        id: id.to_string(),
        label: label.to_string(),
        required,
        status,
        fix: issue.as_ref().map(|_| fix.to_string()),
        why: issue.unwrap_or_else(|| "已就绪".into()),
    }
}
