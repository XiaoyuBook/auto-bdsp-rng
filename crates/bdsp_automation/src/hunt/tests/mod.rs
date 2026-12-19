use super::{
    HuntGuard, HuntOcrRegions, HuntPreparation, HuntRecipe, HuntRound, HuntRunFrozen, HuntRunner,
    HuntSeedTemplate, Position, RoundConfigProvider, RoundFlow, Selection,
    candidate::{candidate_row, rng_filter},
    capture::CorrectionKind,
    delay_policy,
    frozen::validate_round,
    judgment::DIALOG_TIMEOUT_MS,
    search::{MAX_CANDIDATES, SEARCH_CHUNK_FRAMES, SearchBlock},
    timing::{
        AdvancePlan, AdvanceRecovery, FinalTiming, advance_and_plan, advance_plan, final_timing,
        trigger_for,
    },
};
use crate::{
    ports::{
        AutomationContext, CaptureWireMode, RunInfo, SearchSnapshotKind, WorkflowEvent,
        WorkflowFailure,
    },
    preflight::uses_teleport_slot,
    scripts::FrozenScript,
    starter::{Judgment, ManagedRecipe},
};
use arbiter::{AutomationRunSlot, Clock, ReadinessChecker, StopPlan, VirtualClock};
use bdsp_actions::{
    blink::{BlinkCaptureConfig, BlinkEntryMode, EyeTemplate},
    controller_port::{ControllerPort, MockEasyConTransport, SwitchButton},
    ocr_panels::SummaryRegions,
    timing::DialogStage,
    video_hub::{
        CaptureSource, FrameHub, LatestFrameHub, RectPx,
        synthetic::{Fault, SyntheticSource},
    },
    vision_ops::pixel::{GrayImage, Rect},
};
use bdsp_config_store::configs::{
    HuntConfig, HuntCorrection, HuntDelay, HuntTarget as StoreTarget, LoopMode, StartPoint,
};
use bdsp_ledger::{
    AbilityFilter, Candidate, CandidateSource, CandidateTag, DelayStrategy, HuntTarget, Phase,
    ReverseMatchKind, RoundFrozen, RoundKey, RoundOutcome, RunLedger, ShinyFilter, StopCode,
    SyncSource, TargetFilter, TaskKind, TimelineKind,
};
use bdsp_rng::{
    SeedPair64,
    blink::{AdvAnchor, AdvanceMode, ReidentifyMode, TimelineConfig, project_adv, time_to_adv_sec},
    generator::{Lead, ScanRange, StaticRequest, TrainerProfile, generate_static},
    species::{CHARACTERISTICS, NATURES, encounter},
};
use ecs_runtime::ScriptBundle;
use serde_json::Value;
use std::{
    collections::HashSet,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

mod judgment;
mod round;
mod search;
mod search_clock;
mod timing;

#[derive(Default)]
struct Provider {
    samples: Mutex<Vec<Vec<u32>>>,
    reads: Mutex<u32>,
}

impl RoundConfigProvider for Provider {
    fn latest_round_params(&self, species: u16, _: bool) -> Result<RoundFrozen, WorkflowFailure> {
        assert_eq!(species, 493);
        let mut reads = self.reads.lock().unwrap();
        *reads += 1;
        Ok(frozen_round(1452 + i64::from(*reads)))
    }
    fn record_delay_sample(
        &self,
        species: u16,
        starter: bool,
        candidates: Vec<u32>,
    ) -> Result<(u32, u64), WorkflowFailure> {
        assert_eq!(species, 493);
        assert!(!starter);
        let estimate = candidates[0];
        let mut samples = self.samples.lock().unwrap();
        samples.push(candidates);
        Ok((estimate, samples.len() as u64))
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<WorkflowEvent>>);

impl crate::ports::AutomationSink for Sink {
    fn on_event(&self, event: WorkflowEvent) {
        self.0.lock().unwrap().push(event);
    }
    fn on_log(
        &self,
        _: Phase,
        _: &'static str,
        _: Option<&RoundKey>,
        _: crate::ports::AutomationLogLevel,
        _: String,
    ) {
    }
}

fn frozen_round(delay: i64) -> RoundFrozen {
    RoundFrozen {
        delay,
        delay_revision: None,
        strategy: DelayStrategy::Last,
        species: 493,
        target: Some(HuntTarget {
            species: 493,
            groups: vec![TargetFilter::default()],
        }),
        script_wait_frames: 0,
        shiny_threshold_sec: Some(0.0),
    }
}

fn fixture_run(
    video_generation: u64,
    controller_generation: u64,
    loop_mode: LoopMode,
) -> HuntRunFrozen {
    let config = HuntConfig {
        target: StoreTarget {
            species: 493,
            ..StoreTarget::default()
        },
        loop_mode,
        // 回合夹具按“入口即采集”的时序排帧，采集前唤醒由 bdsp_actions 的 blink_wake 覆盖。
        wake_before_capture: false,
        ..HuntConfig::default()
    };
    let script = |slot, body| FrozenScript::compile(&ScriptBundle::standalone(slot, body)).unwrap();
    HuntRunFrozen::new(
        &config,
        HuntPreparation {
            scripts: [
                ("seed".into(), script("seed.ecs", "WAIT 1")),
                ("shiny".into(), script("shiny.ecs", "_闪帧 = 10\nA 50")),
            ]
            .into(),
            seed: HuntSeedTemplate {
                template: EyeTemplate::new(GrayImage::new(2, 2, vec![0, 0, 255, 255]).unwrap())
                    .unwrap(),
                capture: BlinkCaptureConfig {
                    region: Rect::full(2, 2),
                    threshold: 0.9,
                    entry: BlinkEntryMode::ManualOrConfigTest,
                    timeout_ms: 20,
                },
                npc: 0,
                one_pk_npc: false,
                timeline: TimelineConfig::default(),
            },
            transition: None,
            profile: TrainerProfile::default(),
            first_round: frozen_round(1452),
            existing_seed: None,
            video_generation,
            controller_generation,
            ocr_regions: HuntOcrRegions::default(),
        },
    )
    .unwrap()
}

struct Harness {
    slot: AutomationRunSlot,
    permit: arbiter::RunPermit,
    clock: Arc<dyn Clock>,
    hub: Arc<dyn FrameHub>,
    controller: ControllerPort,
    transport: MockEasyConTransport,
    ledger: RunLedger,
    sink: Sink,
    now: Arc<VirtualClock>,
}

impl Harness {
    fn new() -> Self {
        let slot = AutomationRunSlot::default();
        let permit = ReadinessChecker::<()>::default()
            .check_and_prepare(&(), &slot, StopPlan::default())
            .admission
            .unwrap();
        let now = Arc::new(VirtualClock::default());
        let clock: Arc<dyn Clock> = now.clone();
        let hub = Arc::new(LatestFrameHub::new(NonZeroUsize::MIN));
        let mut source =
            SyntheticSource::color_bars("hunt-test", hub.generation(), 64, 32, 60, Fault::None)
                .unwrap();
        hub.publish(source.next_frame(100).unwrap()).unwrap();
        let controller = ControllerPort::new();
        let transport = MockEasyConTransport::new();
        controller
            .connect_with("COM23", Box::new(transport.clone()))
            .unwrap();
        Self {
            slot,
            permit,
            clock,
            hub,
            controller,
            transport,
            ledger: RunLedger::new(),
            sink: Sink::default(),
            now,
        }
    }
    /// 最近一次阶段事件。
    fn last_phase(&self) -> Option<Phase> {
        self.sink
            .0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                WorkflowEvent::PhaseChanged { phase, .. } => Some(*phase),
                _ => None,
            })
    }

    /// SPEC-11 测试时钟：真实时钟下，判闪线程的轮询与撞闪脚本并行，不会让时间多走。
    /// 共享虚拟时钟若被两个线程各自累加，推进量取决于调度，运行线程可能在首键复核时
    /// 被判越过触发帧。运行线程仍在执行脚本时，判闪线程的等待只让出 CPU，由运行线程推进；
    /// 运行线程进入“读取撞闪结果”后在等判闪线程结束，才由判闪线程推进。
    /// 返回 `true` 时调用方的 sleeper 应直接返回，不推进时钟、不发布画面。
    fn judge_waits_for_runner(&self) -> bool {
        if thread::current().name() != Some("定点判闪") || self.last_phase() == Some(Phase::Ocr)
        {
            return false;
        }
        thread::sleep(std::time::Duration::from_micros(50));
        true
    }

    /// 可重放的调度扰动（真实时间）：运行线程在撞闪阶段每次复核设备时随机停顿 0～1 毫秒，
    /// 模拟 CPU 繁忙时被抢占。`generation` 原样返回，作 `video_generation` 使用。
    fn runner_jitter(&self, seed: u64, generation: u64) -> impl Fn() -> u64 + Send + Sync + '_ {
        let state = Mutex::new(seed.max(1));
        move || {
            if thread::current().name() != Some("定点判闪")
                && self.last_phase() == Some(Phase::Shiny)
            {
                let mut x = state.lock().unwrap();
                *x ^= *x << 13;
                *x ^= *x >> 7;
                *x ^= *x << 17;
                let micros = [0, 20, 200, 1_000][(*x % 4) as usize];
                drop(x);
                thread::sleep(std::time::Duration::from_micros(micros));
            }
            generation
        }
    }

    fn context<'a>(
        &'a self,
        sleeper: &'a crate::ports::AutomationSleeper<'a>,
    ) -> AutomationContext<'a> {
        static WALL: fn() -> u64 = || 1_700_000_000_000;
        static VIDEO: fn() -> u64 = || 0;
        // LatestFrameHub 从第一代起步。读取同步槽时沿用同一常量。
        static VIDEO_ONE: fn() -> u64 = || 1;
        let video = self.hub.latest(1).map_or(0, |frame| frame.video_generation);
        AutomationContext {
            permit: &self.permit,
            slot: &self.slot,
            clock: &self.clock,
            wall_now_ms: &WALL,
            frame_hub: &self.hub,
            video_generation: if video == 0 { &VIDEO } else { &VIDEO_ONE },
            expected_video_gen: video,
            controller: &self.controller,
            expected_controller_gen: self.controller.output().connection_generation,
            ocr: None,
            ledger: &self.ledger,
            sink: &self.sink,
            sleeper: Some(sleeper),
        }
    }
}

fn test_candidate(round: &HuntRound<'_, '_, '_>, seed: SeedPair64) -> Candidate {
    let row = generate_static(
        &round.request(
            seed,
            ScanRange {
                initial_adv: 0,
                extra_adv: 0,
                offset: 0,
            },
            Lead::None,
        ),
        &[],
        None,
    )
    .unwrap()
    .remove(0);
    candidate_row(
        &row,
        1,
        "测试",
        Lead::None,
        CandidateSource::Normal,
        Some(true),
        true,
    )
}

fn start_search<'a, 'run, 'ctx>(
    runner: &'a HuntRunner<'run>,
    ctx: &'a AutomationContext<'ctx>,
    key: &'a RoundKey,
) -> HuntRound<'a, 'run, 'ctx> {
    let frozen = &runner.frozen.prepared.first_round;
    ctx.start_run(RunInfo {
        kind: TaskKind::Hunt,
        start_point: StartPoint::Capture,
        loop_mode: LoopMode::Once,
        started_at: 0,
    })
    .unwrap();
    ctx.start_round(key, TaskKind::Hunt, Phase::Search, frozen.clone())
        .unwrap();
    HuntRound {
        runner,
        ctx,
        key,
        frozen,
        phase: Phase::Search,
        search_count: 0,
        snapshot_id: None,
        parent_snapshot_id: None,
        sync_active: false,
        locked_target: None,
    }
}
