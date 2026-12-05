use std::{
    io, thread,
    time::{Duration, Instant},
};

use controller_port::{
    ControllerError, ControllerOutput, ControllerOutputSubscription, ControllerPort, HatDir,
    ManualChannelState, ManualInputChange, ManualInputEdge, MockEasyConTransport, NeutralReceipt,
    StickPos, SwitchButton, SwitchReport,
};

fn limit() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

fn connected() -> (ControllerPort, MockEasyConTransport, u64) {
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    let generation = port.connect_with("COM17", Box::new(mock.clone())).unwrap();
    (port, mock, generation)
}

fn report(buttons: &[SwitchButton]) -> SwitchReport {
    SwitchReport {
        buttons: buttons.to_vec(),
        ..SwitchReport::NEUTRAL
    }
}

fn edge(generation: u64, seq: u64, change: ManualInputChange) -> ManualInputEdge {
    ManualInputEdge {
        connection_generation: generation,
        edge_seq: seq,
        observed_at_ms: 10 * seq,
        change,
    }
}

fn button(generation: u64, seq: u64, button: SwitchButton, pressed: bool) -> ManualInputEdge {
    edge(
        generation,
        seq,
        ManualInputChange::Button { button, pressed },
    )
}

fn until_output(
    sub: &mut ControllerOutputSubscription,
    predicate: impl Fn(&ControllerOutput) -> bool,
) -> ControllerOutput {
    let deadline = limit();
    loop {
        let output = sub.next_until(deadline).expect("等待控制器状态超时");
        if predicate(&output) {
            return output;
        }
    }
}

#[test]
fn report_matches_archived_wire_bytes() {
    use SwitchButton::*;
    // 归档设备序列化 00 00 08 80 80 80 80，再按七位分组并置结束标记。
    let neutral = [0x00, 0x00, 0x01, 0x08, 0x04, 0x02, 0x01, 0x80];
    assert_eq!(SwitchReport::NEUTRAL.to_easycon_bytes(), neutral);
    assert_eq!(
        SwitchReport::from_easycon_bytes(neutral),
        Some(SwitchReport::NEUTRAL)
    );
    assert_eq!(
        report(&[Home]).to_easycon_bytes(),
        [0x08, 0, 1, 8, 4, 2, 1, 0x80]
    );
    assert_eq!(
        report(&[Capture]).to_easycon_bytes(),
        [0x10, 0, 1, 8, 4, 2, 1, 0x80]
    );

    let buttons = [
        Y, B, A, X, L, R, Zl, Zr, Minus, Plus, LStick, RStick, Home, Capture,
    ];
    for (bit, key) in buttons.into_iter().enumerate() {
        let mut expected = neutral;
        // 按键字段的起点在整个帧的 56 位有效载荷的最高位。
        let group = (55 - 40 - bit) / 7;
        expected[group] |= 1 << ((40 + bit) % 7);
        assert_eq!(report(&[key]).to_easycon_bytes(), expected);
    }
    let all_buttons = SwitchReport {
        buttons: buttons.to_vec(),
        hat: HatDir::UpLeft,
        left_stick: StickPos { x: 0, y: 255 },
        right_stick: StickPos { x: 1, y: 254 },
    };
    let golden = [0x1F, 0x7F, 0x60, 0x70, 0x07, 0x7C, 0x03, 0xFE];
    assert_eq!(all_buttons.to_easycon_bytes(), golden);
    assert_eq!(SwitchReport::from_easycon_bytes(golden), Some(all_buttons));

    let hats = [
        HatDir::Up,
        HatDir::UpRight,
        HatDir::Right,
        HatDir::DownRight,
        HatDir::Down,
        HatDir::DownLeft,
        HatDir::Left,
        HatDir::UpLeft,
        HatDir::Center,
    ];
    for (value, hat) in hats.into_iter().enumerate() {
        let actual = SwitchReport {
            hat,
            ..SwitchReport::NEUTRAL
        };
        let mut expected = neutral;
        expected[2] = (value >> 3) as u8;
        expected[3] = (((value & 7) << 4) | 8) as u8;
        assert_eq!(actual.to_easycon_bytes(), expected);
        assert_eq!(SwitchReport::from_easycon_bytes(expected), Some(actual));
    }
    assert_eq!(SwitchReport::from_easycon_bytes([0x80; 8]), None);
    assert_eq!(SwitchReport::from_easycon_bytes([0; 8]), None);
}

#[test]
fn polar_coordinates_use_full_square_range() {
    assert_eq!(StickPos::from_polar(0.0, 1.0), StickPos { x: 255, y: 128 });
    assert_eq!(StickPos::from_polar(45.0, 1.0), StickPos { x: 255, y: 0 });
    assert_eq!(StickPos::from_polar(90.0, 1.0), StickPos { x: 128, y: 0 });
    assert_eq!(StickPos::from_polar(180.0, 1.0), StickPos { x: 0, y: 128 });
    assert_eq!(
        StickPos::from_polar(-90.0, 1.0),
        StickPos { x: 128, y: 255 }
    );
    assert_eq!(StickPos::from_polar(450.0, 0.5), StickPos { x: 128, y: 64 });
    assert_eq!(StickPos::from_polar(30.0, 1.0), StickPos { x: 255, y: 54 });
    assert_eq!(StickPos::from_polar(45.0, 0.0), StickPos::CENTER);
    assert_eq!(StickPos::from_polar(f64::NAN, 1.0), StickPos::CENTER);
}

#[test]
fn handshake_falls_back_and_amiibo_requires_its_own_ack() {
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    mock.set_handshake_reply(115_200, [0xFF]);
    mock.set_handshake_reply(9_600, [0x02, 0x80]);
    let generation = port
        .connect_with(" COM17 ", Box::new(mock.clone()))
        .unwrap();
    assert_eq!(port.output().baud_rate, Some(9_600));
    assert_eq!(
        mock.opens(),
        [("COM17".into(), 115_200), ("COM17".into(), 9_600)]
    );
    assert_eq!(mock.writes(), vec![vec![0xA5, 0xA5, 0x81]; 2]);
    let lease = port.acquire().unwrap();
    let previous = mock.writes().len();
    assert!(lease.change_amiibo(16).is_err());
    assert_eq!(mock.writes().len(), previous);
    mock.set_amiibo_reply([0x80, 0xFF]);
    lease.change_amiibo(15).unwrap();
    assert_eq!(mock.writes().last().unwrap(), &[0xA5, 15, 0x91]);
    assert_eq!(
        lease.neutral_keep_lease(),
        NeutralReceipt::SerialWrite {
            connection_generation: generation
        }
    );
    mock.set_amiibo_reply([0x80]);
    assert_eq!(lease.change_amiibo(0), Err(ControllerError::ControllerLost));
    assert_eq!(mock.writes().last().unwrap(), &[0xA5, 0, 0x91]);
    assert!(port.output().connection_generation > generation);
}

#[test]
fn amiibo_ignores_a_stale_ack_left_in_the_input_buffer() {
    let port = ControllerPort::new();
    let mock = MockEasyConTransport::new();
    let mut hello = vec![0x80; 32];
    hello.push(0xFF);
    mock.set_handshake_reply(115_200, hello);
    mock.set_amiibo_reply([]);
    port.connect_with("COM17", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    assert_eq!(lease.change_amiibo(2), Err(ControllerError::ControllerLost));
    assert_eq!(mock.writes().last().unwrap(), &[0xA5, 2, 0x91]);
}

#[test]
fn quick_home_double_tap_is_not_coalesced_during_a_slow_write() {
    use SwitchButton::Home;
    let (port, mock, generation) = connected();
    let manual = port.manual_channel();
    let tap = port.subscribe_manual_tap();
    manual.set_state(ManualChannelState::Enabled).unwrap();
    let gate = mock.block_next_write();
    let events = [
        button(generation, 1, Home, true),
        button(generation, 2, Home, false),
        button(generation, 3, Home, true),
        button(generation, 4, Home, false),
    ];
    assert!(manual.submit(events[0]).unwrap());
    assert!(gate.wait_until_entered(limit()));
    assert!(mock.reports().is_empty());
    for event in events[1..].iter().copied() {
        assert!(manual.submit(event).unwrap());
    }
    assert!(!manual.submit(events[3]).unwrap());
    gate.release();
    let expected = [
        report(&[Home]),
        SwitchReport::NEUTRAL,
        report(&[Home]),
        SwitchReport::NEUTRAL,
    ];
    for (event, expected) in events.into_iter().zip(&expected) {
        let actual = tap.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(actual.edge, event);
        assert_eq!(&actual.report, expected);
    }
    assert_eq!(mock.reports(), expected);
}

#[test]
fn takeover_discards_queued_edges_and_manual_stays_in_standby() {
    use SwitchButton::{Capture, Home};
    let (port, mock, generation) = connected();
    let manual = port.manual_channel();
    manual.set_state(ManualChannelState::Enabled).unwrap();
    let epoch = port.output().manual_epoch;
    let mut sub = port.subscribe_output();
    let gate = mock.block_next_write();
    assert!(manual.submit(button(generation, 1, Home, true)).unwrap());
    assert!(gate.wait_until_entered(limit()));
    for (seq, pressed) in [(2, false), (3, true), (4, false)] {
        assert!(
            manual
                .submit(button(generation, seq, Home, pressed))
                .unwrap()
        );
    }
    let lease = thread::scope(|scope| {
        let worker = scope.spawn(|| port.acquire().unwrap());
        let output = until_output(&mut sub, |output| output.lease_active);
        assert_eq!(output.manual_epoch, epoch + 1);
        assert_eq!(output.manual_state, ManualChannelState::Standby);
        assert!(!manual.submit(button(generation, 5, Capture, true)).unwrap());
        gate.release();
        worker.join().unwrap()
    });
    assert_eq!(mock.reports(), [report(&[Home]), SwitchReport::NEUTRAL]);
    assert_eq!(
        lease.release_with_deadline(limit()),
        NeutralReceipt::SerialWrite {
            connection_generation: generation
        }
    );
    assert_eq!(port.output().manual_state, ManualChannelState::Standby);
    assert!(!manual.submit(button(generation, 6, Capture, true)).unwrap());
    manual.set_state(ManualChannelState::Enabled).unwrap();
    assert!(manual.submit(button(generation, 7, Capture, true)).unwrap());
    assert!(
        manual
            .submit(button(generation, 8, Capture, false))
            .unwrap()
    );
    assert!(mock.wait_for_reports(5, limit()));
    assert_eq!(
        mock.reports(),
        [
            report(&[Home]),
            SwitchReport::NEUTRAL,
            SwitchReport::NEUTRAL,
            report(&[Capture]),
            SwitchReport::NEUTRAL
        ]
    );
}

#[test]
fn interleaved_buttons_hat_and_sticks_are_released_on_standby() {
    use SwitchButton::{A, B};
    let (port, mock, generation) = connected();
    let manual = port.manual_channel();
    let mut sub = port.subscribe_output();
    manual.set_state(ManualChannelState::Enabled).unwrap();
    let stick = StickPos { x: 0, y: 255 };
    for event in [
        button(generation, 1, A, true),
        button(generation, 2, B, true),
        button(generation, 3, A, false),
        edge(generation, 4, ManualInputChange::Hat(HatDir::DownRight)),
        edge(generation, 5, ManualInputChange::RightStick(stick)),
    ] {
        assert!(manual.submit(event).unwrap());
    }
    until_output(&mut sub, |out| out.report.right_stick == stick);
    manual.set_state(ManualChannelState::Standby).unwrap();
    until_output(&mut sub, |out| out.report == SwitchReport::NEUTRAL);
    assert!(!manual.submit(button(generation, 6, B, false)).unwrap());
    let reports = mock.reports();
    assert_eq!(reports[0..3], [report(&[A]), report(&[B, A]), report(&[B])]);
    assert_eq!(reports[3].hat, HatDir::DownRight);
    assert_eq!(reports[4].right_stick, stick);
    assert_eq!(reports[5], SwitchReport::NEUTRAL);
}

#[test]
fn explicit_neutral_fences_manual_frames_queued_during_a_slow_write() {
    use SwitchButton::{A, B};
    let (port, mock, generation) = connected();
    let manual = port.manual_channel();
    manual.set_state(ManualChannelState::Enabled).unwrap();
    let epoch = port.output().manual_epoch;
    let mut sub = port.subscribe_output();
    let gate = mock.block_next_write();
    assert!(manual.submit(button(generation, 1, A, true)).unwrap());
    assert!(gate.wait_until_entered(limit()));
    assert!(manual.submit(button(generation, 2, B, true)).unwrap());
    thread::scope(|scope| {
        let neutral = scope.spawn(|| port.send_neutral());
        until_output(&mut sub, |out| out.manual_epoch > epoch);
        assert!(manual.submit(button(generation, 3, B, true)).unwrap());
        gate.release();
        assert_eq!(
            neutral.join().unwrap(),
            NeutralReceipt::SerialWrite {
                connection_generation: generation
            }
        );
    });
    assert!(mock.wait_for_reports(3, limit()));
    assert_eq!(
        mock.reports(),
        [report(&[A]), SwitchReport::NEUTRAL, report(&[B])]
    );
}

#[test]
fn pause_keeps_lease_and_resume_accepts_reports() {
    use SwitchButton::A;
    let (port, mock, generation) = connected();
    let lease = port.acquire().unwrap();
    let token = lease.token();
    lease.send_report(report(&[A])).unwrap();
    assert_eq!(
        lease.neutral_keep_lease(),
        NeutralReceipt::SerialWrite {
            connection_generation: generation
        }
    );
    assert_eq!(lease.token(), token);
    assert!(port.output().lease_active);
    assert_eq!(port.acquire().err().unwrap(), ControllerError::Busy);
    assert!(
        !port
            .manual_channel()
            .submit(button(generation, 1, A, true))
            .unwrap()
    );
    lease.send_report(report(&[A])).unwrap();
    assert_eq!(
        mock.reports(),
        [
            SwitchReport::NEUTRAL,
            report(&[A]),
            SwitchReport::NEUTRAL,
            report(&[A])
        ]
    );
    assert_eq!(
        lease.release_with_deadline(limit()),
        NeutralReceipt::SerialWrite {
            connection_generation: generation
        }
    );
}

#[test]
fn concurrent_stop_calls_share_one_successful_receipt() {
    let (port, mock, generation) = connected();
    let lease = port.acquire().unwrap();
    lease.send_report(report(&[SwitchButton::A])).unwrap();
    let gate = mock.block_next_write();
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| lease.release_with_deadline(limit()));
        assert!(gate.wait_until_entered(limit()));
        let second = scope.spawn(|| lease.release_with_deadline(limit()));
        assert_eq!(
            lease.send_report(report(&[SwitchButton::B])),
            Err(ControllerError::LeaseExpired)
        );
        gate.release();
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_eq!(
        first,
        NeutralReceipt::SerialWrite {
            connection_generation: generation
        }
    );
    assert_eq!(second, first);
    assert_eq!(lease.release_with_deadline(Instant::now()), first);
    assert!(!port.output().lease_active);
    drop(lease);
    assert_eq!(
        mock.reports(),
        [
            SwitchReport::NEUTRAL,
            report(&[SwitchButton::A]),
            SwitchReport::NEUTRAL
        ]
    );
}

#[test]
fn stop_deadline_expires_even_while_an_earlier_write_is_blocked() {
    let (port, mock, generation) = connected();
    let lease = port.acquire().unwrap();
    let gate = mock.block_next_write();
    thread::scope(|scope| {
        let pending = scope.spawn(|| lease.send_report(report(&[SwitchButton::A])));
        assert!(gate.wait_until_entered(limit()));
        let first = scope.spawn(|| lease.release_with_deadline(limit()));
        let failure = lease.release_with_deadline(Instant::now() + Duration::from_millis(20));
        assert_eq!(
            failure,
            NeutralReceipt::Failed {
                connection_generation: generation,
                error: ControllerError::TimedOut
            }
        );
        assert_eq!(first.join().unwrap(), failure);
        assert_eq!(
            pending.join().unwrap(),
            Err(ControllerError::ControllerLost)
        );
        assert_eq!(mock.reports(), [SwitchReport::NEUTRAL]);
        assert!(port.output().connection_generation > generation);
        gate.release();
    });
}

#[test]
fn old_in_flight_and_queued_requests_never_reach_the_replacement_transport() {
    let (port, old, generation) = connected();
    let lease = port.acquire().unwrap();
    let mut sub = port.subscribe_output();
    let gate = old.block_next_write();
    let replacement = MockEasyConTransport::new();
    thread::scope(|scope| {
        let pending = scope.spawn(|| lease.send_report(report(&[SwitchButton::A])));
        assert!(gate.wait_until_entered(limit()));
        let queued = scope.spawn(|| lease.send_report(report(&[SwitchButton::B])));
        let connecting = scope.spawn(|| port.connect_with("COM18", Box::new(replacement.clone())));
        let observed = until_output(&mut sub, |out| out.connection_generation > generation);
        assert_eq!(
            pending.join().unwrap(),
            Err(ControllerError::ControllerLost)
        );
        assert_eq!(queued.join().unwrap(), Err(ControllerError::ControllerLost));
        assert_eq!(
            lease.release_with_deadline(limit()),
            NeutralReceipt::Failed {
                connection_generation: generation,
                error: ControllerError::ControllerLost,
            }
        );
        gate.release();
        let new_generation = connecting.join().unwrap().unwrap();
        // 若旧写先超时，故障和重连各自推进代数。快照订阅也允许合并中间版本。
        assert!(new_generation >= observed.connection_generation);
    });
    assert!(
        old.reports()
            .iter()
            .all(|frame| !frame.buttons.contains(&SwitchButton::B))
    );
    assert_eq!(replacement.writes(), [vec![0xA5, 0xA5, 0x81]]);
    assert_eq!(
        lease.send_report(report(&[SwitchButton::A])),
        Err(ControllerError::ControllerLost)
    );
    assert_eq!(
        port.manual_channel()
            .submit(button(generation, 1, SwitchButton::A, true)),
        Err(ControllerError::ControllerLost)
    );
    assert_eq!(replacement.writes(), [vec![0xA5, 0xA5, 0x81]]);
}

#[test]
fn physical_disconnect_while_writing_fails_the_pending_lease() {
    let (port, mock, generation) = connected();
    let lease = port.acquire().unwrap();
    let gate = mock.block_next_write();
    thread::scope(|scope| {
        let pending = scope.spawn(|| lease.send_report(report(&[SwitchButton::Home])));
        assert!(gate.wait_until_entered(limit()));
        mock.set_disconnected(true);
        assert_eq!(
            pending.join().unwrap(),
            Err(ControllerError::ControllerLost)
        );
    });
    assert_eq!(port.output().connection_generation, generation + 1);
    assert_eq!(port.output().baud_rate, None);
    assert_eq!(mock.reports(), [SwitchReport::NEUTRAL]);
}

#[test]
fn driver_timeout_and_windows_disconnect_codes_advance_generation() {
    let mut errors = vec![
        io::ErrorKind::TimedOut.into(),
        io::ErrorKind::PermissionDenied.into(),
    ];
    errors.extend([22, 31, 995, 1167].map(io::Error::from_raw_os_error));
    for error in errors {
        let (port, mock, generation) = connected();
        let lease = port.acquire().unwrap();
        mock.fail_next_write(error);
        assert_eq!(
            lease.send_report(report(&[SwitchButton::A])),
            Err(ControllerError::ControllerLost)
        );
        assert_eq!(port.output().connection_generation, generation + 1);
        assert_eq!(mock.reports(), [SwitchReport::NEUTRAL]);
    }
}

#[test]
fn release_write_failure_is_reported_once_and_connection_is_discarded() {
    let (port, mock, generation) = connected();
    let lease = port.acquire().unwrap();
    mock.fail_next_write(io::Error::other("写入失败"));
    let failure = lease.release_with_deadline(limit());
    assert_eq!(
        failure,
        NeutralReceipt::Failed {
            connection_generation: generation,
            error: ControllerError::WriteFailed("写入失败".into())
        }
    );
    assert_eq!(lease.release_with_deadline(limit()), failure);
    assert_eq!(port.output().connection_generation, generation + 1);
    assert_eq!(mock.reports(), [SwitchReport::NEUTRAL]);
}

#[test]
fn drop_requests_one_fallback_neutral() {
    let (port, mock, _) = connected();
    let lease = port.acquire().unwrap();
    lease.send_report(report(&[SwitchButton::A])).unwrap();
    let mut sub = port.subscribe_output();
    drop(lease);
    let output = until_output(&mut sub, |out| !out.lease_active);
    assert_eq!(output.report, SwitchReport::NEUTRAL);
    assert_eq!(
        mock.reports(),
        [
            SwitchReport::NEUTRAL,
            report(&[SwitchButton::A]),
            SwitchReport::NEUTRAL
        ]
    );
}

#[test]
fn release_neutral_releases_without_extra_packet_when_already_neutral_and_rejects_active_press() {
    let (port, mock, _) = connected();
    let lease = port.acquire().unwrap();
    let writes_after_acquire = mock.writes().len();
    lease.release_neutral().unwrap();
    // 重复调用幂等，Drop 也不会补发额外归中报文
    lease.release_neutral().unwrap();
    drop(lease);
    assert!(!port.output().lease_active);
    assert_eq!(port.output().manual_state, ManualChannelState::Standby);
    assert_eq!(mock.writes().len(), writes_after_acquire);

    // 非中立时拒绝静默释放，需先归中再释放
    let lease2 = port.acquire().unwrap();
    lease2.send_report(report(&[SwitchButton::A])).unwrap();
    assert_eq!(lease2.release_neutral(), Err(ControllerError::Busy));
    assert!(port.output().lease_active);
    let _ = lease2.neutral_keep_lease();
    let writes_after_neutral = mock.writes().len();
    lease2.release_neutral().unwrap();
    drop(lease2);
    assert!(!port.output().lease_active);
    assert_eq!(mock.writes().len(), writes_after_neutral);
}
