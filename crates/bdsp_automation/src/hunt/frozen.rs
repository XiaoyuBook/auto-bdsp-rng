use super::candidate::{lexicon_index, rng_filter};
use crate::{
    ports::WorkflowFailure, preflight::uses_teleport_slot, scripts::FrozenScripts,
    starter::ManagedRecipe,
};
use bdsp_actions::{
    blink::{BlinkCaptureConfig, EyeTemplate},
    ocr_panels::SummaryRegions,
    video_hub::RectPx,
};
use bdsp_config_store::configs::{HuntConfig, StartPoint};
use bdsp_ledger::{RoundFrozen, TaskKind};
use bdsp_rng::{
    SeedPair64,
    blink::TimelineConfig,
    generator::{Lead, TrainerProfile},
    species::{NATURES, encounter},
};

/// 预检构建的眼睛模板和测种时序。区域为原图像素，采集预算为毫秒。
#[derive(Clone, Debug)]
pub struct HuntSeedTemplate {
    pub template: EyeTemplate,
    pub capture: BlinkCaptureConfig,
    pub npc: u8,
    pub one_pk_npc: bool,
    /// 过场校正后使用的冻结时间线，白屏延迟以秒计，推进补偿以帧计。
    pub timeline: TimelineConfig,
}

/// 冻结的判闪及反查区域。所有矩形均为原图像素。
#[derive(Clone, Copy, Debug, Default)]
pub struct HuntOcrRegions {
    /// 两段对话的共用 OCR 区域，缺省时使用检测到的白底框。
    pub dialog: Option<RectPx>,
    /// 御三家第二段战斗按钮框，缺省时使用动作侧的战斗框探针。
    pub starter_battle: Option<RectPx>,
    /// 反查双页所用区域，配置 `reverse` 脚本时需要提供。
    pub summary: Option<SummaryRegions>,
}

/// 本次运行所需的已加载输入。在启动准入期解析并编译，运行器不访问原始脚本和模板文件。
pub struct HuntPreparation {
    pub scripts: FrozenScripts,
    pub seed: HuntSeedTemplate,
    pub transition: Option<HuntSeedTemplate>,
    pub profile: TrainerProfile,
    pub first_round: RoundFrozen,
    /// 校正入口的原始 Seed 和绝对推进提示，单位为帧。
    pub existing_seed: Option<(SeedPair64, u64)>,
    pub video_generation: u64,
    pub controller_generation: u64,
    pub ocr_regions: HuntOcrRegions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HuntRecipe {
    Custom,
    Managed(ManagedRecipe),
}

impl HuntRecipe {
    /// SPEC-08：入口、预检和运行共用此解析。显式托管但未注册的物种必须拒绝。
    pub fn resolve(config: &HuntConfig) -> Result<Self, WorkflowFailure> {
        if !config.starter_auto {
            return Ok(Self::Custom);
        }
        ManagedRecipe::from_species(config.target.species)
            .map(Self::Managed)
            .ok_or_else(|| WorkflowFailure::script("当前物种没有可用的托管配方"))
    }

    /// 返回已绑定目标物种的动作实现，自定义脚本无需托管资源。
    pub fn managed(self) -> Option<ManagedRecipe> {
        match self {
            Self::Managed(recipe) => Some(recipe),
            Self::Custom => None,
        }
    }

    /// 仅对已解析的入口判断模式，不能用它把解析错误降级为自定义脚本。
    pub fn is_managed(self) -> bool {
        self.managed().is_some()
    }

    // SPEC-12/19：主动关闭判闪只适用于不续搜的普通定点。后续轮次也必须守住准入条件。
    pub(crate) fn valid_threshold(self, seconds: f64, escape: bool) -> bool {
        (0.0..=300.0).contains(&seconds)
            && (seconds > 0.0 || !(escape || self.managed().is_some_and(|r| r.spec().requires_ocr)))
    }

    /// 准入、账本、测种广播使用相同的任务类型。
    pub fn kind(self) -> TaskKind {
        self.managed()
            .map_or(TaskKind::Hunt, |recipe| recipe.spec().kind)
    }
}

/// 已冻结的运行配置。`new` 校验物种、起点、首轮 Delay 及配方必需的脚本。
pub struct HuntRunFrozen {
    pub(super) config: HuntConfig,
    pub(super) prepared: HuntPreparation,
    pub(super) encounter: bdsp_rng::species::Encounter,
    pub(super) recipe: HuntRecipe,
    pub(super) sync_lead: Option<Lead>,
    pub(super) wait_frames: u64,
}

impl HuntRunFrozen {
    /// 从已提交的启动配置与预检素材冻结。素材不全或参数非法时返回 `ScriptError`。
    pub fn new(
        config: &HuntConfig,
        mut prepared: HuntPreparation,
    ) -> Result<Self, WorkflowFailure> {
        let species = u16::try_from(config.target.species).map_err(WorkflowFailure::script)?;
        let encounter = *encounter(species, prepared.profile.version)
            .ok_or_else(|| WorkflowFailure::script("没有适用于当前版本的定点物种预设"))?;
        let recipe = HuntRecipe::resolve(config)?;
        if let Some(managed) = recipe.managed() {
            if !managed.allows_start(config.start) {
                return Err(WorkflowFailure::script("托管配方需要从新测种交接"));
            }
            // SPEC-08：内置资源必须真实冻结，不能由空槽或玩家选择的同名脚本替代。
            for &(slot, _) in managed.spec().scripts {
                if managed.spec().requires_slot(slot, config.start)
                    && !prepared.scripts.contains_key(slot)
                {
                    return Err(WorkflowFailure::script(format!("缺少内置 {slot} 脚本")));
                }
            }
        } else if !prepared.scripts.contains_key("shiny") {
            return Err(WorkflowFailure::script("没有配置撞闪脚本"));
        }
        if config.start == StartPoint::Script && !prepared.scripts.contains_key("seed") {
            return Err(WorkflowFailure::script("脚本起点需要测种脚本"));
        }
        if config.start == StartPoint::Correction && prepared.existing_seed.is_none() {
            return Err(WorkflowFailure::script("校正入口需要已有 Seed"));
        }
        if (prepared.scripts.contains_key("reverse")
            || recipe.managed().is_some_and(|r| r.spec().requires_summary))
            && prepared.ocr_regions.summary.is_none()
        {
            return Err(WorkflowFailure::script(
                "反查脚本需要训练家笔记和能力页 OCR 区域",
            ));
        }
        if config.transition_reserve > 0
            && !matches!(recipe, HuntRecipe::Managed(_))
            && prepared.scripts.contains_key("transition") != prepared.transition.is_some()
        {
            return Err(WorkflowFailure::script("过场脚本和过场模板需要配套设置"));
        }
        // SPEC-09: 两种初始队首共用原版撞闪和过帧脚本，历史同步槽不参与运行。
        let sync_lead = match config.sync_mode.as_str() {
            "sync" | "noSync" if !matches!(recipe, HuntRecipe::Managed(_)) => {
                if uses_teleport_slot(config.target.species)
                    && let Some(issue) = prepared.scripts["shiny"].teleport_issue()
                {
                    return Err(WorkflowFailure::script(issue));
                }
                Some(Lead::Synchronize(
                    lexicon_index(&NATURES, &config.sync_nature)
                        .ok_or_else(|| WorkflowFailure::script("请选择有效的同步性格"))?,
                ))
            }
            "off" | "noSync" | "sync" => None,
            _ => return Err(WorkflowFailure::script("同步模式无效")),
        };
        let wait_frames = if matches!(recipe, HuntRecipe::Managed(_)) {
            0
        } else {
            prepared.scripts["shiny"].script_wait_frames
        };
        prepared.first_round.script_wait_frames = wait_frames;
        validate_round(
            &prepared.first_round,
            species,
            recipe,
            config.escape_continue,
        )?;
        Ok(Self {
            config: config.clone(),
            prepared,
            encounter,
            recipe,
            sync_lead,
            wait_frames,
        })
    }

    /// 读取冻结的配方类型。
    pub fn recipe(&self) -> HuntRecipe {
        self.recipe
    }
}

pub(super) fn validate_round(
    round: &RoundFrozen,
    species: u16,
    recipe: HuntRecipe,
    escape: bool,
) -> Result<(), WorkflowFailure> {
    if round.species != species
        || !round
            .target
            .as_ref()
            .is_some_and(|target| target.species == species && !target.groups.is_empty())
    {
        return Err(WorkflowFailure::script("本轮缺少与运行物种一致的目标条件"));
    }
    if !recipe.valid_threshold(round.shiny_threshold_sec.unwrap_or(0.0), escape) || round.delay < 0
    {
        return Err(WorkflowFailure::script("Delay 或判闪阈值无效"));
    }
    if let Some(managed) = recipe.managed() {
        managed.validate_delay(round.delay)?;
    }
    if let Some(target) = &round.target {
        target
            .groups
            .iter()
            .map(rng_filter)
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
}
