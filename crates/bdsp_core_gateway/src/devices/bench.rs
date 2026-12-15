//! 手动推进采集和交付边界，按实际持有的原帧和像素缓冲区分别去重。

use super::*;
use crate::GatewayOptions;
use std::{collections::HashSet, sync::Weak};
use video_hub::{CaptureCancellation, PixelFormat, PlaneLayout, VideoError};

impl CoreGateway {
    // 差分参照从同一份设备状态与实时控制器输出直接构造，独立于缓存和复用条件。
    pub(crate) fn reference_devices(&self) -> Value {
        let state = self.devices.state.lock().unwrap();
        let generation = self.frames.generation();
        let mut video = json!({"status":"disconnected"});
        if let Some(current) = &state.current_video {
            video["device"] = json!(current.device);
            video["api"] = json!(current.api);
            if let Some(error) = &state.video_error {
                video["status"] = json!("error");
                video["error"] = json!(error);
            } else {
                let error = match self.frames.status(generation) {
                    Ok(CaptureStatus::WaitingForFirstFrame | CaptureStatus::Idle) => {
                        video["status"] = json!("connecting");
                        None
                    }
                    Ok(CaptureStatus::Live) => {
                        if let Ok(frame) = self.frames.latest(generation) {
                            video["status"] = json!("connected");
                            video["sourceId"] = json!(generation.to_string());
                            video["sourceWidth"] = json!(frame.width);
                            video["sourceHeight"] = json!(frame.height);
                            video["previewUrl"] =
                                json!(format!("{PREVIEW_ORIGIN}/live/{generation}"));
                        }
                        None
                    }
                    Ok(CaptureStatus::NoFrames) => Some("NO_FRAMES".to_owned()),
                    Ok(CaptureStatus::Failed(error)) | Err(error) => Some(error.to_string()),
                };
                if let Some(error) = error {
                    video["status"] = json!("error");
                    video["error"] = json!(error);
                }
            }
        }
        let controller = self.controller.output();
        let mut easycon = json!({"status": if state.port_opening { "connecting" } else if controller.baud_rate.is_some() { "connected" } else if state.port.is_some() { "error" } else { "disconnected" }});
        if let Some(port) = &state.port {
            easycon["port"] = json!(port);
        }
        if let Some(error) = &state.port_error {
            easycon["error"] = json!(error);
        }
        // SPEC-LOCK: 倒计时可能无动作租约，设备状态仍要显示自动任务占用。
        if controller.automation_reserved {
            if let Some(kind) = self.automation_kind() {
                easycon["busyBy"] = json!(if kind == bdsp_ledger::TaskKind::Tid {
                    "tid"
                } else {
                    "hunt"
                });
            }
        } else if controller.lease_active {
            easycon["busyBy"] = self.activity_controller_owner();
        }
        let mut value = json!({ "video":video, "easycon":easycon, "ports":state.ports, "cameras":state.cameras.iter().map(|camera| &camera.name).collect::<Vec<_>>() });
        if let Some(preference) = &state.preference {
            value["videoPreference"] = json!(preference);
        }
        value
    }

    pub(crate) fn reference_controller(&self) -> Value {
        let report = self.controller.output().report;
        controller_wire(&report)
    }

    // 直接驱动首帧等待和打开失败，随后走真实断开入口检查偏好和空闲缓存。
    pub(crate) fn set_opening_video_for_test(&self, error: Option<&str>) {
        let mut state = self.devices.state.lock().unwrap();
        state.current_video = Some(VideoPreference {
            device: SYNTHETIC_VIDEO_NAME.into(),
            id: SYNTHETIC_VIDEO_ID.into(),
            api: VideoApi::Mf,
        });
        state.preference = state.current_video.clone();
        state.video_error = error.map(str::to_owned);
    }

    // 主动扫描与观察线程并行时，基准线程须等上一轮释放设备锁，保证每个样本都完整执行。
    pub(crate) fn scan_devices_for_test(&self) {
        let _transition = self.devices.transition.lock().unwrap();
        self.sync_devices_locked();
    }
}

#[test]
fn idle_snapshots_follow_virtual_reconnect_manual_output_and_background_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.synthetic.enabled = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let initial = gateway.snapshot_bundle();
    let status = |kind: &str| {
        gateway
            .snapshot_bundle()
            .events
            .into_iter()
            .find(|event| event["type"] == kind)
            .unwrap()
    };
    let verify_devices = || {
        gateway.scan_devices_for_test();
        let state = gateway.devices.state.lock().unwrap();
        let expected = json!({"type":"device.status","devices":gateway.devices_wire(&state, None)});
        assert_eq!(status("device.status"), expected);
    };
    let idle = status("app.activity");
    assert_eq!(idle["activity"]["busy"], false);
    assert_eq!(status("device.status")["devices"]["ports"], json!([]));
    verify_devices();
    gateway.sync_controller();
    gateway.sync_activity();
    assert_eq!(gateway.snapshot_bundle(), initial);

    let events = gateway.subscribe_events();
    let wait_for = |expected: &Value| {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            let row = events
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("等待 {expected} 失败：{error}"));
            if &row.event == expected {
                break;
            }
        }
    };
    for command in ["devices.connectEasyCon", "devices.reconnectEasyCon"] {
        let payload = if command == "devices.connectEasyCon" {
            json!({"port":VIRTUAL_EASYCON_PORT})
        } else {
            json!({})
        };
        gateway.request(command, payload).unwrap();
        verify_devices();
        for pressed in [true, false] {
            gateway
                .request("controller.key", json!({"key":"A","pressed":pressed}))
                .unwrap();
            let expected = if pressed {
                controller_wire(&SwitchReport {
                    buttons: vec![SwitchButton::A],
                    ..SwitchReport::NEUTRAL
                })
            } else {
                controller_wire(&SwitchReport::NEUTRAL)
            };
            // 等实际手动边沿经观察线程发布，归中也必须覆盖前一个非中立报告。
            wait_for(&expected);
        }
        gateway
            .request("devices.disconnectEasyCon", json!({}))
            .unwrap();
        verify_devices();
        let devices = status("device.status");
        assert_eq!(devices["devices"]["ports"], json!([VIRTUAL_EASYCON_PORT]));
        assert_eq!(devices["devices"]["easycon"]["status"], "disconnected");
    }
    for kind in ["tid", "static", "export"] {
        let job = gateway.arbiter.background_jobs().register(kind).unwrap();
        let active = gateway.request("app.activity", json!({})).unwrap();
        assert_eq!(active["busy"], true);
        wait_for(&json!({"type":"app.activity","activity":active}));
        drop(job);
        gateway.sync_activity();
        wait_for(&idle);
    }
    gateway.shutdown_drain().unwrap();
    let mut closing = idle;
    closing["activity"]["mode"] = json!("shuttingDown");
    wait_for(&closing);
}

fn frame(generation: u64, seq: u64) -> Arc<RawFrame> {
    Arc::new(RawFrame {
        source_id: generation.to_string(),
        video_generation: generation,
        frame_id: seq,
        frame_seq: seq,
        captured_at_ms: video_hub::monotonic_ms(),
        width: 1920,
        height: 1080,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 1920 * 4,
        }],
        bytes: vec![seq as u8; 1920 * 1080 * 4].into(),
    })
}

#[test]
fn repeated_device_status_still_announces_latest_frame_and_drops_last_owner() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let events = gateway.subscribe_events();
    let transition = gateway.devices.transition.lock().unwrap();
    let generation = gateway.frames.generation();
    let first = frame(generation, 1);
    gateway.frames.publish(first.clone()).unwrap();
    gateway.sync_devices_locked();
    assert_eq!(
        events.try_recv().unwrap().event["frame"],
        frame_wire(&first, "frame")
    );

    // 固定上次公告的时间锚点，先关闭公告窗口，再让它经过 125 ms。观察线程不会并发刷新该锚点。
    assert_eq!(PREVIEW_INTERVAL, Duration::from_millis(125));
    gateway.devices.state.lock().unwrap().last_emit = Some(Instant::now() + Duration::from_secs(2));
    let next = frame(generation, 2);
    gateway.frames.publish(next.clone()).unwrap();
    gateway.sync_devices_locked();
    assert!(events.try_recv().is_err());
    gateway.devices.state.lock().unwrap().last_emit = Some(Instant::now() - PREVIEW_INTERVAL);
    gateway.sync_devices_locked();
    assert_eq!(
        events.try_recv().unwrap().event["frame"],
        frame_wire(&next, "frame")
    );
    gateway.devices.state.lock().unwrap().last_emit = None;
    gateway.sync_devices_locked();
    assert!(events.try_recv().is_err());
    gateway.frames.advance_generation();
    gateway.sync_devices_locked();
    assert_eq!(
        events.try_recv().unwrap().event,
        json!({"type":"frame.clear"})
    );

    // 订阅只持有接收端，释放最后一个调用者后，观察线程和缓存均不得继续持有网关。
    let weak = Arc::downgrade(&gateway.inner);
    drop(transition);
    drop(gateway);
    assert_eq!(
        events.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(weak.upgrade().is_none());
}

// 原生 Inbox 是驱动私有槽。测试源持有同样的一个 Arc，模拟回调已写入、采集桥尚未读取的边界。
// 由基准直接向真实总线逐帧发布，以便固定采样时刻的池重叠关系。
struct PendingSource {
    pending: Arc<RawFrame>,
    cancel: CaptureCancellation,
}

impl CaptureSource for PendingSource {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        Some(self.cancel.clone())
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        self.cancel.wait(Duration::from_millis(timeout_ms));
        Err(VideoError::NoFrames)
    }

    fn stop(&mut self, _: u64) -> Result<(), VideoError> {
        self.pending.validate_layout()
    }
}

fn retention(shared: bool) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let transition = gateway.devices.transition.lock().unwrap();
    let hub = &gateway.frames;
    let generation = hub.generation();
    let pending = frame(generation, if shared { 12 } else { 31 });
    let inbox = Arc::downgrade(&pending);
    let source = PendingSource {
        pending,
        cancel: CaptureCancellation::default(),
    };
    gateway
        .video
        .lock()
        .unwrap()
        .start(source, OPEN_MS)
        .unwrap();
    let mut pins = Vec::new();
    for seq in 1..=if shared { 12 } else { 28 } {
        let raw = if shared && seq == 12 {
            inbox.upgrade().unwrap()
        } else {
            frame(generation, seq)
        };
        hub.publish(raw.clone()).unwrap();
        if seq <= 12 {
            pins.push(hub.pin(raw.clone()).unwrap());
        }
        // 只在选定的公告点调用生产同步路径，消除测试机调度对 125 ms 窗口的影响。
        if (if shared { 9..=12 } else { 13..=16 }).contains(&seq) {
            gateway.devices.state.lock().unwrap().last_emit = None;
            gateway.sync_devices_locked();
        }
        if shared || seq > 16 {
            gateway.retain_live_frame(raw).unwrap();
        }
    }
    if !shared {
        hub.publish(frame(generation, 29)).unwrap();
    }
    let preview = {
        let reader = gateway.video.lock().unwrap().subscribe_preview();
        let jpeg = reader
            .wait_at_least(1, Duration::from_secs(2))
            .unwrap()
            .unwrap();
        Arc::downgrade(&reader.raw_frame(&jpeg).unwrap())
    };
    if !shared {
        hub.publish(frame(generation, 30)).unwrap();
    }
    let state = gateway.devices.state.lock().unwrap();
    assert_eq!(state.advertised.len(), RECENT_FRAMES);
    assert_eq!(state.delivered.len(), DELIVERED_FRAMES);
    let held: Vec<_> = state
        .advertised
        .iter()
        .chain(&state.delivered)
        .cloned()
        .chain(pins.iter().map(|key| hub.get(*key).unwrap()))
        .chain([
            hub.latest(generation).unwrap(),
            preview.upgrade().unwrap(),
            inbox.upgrade().unwrap(),
        ])
        .collect();
    drop(state);
    let mut frames = HashSet::new();
    let mut pixels = HashSet::new();
    let mut references: Vec<Weak<RawFrame>> = Vec::new();
    let mut bytes = 0;
    for raw in held {
        if frames.insert(Arc::as_ptr(&raw)) {
            references.push(Arc::downgrade(&raw));
        }
        if pixels.insert(raw.bytes.as_ptr()) {
            bytes += raw.bytes.len();
        }
    }
    assert_eq!(frames.len(), if shared { 12 } else { 31 });
    assert_eq!(pixels.len(), frames.len());
    gateway.disconnect_video().unwrap();
    assert!(references.iter().all(|raw| raw.upgrade().is_none()));
    drop(transition);
    gateway.shutdown_drain().unwrap();
    bytes
}

#[test]
#[ignore = "1080p 原帧六个持有点，分开统计共享和错开的满池边界"]
fn bench_frame_retention() {
    for shared in [true, false] {
        let mut sizes: [usize; 3] = std::array::from_fn(|_| retention(shared));
        sizes.sort_unstable();
        println!(
            "frame_retention shared={shared} n=3 slots=4+12+12+1+1+1 bytes(median/max)={}/{} after_disconnect=0",
            sizes[1], sizes[2]
        );
    }
}
