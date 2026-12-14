use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use arbiter::{Clock, VirtualClock};
use bdsp_core_gateway::{CoreGateway, GatewayOptions, next_manual_edge};
use controller_port::{
    ManualChannelState, ManualInputChange, ManualInputEdge, MockEasyConTransport, SwitchButton,
    SwitchReport,
};
use serde_json::json;

fn gateway(dir: &tempfile::TempDir, clock: &Arc<VirtualClock>) -> CoreGateway {
    let mut options = GatewayOptions::new(dir.path(), dir.path().join("scripts"));
    options.clock = Some(clock.clone());
    CoreGateway::new(options).unwrap()
}

fn record(core: &CoreGateway, action: &str) {
    core.request("scripts.record", json!({"action":action}))
        .unwrap();
}

#[test]
fn automation_reservation_blocks_recording_even_in_action_gaps() {
    // SPEC-LOCK/29：倒计时等阶段没有动作租约，预留仍覆盖开始和继续录制。
    for action in ["start", "resume"] {
        let dir = tempfile::tempdir().unwrap();
        let core = gateway(&dir, &Arc::new(VirtualClock::default()));
        let port = core.controller_port();
        let mock = MockEasyConTransport::new();
        let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
        if action == "resume" {
            record(&core, "start");
            record(&core, "pause");
        }
        let reserved = port.reserve_for_automation(generation).unwrap();
        let events = core.subscribe_events();
        for lease in [false, true, false] {
            let owner = lease.then(|| reserved.acquire().unwrap());
            assert!(port.output().automation_reserved);
            assert_eq!(port.output().lease_active, lease);
            let before = mock.reports();
            let result = core.request("scripts.record", json!({"action":action}));
            assert!(result.is_err(), "{action} 在 lease={lease} 时误放行");
            assert_eq!(mock.reports(), before);
            assert!(!events.try_iter().any(|item| matches!(
                item.event["type"].as_str(),
                Some("script.recorded" | "script.state")
            )));
            if let Some(owner) = owner {
                // 测试只借用租约，不发键。同步归还后才能准确观察下一次动作间隙。
                owner.release_neutral().unwrap();
            }
        }
        // 失败不得改变原状态，释放预留后相同动作应立即可用。
        drop(reserved);
        record(&core, action);
        assert!(
            events
                .try_iter()
                .any(|e| e.event["state"]["recording"] == "on")
        );
        record(&core, "stop");
        core.shutdown_drain().unwrap();
    }
}

#[test]
fn ending_recording_during_automation_handoff_keeps_edges_without_second_neutral() {
    // SPEC-LOCK/29：预留已经归中，键盘接管回调结束前收到的暂停/停止只结算录制文本。
    for action in ["pause", "stop"] {
        let dir = tempfile::tempdir().unwrap();
        let core = gateway(&dir, &Arc::new(VirtualClock::default()));
        let port = core.controller_port();
        let mock = MockEasyConTransport::new();
        let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
        let channel = port.manual_channel();
        channel.set_state(ManualChannelState::Enabled).unwrap();
        let events = core.subscribe_events();
        let taps = port.subscribe_manual_tap();
        record(&core, "start");
        assert!(
            channel
                .submit(ManualInputEdge {
                    connection_generation: generation,
                    edge_seq: next_manual_edge(),
                    observed_at_ms: 0,
                    change: ManualInputChange::Button {
                        button: SwitchButton::A,
                        pressed: true
                    },
                })
                .unwrap()
        );
        taps.recv_timeout(Duration::from_secs(2)).unwrap();
        let reserved = port.reserve_for_automation(generation).unwrap();
        let before = mock.reports();
        assert_eq!(before.last(), Some(&SwitchReport::NEUTRAL));
        record(&core, action);
        assert_eq!(mock.reports(), before);
        let lines: Vec<_> = events
            .try_iter()
            .filter(|e| e.event["type"] == "script.recorded")
            .flat_map(|e| e.event["lines"].as_array().unwrap().clone())
            .collect();
        assert_eq!(lines, [json!("A DOWN"), json!("A UP")]);
        drop(reserved);
        core.shutdown_drain().unwrap();
    }
}

#[test]
fn pause_or_stop_keeps_the_press_already_in_the_serial_driver() {
    for action in ["pause", "stop"] {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(VirtualClock::default());
        let core = gateway(&dir, &clock);
        let port = core.controller_port();
        let mock = MockEasyConTransport::new();
        let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
        let channel = port.manual_channel();
        channel.set_state(ManualChannelState::Enabled).unwrap();
        let events = core.subscribe_events();
        let taps = port.subscribe_manual_tap();
        record(&core, "start");
        clock.advance_to(30);
        let epoch = port.output().manual_epoch;
        let mut output = port.subscribe_output();
        let gate = mock.block_next_write_completion();
        assert!(
            channel
                .submit(ManualInputEdge {
                    connection_generation: generation,
                    edge_seq: next_manual_edge(),
                    observed_at_ms: clock.now_ms(),
                    change: ManualInputChange::Button {
                        button: SwitchButton::A,
                        pressed: true
                    },
                })
                .unwrap()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(gate.wait_until_entered(deadline));
        assert!(taps.try_recv().is_err());
        assert_ne!(mock.reports().last(), Some(&SwitchReport::NEUTRAL));

        // SPEC-29: 最小反例只有一个按下帧，按键仍按住，写入回执会等到结束请求封存旧输入后才返回。
        thread::scope(|scope| {
            let end = scope.spawn(|| record(&core, action));
            while let Some(current) = output.next_until(deadline) {
                if current.manual_epoch > epoch {
                    break;
                }
            }
            gate.release();
            end.join().unwrap();
        });
        let lines: Vec<_> = events
            .try_iter()
            .filter(|event| event.event["type"] == "script.recorded")
            .flat_map(|event| event.event["lines"].as_array().unwrap().clone())
            .collect();
        assert_eq!(lines, [json!("A DOWN"), json!("A UP")], "{action}");
        assert_eq!(
            mock.reports().last(),
            Some(&SwitchReport::NEUTRAL),
            "{action}"
        );
        core.shutdown_drain().unwrap();
    }
}

#[test]
fn ending_recording_preserves_written_edges_and_trims_idle_waits() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(VirtualClock::default());
    let core = gateway(&dir, &clock);
    let port = core.controller_port();
    let mock = MockEasyConTransport::new();
    let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
    let channel = port.manual_channel();
    channel.set_state(ManualChannelState::Enabled).unwrap();
    let events = core.subscribe_events();
    let taps = port.subscribe_manual_tap();
    let buttons = [
        (SwitchButton::A, "A"),
        (SwitchButton::B, "B"),
        (SwitchButton::X, "X"),
    ];

    // SPEC-29/30: 枚举空录、已松开及任意仍按住的子集，同时覆盖同毫秒输入和正的按住时长。
    for action in ["pause", "stop"] {
        for held in 0..(1 << buttons.len()) {
            for hold_ms in [0, 37] {
                let mut expected = Vec::new();
                record(&core, "start");
                clock.advance_by(Duration::from_millis(51));
                let submit = |button, pressed| {
                    let edge = ManualInputEdge {
                        connection_generation: generation,
                        edge_seq: next_manual_edge(),
                        observed_at_ms: clock.now_ms(),
                        change: ManualInputChange::Button { button, pressed },
                    };
                    assert!(channel.submit(edge).unwrap());
                    assert_eq!(
                        taps.recv_timeout(Duration::from_secs(2)).unwrap().edge,
                        edge
                    );
                };
                let count = if held == 0 && hold_ms == 0 {
                    0
                } else {
                    buttons.len()
                };
                for (index, (button, name)) in buttons.into_iter().take(count).enumerate() {
                    submit(button, true);
                    expected.push(json!(format!("{name} DOWN")));
                    if held & (1 << index) == 0 {
                        submit(button, false);
                        expected.push(json!(format!("{name} UP")));
                    }
                }
                clock.advance_by(Duration::from_millis(hold_ms));
                if held != 0 && hold_ms != 0 {
                    expected.push(json!(format!("WAIT {hold_ms}")));
                }
                for (index, (_, name)) in buttons.into_iter().enumerate() {
                    if held & (1 << index) != 0 {
                        expected.push(json!(format!("{name} UP")));
                    }
                }
                let reports_before = mock.reports().len();
                record(&core, action);
                let lines: Vec<_> = events
                    .try_iter()
                    .filter(|event| event.event["type"] == "script.recorded")
                    .flat_map(|event| event.event["lines"].as_array().unwrap().clone())
                    .collect();
                assert_eq!(
                    lines, expected,
                    "{action}, held={held:03b}, hold_ms={hold_ms}"
                );
                assert_eq!(&mock.reports()[reports_before..], &[SwitchReport::NEUTRAL]);
                if action == "pause" {
                    record(&core, "stop");
                }
            }
        }
    }
    core.shutdown_drain().unwrap();
}
