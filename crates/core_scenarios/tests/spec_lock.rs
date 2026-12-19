//! PAD-05 通过真实定点倒计时驱动键盘通道和模拟串口。
#[allow(dead_code)]
#[path = "hunt/replay.rs"]
mod replay;

use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use bdsp_core_gateway::next_manual_edge;
use bdsp_rng::{
    generator::{Lead, ScanRange, StaticRequest, TrainerProfile, generate_static},
    species::encounter,
};
use controller_port::{
    ControllerError, ControllerPort, ManualChannelState, ManualInputChange, ManualInputEdge,
    SwitchButton,
};
use replay::{Replay, corpus, golden_seed};
use serde_json::{Value, json};
use video_hub::{CaptureSource, RawFrame, VideoError};

fn future_target_group(corpus: &Value) -> Value {
    let profile = TrainerProfile::default();
    let wanted = generate_static(
        &StaticRequest {
            seed: golden_seed(corpus),
            range: ScanRange {
                initial_adv: 0,
                extra_adv: 256,
                offset: 0,
            },
            encounter: *encounter(483, profile.version).unwrap(),
            profile,
            lead: Lead::None,
        },
        &[],
        None,
    )
    .unwrap()
    .into_iter()
    .find(|row| row.advances >= 60)
    .expect("应存在距当前至少 60 帧的未来候选");
    json!({"ivMin": wanted.ivs, "ivMax": wanted.ivs})
}

fn hunt_config(groups: Vec<Value>) -> Value {
    json!({
        "target":{"species":483,"groups":groups},"wakeBeforeCapture":false,"seedConfigId":"config_hunt_replay.json",
        "range":256,"maxWait":100000,"start":"capture","loop":{"kind":"once"},
        "delay":{"strategy":"fixed","base":0,"nextEstimate":0,"window":5},
        "shinyThresholdSec":0,"scripts":{"shiny":"shiny.txt"}
    })
}

fn wait_for_unlock(port: &ControllerPort) {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut changes = port.subscribe_output();
    loop {
        let output = changes.next_until(deadline).expect("等待收尾释放手柄");
        assert_ne!(output.manual_state, ManualChannelState::Enabled);
        if !output.input_locked() {
            return;
        }
    }
}

#[test]
fn reopening_virtual_pad_during_hunt_countdown_blocks_default_l() {
    let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
    let port = replay.core.controller_port();
    let manual = port.manual_channel();
    let taps = port.subscribe_manual_tap();
    let press_l = |pressed| {
        // SPEC-LOCK: 复用原生钩子的键盘入队入口，默认物理 L 映射 Switch A。
        manual
            .submit_keyboard_with_age(
                ManualInputEdge {
                    connection_generation: port.output().connection_generation,
                    edge_seq: next_manual_edge(),
                    observed_at_ms: 0,
                    change: ManualInputChange::Button {
                        button: SwitchButton::A,
                        pressed,
                    },
                },
                Duration::ZERO,
            )
            .unwrap()
    };
    let corpus = corpus();
    assert_eq!(port.output().manual_state, ManualChannelState::Closed);
    // 选取距当前至少 60 帧的未来候选，保证停留在纯倒计时 waitTrigger 而不触发撞闪脚本。
    let run = replay.request(
        "hunt.start",
        json!({"config":hunt_config(vec![future_target_group(&corpus)])}),
    );
    replay.event("round.started", |_| true);
    replay.capture(1, &corpus);
    replay.event("phase", |event| event["phase"] == "waitTrigger");
    assert!(!port.output().lease_active, "倒计时不持有动作租约");
    let count_a = || {
        replay
            .reports()
            .iter()
            .filter(|report| report.buttons == [SwitchButton::A])
            .count()
    };
    let before = count_a();
    // SPEC-LOCK: 重开浮窗请求启用，是否拦截由串口仲裁决定。
    let _ = manual.set_state(ManualChannelState::Enabled);
    if press_l(true) {
        taps.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    assert_eq!(count_a() - before, 0, "撞闪倒计时收到手动 A");
    assert!(!press_l(false));

    replay.request("task.stop", json!({"runId":run["runId"]}));
    replay.event("run.stopped", |event| {
        event["report"]["runId"] == run["runId"]
    });
    wait_for_unlock(&port);
    manual.set_state(ManualChannelState::Enabled).unwrap();
    assert!(press_l(true));
    taps.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(press_l(false));
    assert_eq!(count_a() - before, 1, "主动接管后只收到一次手动 A");
    replay.shutdown();
}

struct FaultCapture(mpsc::Receiver<VideoError>);

impl CaptureSource for FaultCapture {
    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        Err(self
            .0
            .recv_timeout(Duration::from_millis(timeout_ms))
            .unwrap_or(VideoError::NoFrames))
    }

    fn stop(&mut self, _: u64) -> Result<(), VideoError> {
        Ok(())
    }
}

#[test]
fn reservation_releases_after_natural_round_end_and_video_fault_protection() {
    let corpus = corpus();
    for fault in [false, true] {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let (fault_tx, fault_rx) = mpsc::channel();
        if fault {
            replay
                .core
                .video_capture()
                .lock()
                .unwrap()
                .start(FaultCapture(fault_rx), 1_000)
                .unwrap();
            replay.frame(2, 0);
        }
        let port = replay.core.controller_port();
        let manual = port.manual_channel();
        let groups = if fault {
            vec![future_target_group(&corpus)]
        } else {
            vec![json!({"ivMin":[31,31,31,31,31,31]})]
        };
        let run = replay.request("hunt.start", json!({"config":hunt_config(groups)}));
        replay.event("round.started", |_| true);
        assert_eq!(
            manual.set_state(ManualChannelState::Enabled),
            Err(ControllerError::Busy)
        );
        let captured = replay.capture(1, &corpus);
        if fault {
            replay.event("phase", |event| event["phase"] == "waitTrigger");
            replay.frame(captured + 1, 2);
            let before = replay.reports().len();
            let gate = replay.serial.block_next_write();
            fault_tx
                .send(VideoError::Backend("测试采集故障".into()))
                .unwrap();
            assert!(gate.wait_until_entered(Instant::now() + replay::WAIT));
            // SPEC-LOCK: 真实硬故障归中未结算时不可抢回控制，保护 HOME 仍能发出。
            assert_eq!(
                manual.set_state(ManualChannelState::Enabled),
                Err(ControllerError::Busy)
            );
            gate.release();
            replay.release_after(before, |report| report.buttons == [SwitchButton::Home]);
        }
        let stopped = replay.event("run.stopped", |event| {
            event["report"]["runId"] == run["runId"]
        });
        if fault {
            assert_eq!(stopped["report"]["code"], "deviceLost");
        } else {
            assert_eq!(stopped["report"]["code"], "noCandidate");
        }
        // SPEC-LOCK: run.stopped 广播时任务预留必须已经释放，避免界面立刻接管撞上 Busy。
        assert!(!port.output().automation_reserved);
        manual.set_state(ManualChannelState::Enabled).unwrap();
        replay.shutdown();
    }
}
