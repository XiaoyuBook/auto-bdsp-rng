use super::*;
use crate::GatewayOptions;
use video_hub::{PixelFormat, PlaneLayout};

fn gateway(dir: &tempfile::TempDir) -> CoreGateway {
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.live_preview = true;
    options.manual_scan = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    CoreGateway::new(options).unwrap()
}

// SPEC-06/15：两种模式的帧通知、覆盖层和重放一致，只有按公告地址取图时才保留原件。
#[test]
fn only_event_readers_retain_announced_pixels() {
    for live in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut options = GatewayOptions::new(dir.path(), dir.path());
        options.live_preview = live;
        options.manual_scan = true;
        options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
        let core = CoreGateway::new(options).unwrap();
        // 不同像素应产生不同的分数，避免相同覆盖层被事件总线正常去重。
        let first = publish(&core, 1);
        let rect = json!({"x":0,"y":0,"w":2,"h":2});
        let draft = core
            .request(
                "config.captureTemplate",
                json!({
                    "configId":"config_preview.json","rect":rect,"frameId":"1"
                }),
            )
            .unwrap();
        core.request("config.previewRoi", json!({
            "configId":"config_preview.json","roi":rect,"threshold":0.8,"templateDraftId":draft["draftId"]
        })).unwrap();
        let events = core.subscribe_events();
        let key = first.key();
        let weak = Arc::downgrade(&first);
        drop(first);
        core.scan_devices_for_test();
        let snapshot = core.snapshot_bundle();
        assert!(
            snapshot
                .events
                .iter()
                .any(|e| e["type"] == "frame" && e["frame"]["frameId"] == "1")
        );
        assert!(
            snapshot
                .events
                .iter()
                .any(|e| e["type"] == "overlay" && e["overlay"]["matchPreview"] == true)
        );
        assert_eq!(
            events
                .try_iter()
                .filter(|e| e.event["type"] == "frame")
                .count(),
            1
        );
        core.devices.state.lock().unwrap().last_emit = Some(Instant::now() + PREVIEW_INTERVAL);
        publish(&core, 2);
        core.scan_devices_for_test();
        assert!(events.try_recv().is_err());
        assert_eq!(weak.upgrade().is_some(), !live);
        assert_eq!(core.preview_frame(key).is_ok(), !live);
        for seq in 2..=6 {
            if seq > 2 {
                publish(&core, seq);
            }
            core.devices.state.lock().unwrap().last_emit = Some(Instant::now() - PREVIEW_INTERVAL);
            core.scan_devices_for_test();
            core.devices.state.lock().unwrap().last_emit = None;
            core.scan_devices_for_test();
            let updates: Vec<_> = events.try_iter().map(|e| e.event).collect();
            assert_eq!(updates.iter().filter(|e| e["type"] == "frame").count(), 1);
            assert_eq!(updates.iter().filter(|e| e["type"] == "overlay").count(), 1);
            assert!(
                updates
                    .iter()
                    .any(|e| e["overlay"]["matchScore"].is_number())
            );
            let expected = if live { 0 } else { (seq as usize).min(4) };
            assert_eq!(
                core.devices.state.lock().unwrap().advertised.len(),
                expected
            );
        }
        assert!(weak.upgrade().is_none());
        core.frames.advance_generation();
        core.scan_devices_for_test();
        let snapshot = core.snapshot_bundle();
        assert!(snapshot.events.iter().any(|e| e["type"] == "frame.clear"));
        assert!(
            snapshot
                .events
                .iter()
                .all(|e| e["type"] != "frame" && e["type"] != "overlay")
        );
        core.shutdown_drain().unwrap();
    }
}

fn publish(core: &CoreGateway, id: u64) -> Arc<RawFrame> {
    let generation = core.frames.generation();
    let frame = Arc::new(RawFrame {
        source_id: generation.to_string(),
        video_generation: generation,
        frame_id: id,
        frame_seq: id,
        captured_at_ms: id,
        width: 2,
        height: 2,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 2,
        }],
        bytes: Arc::new(vec![id as u8, 100, 200, 255]),
    });
    core.frames.publish(frame.clone()).unwrap();
    frame
}

fn retained(core: &CoreGateway, window: &str) -> Vec<u64> {
    core.devices.state.lock().unwrap().edits[window]
        .iter()
        .flat_map(|edit| edit.frames.keys().copied())
        .collect()
}

#[test]
fn oversized_keep_always_delivers_and_discards_the_oldest() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let generation = core.frames.generation();
    let session = core.begin_frame_edit("main", generation).unwrap();
    for id in 1..=12u64 {
        let keep: Vec<_> = (1..id).collect();
        core.confirm_frame_edit("main", generation, session, id, &keep)
            .unwrap();
        let frame = publish(&core, id);
        core.retain_live_frame("main", session, id, frame.clone())
            .unwrap();
        assert_eq!(
            retained(&core, "main"),
            (id.saturating_sub(5).max(1)..=id).collect::<Vec<_>>()
        );
        assert!(Arc::ptr_eq(
            &core.preview_frame(frame.key()).unwrap(),
            &frame
        ));
    }
    // 清单交集不能复活被删除的帧，重复请求和迟到的交付均不能修改新清单。
    core.confirm_frame_edit("main", generation, session, 13, &[1, 10])
        .unwrap();
    core.confirm_frame_edit("main", generation, session, 14, &[1, 10, 11])
        .unwrap();
    for id in [12, 14] {
        assert_eq!(
            core.confirm_frame_edit("main", generation, session, id, &[]),
            Err(VideoError::FrameExpired)
        );
    }
    let next = publish(&core, 15);
    assert_eq!(
        core.retain_live_frame("main", session, 13, next),
        Err(VideoError::FrameExpired)
    );
    assert_eq!(retained(&core, "main"), [10]);
    assert_eq!(
        core.lookup_frame(Some(11), None)
            .unwrap_err()
            .code
            .as_deref(),
        Some("FRAME_EXPIRED")
    );
    core.shutdown_drain().unwrap();
}

// X91：每个窗口分别生成丢包、慢解码、长拖动、取消、换会话与离页。逐步按界面实际引用对照。
#[test]
fn independent_editors_keep_only_painted_candidate_and_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let windows = ["ocr", "label"];
    for seed in 0..16u64 {
        let generation = core.frames.generation();
        let mut sessions = windows.map(|window| core.begin_frame_edit(window, generation).unwrap());
        let mut expected = [Vec::new(), Vec::new()];
        let mut weak = Vec::new();
        let mut random = seed;
        for id in 1..=48 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let index = (random >> 8 & 1) as usize;
            let window = windows[index];
            let previous = sessions[index];
            let keep = &mut expected[index];
            if random % 13 == 0 {
                sessions[index] = core.begin_frame_edit(window, generation).unwrap();
                core.end_frame_edit(window, previous);
                assert!(
                    core.confirm_frame_edit(window, generation, previous, id, &[])
                        .is_err()
                );
                keep.clear();
            }
            match random % 4 {
                0 => keep.clear(),
                1 => keep.truncate(1),
                2 => {
                    keep.pop();
                }
                _ => {
                    keep.reverse();
                }
            }
            keep.truncate(2);
            let session = sessions[index];
            core.confirm_frame_edit(window, generation, session, id, keep)
                .unwrap();
            let raw = publish(&core, id);
            weak.push(Arc::downgrade(&raw));
            assert!(core.frames.get(raw.key()).is_err());
            if random % 5 != 0 {
                core.retain_live_frame(window, session, id, raw).unwrap();
                keep.push(id);
            }
            for (i, window) in windows.iter().enumerate() {
                let mut ids = expected[i].clone();
                ids.sort_unstable();
                assert_eq!(retained(&core, window), ids, "seed={seed}, id={id}");
                assert!(ids.len() <= 3);
                for expected in ids {
                    assert_eq!(
                        core.lookup_frame(Some(expected), None).unwrap().frame_id,
                        expected
                    );
                }
            }
        }
        for (window, session) in windows.into_iter().zip(sessions) {
            core.end_frame_edit(window, session);
        }
        publish(&core, 49);
        assert!(core.devices.state.lock().unwrap().edits.is_empty());
        assert!(
            weak.iter().all(|frame| frame.upgrade().is_none()),
            "seed={seed}"
        );
        core.frames.advance_generation();
    }
    core.shutdown_drain().unwrap();
}

#[test]
fn generation_window_disconnect_and_drain_retire_editors_and_snapshots() {
    for exit in ["generation", "window", "disconnect", "shutdown"] {
        let dir = tempfile::tempdir().unwrap();
        let core = gateway(&dir);
        core.set_opening_video_for_test(None);
        let generation = core.frames.generation();
        let session = core.begin_frame_edit("main", generation).unwrap();
        let second = core.begin_frame_edit("main", generation).unwrap();
        let frame = publish(&core, 42);
        core.confirm_frame_edit("main", generation, session, 1, &[])
            .unwrap();
        core.retain_live_frame("main", session, 1, frame.clone())
            .unwrap();
        core.confirm_frame_edit("main", generation, second, 1, &[])
            .unwrap();
        core.retain_live_frame("main", second, 1, frame.clone())
            .unwrap();
        core.request("devices.captureSnapshot", json!({})).unwrap();
        assert!(core.frames.get(frame.key()).is_ok());
        match exit {
            "window" => core.close_frame_editor("main"),
            "generation" => {
                core.frames.advance_generation();
                core.scan_devices_for_test();
            }
            "disconnect" => {
                core.request("devices.disconnectVideo", json!({})).unwrap();
            }
            _ => core.shutdown_drain().unwrap(),
        }
        assert!(core.frames.get(frame.key()).is_err());
        assert!(
            core.retain_live_frame("main", session, 1, frame.clone())
                .is_err()
        );
        assert!(core.retain_live_frame("main", second, 1, frame).is_err());
        let state = core.devices.state.lock().unwrap();
        assert!(state.edits.is_empty() && state.snapshot.is_none(), "{exit}");
        if exit != "window" {
            assert!(state.advertised.is_empty(), "{exit}");
        }
        drop(state);
        core.shutdown_drain().unwrap();
        assert!(core.begin_frame_edit("main", generation).is_err());
    }
}

// F1：旧画布的释放回执到达新画布之后，只能释放自己的快照身份。
#[test]
fn late_snapshot_release_cannot_release_replaced_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let frame_42 = publish(&core, 42);
    let first = core.request("devices.captureSnapshot", json!({})).unwrap();
    let second = core.request("devices.captureSnapshot", json!({})).unwrap();
    assert_ne!(first["snapshotId"], second["snapshotId"]);
    core.request(
        "devices.releaseSnapshot",
        json!({
            "snapshotId": first["snapshotId"],
            "frameId": first["frameId"],
            "sourceId": "wrong-source",
        }),
    )
    .unwrap();
    {
        let state = core.devices.state.lock().unwrap();
        let snapshot = state.snapshot.as_ref().expect("第二张快照仍应占用单槽");
        assert_eq!(
            snapshot.key.frame_id,
            second["frameId"].as_str().unwrap().parse::<u64>().unwrap()
        );
        assert_eq!(
            snapshot.id.to_string(),
            second["snapshotId"].as_str().unwrap()
        );
    }
    let frame_43 = publish(&core, 43);
    assert!(core.frames.get(frame_42.key()).is_ok());
    assert_eq!(
        core.lookup_frame(None, None).unwrap().frame_id,
        frame_43.frame_id
    );
    let draft = core
        .request(
            "config.captureTemplate",
            json!({
                "configId": "config_preview.json",
                "rect": {"x": 0, "y": 0, "w": 2, "h": 2},
                "frameId": second["frameId"],
                "sourceId": second["sourceId"],
            }),
        )
        .unwrap();
    assert!(draft["draftId"].is_string());
    assert!(
        core.request(
            "devices.releaseSnapshot",
            json!({"snapshotId": second["snapshotId"]}),
        )
        .is_ok()
    );
    assert_eq!(
        core.frames.get(frame_42.key()).unwrap_err(),
        VideoError::FrameExpired
    );
    core.shutdown_drain().unwrap();
}

#[test]
fn snapshot_release_with_wrong_frame_identity_does_not_release_current_slot() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let frame_42 = publish(&core, 42);
    let snapshot = core.request("devices.captureSnapshot", json!({})).unwrap();
    core.request(
        "devices.releaseSnapshot",
        json!({
            "snapshotId": snapshot["snapshotId"],
            "frameId": "999",
            "sourceId": snapshot["sourceId"],
        }),
    )
    .unwrap();
    {
        let state = core.devices.state.lock().unwrap();
        let current = state.snapshot.as_ref().expect("身份错误的释放不得清空快照");
        assert_eq!(
            current.key.frame_id,
            snapshot["frameId"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        );
    }
    publish(&core, 43);
    assert!(core.frames.get(frame_42.key()).is_ok());
    let draft = core
        .request(
            "config.captureTemplate",
            json!({
                "configId": "config_preview.json",
                "rect": {"x": 0, "y": 0, "w": 2, "h": 2},
                "frameId": snapshot["frameId"],
                "sourceId": snapshot["sourceId"],
            }),
        )
        .unwrap();
    assert!(draft["draftId"].is_string());
    core.request(
        "devices.releaseSnapshot",
        json!({"snapshotId": snapshot["snapshotId"]}),
    )
    .unwrap();
    assert_eq!(
        core.frames.get(frame_42.key()).unwrap_err(),
        VideoError::FrameExpired
    );
    core.shutdown_drain().unwrap();
}

#[test]
fn third_same_window_session_evicts_the_oldest_session() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let generation = core.frames.generation();
    let first = core.begin_frame_edit("main", generation).unwrap();
    let second = core.begin_frame_edit("main", generation).unwrap();
    let third = core.begin_frame_edit("main", generation).unwrap();
    assert_ne!(first, second);
    assert_ne!(second, third);
    assert!(
        core.confirm_frame_edit("main", generation, first, 1, &[])
            .is_err()
    );
    assert!(
        core.confirm_frame_edit("main", generation, second, 1, &[])
            .is_ok()
    );
    assert!(
        core.confirm_frame_edit("main", generation, third, 1, &[])
            .is_ok()
    );
    core.end_frame_edit("main", second);
    core.end_frame_edit("main", third);
    core.shutdown_drain().unwrap();
}

// F3：同窗新会话立即建立，旧会话在自身引用清空前继续可读。
#[test]
fn same_window_sessions_overlap_until_each_session_ends() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let generation = core.frames.generation();
    let first = core.begin_frame_edit("main", generation).unwrap();
    let first_frame = publish(&core, 1);
    core.confirm_frame_edit("main", generation, first, 1, &[])
        .unwrap();
    core.retain_live_frame("main", first, 1, first_frame)
        .unwrap();
    let second = core.begin_frame_edit("main", generation).unwrap();
    assert_ne!(first, second);
    let second_frame = publish(&core, 2);
    core.confirm_frame_edit("main", generation, second, 1, &[])
        .unwrap();
    core.retain_live_frame("main", second, 1, second_frame)
        .unwrap();
    assert_eq!(core.lookup_frame(Some(1), None).unwrap().frame_id, 1);
    assert_eq!(core.lookup_frame(Some(2), None).unwrap().frame_id, 2);
    core.end_frame_edit("main", first);
    assert!(core.lookup_frame(Some(1), None).is_err());
    assert_eq!(core.lookup_frame(Some(2), None).unwrap().frame_id, 2);
    core.end_frame_edit("main", second);
    core.shutdown_drain().unwrap();
}

// 实际采集线程先发布硬故障再回执 stop。用回执推进观察，避免拿固定延时猜测故障是否生效。
struct FaultSource {
    fail: std::sync::mpsc::Receiver<()>,
    stopped: std::sync::mpsc::Sender<()>,
}

impl CaptureSource for FaultSource {
    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        match self.fail.recv_timeout(Duration::from_millis(timeout_ms)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(VideoError::NoFrames),
            _ => Err(VideoError::SourceLost),
        }
    }

    fn stop(&mut self, _: u64) -> Result<(), VideoError> {
        self.stopped.send(()).unwrap();
        Ok(())
    }
}

#[test]
fn hard_fault_clears_editors_once_but_preserves_the_last_valid_frame() {
    let dir = tempfile::tempdir().unwrap();
    let core = gateway(&dir);
    let (trigger, fail) = std::sync::mpsc::channel();
    let (stopped, receipt) = std::sync::mpsc::channel();
    let generation = core
        .video
        .lock()
        .unwrap()
        .start(FaultSource { fail, stopped }, OPEN_MS)
        .unwrap();
    let raw = publish(&core, 1);
    let id = core.begin_frame_edit("main", generation).unwrap();
    core.confirm_frame_edit("main", generation, id, 1, &[])
        .unwrap();
    core.retain_live_frame("main", id, 1, raw.clone()).unwrap();
    core.request("devices.captureSnapshot", json!({})).unwrap();
    let events = core.subscribe_events();
    trigger.send(()).unwrap();
    receipt.recv_timeout(Duration::from_secs(3)).unwrap();
    // SPEC-06：不推进代数。硬故障及保护末帧归总线，预览清单、定格和重放帧随扫描撤下。
    assert_eq!(
        core.frames.hard_fault(generation),
        Some(VideoError::SourceLost)
    );
    core.scan_devices_for_test();
    core.scan_devices_for_test();
    assert_eq!(
        events
            .try_iter()
            .filter(|e| e.event["type"] == "frame.clear")
            .count(),
        1
    );
    assert!(core.devices.state.lock().unwrap().edits.is_empty());
    assert_eq!(
        core.frames.get(raw.key()).unwrap_err(),
        VideoError::FrameExpired
    );
    assert_eq!(
        core.preview_frame(raw.key()).unwrap_err().code.as_deref(),
        Some("FRAME_EXPIRED")
    );
    assert!(Arc::ptr_eq(
        &core.frames.last_valid_frame(generation).unwrap(),
        &raw
    ));
    core.shutdown_drain().unwrap();
}
