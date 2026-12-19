//! 手动测种与校正。仅实际接受的结果可更新实时推进锚点。

use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use arbiter::{CancelToken, InteractivePermit};
use bdsp_actions::{
    blink::{
        BlinkActionError, BlinkCapture, BlinkCaptureConfig, BlinkEntryMode, BlinkEvent,
        blink_keepalive_due, capture_player_blinks, capture_seed_munchlax_64, player_seed_anchor,
        reidentify_seed_with_limit,
    },
    timing::ActionContext,
};
use bdsp_automation::ports::CaptureClock;
use bdsp_config_store::seed_config::SeedKind;
use bdsp_rng::{
    blink::{AdvAnchor, AdvanceMode, REGULAR_LAST_ADVANCE, ReidentifyMode, project_adv},
    prng::SeedPair64,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use table_and_logs::{LogLevel, LogMessage};
use video_hub::FrameHub;

use crate::{
    CoreGateway, GatewayError, decode,
    seed::{ResolvedSeed, save_before_probe_error, vision_rect},
    wall_ms,
};

/// 手动 40 眨测种与校正超时预算（10 分钟）。
const CAPTURE_TIMEOUT_MS: u64 = 600_000;
/// 手动小卡比兽 64 眨测种超时预算（20 分钟，覆盖长间隔 64 眨回放与实机采集）。
const TID_CAPTURE_TIMEOUT_MS: u64 = 1_200_000;

fn manual_capture_timeout_ms(mode: Mode) -> u64 {
    if matches!(mode, Mode::Tid) {
        TID_CAPTURE_TIMEOUT_MS
    } else {
        CAPTURE_TIMEOUT_MS
    }
}

#[derive(Default)]
pub(crate) struct CaptureState(Mutex<CaptureSession>);

#[derive(Default)]
struct CaptureSession {
    capture: Option<CancelToken>,
    live: Option<CancelToken>,
    accepted: Option<Accepted>,
    attempt: Option<Value>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Seed,
    Tid,
    Correction,
}

/// 配置试测传 `test: true` 和已保存 `seedConfigId`；兼容手动入口的旧 `configId` 字段。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptureConfigRequest {
    #[serde(alias = "configId")]
    seed_config_id: Option<String>,
    #[serde(default)]
    test: bool,
    #[serde(default)]
    use_draft: bool,
    #[serde(default)]
    unsaved_changes: bool,
}

impl CaptureConfigRequest {
    fn config_id(&self) -> Result<&str, GatewayError> {
        // SPEC-15: 兼容旧请求以便给出保存提示，但不允许拿任何草稿开始采集。
        if self.use_draft || self.unsaved_changes {
            return Err(save_before_probe_error());
        }
        self.seed_config_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| {
                if self.test {
                    save_before_probe_error()
                } else {
                    GatewayError::new("请选择 Seed 配置。")
                }
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    #[serde(flatten)]
    config: CaptureConfigRequest,
    mode: Mode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CorrectRequest {
    #[serde(flatten)]
    config: CaptureConfigRequest,
    seed0: String,
    seed1: String,
    npc_mode: Option<NpcMode>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum NpcMode {
    Normal,
    OnePkNpc,
}

#[derive(Clone, Copy)]
struct Correction {
    seed: SeedPair64,
    npc_mode: NpcMode,
}

#[derive(Clone, Copy)]
struct Accepted {
    generation: u64,
    mode: Mode,
    seed: SeedPair64,
    anchor: AdvAnchor,
    measured_at: u64,
}

impl Accepted {
    fn wire(self, adv: u64) -> Value {
        json!({"mode":self.mode,"seed0":format!("{:016X}",self.seed.0),"seed1":format!("{:016X}",self.seed.1),"adv":adv,"measuredAt":self.measured_at})
    }
}

impl CoreGateway {
    pub(crate) fn request_capture(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "capture.start" => {
                let request: StartRequest = decode(payload)?;
                if matches!(request.mode, Mode::Correction) {
                    return Err(GatewayError::new("捕获模式无效。"));
                }
                self.start_capture(
                    request.mode,
                    request.config.config_id()?,
                    request.config.test,
                    None,
                )?;
            }
            "capture.correct" => {
                let request: CorrectRequest = decode(payload)?;
                let config_id = request.config.config_id()?;
                let seed = SeedPair64(
                    parse_seed_word(&request.seed0)?,
                    parse_seed_word(&request.seed1)?,
                );
                if seed == SeedPair64(0, 0) {
                    return Err(GatewayError::new("Seed 不能全为零。"));
                }
                let npc_mode = if request.config.test {
                    // 试测在读盘后按保存的 onePkNpc 决定眨眼模式。
                    NpcMode::Normal
                } else {
                    request
                        .npc_mode
                        .ok_or_else(|| GatewayError::new("请选择校正模式。"))?
                };
                self.start_capture(
                    Mode::Correction,
                    config_id,
                    request.config.test,
                    Some(Correction { seed, npc_mode }),
                )?;
            }
            "capture.stop" => {
                let state = self.capture.0.lock().unwrap();
                // SPEC-15/18：编辑卡卸载时发出的停止可能晚于下一次手动捕获，持同一把锁核对来源。
                // 手动采集的进度省略 test。旧窗口的空参数仍停止当前采集。
                let testing = state.attempt.as_ref().is_some_and(|a| a["test"] == true);
                if let Some(cancel) = &state.capture
                    && payload.get("test").is_none_or(|test| test == testing)
                {
                    cancel.cancel();
                }
            }
            "capture.state" => return Ok(self.capture_state_wire()),
            "capture.liveStart" => {
                let mut state = self.capture.0.lock().unwrap();
                self.start_live(&mut state)?;
            }
            "capture.liveStop" => self.stop_capture_live(),
            _ => return Err(GatewayError::new("未知的捕获命令。")),
        }
        Ok(Value::Null)
    }

    pub(crate) fn active_capture(&self) -> bool {
        self.capture.0.lock().unwrap().capture.is_some()
    }

    pub(crate) fn capture_state_wire(&self) -> Value {
        let state = self.capture.0.lock().unwrap();
        let mut wire = json!({"live":state.live.is_some()});
        if let Some(seed) = self.last_successful_seed() {
            wire["lastSuccessfulSeed"] = seed;
        }
        if let Some(accepted) = state.accepted {
            wire["accepted"] = accepted.wire(accepted.anchor.advances);
        }
        if let Some(attempt) = &state.attempt {
            wire["attempt"] = attempt.clone();
        }
        wire
    }

    /// 隐藏实时推进，保留测量锚点供同一视频代重新打开。
    pub(crate) fn stop_capture_live(&self) {
        let mut state = self.capture.0.lock().unwrap();
        if let Some(cancel) = state.live.take() {
            cancel.cancel();
            if let Some(accepted) = state.accepted {
                self.publish_live(accepted, false);
            }
        }
    }

    fn start_capture(
        &self,
        mode: Mode,
        config_id: &str,
        test: bool,
        mut correction: Option<Correction>,
    ) -> Result<(), GatewayError> {
        // SPEC-15: 先校验试测是否已保存，设备故障不能覆盖明确的保存提示。
        let saved_probe = test
            .then(|| self.resolve_seed(config_id, true))
            .transpose()?;
        let frame = self.lookup_frame(None, None)?;
        let generation = frame.video_generation;
        let seed = match saved_probe {
            Some(seed) => seed,
            None => self.resolve_seed(config_id, false)?,
        };
        if test && let Some(correction) = &mut correction {
            correction.npc_mode = if seed.config.one_pk_npc {
                NpcMode::OnePkNpc
            } else {
                NpcMode::Normal
            };
        }
        let region = seed.config.roi;
        let template_size = seed.template_size;
        // SPEC-15: 两类模板都允许闭区间配置。匹配分数下界只判闭眼，空区间仍可启动采集。
        if !(0.0..=1.0).contains(&seed.config.threshold) {
            return Err(GatewayError::new("匹配阈值须在 0 到 1 之间（含端点）。"));
        }
        // SPEC-15: 手动采集和试测检查同一份保存尺寸，识别区越界要在申请采集槽或发键前报错。
        if !vision_rect(region).fits(frame.width, frame.height) {
            return Err(GatewayError::new("识别区域须完整放入当前视频画面"));
        }
        // SPEC-15: 逐边比较模板与识别区的原始像素，同尺寸恰好可以匹配。
        for (axis, template, search) in [
            ("宽度", template_size.0, region.w),
            ("高度", template_size.1, region.h),
        ] {
            if template > search {
                return Err(GatewayError::new(format!(
                    "眼睛模板{axis} {template} 像素大于识别区域{axis} {search} 像素"
                )));
            }
        }
        let npc = if matches!(mode, Mode::Tid) {
            0
        } else {
            u8::try_from(seed.config.npc)
                .map_err(|_| GatewayError::new("NPC 数必须在 0–255 之间。"))?
        };
        let total = match (mode, correction.map(|value| value.npc_mode)) {
            (Mode::Seed, _) => 40,
            (Mode::Tid, _) => 64,
            (_, Some(NpcMode::OnePkNpc)) => 20,
            _ => 7,
        };
        let permit = self
            .arbiter
            .interactive_tools()
            .try_acquire()
            .map_err(crate::capture::interactive_admission_error)?;
        let cancel = permit.cancel_token();
        let gateway = self.clone();
        let mut state = self.capture.0.lock().unwrap();
        // 前一轮在发布终态前仍持有交互槽。任务开始后从该锁读到完整进度。
        self.spawn("manual-capture", move || {
            gateway.run_capture(permit, mode, generation, seed, npc, total, test, correction)
        })?;
        state.capture = Some(cancel);
        self.publish_capture_progress(&mut state, mode, 0, total, test);
        if !test && let Some(live) = state.live.take() {
            live.cancel();
            if let Some(accepted) = state.accepted {
                self.publish_live(accepted, false);
            }
        }
        drop(state);
        self.sync_activity();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_capture(
        &self,
        permit: InteractivePermit,
        mode: Mode,
        generation: u64,
        seed: ResolvedSeed,
        npc: u8,
        total: usize,
        test: bool,
        correction: Option<Correction>,
    ) {
        let token = permit.cancel_token();
        {
            // 等待入口发布进度后才提交识别参数，也避免启动前就发生设备接管。
            let _state = self.capture.0.lock().unwrap();
            if !token.is_cancelled() && self.frames.generation() == generation {
                self.set_capture_overlay(generation, Some(&seed));
            }
        }
        let entry = if test { "配置试测" } else { "手动" };
        let action = match mode {
            Mode::Seed => "主角测种",
            Mode::Tid => "小卡比兽测种",
            Mode::Correction => "校正",
        };
        let mut log = LogMessage::new(
            wall_ms(),
            LogLevel::Info,
            "capture",
            format!("{entry}{action}开始（0/{total} 眨）"),
        );
        log.context = BTreeMap::from([
            ("mode".into(), json!(mode)),
            ("test".into(), json!(test)),
            ("configId".into(), json!(seed.config.id)),
            ("threshold".into(), json!(seed.config.threshold)),
            ("roi".into(), json!(seed.config.roi)),
            (
                "templateSize".into(),
                json!({"w":seed.template_size.0,"h":seed.template_size.1}),
            ),
            ("videoGeneration".into(), json!(generation)),
            ("npc".into(), json!(npc)),
            ("total".into(), json!(total)),
            ("done".into(), json!(0)),
            ("status".into(), json!("running")),
            ("stage".into(), json!("observe")),
        ]);
        if test && seed.config.kind == SeedKind::Transition {
            // SPEC-15: 过场试测保留磁盘高级参数便于核对；手动校正从观测末眨起算，无白屏段。
            log.context
                .insert("advanced".into(), json!(seed.config.advanced));
        }
        if let Some(correction) = correction {
            log.context
                .insert("maxAdv".into(), json!(REGULAR_LAST_ADVANCE));
            log.context
                .insert("npcMode".into(), json!(correction.npc_mode));
            log.context
                .insert("seed0".into(), json!(format!("{:016X}", correction.seed.0)));
            log.context
                .insert("seed1".into(), json!(format!("{:016X}", correction.seed.1)));
        }
        self.logs.publish(log.clone());
        self.sync_logs();
        let controller = self.controller.output();
        let lease = if blink_keepalive_due(10, total)
            && controller.baud_rate.is_some()
            && !token.is_cancelled()
            && self.frames.generation() == generation
        {
            // SPEC-18: 已连接手柄占锁失败仍可观测，但必须告警让玩家知道未执行保活。
            match self.controller.acquire() {
                Ok(lease) => Some(lease),
                Err(error) => {
                    self.capture_keepalive_warning(mode, test, None, &error);
                    None
                }
            }
        } else {
            None
        };
        let clock = CaptureClock {
            clock: self.clock.as_ref(),
            token: &token,
        };
        // SPEC-06/18：保活期间虚拟时间可能停住，同代故障仍须打断租期并松键，收尾保留故障原因。
        let virtual_fault = || {
            self.clock
                .is_virtual()
                .then(|| self.frames.hard_fault(generation))
                .flatten()
        };
        let cancelled = || {
            token.is_cancelled()
                || self.frames.generation() != generation
                || virtual_fault().is_some()
        };
        let capture = BlinkCapture {
            ctx: ActionContext::new(&clock, &cancelled),
            hub: self.frames.as_ref(),
            video_generation: generation,
            template: &seed.template,
            config: BlinkCaptureConfig {
                region: vision_rect(seed.config.roi),
                threshold: seed.config.threshold,
                entry: BlinkEntryMode::ManualOrConfigTest,
                timeout_ms: manual_capture_timeout_ms(mode),
            },
            keepalive: lease.as_ref(),
        };
        let mut done = 0;
        let on_event = |event| {
            match event {
                BlinkEvent::Diagnostics {
                    skipped_frames,
                    ring_overflows,
                } => {
                    log.context
                        .insert("skippedFrames".into(), json!(skipped_frames));
                    log.context
                        .insert("ringOverflows".into(), json!(ring_overflows));
                }
                BlinkEvent::Progress(progress) => {
                    done = progress.done;
                    if !cancelled() {
                        let mut state = self.capture.0.lock().unwrap();
                        self.publish_capture_progress(&mut state, mode, done, total, test);
                    }
                }
                BlinkEvent::Sample(sample) => {
                    if !cancelled() {
                        self.publish_blink_sample(generation, Some(&seed.config.id), sample);
                    }
                }
                // SPEC-18: 实际写入失败继续观测，将眨次和驱动错误推给日志与工具页。
                BlinkEvent::KeepAliveFailed { blink, error } => {
                    self.capture_keepalive_warning(mode, test, Some(blink), &error);
                }
            }
        };
        let mut failed_observation = None;
        let result = match (mode, correction) {
            (Mode::Seed, _) => {
                capture_player_blinks(&capture, total, on_event).and_then(|observation| {
                    let result = player_seed_anchor(&observation, npc);
                    // 求解期间停止或视频换代时，优先收尾，不能发布求解结果或据此更新锚点。
                    capture.ctx.check()?;
                    if result.is_err() {
                        failed_observation = Some(observation);
                    }
                    result.map(|anchor| (anchor.state.into(), anchor))
                })
            }
            (Mode::Tid, _) => capture_seed_munchlax_64(&capture, on_event)
                .map(|result| (result.anchor.state.into(), result.anchor)),
            (Mode::Correction, Some(correction)) => {
                let reidentify_mode = match correction.npc_mode {
                    NpcMode::Normal => ReidentifyMode::Regular { npc },
                    NpcMode::OnePkNpc => ReidentifyMode::OnePokemonNpc,
                };
                // SPEC-25: 手动校正无提示，7/20 眨均覆盖 0..=1_000_000，含最后一帧。
                reidentify_seed_with_limit(
                    &capture,
                    correction.seed.into(),
                    None,
                    reidentify_mode,
                    0,
                    REGULAR_LAST_ADVANCE,
                    on_event,
                )
                .map(|result| {
                    (
                        correction.seed,
                        AdvAnchor {
                            state: result.state,
                            advances: result.advances,
                            measured_at_sec: result.measured_at_sec,
                            mode: correction_advance_mode(correction.npc_mode, npc),
                        },
                    )
                })
            }
            _ => Err(bdsp_actions::blink::BlinkActionError::InvalidConfig),
        };
        if let Some(lease) = lease {
            let _ = lease.release_neutral().or_else(|_| {
                lease.release_with_deadline(Instant::now() + Duration::from_millis(500));
                Ok::<(), controller_port::ControllerError>(())
            });
        }
        let mut state = self.capture.0.lock().unwrap();
        let (status, (stage, stage_label), message, accepted) = if token.is_cancelled() {
            (
                "stopped",
                ("cancelled", "停止"),
                "已停止捕获，保留上次成功的 Seed。".to_owned(),
                None,
            )
        } else if self.frames.generation() != generation {
            (
                "failed",
                ("sourceChanged", "视频源切换"),
                "视频源已断开或切换，本次捕获已停止。".to_owned(),
                None,
            )
        } else if let Some(error) = virtual_fault() {
            ("failed", ("observe", "采集"), error.to_string(), None)
        } else {
            match result {
                Ok((seed, anchor)) => {
                    let age_ms = self
                        .clock
                        .now_ms()
                        .saturating_sub((anchor.measured_at_sec * 1000.0).round() as u64);
                    let accepted = Accepted {
                        generation,
                        mode,
                        seed,
                        anchor,
                        measured_at: wall_ms().saturating_sub(age_ms),
                    };
                    let message = match mode {
                        Mode::Seed => "Seed 捕获成功".to_owned(),
                        Mode::Tid => "TID/SID 测种成功".to_owned(),
                        Mode::Correction => format!("校正成功，当前 Adv {}", anchor.advances),
                    };
                    ("success", ("complete", "完成"), message, Some(accepted))
                }
                Err(error) => {
                    let stage = match error {
                        BlinkActionError::Solver(_) => ("solve", "求解"),
                        BlinkActionError::ReidentifyNotFound => ("reidentify", "校正搜索"),
                        _ => ("observe", "采集"),
                    };
                    ("failed", stage, error.to_string(), None)
                }
            }
        };
        let mut event = accepted.map_or_else(
            || json!({"mode":mode}),
            |accepted| accepted.wire(accepted.anchor.advances),
        );
        if let Some(accepted) = accepted.filter(|_| !matches!(mode, Mode::Correction)) {
            let words = bdsp_rng::prng::SeedState32::from(accepted.seed).0;
            event["seeds"] = json!(words.map(|word| format!("{word:08X}")));
        }
        event["type"] = json!("capture.result");
        event["ok"] = json!(accepted.is_some());
        event["message"] = json!(message);
        let mut attempt =
            json!({"mode":mode,"done":done,"total":total,"status":status,"message":message});
        if test {
            event["test"] = json!(true);
            attempt["test"] = json!(true);
        }
        log.ts = wall_ms();
        log.level = if status == "failed" {
            LogLevel::Error
        } else {
            LogLevel::Info
        };
        log.summary = format!("{entry}{action}（{stage_label}，{done}/{total} 眨）：{message}");
        log.context.insert("status".into(), json!(status));
        log.context.insert("stage".into(), json!(stage));
        log.context.insert("done".into(), json!(done));
        if stage == "solve"
            && let Some(observation) = failed_observation
        {
            log.context.insert("observation".into(), json!(observation));
        }
        self.logs.publish(log);
        self.sync_logs();
        state.capture = None;
        state.attempt = Some(attempt);
        if let Some(accepted) = accepted.filter(|_| test || !matches!(mode, Mode::Correction)) {
            // SPEC-15: 试测校正写入观测末眨的真实状态；手动校正仅更新自身走表锚点。
            self.record_last_successful_seed(
                accepted.anchor.state.into(),
                if test { "probe" } else { "manual" },
            );
        }
        self.emit(event);
        if !test && let Some(accepted) = accepted {
            state.accepted = Some(accepted);
            let _ = self.start_live(&mut state);
        }
        self.set_capture_overlay(generation, None);
        permit.complete();
        drop(state);
        self.publish_current_overlay();
        self.sync_activity();
    }

    fn capture_keepalive_warning(
        &self,
        mode: Mode,
        test: bool,
        blink: Option<usize>,
        error: &controller_port::ControllerError,
    ) {
        let message = match blink {
            Some(0) => format!("采集前唤醒画面失败：{error}"),
            Some(blink) => format!("第 {blink} 眨保活失败：{error}"),
            None => format!("保活无法占用控制器：{error}"),
        };
        let mut warning = LogMessage::new(wall_ms(), LogLevel::Warn, "capture", &message);
        warning.context = BTreeMap::from([
            ("mode".into(), json!(mode)),
            ("test".into(), json!(test)),
            ("blink".into(), json!(blink)),
            ("stage".into(), json!("keepAlive")),
        ]);
        self.logs.publish(warning);
        self.sync_logs();
        self.emit(json!({"type":"capture.warning","mode":mode,"test":test,"blink":blink,"message":message}));
    }

    fn publish_capture_progress(
        &self,
        state: &mut CaptureSession,
        mode: Mode,
        done: usize,
        total: usize,
        test: bool,
    ) {
        let mut attempt = json!({"mode":mode,"done":done,"total":total});
        if test {
            attempt["test"] = json!(true);
        }
        let mut event = attempt.clone();
        attempt["status"] = json!("running");
        event["type"] = json!("capture.progress");
        state.attempt = Some(attempt);
        self.emit(event);
    }

    fn start_live(&self, state: &mut CaptureSession) -> Result<(), GatewayError> {
        let accepted = state
            .accepted
            .filter(|accepted| accepted.generation == self.frames.generation())
            .ok_or_else(|| GatewayError::new("请先成功测种或校正。"))?;
        if state.live.is_some() {
            return Ok(());
        }
        let cancel = CancelToken::default();
        let token = cancel.clone();
        let gateway = self.clone();
        self.spawn("manual-capture-live", move || {
            while !token.wait_cancelled_until(Instant::now() + Duration::from_millis(200)) {
                let mut state = gateway.capture.0.lock().unwrap();
                if token.is_cancelled() {
                    return;
                }
                if gateway.stopping() || gateway.frames.generation() != accepted.generation {
                    state.live = None;
                    gateway.publish_live(accepted, false);
                    return;
                }
                gateway.publish_live(accepted, true);
            }
        })?;
        state.live = Some(cancel);
        self.publish_live(accepted, true);
        Ok(())
    }

    fn publish_live(&self, accepted: Accepted, active: bool) {
        let adv = project_adv(&accepted.anchor, self.clock.now_ms() as f64 / 1000.0)
            .unwrap_or(accepted.anchor.advances);
        let mut event = accepted.wire(adv);
        event["type"] = json!("capture.live");
        event["active"] = json!(active);
        self.emit(event);
    }
}

/// 将交互槽的准入失败转为桌面可显示的错误。
pub(crate) fn interactive_admission_error(error: arbiter::AdmissionError) -> GatewayError {
    use arbiter::AdmissionError;
    match error {
        AdmissionError::Closed => GatewayError::coded("SHUTTING_DOWN", "业务入口正在排空。"),
        AdmissionError::AutomationBusy | AdmissionError::InteractiveBusy => {
            GatewayError::coded("TOOL_BUSY", "已有任务正在运行，请停止后重试。")
        }
        AdmissionError::IdExhausted => GatewayError::new("任务编号已用尽，请重启应用。"),
    }
}

fn correction_advance_mode(mode: NpcMode, npc: u8) -> AdvanceMode {
    // SPEC-25: 7 眨沿用 1.018 s 线性走表；20 眨从末眨开始包含 1 只宝可梦的 Timeline。
    match mode {
        NpcMode::Normal => AdvanceMode::Player { npc },
        NpcMode::OnePkNpc => AdvanceMode::Timeline {
            npc,
            pokemon_npc: 1,
        },
    }
}

fn parse_seed_word(value: &str) -> Result<u64, GatewayError> {
    if value.is_empty() || value.len() > 16 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(GatewayError::new(
            "Seed0 和 Seed1 必须分别是 1–16 位十六进制数。",
        ));
    }
    u64::from_str_radix(value, 16).map_err(GatewayError::from_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_capture_timeout_extends_for_munchlax_64_blinks() {
        assert_eq!(manual_capture_timeout_ms(Mode::Seed), 600_000);
        assert_eq!(manual_capture_timeout_ms(Mode::Correction), 600_000);
        assert_eq!(manual_capture_timeout_ms(Mode::Tid), 1_200_000);
    }
}
