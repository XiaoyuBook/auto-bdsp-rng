//! 事件信封基准参照。保留分配、去重和追加顺序，逐条检查序列化字节。

use super::*;
use crate::{CoreGateway, GatewayOptions, VIRTUAL_EASYCON_PORT};
use arbiter::RunSlotState;
use controller_port::{HatDir, StickPos, SwitchButton, SwitchReport};
use std::sync::Arc;
use table_and_logs::{LogLevel, LogMessage};

impl EventHub {
    pub(crate) fn emit_reference(&self, event: Value, ledger_epoch: u64) {
        let Some(kind) = event["type"].as_str() else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        let mut envelope = GatewayEventEnvelope {
            session_epoch: self.epoch.clone(),
            slice: None,
            slice_seq: None,
            stream: None,
            cursor: None,
            gap: None,
            event: event.clone(),
        };
        match kind {
            "timeline" => {
                state.cursors.timeline += 1;
                envelope.stream = Some(GatewayStream::Timeline);
                envelope.cursor = Some(state.cursors.timeline);
                push_bounded(&mut state.timeline, event, TIMELINE_WINDOW);
            }
            "script.recorded" => {
                state.cursors.recorded += 1;
                envelope.stream = Some(GatewayStream::Recorded);
                envelope.cursor = Some(state.cursors.recorded);
                push_bounded(&mut state.recorded, event, RECORDED_WINDOW);
            }
            "notice" => {}
            _ => {
                let slice = slice_of(kind, &event);
                if !state.remember(kind, &event) {
                    return;
                }
                let watermark = state.watermarks.get_mut(slice);
                // 账本更新与发布存在短暂间隔。快照只声明已进入读模型的账本水位；
                // 同一账本更新可触发数条不同事件，每条仍必须严格大于前一条。
                let base = if slice == GatewaySlice::Run {
                    ledger_epoch.saturating_mul(16)
                } else {
                    0
                };
                *watermark = watermark.saturating_add(1).max(base);
                envelope.slice = Some(slice);
                envelope.slice_seq = Some(*watermark);
            }
        }
        Self::publish(&mut state, envelope);
    }
}

#[test]
fn borrowed_status_and_owned_events_match_each_envelope_and_replay() {
    // 相同状态既可连续出现，也可被另一个状态覆盖后再次出现。用序列号重放任意三步组合。
    let events = [
        json!({"type":"device.status","devices":{"video":{"status":"disconnected"}}}),
        json!({"type":"device.status","devices":{"video":{"status":"connected"}}}),
        json!({"type":"controller.output","buttons":[]}),
        json!({"type":"controller.output","buttons":["A"]}),
        json!({"type":"app.activity","activity":{"busy":false}}),
        json!({"type":"app.activity","activity":{"busy":true}}),
        json!({"type":"frame","frame":{"frameId":u64::MAX.to_string()}}),
        json!({"type":"frame.clear"}),
        json!({"type":"timeline","item":{"round":1}}),
        json!({"type":"script.recorded","line":"A"}),
        json!({"type":"notice","message":"提示"}),
        json!({"type":"run.preparing","runId":"1"}),
        json!({"type":"capture.warning","message":"占用"}),
    ];
    let fresh = || EventHub {
        epoch: "same-session".into(),
        state: Mutex::default(),
    };
    let n = events.len();
    for case in 0..n.pow(3) {
        let reference = fresh();
        let actual = fresh();
        let original = reference.subscribe();
        let received = actual.subscribe();
        let logs = LogHub::new(1);
        let sequence = [case / n / n, case / n % n, case % n];
        for (step, index) in sequence.into_iter().enumerate() {
            let event = &events[index];
            let epoch = [0, 17, u64::MAX][step];
            reference.emit_reference(event.clone(), epoch);
            if matches!(index, 0 | 2 | 4) {
                actual.emit_event(Cow::Borrowed(event), epoch);
            } else {
                actual.emit(event.clone(), epoch);
            }
            // 在状态更新间穿插追加和日志窗口溢出，逐步核对 gap、游标和水位。
            for i in 0..=step {
                logs.publish(LogMessage::new(i as u64, LogLevel::Info, "app", "日志"));
            }
            reference.sync_logs(&logs);
            actual.sync_logs(&logs);
            let expected = (
                original.try_iter().collect::<Vec<_>>(),
                reference.snapshot(&logs),
            );
            let observed = (
                received.try_iter().collect::<Vec<_>>(),
                actual.snapshot(&logs),
            );
            assert_eq!(
                serde_json::to_vec(&observed).unwrap(),
                serde_json::to_vec(&expected).unwrap(),
                "case={case} sequence={sequence:?} step={step}"
            );
        }
    }
}

// 按原活动路径现场读取槽位、任务预留、交互工具和作业状态，独立生成完整 JSON。
impl CoreGateway {
    fn reference_activity(&self) -> Value {
        let mut blockers = Vec::new();
        match self.arbiter.state() {
            RunSlotState::Idle => {
                // SPEC-LOCK: 紧急停止会先令槽位空闲，在收尾保护真正释放任务预留前仍应保持忙碌状态。
                if self.controller.output().automation_reserved {
                    blockers.push(json!({"id":"automation", "kind":"run", "label":"自动化任务", "stage":"saving", "cancellable":false}));
                }
            }
            RunSlotState::Preparing => blockers.push(json!({"id":"automation", "kind":"prepare", "label":"正在准备自动化", "stage":"preparing", "cancellable":true})),
            state => blockers.push(json!({"id":"automation", "kind":"run", "label":"自动化任务", "stage":if state == RunSlotState::Stopping { "saving" } else { "running" }, "cancellable":state == RunSlotState::Running})),
        }
        if self.arbiter.interactive_tools().is_occupied() {
            let script = self.script_runtime_state();
            let (kind, label) = if !matches!(
                script.status,
                ecs_runtime::ScriptStatus::Idle | ecs_runtime::ScriptStatus::Error
            ) {
                ("script", "脚本运行")
            } else if self.active_capture() {
                ("capture", "手动测种或校正")
            } else if self.active_ocr() {
                ("ocr", "OCR 识别")
            } else {
                ("ocr", "交互操作")
            };
            blockers.push(json!({"id":"interactive", "kind":kind, "label":label, "stage":"running", "cancellable":true}));
        }
        for job in self.arbiter.background_jobs().snapshots() {
            let name = job.kind.to_ascii_lowercase();
            let (kind, label) =
                if name.contains("tid") && !name.contains("export") && !name.contains("transfer") {
                    ("tidBuild", "生成 TID 表")
                } else if name.contains("static")
                    && !name.contains("export")
                    && !name.contains("transfer")
                {
                    ("staticQuery", "生成静态表")
                } else {
                    ("export", "导出数据")
                };
            blockers.push(json!({"id":job.job_id.to_string(), "kind":kind, "label":label, "stage":"running", "cancellable":!job.cancelled}));
        }
        json!({"busy":!blockers.is_empty(), "mode":if self.closing() { "shuttingDown" } else { "normal" }, "blockers":blockers})
    }
}

#[test]
fn complete_status_scans_match_uncached_inputs_and_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.manual_scan = true;
    options.synthetic.enabled = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let original = EventHub {
        epoch: gateway.snapshot_bundle().session_epoch,
        state: Mutex::default(),
    };
    for event in [
        json!({"type":"hello","sample":false,"version":env!("CARGO_PKG_VERSION")}),
        gateway.script_snapshot_event(),
        json!({"type":"logs.settings","settings":gateway.log_settings_wire()}),
        json!({"type":"device.status","devices":gateway.reference_devices()}),
        gateway.reference_controller(),
        json!({"type":"app.activity","activity":gateway.reference_activity()}),
    ] {
        original.emit_reference(event, 0);
    }
    let expected = original.subscribe();
    let actual = gateway.subscribe_events();
    let compare = |step: &str| {
        let before = (
            expected.try_iter().collect::<Vec<_>>(),
            original.snapshot(&gateway.logs),
        );
        let after = (
            actual.try_iter().collect::<Vec<_>>(),
            gateway.snapshot_bundle(),
        );
        assert_eq!(
            serde_json::to_string(&after).unwrap(),
            serde_json::to_string(&before).unwrap(),
            "状态回放 {step}"
        );
    };
    compare("初始快照");
    let scan = |step: &str| {
        // 同一份输入同时喂给原构造和生产扫描。第二次扫描检查复用、去重及水位。
        for _ in 0..2 {
            original.emit_reference(gateway.reference_controller(), 0);
            original.emit_reference(
                json!({"type":"device.status","devices":gateway.reference_devices()}),
                0,
            );
            original.emit_reference(
                json!({"type":"app.activity","activity":gateway.reference_activity()}),
                0,
            );
            original.sync_logs(&gateway.logs);
            gateway.sync_controller();
            gateway.sync_devices();
            gateway.sync_activity();
            gateway.sync_logs();
            compare(step);
        }
    };
    scan("空闲");
    for interactive in [false, true] {
        let permit =
            interactive.then(|| gateway.arbiter.interactive_tools().try_acquire().unwrap());
        for kind in ["tid", "static", "export"] {
            let jobs = gateway.arbiter.background_jobs();
            let job = jobs.register(kind).unwrap();
            let case = format!("交互={interactive} 作业={kind}");
            scan(&case);
            assert!(jobs.cancel(job.job_id()));
            scan(&format!("{case} 取消"));
            drop(job);
            scan(&format!("{case} 完成"));
        }
        drop(permit);
        scan("释放交互槽");
    }

    for command in ["devices.connectEasyCon", "devices.reconnectEasyCon"] {
        let mut opening = gateway.reference_devices();
        opening["easycon"] = json!({"status":"connecting","port":VIRTUAL_EASYCON_PORT});
        original.emit_reference(json!({"type":"device.status","devices":opening}), 0);
        let payload = if command == "devices.connectEasyCon" {
            json!({"port":VIRTUAL_EASYCON_PORT})
        } else {
            json!({})
        };
        gateway.request(command, payload).unwrap();
        scan(command);
        for reserved in [false, true] {
            // SPEC-LOCK：任务预留可独立于动作租约存在，空档和释放都要重新读占用状态。
            let generation = gateway.controller.output().connection_generation;
            let reservation = reserved.then(|| {
                gateway
                    .controller
                    .reserve_for_automation(generation)
                    .unwrap()
            });
            scan(&format!("{command} 预留={reserved}"));
            let owner = reservation.as_ref().unwrap_or(&gateway.controller);
            let lease = owner.acquire_neutral().unwrap();
            for buttons in [vec![], vec![SwitchButton::A, SwitchButton::Zl]] {
                for hat in [HatDir::Center, HatDir::UpRight] {
                    for x in [0, 128, 255] {
                        lease
                            .send_report(SwitchReport {
                                buttons: buttons.clone(),
                                hat,
                                left_stick: StickPos { x, y: 128 },
                                ..SwitchReport::NEUTRAL
                            })
                            .unwrap();
                        scan(&format!(
                            "{command} 预留={reserved} {buttons:?} {hat:?} x={x}"
                        ));
                    }
                }
            }
            lease.send_report(SwitchReport::NEUTRAL).unwrap();
            scan("归中");
            lease.release_neutral().unwrap();
            drop(lease);
            scan("归还租约");
            drop(reservation);
            scan("释放任务预留");
        }
        // 串口丢失时端口名仍在，显式断开则清除端口名。两者都可能走空闲缓存。
        gateway.controller.disconnect();
        scan("串口丢失");
        gateway
            .request("devices.disconnectEasyCon", json!({}))
            .unwrap();
        scan("显式断开");
    }
    for error in [None, Some("测试视频打开失败")] {
        gateway.set_opening_video_for_test(error);
        scan(&format!("视频状态 {error:?}"));
    }
    original.emit_reference(json!({"type":"frame.clear"}), 0);
    gateway
        .request("devices.disconnectVideo", json!({}))
        .unwrap();
    scan("断开视频后保留偏好");
    gateway.shutdown_drain().unwrap();
    scan("关窗排空");
}
