//! `Managed("bdsp-starter")` 的对话推进、两段定拍与选球。

use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use arbiter::{CancelToken, Clock};
use bdsp_actions::{
    controller_port::{ControllerLease, HatDir, SwitchButton, SwitchReport},
    timing::{DialogStage, frame_image},
    video_hub::{FrameHub, RawFrame, VideoError},
    vision_ops::{
        ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath},
        pixel::{Connectivity, HsvRange, Rect, RgbaImage, connected_components},
    },
};
use bdsp_ledger::{Phase, RoundKey, RoundOutcome, StopCode, TaskKind};
use bdsp_rng::{
    blink::{AdvAnchor, AdvanceMode, TRACKING_PERIOD_SEC},
    prng::{SeedPair64, Xorshift128},
};

use bdsp_config_store::{
    configs::{HuntConfig, HuntDelay, STARTER_SPECIES, StartPoint},
    seed_config::{STARTER_ID, SeedKind},
};

use crate::ports::{AutomationContext, WorkflowFailure};

/// 托管配方的行为标识。运行器只依赖这些能力，不再按具体物种散落判断。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagedRecipe {
    /// SPEC-08：御三家从 Adv=1 的新测种交接进入两段定拍。
    Starter { species: u16 },
}

/// 托管入口的只读资源与时序。预检、冻结和执行都使用同一份声明。
pub struct ManagedRecipeSpec {
    /// 账本及测种广播的任务类型。
    pub kind: TaskKind,
    /// 内置模板的文件名和预期类型；仍允许玩家标定对应模板。
    pub seed: (&'static str, SeedKind),
    /// 随包脚本所在的只读资源目录。
    pub resource_dir: &'static str,
    /// 必需的脚本槽与随包源码，绝不由用户同名脚本覆盖。
    pub scripts: &'static [(&'static str, &'static str)],
    /// 入口是否需要对话 OCR 和反查双页区域。
    pub requires_ocr: bool,
    pub requires_summary: bool,
    /// 预检中展示的内置资源检查项和名称。
    pub script_check: (&'static str, &'static str),
    /// 新样本的模式桶，旧基线仍按物种共享。
    pub delay_bucket: &'static str,
    /// 无任何显式策略时的基准帧数。
    pub default_delay: u32,
    /// 测种交接的初始推进与跟踪 NPC 数量。
    pub initial_adv: u64,
    pub tracking_npc: u8,
    /// 目标必须严格留出的对话准备时间，单位毫秒。
    pub preparation_ms: u64,
    /// 撞闪动作的起始阶段与用户可见标题。
    pub action: (Phase, &'static str),
}

impl ManagedRecipeSpec {
    /// SPEC-10：捕获入口可在没有重开脚本的情况下完成首轮，无脚本时公共循环禁止重开。
    pub(crate) fn requires_slot(&self, slot: &str, start: StartPoint) -> bool {
        slot != "seed" || start == StartPoint::Script
    }
}

static STARTER_SPEC: ManagedRecipeSpec = ManagedRecipeSpec {
    kind: TaskKind::Starter,
    seed: (STARTER_ID, SeedKind::Starter),
    resource_dir: "bdsp-starter",
    scripts: &[
        ("seed", include_str!("../../../data/bdsp-starter/seed.ecs")),
        (
            "reverse",
            include_str!("../../../data/bdsp-starter/reverse.ecs"),
        ),
    ],
    requires_ocr: true,
    requires_summary: true,
    script_check: ("starterScripts", "御三家脚本"),
    delay_bucket: "starter",
    default_delay: 66,
    initial_adv: STARTER_INITIAL_ADV,
    tracking_npc: 1,
    preparation_ms: STARTER_PREPARATION_MS,
    action: (Phase::StarterDialog, "御三家对话推进"),
};

/// SPEC-12：对话由目标物种决定，自定义脚本也必须沿用同一关键词、战斗框和停机码。
#[derive(Clone, Copy)]
pub(crate) struct Judgment {
    pub first: &'static [&'static str],
    pub second: &'static [&'static str],
    pub battle: bool,
    pub shiny: StopCode,
    pub unknown: StopCode,
}

impl Judgment {
    pub(crate) fn for_species(species: u16) -> Self {
        match ManagedRecipe::from_species(u32::from(species)) {
            Some(ManagedRecipe::Starter { .. }) => Self {
                first: &["去吧", "上吧"],
                second: &["战斗", "戰鬥"],
                battle: true,
                shiny: StopCode::StarterShiny,
                unknown: StopCode::StarterUnknown,
            },
            None => Self {
                first: &["出现了！"],
                second: &["去吧", "上吧"],
                battle: false,
                shiny: StopCode::ShinyFound,
                unknown: StopCode::Completed,
            },
        }
    }
    pub(crate) fn keywords(self, stage: DialogStage) -> &'static [&'static str] {
        match stage {
            DialogStage::First => self.first,
            DialogStage::Second => self.second,
        }
    }
}

impl ManagedRecipe {
    /// 按全国图鉴号解析，未注册物种没有托管入口。
    pub fn from_species(species: u32) -> Option<Self> {
        STARTER_SPECIES.contains(&species).then_some(Self::Starter {
            species: species as u16,
        })
    }

    /// 返回当前配方的固定资源与交接时序，运行期间不重新读取配置。
    pub fn spec(self) -> &'static ManagedRecipeSpec {
        match self {
            Self::Starter { .. } => &STARTER_SPEC,
        }
    }

    /// SPEC-08：旧 Seed 校正没有博士对话的物理起点，只能从测种脚本或现场捕获进入。
    pub fn allows_start(self, start: StartPoint) -> bool {
        match self {
            Self::Starter { .. } => matches!(start, StartPoint::Capture | StartPoint::Script),
        }
    }

    /// SPEC-08：按本轮实测估值（帧）校验可用窗口，失败禁止启动或发键。
    pub fn validate_delay(self, delay: i64) -> Result<(), WorkflowFailure> {
        match self {
            Self::Starter { .. } => validate_starter_delay(delay),
        }
    }

    /// 普通页面的同步、逃跑偏好只在运行快照中停用，不能回写覆盖玩家选择。
    pub fn configure(self, config: &mut HuntConfig) {
        match self {
            Self::Starter { .. } => {
                config.sync_mode = "off".into();
                config.escape_continue = false;
            }
        }
    }

    pub(crate) fn policy(self, config: &HuntConfig, ordinary: Option<&HuntDelay>) -> HuntDelay {
        // SPEC-9C：托管回退每轮重算；显式普通 100 也不能改成 66。
        match self {
            Self::Starter { species } => config
                .starter_delays_by_species
                .get(&u32::from(species))
                .or(ordinary)
                .cloned()
                .unwrap_or_else(|| {
                    let base = self.spec().default_delay;
                    HuntDelay {
                        base,
                        next_estimate: base,
                        ..HuntDelay::default()
                    }
                }),
        }
    }

    pub(crate) fn anchor(self, measured: AdvAnchor) -> AdvAnchor {
        // SPEC-08：保留交接状态和单调时刻，按第一拍相位设置推进与 NPC 模型。
        let spec = self.spec();
        AdvAnchor {
            advances: spec.initial_adv,
            mode: AdvanceMode::Tracking {
                npc: spec.tracking_npc,
            },
            ..measured
        }
    }

    pub(crate) fn trigger(self, anchor: &AdvAnchor, adv: u64, now_sec: f64) -> Option<u64> {
        // SPEC-08：先按单调秒核对严格准备余量，不把时间取整为帧。
        match self {
            Self::Starter { .. } => {
                let adv = u32::try_from(adv).ok()?;
                target_is_reachable_with_preparation(
                    &StarterSeed::from(anchor),
                    adv,
                    now_sec,
                    self.spec().preparation_ms,
                )
                .then(|| u64::from(adv - TIMELINE_BUFFER))
            }
        }
    }

    /// SPEC-08：迟到可按循环规则重开，对话未知必须保留现场。其余故障交公共保护。
    pub(crate) fn recovery(self, code: StopCode) -> Option<(RoundOutcome, &'static str, bool)> {
        match (self, code) {
            (Self::Starter { .. }, StopCode::MissedTrigger) => {
                Some((RoundOutcome::StarterMissed, "错过御三家选择时机", true))
            }
            (Self::Starter { .. }, StopCode::StarterUnknown) => {
                Some((RoundOutcome::Unknown, "御三家流程需要人工确认", false))
            }
            _ => None,
        }
    }

    pub(crate) fn run(
        self,
        ctx: &AutomationContext<'_>,
        key: &RoundKey,
        anchor: &AdvAnchor,
        target_adv: u64,
        delay: i64,
        start_judgment: &mut dyn FnMut(),
    ) -> Result<(), WorkflowFailure> {
        // SPEC-08：动作实现独占选球位置、两段精准定拍和独立 OCR 观察线程。
        match self {
            Self::Starter { species } => StarterRecipe::new(species, delay)?.run_with_confirm_hook(
                ctx,
                key,
                StarterSeed::from(anchor),
                u32::try_from(target_adv).map_err(WorkflowFailure::script)?,
                start_judgment,
            ),
        }
    }
}

impl From<&AdvAnchor> for StarterSeed {
    fn from(anchor: &AdvAnchor) -> Self {
        Self {
            seed: SeedPair64::from(anchor.state),
            base_adv: anchor.advances,
            measured_at_sec: anchor.measured_at_sec,
            // SPEC-08：测种交接的 Adv=1 只标记奇偶相位，未预扣关菜单的 RNG。
            // 原版托管沿用 menuClose=true，在切入 Timeline 时再消耗，避免错排第二段归零和选球。
            menu_close: true,
        }
    }
}

/// 从原始目标 Adv 向前预留的 Timeline 窗口，单位帧。
pub const TIMELINE_BUFFER: u32 = 200;
/// 两段实战过场推进数，单位帧。
pub const TRANSITION_ADVANCES: u32 = 11 * 2 + 41 + 11 + 48;
/// 在 Timeline 起点前预留的博士对话推进时间和额外余量，单位毫秒。
pub const STARTER_PREPARATION_MS: u64 = 19_190;
/// SPEC-08: 御三家测得的状态原样交接，显示 Adv 从 1 开始以保留奇偶相位。
pub const STARTER_INITIAL_ADV: u64 = 1;

const STARTER_TRACKING_STRIDE: u64 = 2;
// SPEC-08：测种与搜索共用微秒时钟，固定 1.018 秒的步长用整数表示，随机 Timeline 仍保留原始浮点间隔。
const TRACKING_PERIOD_US: u64 = (TRACKING_PERIOD_SEC * 1_000_000.0).round() as u64;

const DOCTOR: &[u64] = &[3540, 1870, 900, 870, 670, 5000, 1140];
const SECOND: &[u64] = &[3470];
const BALL: &[u64] = &[4840];
const DIALOG_PRESS_MS: u64 = 200;
const ZERO_PRESS_MS: u64 = 100;
const ZERO_LATENESS_SEC: f64 = 0.150;
const CLOCK_EPSILON_SEC: f64 = 1e-9;
const DIALOG_TIMEOUT_SEC: f64 = 45.0;
const OBSERVER_INTERVAL: Duration = Duration::from_millis(100);
const OBSERVATION_TTL_MS: u64 = 2_000;

/// 检查冻结的御三家 `delay`（单位帧）。越界返回 `ScriptError`。
pub fn validate_starter_delay(delay: i64) -> Result<(), WorkflowFailure> {
    let limit = i64::from(TIMELINE_BUFFER - TRANSITION_ADVANCES);
    if (0..limit).contains(&delay) {
        Ok(())
    } else {
        Err(WorkflowFailure::new(
            StopCode::ScriptError,
            format!(
                "御三家本轮 delay 为 {delay} 帧，固定 200 帧窗口要求 0 ≤ delay < {limit}，请检查 delay 策略"
            ),
        ))
    }
}

/// 御三家主角时钟的测种或校正锚点。
#[derive(Clone, Copy, Debug)]
pub struct StarterSeed {
    /// 在 `base_adv` 的 Xorshift128 状态。
    pub seed: SeedPair64,
    /// 状态相对本轮 Seed 的累计推进数，单位帧。
    pub base_adv: u64,
    /// 对应的共享单调时刻，单位秒。
    pub measured_at_sec: f64,
    /// 兼容 Project_Xs 的关菜单分支，额外消耗一次不计入 Adv 的 RNG。
    pub menu_close: bool,
}

/// 判断原始目标 `target_adv`（单位帧）能否在 `now_sec`（共享单调秒）后及时开始托管。
/// 固定 Timeline 起点不可达、时钟无效或准备时间不足时返回 `false`。
pub fn starter_target_is_reachable(seed: &StarterSeed, target_adv: u32, now_sec: f64) -> bool {
    target_is_reachable_with_preparation(seed, target_adv, now_sec, STARTER_PREPARATION_MS)
}

fn target_is_reachable_with_preparation(
    seed: &StarterSeed,
    target_adv: u32,
    now_sec: f64,
    preparation_ms: u64,
) -> bool {
    let Some(remaining) = target_adv
        .checked_sub(TIMELINE_BUFFER)
        .and_then(|anchor| u64::from(anchor).checked_sub(seed.base_adv))
    else {
        return false;
    };
    if remaining == 0
        || !remaining.is_multiple_of(STARTER_TRACKING_STRIDE)
        || !now_sec.is_finite()
        || !seed.measured_at_sec.is_finite()
    {
        return false;
    }
    // SPEC-08：测量时刻立即消费首拍。按宿主的微秒精度比较，避免 220.360 与 201.170 + 19.190
    // 的浮点差异误放行卡线目标。准备时间恰好 19.190 秒也要跳过，早 1 微秒仍可用。
    let ticks = remaining / STARTER_TRACKING_STRIDE;
    let anchor_us = (ticks - 1) * TRACKING_PERIOD_US;
    let elapsed_us = ((now_sec - seed.measured_at_sec) * 1_000_000.0).round() as i64;
    elapsed_us < anchor_us as i64 - (preparation_ms * 1_000) as i64
}

/// 御三家托管配方，持有本轮冻结的选球位置和延迟。
#[derive(Clone, Copy, Debug)]
pub struct StarterRecipe {
    slot: u8,
    delay: u32,
}

impl StarterRecipe {
    /// 按全国图鉴 ID `387`、`390`、`393` 和本轮 `delay` 帧数建立配方。输入不合法返回 `ScriptError`。
    pub fn new(species: u16, delay: i64) -> Result<Self, WorkflowFailure> {
        validate_starter_delay(delay)?;
        let slot = match species {
            387 => 0,
            390 => 1,
            393 => 2,
            _ => {
                return Err(WorkflowFailure::new(
                    StopCode::ScriptError,
                    "御三家全自动目标无效",
                ));
            }
        };
        Ok(Self {
            slot,
            delay: delay as u32,
        })
    }

    /// 启动观察线程并推进至选球确认。`target_adv` 是搜索结果的原始 Adv（单位帧）。
    /// 迟到返回 `MissedTrigger`，由外层标记 `StarterMissed` 并决定是否重开。
    /// 对话观察线程创建失败或锚点超时返回 `StarterUnknown`，交还已归中的租约。取消或设备换代沿用工作流错误。
    pub fn run(
        &self,
        ctx: &AutomationContext<'_>,
        key: &RoundKey,
        seed: StarterSeed,
        target_adv: u32,
    ) -> Result<(), WorkflowFailure> {
        self.run_with_confirm_hook(ctx, key, seed, target_adv, &mut || {})
    }

    /// 保持现有选球时序，在最终确认阶段同步发出判闪启动信号。
    pub(crate) fn run_with_confirm_hook(
        &self,
        ctx: &AutomationContext<'_>,
        key: &RoundKey,
        seed: StarterSeed,
        target_adv: u32,
        start_judgment: &mut dyn FnMut(),
    ) -> Result<(), WorkflowFailure> {
        let flow = StarterFlow::new(*self, seed, target_adv)?;
        ctx.check()?;
        let ocr = ctx.ocr.ok_or_else(|| unknown("御三家托管流程需要 OCR"))?;
        // SPEC-01 / SPEC-08: 直接捕获期间保留放大画面，交接给白底对话 OCR 前才退出放大。
        ctx.recover_zoom()?;
        let lease = ctx.lease()?;
        let observer = DialogObserver::spawn(
            Arc::clone(ctx.clock),
            Arc::clone(ctx.frame_hub),
            Arc::clone(ocr),
            ctx.expected_video_gen,
            ctx.permit.cancel_token().child_token(),
        )
        .inspect_err(|_| {
            // SPEC-LOCK/06：对话线程创建失败时尚未选球。同步交回已归中的租约，
            // 让停机保护能立即接管，并保留原观察器错误。
            let _ = lease.release_neutral();
        })?;
        let mut io = LiveStarterIo {
            ctx,
            key,
            lease: &lease,
            observer,
            start_judgment,
        };
        let result = flow.run(&mut io);
        io.observer.stop_nonblocking();
        // 正常和迟到路径已松键，可静默交还。若写入失败，析构按租约协议尝试归中。
        let released = lease.release_neutral().map_err(WorkflowFailure::from);
        result.and(released)
    }
}

struct ObserverState {
    enabled: bool,
    generation: u64,
    latest: Option<(String, u64)>,
    error: Option<(StopCode, String)>,
}

struct DialogObserver {
    state: Arc<Mutex<ObserverState>>,
    cancel: CancelToken,
    worker: thread::Thread,
}

#[cfg(test)]
thread_local! {
    // SPEC-06/LOCK：仅让当前测试线程下一次对话观察器启动失败，不干扰并行的托管回放。
    pub(super) static FAIL_DIALOG_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl DialogObserver {
    fn spawn(
        clock: Arc<dyn Clock>,
        hub: Arc<dyn FrameHub>,
        ocr: Arc<dyn OcrEngine>,
        video_gen: u64,
        cancel: CancelToken,
    ) -> Result<Self, WorkflowFailure> {
        #[cfg(test)]
        if FAIL_DIALOG_SPAWN.take() {
            return Err(unknown("无法启动御三家对话观察：模拟线程创建失败"));
        }
        let state = Arc::new(Mutex::new(ObserverState {
            enabled: false,
            generation: 0,
            latest: None,
            error: None,
        }));
        let worker = {
            let state = Arc::clone(&state);
            let cancel = cancel.clone();
            thread::Builder::new()
                .name("bdsp-starter-dialog".into())
                .spawn(move || {
                    observe_dialogs(&state, &cancel, &*clock, &*hub, &*ocr, video_gen);
                })
                .map_err(|err| unknown(format!("无法启动御三家对话观察：{err}")))?
        };
        // OCR 可在停止后才返回。线程只持有独立 Arc，释放 JoinHandle 无需等待。
        Ok(Self {
            state,
            cancel,
            worker: worker.thread().clone(),
        })
    }

    fn set_enabled(&self, enabled: bool) {
        let mut state = self.state.lock().unwrap();
        state.enabled = enabled;
        state.generation += 1;
        state.latest = None;
        state.error = None;
        if enabled {
            self.worker.unpark();
        }
    }

    fn latest(&self, now_ms: u64) -> Result<Option<String>, WorkflowFailure> {
        let state = self.state.lock().unwrap();
        if let Some((code, message)) = &state.error {
            return Err(WorkflowFailure::new(*code, message.clone()));
        }
        Ok(state.latest.as_ref().and_then(|(text, observed_at)| {
            (now_ms.saturating_sub(*observed_at) <= OBSERVATION_TTL_MS).then(|| text.clone())
        }))
    }

    fn stop_nonblocking(&self) {
        self.cancel.cancel();
        self.worker.unpark();
    }
}

impl Drop for DialogObserver {
    fn drop(&mut self) {
        self.stop_nonblocking();
    }
}

fn observe_dialogs(
    state: &Mutex<ObserverState>,
    cancel: &CancelToken,
    clock: &dyn Clock,
    hub: &dyn FrameHub,
    ocr: &dyn OcrEngine,
    video_gen: u64,
) {
    let mut previous: Option<(u64, String, u64)> = None;
    let mut seen = None;
    while !cancel.is_cancelled() {
        let (enabled, generation) = {
            let state = state.lock().unwrap();
            (state.enabled, state.generation)
        };
        if !enabled {
            thread::park_timeout(OBSERVER_INTERVAL);
            continue;
        }
        let frame = hub.latest(video_gen);
        let observation = match frame {
            Ok(frame) => {
                let id = (frame.video_generation, frame.frame_seq);
                if seen == Some(id) {
                    cancel.wait_cancelled_until(std::time::Instant::now() + OBSERVER_INTERVAL);
                    continue;
                }
                // 同一帧即使跨观察阶段，也不能重新贡献一次稳定计数。
                seen = Some(id);
                let captured = frame.captured_at_ms;
                read_dialog(&frame, ocr).map(|text| (text, captured))
            }
            Err(VideoError::NoFrames) => Ok((None, 0)),
            Err(error) => Err(error.into()),
        };
        let now = clock.now_ms();
        let mut state = state.lock().unwrap();
        if cancel.is_cancelled() {
            break;
        }
        // 旧代推理在恢复观察后才返回时，不能污染新锚点或阻塞定拍。
        if state.enabled && state.generation == generation {
            match observation {
                Ok((text, captured)) => {
                    let fresh = text.filter(|_| now.saturating_sub(captured) <= OBSERVATION_TTL_MS);
                    state.latest = fresh.as_ref().and_then(|text| {
                        previous
                            .as_ref()
                            .is_some_and(|(old_generation, old_text, old_at)| {
                                *old_generation == generation
                                    && old_text == text
                                    && now.saturating_sub(*old_at) <= OBSERVATION_TTL_MS
                            })
                            .then(|| (text.clone(), captured))
                    });
                    previous = fresh.map(|text| (generation, text, captured));
                }
                Err(err) => {
                    state.error = Some((err.code, err.message));
                    break;
                }
            }
        }
        drop(state);
        cancel.wait_cancelled_until(std::time::Instant::now() + OBSERVER_INTERVAL);
    }
}

fn read_dialog(frame: &RawFrame, ocr: &dyn OcrEngine) -> Result<Option<String>, WorkflowFailure> {
    let Some(image) = crop_starter_dialog(frame)? else {
        return Ok(None);
    };
    match ocr.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0) {
        Ok(reading) => {
            let text = normalize_dialog(&reading.text);
            Ok((!text.is_empty()).then_some(text))
        }
        Err(OcrError::Unreadable | OcrError::Busy) => Ok(None),
        Err(error) => Err(unknown(format!("御三家对话识别失败：{error}"))),
    }
}

fn crop_starter_dialog(frame: &RawFrame) -> Result<Option<RgbaImage>, WorkflowFailure> {
    let view = frame_image(frame)?;
    let (w, h) = (f64::from(frame.width), f64::from(frame.height));
    let top = (u64::from(frame.height) * 66 / 100) as u32;
    let lower = view
        .crop_rgba(Rect {
            x: 0,
            y: top,
            width: frame.width,
            height: frame.height - top,
        })
        .map_err(WorkflowFailure::script)?;
    let white = lower
        .to_hsv()
        .mask(HsvRange {
            low: [0, 0, 206],
            high: [179, 69, 255],
        })
        .map_err(WorkflowFailure::script)?;
    // 对话底色的尺寸与面积门槛来自御三家录屏，和通用战斗提示框的 ROI 不同。
    let rect = connected_components(&white, Connectivity::Eight, (w * h * 0.02).ceil() as usize)
        .into_iter()
        .map(|component| component.bounds)
        .filter(|r| {
            f64::from(r.width) >= w * 0.5 && (h * 0.045..=h * 0.20).contains(&f64::from(r.height))
        })
        .max_by_key(|r| {
            (
                u64::from(r.width) * u64::from(r.height),
                r.x,
                r.y,
                r.width,
                r.height,
            )
        });
    rect.map(|mut rect| {
        rect.y += top;
        view.crop_rgba(rect).map_err(WorkflowFailure::script)
    })
    .transpose()
}

fn normalize_dialog(text: &str) -> String {
    // 归档识别允许省略号页保有文本，同时忽略 OCR 产生的空格与标点。
    text.chars()
        .filter(|c| c.is_alphanumeric() || matches!(*c, '_' | '…' | '.'))
        .collect()
}

fn start_dialog(text: &str) -> bool {
    (text.contains("怎么回事") || text.contains("怎麼回事"))
        && (text.contains("刚才那两人") || text.contains("剛才那兩人"))
}

fn doctor_dialog(text: &str) -> bool {
    (text.contains("想还") || text.contains("想還")) && text.contains("博士")
}

fn second_dialog(text: &str) -> bool {
    text.contains("搞什么") || text.contains("搞什麼")
}

fn balls_dialog(text: &str) -> bool {
    text.contains("要选哪") || text.contains("要選哪")
}

fn unknown(message: impl Into<String>) -> WorkflowFailure {
    WorkflowFailure::new(StopCode::StarterUnknown, message)
}

fn missed(message: impl Into<String>) -> WorkflowFailure {
    WorkflowFailure::new(StopCode::MissedTrigger, message)
}

struct StarterClock {
    rng: Xorshift128,
    advances: u64,
    next_tracking_us: u64,
    menu_close: bool,
    remaining_ticks: Option<u8>,
    first_zero_at: Option<f64>,
    second_zero_at: Option<f64>,
    next_pokemon_at: Option<[f64; 2]>,
    timeline_events: u8,
}

impl StarterClock {
    fn new(seed: StarterSeed) -> Self {
        Self {
            rng: Xorshift128::new(seed.seed),
            advances: seed.base_adv,
            next_tracking_us: (seed.measured_at_sec * 1_000_000.0).round() as u64,
            menu_close: seed.menu_close,
            remaining_ticks: None,
            first_zero_at: None,
            second_zero_at: None,
            next_pokemon_at: None,
            timeline_events: 0,
        }
    }

    fn update(&mut self, now: f64) -> u64 {
        let now = now + CLOCK_EPSILON_SEC;
        while self.next_pokemon_at.is_none() && self.next_at() <= now {
            match self.remaining_ticks {
                Some(0) => {
                    // SPEC-08：启动 Timeline 与关菜单各消费一次 RNG；两次都不计入 Adv，只显示过场的 41 帧。
                    self.rng.advance(1 + u64::from(self.menu_close));
                    self.rng.advance(41);
                    self.advances += 41;
                    let at = self.next_at();
                    self.next_pokemon_at = Some([
                        at + self.rng.rangefloat(3.0, 12.0) + 0.285,
                        at + self.rng.rangefloat(3.0, 12.0) + 0.285,
                    ]);
                    break;
                }
                Some(1) => {
                    self.first_zero_at = Some(self.next_at());
                    self.remaining_ticks = Some(0);
                }
                Some(remaining) => self.remaining_ticks = Some(remaining - 1),
                None => {}
            }
            // SPEC-08: 延续 Adv=1 的奇数相位，NPC=1 时每 1.018 秒推进两帧。
            self.advances += STARTER_TRACKING_STRIDE;
            self.rng.advance(STARTER_TRACKING_STRIDE);
            // SPEC-08：长时间逐拍累加浮点秒会让归零时刻提前，导致恰好迟到 150 ms 也被误拒。
            self.next_tracking_us += TRACKING_PERIOD_US;
        }
        if let Some(next) = &mut self.next_pokemon_at {
            loop {
                let index = usize::from(next[1] < next[0]);
                let at = next[index];
                if at > now {
                    break;
                }
                self.advances += 1;
                // timeline_npc=-1，无固定 NPC；两只宝可梦各按随机间隔重入队。
                // 第二段按键在第十次事件发出，紧随的第十一次才消耗 48 帧。
                if self.timeline_events < 11 {
                    self.timeline_events += 1;
                    if self.timeline_events == 10 {
                        self.second_zero_at = Some(at);
                    } else if self.timeline_events == 11 {
                        self.rng.advance(48);
                        self.advances += 48;
                    }
                }
                next[index] = at + self.rng.rangefloat(3.0, 12.0) + 0.285;
            }
        }
        self.advances
    }

    fn next_at(&self) -> f64 {
        self.next_pokemon_at
            .map_or(self.next_tracking_us as f64 / 1_000_000.0, |times| {
                times[0].min(times[1])
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Start,
    Doctor,
    Anchor,
    FirstCountdown,
    Second,
    SecondCountdown,
    Balls,
    Position,
    Selection,
    Confirm,
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "确认起点对话",
            Self::Doctor => "自动推进到博士对话",
            Self::Anchor => "博士对话等待目标前 200 帧",
            Self::FirstCountdown => "Timeline 第一段倒计时",
            Self::Second => "自动推进到搞什么啊对话",
            Self::SecondCountdown => "Timeline 第二段倒计时",
            Self::Balls => "自动推进到精灵球界面",
            Self::Position => "提前移动到目标精灵球",
            Self::Selection => "光标已定位，等待本轮 delay 触发",
            Self::Confirm => "到达选择帧，确认目标精灵球",
        }
    }

    fn is_dialog(self) -> bool {
        matches!(
            self,
            Self::Start | Self::Doctor | Self::Second | Self::Balls
        )
    }
}

trait StarterIo {
    fn check(&self) -> Result<(), WorkflowFailure>;
    fn now_sec(&self) -> f64;
    fn wait_ms(&mut self, ms: u64) -> Result<(), WorkflowFailure>;
    fn tap(&mut self, report: SwitchReport, hold_ms: u64) -> Result<(), WorkflowFailure>;
    fn latest_dialog(&mut self) -> Result<Option<String>, WorkflowFailure>;
    fn observe(&mut self, enabled: bool);
    fn stage_changed(&mut self, stage: Stage) -> Result<(), WorkflowFailure>;
}

struct LiveStarterIo<'a, 'b> {
    ctx: &'a AutomationContext<'b>,
    key: &'a RoundKey,
    lease: &'a ControllerLease,
    observer: DialogObserver,
    start_judgment: &'a mut dyn FnMut(),
}

impl StarterIo for LiveStarterIo<'_, '_> {
    fn check(&self) -> Result<(), WorkflowFailure> {
        self.ctx.check()
    }

    fn now_sec(&self) -> f64 {
        self.ctx.now_sec()
    }

    fn wait_ms(&mut self, ms: u64) -> Result<(), WorkflowFailure> {
        self.ctx.wait_ms(ms)
    }

    fn tap(&mut self, report: SwitchReport, hold_ms: u64) -> Result<(), WorkflowFailure> {
        self.ctx.check()?;
        let result = self
            .ctx
            .action_context()
            .tap_report(self.lease, report, hold_ms);
        self.ctx.check()?;
        result.map_err(WorkflowFailure::from)
    }

    fn latest_dialog(&mut self) -> Result<Option<String>, WorkflowFailure> {
        let now = self.ctx.clock.now_ms();
        let live = self.ctx.frame_hub.latest(self.ctx.expected_video_gen)?;
        if now.saturating_sub(live.captured_at_ms) > OBSERVATION_TTL_MS {
            return Err(WorkflowFailure::new(
                StopCode::DeviceLost,
                "御三家视频停帧超过 2 秒，已停止对话推进",
            ));
        }
        self.observer.latest(now)
    }

    fn observe(&mut self, enabled: bool) {
        self.observer.set_enabled(enabled);
    }

    fn stage_changed(&mut self, stage: Stage) -> Result<(), WorkflowFailure> {
        if stage == Stage::Confirm {
            self.observer.stop_nonblocking();
            // SPEC-11: 最终选球的按键尾段可能盖住首段出场，进确认阶段即并发监听。
            (self.start_judgment)();
        }
        self.ctx
            .phase(self.key, Phase::StarterDialog, stage.label())
    }
}

struct FixedPresses {
    remaining: &'static [u64],
    due_at: f64,
}

impl FixedPresses {
    fn after(intervals: &'static [u64], started: f64, released: f64, hold_ms: u64) -> Option<Self> {
        let (&interval_ms, remaining) = intervals.split_first()?;
        // 实际松键过慢时，保留余下的松开间隙，避免为了补进度连发 A。
        let due_at = (started + interval_ms as f64 / 1000.0)
            .max(released + interval_ms.saturating_sub(hold_ms) as f64 / 1000.0);
        Some(Self { remaining, due_at })
    }
}

struct StarterFlow {
    recipe: StarterRecipe,
    clock: StarterClock,
    anchor: u64,
    select_at: u64,
    fixed: Option<FixedPresses>,
}

impl StarterFlow {
    fn new(
        recipe: StarterRecipe,
        seed: StarterSeed,
        target_adv: u32,
    ) -> Result<Self, WorkflowFailure> {
        if !seed.measured_at_sec.is_finite() || seed.measured_at_sec < 0.0 {
            return Err(WorkflowFailure::new(
                StopCode::ScriptError,
                "御三家测种时刻无效",
            ));
        }
        // 归档流程以原始目标为 Timeline 锚点。delay 只提前最终选球。
        let anchor = target_adv
            .checked_sub(TIMELINE_BUFFER)
            .ok_or_else(|| missed("御三家目标过近，无法预留固定 200 帧窗口"))?;
        Ok(Self {
            recipe,
            clock: StarterClock::new(seed),
            anchor: u64::from(anchor),
            select_at: u64::from(target_adv - recipe.delay),
            fixed: None,
        })
    }

    fn run(mut self, io: &mut impl StarterIo) -> Result<(), WorkflowFailure> {
        let mut stage = Stage::Start;
        let mut entered_at = io.now_sec();
        let mut reported = None;
        io.observe(true);
        loop {
            io.check()?;
            if reported != Some(stage) {
                io.stage_changed(stage)?;
                reported = Some(stage);
            }
            let now = io.now_sec();
            let adv = self.clock.update(now);
            if adv >= self.select_at && !matches!(stage, Stage::Position | Stage::Selection) {
                return Err(missed("到达选择帧时尚未完成精灵球界面准备，本轮不选精灵"));
            }
            if matches!(stage, Stage::Start | Stage::Doctor | Stage::Anchor) && adv > self.anchor {
                return Err(missed(format!(
                    "御三家未及时进入博士对话，错过固定启动帧 {}",
                    self.anchor
                )));
            }
            if stage.is_dialog() && now - entered_at > DIALOG_TIMEOUT_SEC {
                return Err(unknown(format!("御三家对话识别超时：{}", stage.label())));
            }
            if stage == Stage::Second && self.clock.second_zero_at.is_some() {
                return Err(missed(
                    "第二段 Timer 归零前未进入搞什么啊对话，本轮不选精灵",
                ));
            }

            let next = if let Some(fixed) = &self.fixed {
                if now + CLOCK_EPSILON_SEC >= fixed.due_at {
                    let started = io.now_sec();
                    tap_a(io, DIALOG_PRESS_MS)?;
                    self.fixed = FixedPresses::after(
                        fixed.remaining,
                        started,
                        io.now_sec(),
                        DIALOG_PRESS_MS,
                    );
                    if self.fixed.is_none() {
                        io.observe(true);
                    }
                }
                stage
            } else {
                let text = if stage.is_dialog() {
                    io.latest_dialog()?.unwrap_or_default()
                } else {
                    String::new()
                };
                match stage {
                    Stage::Start if start_dialog(&text) => {
                        self.press_and_queue(io, DOCTOR, DIALOG_PRESS_MS, None)?;
                        Stage::Doctor
                    }
                    Stage::Doctor if doctor_dialog(&text) => {
                        io.observe(false);
                        Stage::Anchor
                    }
                    Stage::Doctor if second_dialog(&text) || balls_dialog(&text) => {
                        return Err(unknown("御三家起点之后未识别到博士对话，已停止"));
                    }
                    Stage::Anchor if adv == self.anchor => {
                        self.clock.remaining_ticks = Some(11);
                        Stage::FirstCountdown
                    }
                    Stage::FirstCountdown if let Some(zero) = self.clock.first_zero_at => {
                        self.press_and_queue(io, SECOND, ZERO_PRESS_MS, Some((zero, "第一段")))?;
                        Stage::Second
                    }
                    Stage::Second
                        if balls_dialog(&text)
                            || text.contains("是精灵球")
                            || text.contains("是精靈球") =>
                    {
                        return Err(missed("未确认第二段对话就进入精灵球界面，本轮不选精灵"));
                    }
                    Stage::Second if second_dialog(&text) => {
                        io.observe(false);
                        Stage::SecondCountdown
                    }
                    Stage::SecondCountdown if let Some(zero) = self.clock.second_zero_at => {
                        self.press_and_queue(io, BALL, ZERO_PRESS_MS, Some((zero, "第二段")))?;
                        Stage::Balls
                    }
                    Stage::Balls if balls_dialog(&text) => {
                        io.observe(false);
                        Stage::Position
                    }
                    Stage::Position => {
                        self.position(io)?;
                        Stage::Selection
                    }
                    Stage::Selection if adv >= self.select_at => {
                        self.confirm(io)?;
                        return Ok(());
                    }
                    _ => stage,
                }
            };
            if next != stage {
                entered_at = now;
                stage = next;
                continue;
            }
            let next_at = self.fixed.as_ref().map_or(self.clock.next_at(), |fixed| {
                self.clock.next_at().min(fixed.due_at)
            });
            // SPEC-08：等待与上面的到点判断沿用同一容差，避免整毫秒的对话间隔因浮点尾差多等一毫秒。
            let wait_ms = ((next_at - io.now_sec() - CLOCK_EPSILON_SEC) * 1000.0)
                .ceil()
                .clamp(1.0, 20.0) as u64;
            io.wait_ms(wait_ms)?;
        }
    }

    fn press_and_queue(
        &mut self,
        io: &mut impl StarterIo,
        intervals: &'static [u64],
        hold_ms: u64,
        zero: Option<(f64, &'static str)>,
    ) -> Result<(), WorkflowFailure> {
        io.observe(false);
        io.check()?;
        let started = io.now_sec();
        if let Some((zero_at, section)) = zero
            && started - zero_at > ZERO_LATENESS_SEC + CLOCK_EPSILON_SEC
        {
            return Err(missed(format!(
                "御三家{section}倒计时按键超时，本轮不选精灵"
            )));
        }
        tap_a(io, hold_ms)?;
        self.fixed = FixedPresses::after(intervals, started, io.now_sec(), hold_ms);
        Ok(())
    }

    fn position(&mut self, io: &mut impl StarterIo) -> Result<(), WorkflowFailure> {
        io.check()?;
        if self.clock.update(io.now_sec()) >= self.select_at {
            return Err(missed("到达选择帧时尚未开始光标定位，本轮不选精灵"));
        }
        for _ in 0..self.recipe.slot {
            tap_hat(io, HatDir::Right, 100)?;
            io.wait_ms(120)?;
        }
        io.check()?;
        if self.clock.update(io.now_sec()) >= self.select_at {
            return Err(missed("光标定位未在选择帧前完成，本轮不选精灵"));
        }
        Ok(())
    }

    fn confirm(&mut self, io: &mut impl StarterIo) -> Result<(), WorkflowFailure> {
        // 阶段事件可消耗时间，发出第一个 A 前再次核对 Adv 与取消。
        io.stage_changed(Stage::Confirm)?;
        io.check()?;
        if self.clock.update(io.now_sec()) != self.select_at {
            return Err(missed("御三家已错过选择帧，本轮不选精灵"));
        }
        tap_a(io, 50)?;
        io.wait_ms(800)?;
        tap_hat(io, HatDir::Up, 50)?;
        io.wait_ms(100)?;
        tap_a(io, 50)
    }
}

fn tap_a(io: &mut impl StarterIo, hold_ms: u64) -> Result<(), WorkflowFailure> {
    io.tap(
        SwitchReport {
            buttons: vec![SwitchButton::A],
            ..SwitchReport::NEUTRAL
        },
        hold_ms,
    )
}

fn tap_hat(io: &mut impl StarterIo, hat: HatDir, hold_ms: u64) -> Result<(), WorkflowFailure> {
    io.tap(
        SwitchReport {
            hat,
            ..SwitchReport::NEUTRAL
        },
        hold_ms,
    )
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Instant,
    };

    use arbiter::VirtualClock;
    use bdsp_actions::{
        controller_port::{ControllerPort, MockEasyConTransport},
        video_hub::{
            CaptureSource, PixelFormat, PlaneLayout,
            synthetic::{Fault, SyntheticSource},
        },
        vision_ops::ocr::MockOcrEngine,
    };
    use serde_json::Value;

    use super::*;

    #[test]
    fn managed_recipe_registry_covers_supported_species_only() {
        for species in 387..=393 {
            let expected = matches!(species, 387 | 390 | 393);
            assert_eq!(ManagedRecipe::from_species(species).is_some(), expected);
        }
        assert_eq!(ManagedRecipe::from_species(386), None);
        assert_eq!(ManagedRecipe::from_species(394), None);
        let recipe = ManagedRecipe::Starter { species: 387 };
        assert_eq!(recipe.spec().preparation_ms, 19_190);
        assert_eq!(recipe.spec().delay_bucket, "starter");
        assert!(!recipe.allows_start(StartPoint::Correction));
        assert!(
            recipe.allows_start(StartPoint::Script) && recipe.allows_start(StartPoint::Capture)
        );
    }

    const SEED: SeedPair64 = SeedPair64(0x12345678_9abcdef0, 0x11111111_22222222);
    const TARGET: u32 = 401;

    fn captured_seed(species: u16) -> StarterSeed {
        // SPEC-08：黄金回放走实际测种后两次交接，不能在夹具里预先填好 Adv 或关菜单开关。
        let measured = AdvAnchor {
            state: SEED.into(),
            advances: 0,
            measured_at_sec: 0.0,
            mode: AdvanceMode::Tracking { npc: 1 },
        };
        let recipe = ManagedRecipe::from_species(species.into()).unwrap();
        StarterSeed::from(&recipe.anchor(measured))
    }

    #[test]
    fn spec08_managed_timeline_matches_archive_rng_and_both_countdowns() {
        // SPEC-08：独立运行归档 starter_clock.py 和 Project_Xs Xorshift，目标 401、Delay 40。
        // 比对入队后状态可区分在测种交接处多消耗一次和在 Timeline 处漏消耗一次的相抵错误。
        for species in [387, 390, 393] {
            let mut clock = StarterClock::new(captured_seed(species));
            assert_eq!(
                (clock.advances, SeedPair64::from(clock.rng.state())),
                (1, SEED)
            );
            assert_eq!(clock.update(100.782), 201);
            clock.remaining_ticks = Some(11);
            assert_eq!(clock.update(111.980), 223);
            assert_eq!(clock.update(112.998), 264);
            assert_eq!(
                SeedPair64::from(clock.rng.state()),
                SeedPair64(0x376b2609_814b4077, 0xd136b9f8_c8bf3839)
            );
            assert_eq!(clock.update(158.524_122), 273);
            assert_eq!(clock.update(158.524_123), 274);
            assert_eq!(clock.update(301.933_198), 360);
            assert_eq!(clock.update(301.933_199), 361);
        }
    }

    struct Replay<'a> {
        clock: VirtualClock,
        lease: &'a ControllerLease,
        stage: Stage,
        stages: Vec<(Stage, u64)>,
        enabled: bool,
        commands: Vec<(u64, SwitchReport, u64)>,
        late_zero: Option<(u64, u64)>,
        cursor_lag: Option<(bool, u64)>,
        withhold: Option<Stage>,
    }

    impl Replay<'_> {
        fn now_ms(&self) -> u64 {
            self.clock.now_ms()
        }
    }

    impl StarterIo for Replay<'_> {
        fn check(&self) -> Result<(), WorkflowFailure> {
            Ok(())
        }

        fn now_sec(&self) -> f64 {
            self.clock.now_us() as f64 / 1_000_000.0
        }

        fn wait_ms(&mut self, ms: u64) -> Result<(), WorkflowFailure> {
            let mut until = self.now_ms() + ms;
            if let Some((at, lag)) = self.late_zero
                && until >= at
            {
                self.late_zero = None;
                until = at + lag;
            }
            assert!(self.clock.advance_to(until));
            Ok(())
        }

        fn tap(&mut self, report: SwitchReport, hold_ms: u64) -> Result<(), WorkflowFailure> {
            assert!(!self.enabled, "按键期间暂停对话 OCR");
            self.commands.push((self.now_ms(), report.clone(), hold_ms));
            let hat = report.hat;
            self.lease.send_report(report)?;
            self.wait_ms(hold_ms)?;
            self.lease.send_report(SwitchReport::NEUTRAL)?;
            if hat == HatDir::Right
                && let Some((true, until)) = self.cursor_lag.take()
            {
                assert!(self.clock.advance_to(until));
            }
            Ok(())
        }

        fn latest_dialog(&mut self) -> Result<Option<String>, WorkflowFailure> {
            assert!(self.enabled, "只在对话锚点查询 OCR");
            if self.withhold == Some(self.stage) {
                return Ok(None);
            }
            let text = match self.stage {
                Stage::Start => "怎麼回事？剛才那兩人……",
                Stage::Doctor => "就是想還，也聽到叫博士……",
                Stage::Second => "搞什麼啊！",
                Stage::Balls => "要選哪一隻？",
                stage => panic!("定拍阶段不应读 OCR：{stage:?}"),
            };
            Ok(Some(normalize_dialog(text)))
        }

        fn observe(&mut self, enabled: bool) {
            self.enabled = enabled;
        }

        fn stage_changed(&mut self, stage: Stage) -> Result<(), WorkflowFailure> {
            self.stage = stage;
            self.stages.push((stage, self.now_ms()));
            if stage == Stage::Position
                && let Some((false, until)) = self.cursor_lag
            {
                assert!(self.clock.advance_to(until));
            }
            Ok(())
        }
    }

    fn with_replay(test: impl FnOnce(&mut Replay<'_>)) {
        let port = ControllerPort::new();
        let transport = MockEasyConTransport::new();
        port.connect_with("COM22", Box::new(transport.clone()))
            .unwrap();
        let lease = port.acquire().unwrap();
        let initial_reports = transport.reports().len();
        let mut replay = Replay {
            clock: VirtualClock::default(),
            lease: &lease,
            stage: Stage::Start,
            stages: Vec::new(),
            enabled: false,
            commands: Vec::new(),
            late_zero: None,
            cursor_lag: None,
            withhold: None,
        };
        test(&mut replay);
        lease.release_neutral().unwrap();
        let expected: Vec<_> = replay
            .commands
            .into_iter()
            .flat_map(|(_, report, _)| [report, SwitchReport::NEUTRAL])
            .collect();
        assert_eq!(transport.reports()[initial_reports..], expected);
    }

    fn run_replay(
        replay: &mut Replay<'_>,
        species: u16,
        delay: i64,
    ) -> Result<(), WorkflowFailure> {
        StarterFlow::new(
            StarterRecipe::new(species, delay)?,
            captured_seed(species),
            TARGET,
        )?
        .run(replay)
    }

    #[test]
    fn replays_all_starter_golden_cases() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../test_corpus/scenarios/tid_and_hunt_golden.json"
        ))
        .unwrap();
        let cases = fixture["hunt"]["starter"].as_array().unwrap();
        assert_eq!(cases.len(), 5);
        let first_zero = cases[0]["timing"][8]["elapsed_ms"].as_f64().unwrap().ceil() as u64;
        let second_zero = cases[0]["timing"][10]["elapsed_ms"]
            .as_f64()
            .unwrap()
            .ceil() as u64;
        for case in cases {
            with_replay(|replay| {
                let species = case["species"].as_u64().unwrap() as u16;
                let delay = case["delay"].as_i64().unwrap();
                let timed_presses = case["timing"].as_array().unwrap();
                let lag = case["injectLatenessMs"].as_u64().unwrap();
                replay.late_zero = match case["injectedAt"].as_str() {
                    Some("first") => Some((first_zero, lag)),
                    Some("second") => Some((second_zero, lag)),
                    None => None,
                    other => panic!("不识别的黄金注入点 {other:?}"),
                };
                let result = run_replay(replay, species, delay);
                for ((at_ms, report, hold_ms), golden) in replay.commands.iter().zip(timed_presses)
                {
                    assert_eq!(*hold_ms, golden["hold_ms"].as_u64().unwrap());
                    assert_eq!(report.buttons, [SwitchButton::A]);
                    assert_eq!(report.hat, HatDir::Center);
                    let golden_at = golden["elapsed_ms"].as_f64().unwrap();
                    assert!(
                        (*at_ms as f64 - golden_at).abs() <= 2.0,
                        "{at_ms}ms vs {golden_at}ms"
                    );
                }
                if case["status"] == "missed" {
                    let error = result.unwrap_err();
                    assert_eq!(error.code, StopCode::MissedTrigger);
                    assert!(error.message.contains("倒计时按键超时"));
                    assert_eq!(replay.commands.len(), timed_presses.len());
                    return;
                }
                result.unwrap();
                let slot = usize::from((species - 387) / 3);
                let cursor = &replay.commands[timed_presses.len()..timed_presses.len() + slot];
                for (_, direction, hold_ms) in cursor {
                    assert_eq!((direction.hat, *hold_ms), (HatDir::Right, 100));
                }
                if slot == 2 {
                    assert_eq!(cursor[1].0 - cursor[0].0, 220);
                }
                let confirm = &replay.commands[timed_presses.len() + slot..];
                assert_eq!(confirm.len(), 3);
                let confirm_script = format!(
                    "A {}\nWAIT {}\nUP {}\nWAIT {}\nA {}\n",
                    confirm[0].2,
                    confirm[1].0 - confirm[0].0 - confirm[0].2,
                    confirm[1].2,
                    confirm[2].0 - confirm[1].0 - confirm[1].2,
                    confirm[2].2
                );
                assert_eq!(case["result"], confirm_script);
                assert_eq!(confirm[0].1.buttons, [SwitchButton::A]);
                assert_eq!(confirm[1].1.hat, HatDir::Up);
                assert_eq!(confirm[2].1.buttons, [SwitchButton::A]);
                let golden_confirm = case["stageTransitions"].as_array().unwrap().last().unwrap();
                assert_eq!(golden_confirm[0], "confirm");
                let golden_confirm_ms = 1_000.0 * golden_confirm[2].as_f64().unwrap();
                assert!((confirm[0].0 as f64 - golden_confirm_ms).abs() <= 2.0);
            });
        }
    }

    #[test]
    fn countdown_allows_exactly_150_ms_and_rejects_151_ms() {
        for lag in [150, 151] {
            with_replay(|replay| {
                replay.late_zero = Some((111_980, lag));
                let result = run_replay(replay, 387, 40);
                if lag == 150 {
                    result.unwrap();
                    assert_eq!(replay.commands[8].0, 111_980 + lag);
                } else {
                    assert_eq!(result.unwrap_err().code, StopCode::MissedTrigger);
                    assert_eq!(replay.commands.len(), 8);
                }
            });
        }
    }

    #[test]
    fn spec08_countdown_lateness_is_inclusive_to_the_microsecond() {
        // SPEC-08：长时间跟踪不能让第一段归零漂移。第二段使用归档随机事件时刻，
        // 158.524122629776 秒的 150 ms 上限落在相邻两个整数微秒之间。
        for origin_us in [0_u64, 200_000_000, 65_536_000_000, 10_000_000_000_000] {
            for (ticks, second) in [(1_000_u64, false), (100, true)] {
                let mut seed = captured_seed(390);
                seed.measured_at_sec = origin_us as f64 / 1_000_000.0;
                let target = (201 + 2 * ticks) as u32;
                let mut flow =
                    StarterFlow::new(StarterRecipe::new(390, 40).unwrap(), seed, target).unwrap();
                let anchor_us = origin_us + (ticks - 1) * 1_018_000;
                assert_eq!(
                    flow.clock.update((anchor_us + 1_000) as f64 / 1_000_000.0),
                    1 + 2 * ticks
                );
                flow.clock.remaining_ticks = Some(11);
                let (last_us, section, intervals) = if second {
                    (origin_us + 158_524_122 + 150_000, "第二段", BALL)
                } else {
                    (anchor_us + 11 * 1_018_000 + 150_000, "第一段", SECOND)
                };
                flow.clock.update(last_us as f64 / 1_000_000.0);
                let zero = if second {
                    flow.clock.second_zero_at
                } else {
                    flow.clock.first_zero_at
                }
                .unwrap();
                for now_us in [last_us - 1, last_us, last_us + 1] {
                    with_replay(|io| {
                        assert!(io.clock.advance_to_us(now_us));
                        let result = flow.press_and_queue(
                            io,
                            intervals,
                            ZERO_PRESS_MS,
                            Some((zero, section)),
                        );
                        if now_us <= last_us {
                            result.unwrap_or_else(|err| {
                                panic!("{section} {origin_us}μs，当前 {now_us}μs：{err:?}")
                            });
                            assert_eq!(io.commands.len(), 1);
                        } else {
                            assert_eq!(result.unwrap_err().code, StopCode::MissedTrigger);
                            assert!(io.commands.is_empty());
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn cursor_must_start_and_finish_before_selection_frame() {
        for on_write in [false, true] {
            with_replay(|replay| {
                // 301.934s 是上述 Seed 的首个选择帧，等于选择帧也应弃轮。
                replay.cursor_lag = Some((on_write, 301_934));
                let error = run_replay(replay, 390, 40).unwrap_err();
                assert_eq!(error.code, StopCode::MissedTrigger);
                assert_eq!(replay.commands.len(), 12 + usize::from(on_write));
                assert!(
                    !replay
                        .stages
                        .iter()
                        .any(|(stage, _)| *stage == Stage::Confirm)
                );
            });
        }
    }

    #[test]
    fn delay_bounds_and_dialog_timeout() {
        assert!(validate_starter_delay(0).is_ok());
        assert!(validate_starter_delay(77).is_ok());
        for invalid in [-1, 78, i64::MAX] {
            assert_eq!(
                validate_starter_delay(invalid).unwrap_err().code,
                StopCode::ScriptError
            );
        }
        assert_eq!(
            StarterRecipe::new(25, 40).unwrap_err().code,
            StopCode::ScriptError
        );
        with_replay(|replay| {
            replay.withhold = Some(Stage::Start);
            let error = run_replay(replay, 393, 40).unwrap_err();
            assert_eq!(error.code, StopCode::StarterUnknown);
            assert!(replay.commands.is_empty());
        });
    }

    struct SingleFrame(Mutex<Arc<RawFrame>>);

    impl FrameHub for SingleFrame {
        fn publish(&self, frame: Arc<RawFrame>) -> Result<(), VideoError> {
            *self.0.lock().unwrap() = frame;
            Ok(())
        }

        fn latest(&self, generation: u64) -> Result<Arc<RawFrame>, VideoError> {
            let frame = self.0.lock().unwrap();
            if generation == frame.video_generation {
                Ok(Arc::clone(&frame))
            } else {
                Err(VideoError::FrameExpired)
            }
        }
    }

    fn synthetic_dialog() -> Arc<SingleFrame> {
        let mut source =
            SyntheticSource::color_bars("test-dialog", 7, 64, 100, 60, Fault::None).unwrap();
        let frame = source.next_frame(100).unwrap();
        let mut pixels = vec![0; 64 * 100];
        for row in pixels.chunks_exact_mut(64).skip(76).take(10) {
            // 206 触发御三家白底阈值，但低于普通对话框探针的 211。
            row[8..56].fill(206);
        }
        Arc::new(SingleFrame(Mutex::new(Arc::new(RawFrame {
            captured_at_ms: 0,
            pixel_format: PixelFormat::Gray8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 64,
            }],
            bytes: pixels.into(),
            ..(*frame).clone()
        }))))
    }

    #[test]
    fn observer_rejects_stale_generation_and_detaches_blocked_ocr() {
        let clock = Arc::new(VirtualClock::default());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let calls = AtomicUsize::new(0);
        let ocr = Arc::new(MockOcrEngine::new(move |image, path| {
            assert_eq!(path, OcrPath::DetRec);
            assert_eq!((image.width(), image.height()), (48, 10));
            let i = calls.fetch_add(1, Ordering::Relaxed);
            entered_tx.send(i).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Ok(("怎麼回事？剛才那兩人……".into(), 1.0))
        }));
        let hub = synthetic_dialog();
        let publish_next = || {
            let mut frame = (*hub.latest(7).unwrap()).clone();
            frame.frame_id += 1;
            frame.frame_seq += 1;
            hub.publish(Arc::new(frame)).unwrap();
        };
        let observer =
            DialogObserver::spawn(clock.clone(), hub.clone(), ocr, 7, CancelToken::default())
                .unwrap();
        let wait = || entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        observer.set_enabled(true);
        assert_eq!(wait(), 0);
        observer.set_enabled(false);
        observer.set_enabled(true);
        publish_next();
        release_tx.send(()).unwrap();
        assert_eq!(wait(), 1);
        publish_next();
        release_tx.send(()).unwrap();
        assert_eq!(wait(), 2);
        assert!(observer.latest(0).unwrap().is_none());
        publish_next();
        release_tx.send(()).unwrap();
        assert_eq!(wait(), 3);
        assert!(observer.latest(0).unwrap().is_some());
        assert!(observer.latest(2_000).unwrap().is_some());
        assert!(observer.latest(2_001).unwrap().is_none());
        // 推理仍锁在回放门控；最终选球前必须在门控释放前完成停机。
        let started = Instant::now();
        observer.stop_nonblocking();
        drop(observer);
        assert!(started.elapsed() < Duration::from_secs(1));
        release_tx.send(()).unwrap();
    }
}
