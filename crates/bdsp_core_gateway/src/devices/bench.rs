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
fn connected_device_status_reuse_matches_fresh_build_across_random_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.synthetic.enabled = true;
    options.live_preview = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let transition = gateway.devices.transition.lock().unwrap();

    let latest_device_status = || {
        gateway
            .snapshot_bundle()
            .events
            .into_iter()
            .find(|event| event["type"] == "device.status")
            .unwrap()
    };

    let mut rng = 0x51a9_c0de_u64;
    let mut next_u64 = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };

    let mut seq = 0_u64;
    let mut connected_easycon = false;
    for step in 0..80 {
        let generation = gateway.frames.generation();
        match (next_u64() as usize) % 10 {
            // 切换 current_video 与 video_error
            0 => {
                let mut state = gateway.devices.state.lock().unwrap();
                state.current_video = match (next_u64() as usize) % 3 {
                    0 => None,
                    1 => Some(VideoPreference {
                        device: "Cap A".into(),
                        id: "cap-a".into(),
                        api: VideoApi::Mf,
                    }),
                    _ => Some(VideoPreference {
                        device: "Cap B".into(),
                        id: "cap-b".into(),
                        api: VideoApi::Dshow,
                    }),
                };
            }
            1 => {
                let mut state = gateway.devices.state.lock().unwrap();
                state.video_error = match (next_u64() as usize) % 3 {
                    0 => None,
                    1 => Some("NO_DEVICE".into()),
                    _ => Some("BUSY".into()),
                };
            }
            // 发布不同分辨率帧或换代
            2..=3 => {
                seq += 1;
                let (w, h) = match (next_u64() as usize) % 3 {
                    0 => (1280, 720),
                    1 => (1920, 1080),
                    _ => (640, 360),
                };
                let frame = Arc::new(RawFrame {
                    source_id: generation.to_string(),
                    video_generation: generation,
                    frame_id: seq,
                    frame_seq: seq,
                    captured_at_ms: video_hub::monotonic_ms(),
                    width: w,
                    height: h,
                    pixel_format: PixelFormat::Bgra8,
                    planes: vec![PlaneLayout {
                        offset: 0,
                        stride: w as usize * 4,
                    }],
                    bytes: vec![0; w as usize * h as usize * 4].into(),
                });
                let _ = gateway.frames.publish(frame);
            }
            4 => {
                gateway.frames.advance_generation();
                seq = 0;
            }
            // 变更串口字段与端口列表
            5 => {
                let mut state = gateway.devices.state.lock().unwrap();
                state.port = match (next_u64() as usize) % 3 {
                    0 => None,
                    1 => Some("COM3".into()),
                    _ => Some("COM7".into()),
                };
                state.port_error = ((next_u64() & 1) == 0).then(|| "PORT_BUSY".into());
                state.port_opening = (next_u64() & 1) == 0;
            }
            6 => {
                let mut state = gateway.devices.state.lock().unwrap();
                state.ports = match (next_u64() as usize) % 3 {
                    0 => vec![],
                    1 => vec!["COM3".into()],
                    _ => vec!["COM3".into(), "COM7".into()],
                };
            }
            // 变更摄像头列表与偏好
            7 => {
                let mut state = gateway.devices.state.lock().unwrap();
                state.cameras = match (next_u64() as usize) % 3 {
                    0 => vec![],
                    1 => vec![Camera {
                        id: "c1".into(),
                        name: "Cam 1".into(),
                        #[cfg(windows)]
                        api: VideoApi::Mf,
                        #[cfg(windows)]
                        window: None,
                    }],
                    _ => vec![
                        Camera {
                            id: "c1".into(),
                            name: "Cam 1".into(),
                            #[cfg(windows)]
                            api: VideoApi::Mf,
                            #[cfg(windows)]
                            window: None,
                        },
                        Camera {
                            id: "c2".into(),
                            name: "Cam 2".into(),
                            #[cfg(windows)]
                            api: VideoApi::Dshow,
                            #[cfg(windows)]
                            window: None,
                        },
                    ],
                };
                state.preference = ((next_u64() & 1) == 0).then(|| VideoPreference {
                    device: "Pref Cam".into(),
                    id: "pref-1".into(),
                    api: VideoApi::Obs,
                });
            }
            // 切换虚拟 EasyCon 连接状态
            8 => {
                if connected_easycon {
                    let _ = gateway.controller.disconnect_neutral();
                    connected_easycon = false;
                } else if gateway.controller.connect(VIRTUAL_EASYCON_PORT).is_ok() {
                    connected_easycon = true;
                }
            }
            // 稳态重复调用（不改输入）
            _ => {}
        }

        // 连续扫描两次（首次可能重建，第二次必走复用），两次结果均须与参照逐字节一致。
        for pass in 0..2 {
            gateway.sync_devices_locked();
            let actual = serde_json::to_vec(&latest_device_status()).unwrap();
            let expected = serde_json::to_vec(
                &json!({"type":"device.status","devices":gateway.reference_devices()}),
            )
            .unwrap();
            assert_eq!(
                actual, expected,
                "step={step} pass={pass} device.status 复用正文与参照不一致"
            );
        }
    }

    drop(transition);
    gateway.shutdown_drain().unwrap();
}

#[test]
fn sync_devices_does_not_force_decode_every_pending_mjpg_frame() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.live_preview = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let transition = gateway.devices.transition.lock().unwrap();
    let generation = gateway.frames.generation();
    gateway.set_opening_video_for_test(None);

    let jpeg = video_hub::LatestFrameHub::encode_test_jpeg(64, 48, 7);
    let counter = Arc::new(AtomicU64::new(0));
    for seq in 1..=60 {
        gateway
            .frames
            .publish_pending_jpeg_for_test(
                generation,
                seq,
                64,
                48,
                jpeg.clone(),
                Some(counter.clone()),
            )
            .unwrap();
        gateway.sync_devices_locked();
    }
    let decodes = counter.load(Ordering::Relaxed);
    drop(transition);
    gateway.shutdown_drain().unwrap();
    // 60 帧短时间内连续发布且无像素消费者时，仅应受 250ms 存活探查节流，远低于逐帧解码（60 次）。
    assert!(
        (1..=5).contains(&decodes),
        "sync_devices 触发了过度解码：decodes={decodes}，预期 <= 5"
    );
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
        frame_wire(FrameMeta::of(&first), "frame")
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
        frame_wire(FrameMeta::of(&next), "frame")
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
    let hub = &gateway.frames;
    let generation = hub.generation();
    // 两个模拟编辑窗分别触及兜底容量，保持十二个交付槽的重合与全错开测量口径。
    let sessions = ["a", "b"].map(|name| gateway.begin_frame_edit(name, generation).unwrap());
    let transition = gateway.devices.transition.lock().unwrap();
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
            let index = (seq % 2) as usize;
            let window = ["a", "b"][index];
            let keep: Vec<_> = (1..seq).collect();
            gateway
                .confirm_frame_edit(window, generation, sessions[index], seq, &keep)
                .unwrap();
            gateway
                .retain_live_frame(window, sessions[index], seq, raw)
                .unwrap();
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
    let delivered: Vec<_> = state
        .edits
        .values()
        .flat_map(|sessions| sessions.iter())
        .flat_map(|edit| edit.frames.values())
        .collect();
    assert_eq!(delivered.len(), 12);
    let held: Vec<_> = state
        .advertised
        .iter()
        .chain(delivered)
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

// 只统计预览和编辑持有点。逐帧核对实际槽位，原图指针和像素地址分别去重。
fn scenario_retention(scene: &str) -> (usize, usize, usize, usize, usize, usize, usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.live_preview = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let hub = &gateway.frames;
    let generation = hub.generation();
    gateway.set_opening_video_for_test(None);
    let edit = matches!(scene, "ocr" | "label");
    let session = edit.then(|| gateway.begin_frame_edit("main", generation).unwrap());
    let mut references = Vec::new();
    let mut peak = 0;
    let sample = |count: u64| {
        let state = gateway.devices.state.lock().unwrap();
        let pins: Vec<_> = (1..=count)
            .filter_map(|frame_id| {
                hub.get(FrameKey {
                    video_generation: generation,
                    frame_id,
                })
                .ok()
            })
            .collect();
        let mut frames = HashSet::new();
        let mut pixels = HashSet::new();
        let mut bytes = 0;
        let delivered: Vec<_> = state
            .edits
            .values()
            .flat_map(|sessions| sessions.iter())
            .flat_map(|edit| edit.frames.values())
            .collect();
        let live = delivered.len();
        for raw in state.advertised.iter().chain(delivered).chain(&pins) {
            frames.insert(Arc::as_ptr(raw));
            if pixels.insert(raw.bytes.as_ptr()) {
                bytes += raw.bytes.len();
            }
        }
        assert_eq!(frames.len(), pixels.len());
        let latest = hub.latest(generation).unwrap();
        (
            state.advertised.len(),
            live,
            pins.len(),
            frames.len(),
            bytes,
            usize::from(pixels.contains(&latest.bytes.as_ptr())),
        )
    };
    for seq in 1..=24 {
        let raw = frame(generation, seq);
        references.push(Arc::downgrade(&raw));
        {
            let _transition = gateway.devices.transition.lock().unwrap();
            hub.publish(raw.clone()).unwrap();
            // 每四次交付一次公告，独立于主机编码和调度耗时。
            gateway.devices.state.lock().unwrap().last_emit =
                (seq % 4 != 0).then(|| Instant::now() + Duration::from_secs(2));
            gateway.sync_devices_locked();
            if scene == "automation" {
                assert!(Arc::ptr_eq(&hub.latest(generation).unwrap(), &raw));
            }
            if let Some(id) = session {
                // 先连续绘制，随后长拖动定格在 13，上一张响应仍可能成为候选。
                let keep = [(seq - 1).min(13), seq - 1];
                gateway
                    .confirm_frame_edit("main", generation, id, seq, &keep)
                    .unwrap();
                gateway.retain_live_frame("main", id, seq, raw).unwrap();
            }
        }
        // 前 13 帧连续编辑，其后手势停在第 13 帧。眼睛编辑在第 13 帧重拍。
        if edit && seq <= 13 {
            gateway.lookup_frame(Some(seq), None).unwrap();
        }
        if scene == "eye" && matches!(seq, 1 | 13) {
            gateway
                .request("devices.captureSnapshot", json!({}))
                .unwrap();
        }
        peak = peak.max(sample(seq).4);
    }
    let (events, live, pins, unique, bytes, overlap) = sample(24);
    if let Some(id) = session {
        gateway.end_frame_edit("main", id);
    }
    if scene == "eye" {
        gateway
            .request("devices.releaseSnapshot", json!({}))
            .unwrap();
    }
    let exit = sample(24).3;
    assert_eq!(events, 0);
    assert_eq!(live, if edit { 3 } else { 0 });
    assert_eq!(pins, usize::from(scene == "eye"));
    assert_eq!(exit, 0);
    gateway
        .request("devices.disconnectVideo", json!({}))
        .unwrap();
    assert!(references.iter().all(|raw| raw.upgrade().is_none()));
    gateway.shutdown_drain().unwrap();
    assert_eq!(peak, bytes);
    (events, live, pins, unique, bytes, overlap, exit)
}

#[test]
#[ignore = "1080p 六种场景，按原帧与像素地址去重并检查退出和断开"]
fn bench_frame_retention_scenarios() {
    for scene in ["monitor", "automation", "preview", "ocr", "label", "eye"] {
        let mut samples: [_; 3] = std::array::from_fn(|_| scenario_retention(scene));
        samples.sort_unstable();
        let (events, live, pins, unique, bytes, overlap, exit) = samples[1];
        assert_eq!(samples[0], samples[2]);
        println!(
            "retention {scene} n=3 slots={events}+{live}+{pins} unique={unique} bytes(median=max=peak)={bytes} hub_overlap={overlap} exit={exit} disconnect=0"
        );
    }
}
