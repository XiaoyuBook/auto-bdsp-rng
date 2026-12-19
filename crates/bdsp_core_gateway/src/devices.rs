use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use controller_port::{
    ControllerOutput, HatDir, ManualChannelState, ManualInputChange, ManualInputEdge,
    NeutralReceipt, StickPos, SwitchButton, SwitchReport, SystemSerialTransport,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use table_and_logs::{LogLevel, LogMessage};
use video_hub::{
    CaptureSource, CaptureStatus, FrameHub, FrameKey, FrameMeta, PinnedFrames, RawFrame, VideoError,
};

use crate::{
    CoreGateway, GatewayError, PREVIEW_ORIGIN, SyntheticOptions, decode,
    synthetic::{
        LoggingMock, SYNTHETIC_VIDEO_ID, SYNTHETIC_VIDEO_NAME, VIRTUAL_EASYCON_PORT, open_synthetic,
    },
    wall_ms,
};

const OPEN_MS: u64 = 1_500;
const STOP_MS: u64 = 1_500;
const PREVIEW_INTERVAL: Duration = Duration::from_millis(125);
const RECENT_FRAMES: usize = 4;
const MAX_EDIT_FRAMES: usize = 6;

pub(crate) struct DeviceState {
    /// 串行化连接、换代和关闭。帧发布观察只尝试获取此锁，避免等待驱动打开。
    pub(crate) transition: Mutex<()>,
    options: SyntheticOptions,
    live_preview: bool,
    state: Mutex<Devices>,
}

impl DeviceState {
    pub(crate) fn new(options: SyntheticOptions, live_preview: bool) -> Self {
        Self {
            transition: Mutex::default(),
            options,
            live_preview,
            state: Mutex::default(),
        }
    }
}

#[derive(Default)]
struct Devices {
    // 缓存上次构造的 `device.status` 正文及其完整输入键；键命中时借用复用，免去稳态每 tick 重建 JSON。
    status_cache: Option<(DeviceStatusKey, Value)>,
    preference: Option<VideoPreference>,
    current_video: Option<VideoPreference>,
    video_error: Option<String>,
    port: Option<String>,
    port_error: Option<String>,
    port_opening: bool,
    last_port: Option<String>,
    cameras: Vec<Camera>,
    ports: Vec<String>,
    advertised: VecDeque<Arc<RawFrame>>,
    next_edit_id: u64,
    edits: BTreeMap<String, Vec<FrameEdit>>,
    last_emit: Option<Instant>,
    last_frame_key: Option<FrameKey>,
    next_snapshot_id: u64,
    snapshot: Option<SnapshotSlot>,
    directions: BTreeSet<&'static str>,
    dir_epoch: u64,
}

// 同一窗口允许两个编辑会话并存，旧会话等待在途业务完成后再结束。
struct FrameEdit {
    generation: u64,
    session_id: u64,
    request_id: u64,
    frames: BTreeMap<u64, Arc<RawFrame>>,
}

struct SnapshotSlot {
    key: FrameKey,
    id: u64,
}

impl Devices {
    fn clear_announcement(&mut self) {
        self.advertised.clear();
        self.last_emit = None;
        self.last_frame_key = None;
    }

    fn clear_snapshot(&mut self, hub: &impl PinnedFrames) {
        if let Some(slot) = self.snapshot.take() {
            hub.release(slot.key);
        }
    }

    fn clear_preview(&mut self, hub: &impl PinnedFrames) {
        self.edits.clear();
        self.clear_snapshot(hub);
        self.clear_announcement();
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
struct VideoPreference {
    device: String,
    id: String,
    api: VideoApi,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum VideoWireState {
    Disconnected,
    Error(String),
    Connecting,
    Connected {
        generation: u64,
        width: u32,
        height: u32,
    },
    /// 总线处于 Live 但元数据暂不可用时，保持与原实现一致的字段输出。
    LiveWithoutMeta,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EasyConWireStatus {
    Connecting,
    Connected,
    Error,
    Disconnected,
}

impl EasyConWireStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Error => "error",
            Self::Disconnected => "disconnected",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BusyByWire {
    Tid,
    Hunt,
    Editor,
    Ocr,
}

impl BusyByWire {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tid => "tid",
            Self::Hunt => "hunt",
            Self::Editor => "editor",
            Self::Ocr => "ocr",
        }
    }
}

/// 每次同步从帧总线、控制器和任务账本采集的动态状态输入。
#[derive(Clone, Debug, Eq, PartialEq)]
struct DynamicDeviceStatus {
    video: VideoWireState,
    easycon: EasyConWireStatus,
    busy_by: Option<BusyByWire>,
}

/// 决定 `device.status` 正文的完整输入键；包含所有会影响输出 JSON 的字段。
#[derive(Clone, Debug, Eq, PartialEq)]
struct DeviceStatusKey {
    dynamic: DynamicDeviceStatus,
    current_video: Option<VideoPreference>,
    video_error: Option<String>,
    port: Option<String>,
    port_error: Option<String>,
    port_opening: bool,
    ports: Vec<String>,
    camera_names: Vec<String>,
    preference: Option<VideoPreference>,
}

impl DeviceStatusKey {
    fn matches(&self, state: &Devices, dynamic: &DynamicDeviceStatus) -> bool {
        self.dynamic == *dynamic
            && self.current_video == state.current_video
            && self.video_error == state.video_error
            && self.port == state.port
            && self.port_error == state.port_error
            && self.port_opening == state.port_opening
            && self.ports == state.ports
            && self.camera_names.len() == state.cameras.len()
            && self
                .camera_names
                .iter()
                .zip(&state.cameras)
                .all(|(cached, camera)| cached == &camera.name)
            && self.preference == state.preference
    }

    fn capture(state: &Devices, dynamic: DynamicDeviceStatus) -> Self {
        Self {
            dynamic,
            current_video: state.current_video.clone(),
            video_error: state.video_error.clone(),
            port: state.port.clone(),
            port_error: state.port_error.clone(),
            port_opening: state.port_opening,
            ports: state.ports.clone(),
            camera_names: state
                .cameras
                .iter()
                .map(|camera| camera.name.clone())
                .collect(),
            preference: state.preference.clone(),
        }
    }
}

#[derive(Clone)]
struct Camera {
    id: String,
    name: String,
    #[cfg(windows)]
    api: VideoApi,
    #[cfg(windows)]
    window: Option<video_hub::wgc::ObsWindow>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum VideoApi {
    #[default]
    Auto,
    Mf,
    Dshow,
    Obs,
}

#[derive(Deserialize)]
struct VideoRequest {
    device: Option<String>,
    api: Option<VideoApi>,
}
#[derive(Deserialize)]
struct PortRequest {
    port: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRequest {
    source_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotIdentity {
    snapshot_id: Option<FrameId>,
    frame_id: Option<FrameId>,
    source_id: Option<String>,
}

/// 传输使用十进制字符串。旧客户端在安全整数范围内仍可发送 JSON 数字。
#[derive(Deserialize)]
#[serde(try_from = "WireFrameId")]
pub(crate) struct FrameId(pub u64);

#[derive(Deserialize)]
#[serde(untagged)]
enum WireFrameId {
    Decimal(String),
    Legacy(u64),
}

impl TryFrom<WireFrameId> for FrameId {
    type Error = &'static str;

    fn try_from(wire: WireFrameId) -> Result<Self, Self::Error> {
        match wire {
            WireFrameId::Decimal(id)
                if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) =>
            {
                id.parse().map(Self).map_err(|_| "帧号超出范围")
            }
            WireFrameId::Legacy(id) if id <= 9_007_199_254_740_991 => Ok(Self(id)),
            _ => Err("帧号必须是十进制字符串或安全整数"),
        }
    }
}

impl CoreGateway {
    /// 为宿主窗口打开指定视频代的编辑会话。同窗最多保留两个会话，第三个会话淘汰最旧会话。
    /// 三个会话同时有在途命令时，最旧会话可能被淘汰并返回 FRAME_EXPIRED。
    pub fn begin_frame_edit(&self, window: &str, generation: u64) -> Result<u64, GatewayError> {
        // SPEC-06：断开会先清理预览再停止采集，不能在两步之间重建即将失效的旧代会话。
        let _transition = self.devices.transition.lock().unwrap();
        let mut state = self.devices.state.lock().unwrap();
        if self.closing() {
            return Err(GatewayError::coded("SHUTTING_DOWN", "正在关闭设备"));
        }
        if self.frames.generation() != generation || self.frames.hard_fault(generation).is_some() {
            return Err(video_error(VideoError::FrameExpired));
        }
        state.next_edit_id += 1;
        let session_id = state.next_edit_id;
        let sessions = state.edits.entry(window.into()).or_default();
        if sessions.len() >= 2 {
            // SPEC-27：每窗最多两个会话。超过上限时回收最旧会话，避免异常页面无限堆积原图。
            sessions.remove(0);
        }
        sessions.push(FrameEdit {
            generation,
            session_id,
            request_id: 0,
            frames: BTreeMap::new(),
        });
        Ok(session_id)
    }

    /// 离页只清理匹配的会话，迟到或重复的结束请求无效。
    pub fn end_frame_edit(&self, window: &str, session_id: u64) {
        let mut state = self.devices.state.lock().unwrap();
        if let Some(sessions) = state.edits.get_mut(window) {
            sessions.retain(|edit| edit.session_id != session_id);
            if sessions.is_empty() {
                state.edits.remove(window);
            }
        }
    }

    /// 编辑窗口销毁时回收该窗的清单及主窗独占的眼睛快照，允许重复调用。
    pub fn close_frame_editor(&self, window: &str) {
        let mut state = self.devices.state.lock().unwrap();
        state.edits.remove(window);
        state.clear_snapshot(self.frames.as_ref());
    }

    fn active_frame_edit<'a>(
        &self,
        state: &'a mut Devices,
        window: &str,
        generation: u64,
        session_id: u64,
    ) -> Result<&'a mut FrameEdit, VideoError> {
        let edit = state
            .edits
            .get_mut(window)
            .and_then(|sessions| {
                sessions
                    .iter_mut()
                    .find(|edit| edit.session_id == session_id)
            })
            .ok_or(VideoError::FrameExpired)?;
        if self.closing()
            || self.frames.generation() != generation
            || edit.generation != generation
            || edit.session_id != session_id
        {
            return Err(VideoError::FrameExpired);
        }
        Ok(edit)
    }

    /// 按来源代数核对编辑请求。只保留已交付且仍在 `keep` 中的帧号，204 也提交确认。
    /// 会话过期或请求号未递增返回 `FrameExpired`，并保留现有清单。
    pub fn confirm_frame_edit(
        &self,
        window: &str,
        generation: u64,
        session_id: u64,
        request_id: u64,
        keep: &[u64],
    ) -> Result<(), VideoError> {
        let mut state = self.devices.state.lock().unwrap();
        let edit = self.active_frame_edit(&mut state, window, generation, session_id)?;
        if request_id <= edit.request_id {
            return Err(VideoError::FrameExpired);
        }
        edit.request_id = request_id;
        edit.frames.retain(|id, _| keep.contains(id));
        Ok(())
    }

    /// JPEG 就绪后加入本次送出的原图。等待期间已换代、换会话或有更新请求时返回 `FrameExpired`。
    pub fn retain_live_frame(
        &self,
        window: &str,
        session_id: u64,
        request_id: u64,
        frame: Arc<RawFrame>,
    ) -> Result<(), VideoError> {
        let mut state = self.devices.state.lock().unwrap();
        let edit =
            self.active_frame_edit(&mut state, window, frame.video_generation, session_id)?;
        if edit.request_id != request_id {
            return Err(VideoError::FrameExpired);
        }
        // SPEC-27：拖动中的已绘帧和唯一候选都要留给画布。异常清单超限时保护本次交付。
        let sent = frame.frame_id;
        edit.frames.insert(sent, frame);
        if edit.frames.len() > MAX_EDIT_FRAMES {
            let oldest = *edit.frames.keys().find(|&&id| id != sent).unwrap();
            edit.frames.remove(&oldest);
        }
        Ok(())
    }

    pub(crate) fn clear_preview_frames(&self) {
        self.devices
            .state
            .lock()
            .unwrap()
            .clear_preview(self.frames.as_ref());
    }

    pub(crate) fn request_device(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        let _transition = self.devices.transition.lock().unwrap();
        if self.closing() {
            return Err(GatewayError::coded("SHUTTING_DOWN", "正在关闭设备"));
        }
        // 连接或枚举在返回错误前也可能已更改状态，必须在进入请求前失效缓存。
        self.devices.state.lock().unwrap().status_cache = None;
        let result = match command {
            "devices.list" => {
                let req: VideoRequest = decode(payload)?;
                self.refresh_devices(req.api.unwrap_or_default());
                let state = self.devices.state.lock().unwrap();
                let value = self.devices_wire(&state, None);
                self.emit(json!({"type":"devices", "devices":value}));
                Ok(value)
            }
            "devices.connectVideo" | "devices.reconnectVideo" => {
                self.connect_video(decode(payload)?, command == "devices.reconnectVideo")
            }
            "devices.disconnectVideo" => self.disconnect_video(),
            "devices.connectEasyCon" | "devices.reconnectEasyCon" => {
                self.connect_controller(decode(payload)?, command == "devices.reconnectEasyCon")
            }
            "devices.disconnectEasyCon" => {
                self.stop_recording();
                let receipt = self
                    .controller
                    .disconnect_neutral()
                    .map_err(GatewayError::from_error);
                self.stop_automation_current();
                self.cancel_editor_script();
                let mut state = self.devices.state.lock().unwrap();
                state.port = None;
                state.port_error = None;
                state.directions.clear();
                receipt.map(|()| Value::Null)
            }
            "devices.captureSnapshot" => {
                let req: SnapshotRequest = decode(payload)?;
                let frame = self.lookup_frame(None, req.source_id.as_deref())?;
                let key = self.frames.pin(frame.clone()).map_err(video_error)?;
                // SPEC-15：重拍成功才替换单槽，同帧重拍仍共享这一个定格。
                let mut state = self.devices.state.lock().unwrap();
                state.next_snapshot_id += 1;
                let id = state.next_snapshot_id;
                let old = state.snapshot.replace(SnapshotSlot { key, id });
                drop(state);
                if let Some(old) = old.filter(|old| old.key != key) {
                    self.frames.release(old.key);
                }
                let mut wire = frame_wire(FrameMeta::of(&frame), "pinned");
                wire["snapshotId"] = json!(id.to_string());
                Ok(wire)
            }
            "devices.releaseSnapshot" => {
                // SPEC-15：迟到回执必须匹配单调快照号，来源和帧号存在时继续核对。
                let identity: Option<SnapshotIdentity> = if payload == json!({}) {
                    None
                } else {
                    let identity: SnapshotIdentity = decode(payload)?;
                    if identity.snapshot_id.is_none()
                        && (identity.frame_id.is_none() || identity.source_id.is_none())
                    {
                        return Err(GatewayError::coded(
                            "INVALID_PAYLOAD",
                            "快照释放需要 snapshotId 或完整帧身份",
                        ));
                    }
                    Some(identity)
                };
                let mut state = self.devices.state.lock().unwrap();
                let matches = state.snapshot.as_ref().is_some_and(|slot| {
                    identity.as_ref().is_none_or(|id| {
                        id.snapshot_id
                            .as_ref()
                            .is_none_or(|snapshot| snapshot.0 == slot.id)
                            && id
                                .frame_id
                                .as_ref()
                                .is_none_or(|frame| frame.0 == slot.key.frame_id)
                            && id.source_id.as_deref().is_none_or(|source| {
                                source == slot.key.video_generation.to_string()
                            })
                    })
                });
                if matches && let Some(slot) = state.snapshot.take() {
                    self.frames.release(slot.key);
                }
                Ok(Value::Null)
            }
            "controller.key" => self.manual_key(payload),
            "controller.stick" => self.manual_stick(payload),
            "controller.release" => self.release_manual().map(|()| Value::Null),
            _ => Err(Self::unknown(command)),
        };
        self.sync_devices_locked();
        self.sync_controller();
        result
    }

    fn refresh_devices(&self, api: VideoApi) {
        let mut cameras = enumerate_cameras(api);
        let mut ports = SystemSerialTransport::available_ports().unwrap_or_else(|error| {
            self.logs.publish(LogMessage::new(
                wall_ms(),
                LogLevel::Warn,
                "easycon",
                error.to_string(),
            ));
            Vec::new()
        });
        if self.devices.options.enabled {
            cameras.push(Camera {
                id: SYNTHETIC_VIDEO_ID.into(),
                name: SYNTHETIC_VIDEO_NAME.into(),
                #[cfg(windows)]
                api,
                #[cfg(windows)]
                window: None,
            });
            ports.push(VIRTUAL_EASYCON_PORT.into());
        }
        ports.sort();
        ports.dedup();
        let mut names = BTreeSet::new();
        for camera in &mut cameras {
            if !names.insert(camera.name.clone()) {
                let base = camera.name.clone();
                for suffix in 2.. {
                    let candidate = format!("{base} ({suffix})");
                    if names.insert(candidate.clone()) {
                        camera.name = candidate;
                        break;
                    }
                }
            }
        }
        let mut state = self.devices.state.lock().unwrap();
        state.cameras = cameras;
        state.ports = ports;
        if state.preference.is_none() || state.last_port.is_none() {
            let saved = self
                .config
                .device_preferences()
                .ok()
                .flatten()
                .unwrap_or_default();
            if state.preference.is_none() {
                state.preference = saved
                    .get("video")
                    .and_then(|value| serde_json::from_value(value.clone()).ok());
            }
            if state.last_port.is_none() {
                state.last_port = saved
                    .get("easyConPort")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
    }

    fn connect_video(&self, req: VideoRequest, reconnect: bool) -> Result<Value, GatewayError> {
        let previous = self
            .config
            .device_preferences()
            .ok()
            .flatten()
            .and_then(|saved| {
                saved
                    .get("video")
                    .and_then(|value| serde_json::from_value::<VideoPreference>(value.clone()).ok())
            });
        let preference = self
            .devices
            .state
            .lock()
            .unwrap()
            .preference
            .clone()
            .or(previous);
        let api = req
            .api
            .or_else(|| preference.as_ref().map(|value| value.api))
            .unwrap_or_default();
        let device = req
            .device
            .or_else(|| {
                reconnect
                    .then(|| preference.as_ref().map(|pref| pref.id.clone()))
                    .flatten()
            })
            .filter(|value| !value.is_empty())
            .ok_or_else(|| GatewayError::coded("VIDEO_DEVICE_REQUIRED", "请先选择视频设备"))?;
        self.refresh_devices(api);
        let selected = {
            let state = self.devices.state.lock().unwrap();
            state
                .cameras
                .iter()
                .find(|camera| camera.id == device || camera.name == device)
                .or_else(|| {
                    preference
                        .as_ref()
                        .filter(|pref| pref.id == device)
                        .and_then(|pref| {
                            state
                                .cameras
                                .iter()
                                .find(|camera| camera.name == pref.device)
                        })
                })
                .cloned()
        }
        .ok_or_else(|| {
            GatewayError::coded("VIDEO_DEVICE_MISSING", "找不到所选视频设备或 OBS 投影")
        })?;
        self.disconnect_video()?;
        let current = VideoPreference {
            device: selected.name.clone(),
            id: selected.id.clone(),
            api,
        };
        {
            let mut state = self.devices.state.lock().unwrap();
            state.current_video = Some(current.clone());
            let mut devices = self.devices_wire(&state, None);
            devices["video"]["status"] = json!("connecting");
            self.emit(json!({"type":"device.status", "devices":devices}));
        }
        let generation = self.frames.generation();
        let source = if selected.id == SYNTHETIC_VIDEO_ID {
            open_synthetic(&self.devices.options, generation, self.clock.clone())
        } else {
            open_camera(selected, generation)
        };
        match source.and_then(|source| {
            self.video
                .lock()
                .unwrap()
                .start(source, OPEN_MS)
                .map_err(video_error)
        }) {
            Ok(_) => {
                self.devices.state.lock().unwrap().preference = Some(current.clone());
                self.save_device_preference("video", json!(current));
                Ok(Value::Null)
            }
            Err(error) => {
                self.devices.state.lock().unwrap().video_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    fn disconnect_video(&self) -> Result<Value, GatewayError> {
        let mut state = self.devices.state.lock().unwrap();
        let was_connected = state.current_video.take().is_some();
        state.clear_preview(self.frames.as_ref());
        state.video_error = None;
        drop(state);
        let before = self.frames.generation();
        let stopped = self.video.lock().unwrap().stop(STOP_MS);
        if was_connected && self.frames.generation() == before {
            self.frames.advance_generation();
        }
        self.emit(json!({"type":"frame.clear"}));
        // 驱动超时仍会失效旧代。调用者可重试连接，不能读出旧帧。
        if was_connected {
            stopped.map_err(video_error)?;
        }
        Ok(Value::Null)
    }

    fn connect_controller(&self, req: PortRequest, reconnect: bool) -> Result<Value, GatewayError> {
        let last = self
            .devices
            .state
            .lock()
            .unwrap()
            .last_port
            .clone()
            .or_else(|| {
                self.config
                    .device_preferences()
                    .ok()
                    .flatten()
                    .and_then(|saved| {
                        saved
                            .get("easyConPort")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            });
        let port = req
            .port
            .or_else(|| reconnect.then_some(last).flatten())
            .filter(|port| !port.trim().is_empty())
            .ok_or_else(|| GatewayError::coded("CONTROLLER_PORT_REQUIRED", "请先选择伊机控串口"))?;
        if port == VIRTUAL_EASYCON_PORT && !self.devices.options.enabled {
            return Err(GatewayError::coded(
                "CONTROLLER_PORT_MISSING",
                "虚拟手柄端口未启用",
            ));
        }
        self.stop_recording();
        let replacing = self.controller.output().baud_rate.is_some();
        let mut state = self.devices.state.lock().unwrap();
        state.port = Some(port.clone());
        state.port_error = None;
        state.port_opening = true;
        state.directions.clear();
        self.emit(json!({"type":"device.status", "devices":self.devices_wire(&state, None)}));
        drop(state);
        let result = if port == VIRTUAL_EASYCON_PORT {
            self.controller.connect_with(
                &port,
                Box::new(LoggingMock::new(self.logs.clone(), self.ledger.clone())),
            )
        } else {
            self.controller.connect(&port)
        };
        if replacing {
            self.stop_automation_current();
            self.cancel_editor_script();
        }
        let mut state = self.devices.state.lock().unwrap();
        state.port_opening = false;
        match result {
            Ok(_) => {
                state.last_port = Some(port.clone());
                if !state.ports.contains(&port) {
                    state.ports.push(port.clone());
                }
                drop(state);
                self.save_device_preference("easyConPort", json!(port));
                Ok(Value::Null)
            }
            Err(error) => {
                state.port_error = Some(error.to_string());
                Err(GatewayError::from_error(error))
            }
        }
    }

    fn save_device_preference(&self, key: &str, value: Value) {
        let mut store = bdsp_config_store::configs::ConfigStore::new(&self.config_dir);
        let result = store.device_preferences().and_then(|old| {
            let mut old = old.unwrap_or_default();
            old.insert(key.into(), value);
            store.save_device_preferences(&old)
        });
        if let Err(error) = result {
            self.logs.publish(LogMessage::new(
                wall_ms(),
                LogLevel::Warn,
                "app",
                format!("设备偏好保存失败：{error}"),
            ));
        }
    }

    pub(crate) fn sync_devices(&self) {
        if let Ok(_guard) = self.devices.transition.try_lock() {
            self.sync_devices_locked();
        }
    }

    fn sync_devices_locked(&self) {
        let generation = self.frames.generation();
        // 仅读帧元数据用于去重与公告，避免无像素消费者时每 16ms 强制解码 MJPG。
        let latest = self.frames.latest_meta(generation).ok();
        let mut state = self.devices.state.lock().unwrap();
        state.edits.retain(|_, sessions| {
            sessions.retain(|edit| edit.generation == generation);
            !sessions.is_empty()
        });
        if state
            .snapshot
            .as_ref()
            .is_some_and(|slot| slot.key.video_generation != generation)
        {
            state.clear_snapshot(self.frames.as_ref());
        }
        let dynamic = self.device_status_dynamic(&state, None);
        let hit = state
            .status_cache
            .as_ref()
            .is_some_and(|(key, _)| key.matches(&state, &dynamic));
        let mut rebuilt = None;
        self.emit_cached(
            hit.then(|| &state.status_cache.as_ref().unwrap().1),
            || json!({"type":"device.status", "devices":build_devices_wire(&state, &dynamic)}),
            |event| rebuilt = Some(event),
        );
        if let Some(event) = rebuilt {
            state.status_cache = Some((DeviceStatusKey::capture(&state, dynamic), event));
        }
        // SPEC-06：按公告帧键独立处理换代和清帧，断流末帧仍由总线留给停机保护。
        let Some(meta) = latest else {
            let announced = state.last_frame_key.is_some();
            if self.frames.hard_fault(generation).is_some() {
                state.clear_preview(self.frames.as_ref());
            } else if announced {
                state.clear_announcement();
            }
            if announced {
                self.emit(json!({"type":"frame.clear"}));
            }
            return;
        };
        if state
            .last_frame_key
            .is_some_and(|key| key.video_generation != generation)
        {
            state.clear_announcement();
        }
        // SPEC-15：实时窗口按协议读取画面，匹配覆盖层和重放元数据仍按 125 ms 节流并按帧去重。
        if state.last_frame_key == Some(meta.key)
            || state
                .last_emit
                .is_some_and(|at| at.elapsed() < PREVIEW_INTERVAL)
        {
            return;
        }
        let mut raw_frame = None;
        if !self.devices.live_preview
            && let Ok(frame) = self.frames.latest(generation)
            && frame.key() == meta.key
        {
            if state.advertised.len() == RECENT_FRAMES {
                state.advertised.pop_front();
            }
            state.advertised.push_back(frame.clone());
            raw_frame = Some(frame);
        }
        state.last_frame_key = Some(meta.key);
        state.last_emit = Some(Instant::now());
        self.emit(json!({"type":"frame", "frame":frame_wire(meta, "frame")}));
        drop(state);
        if self.overlay_wanted(generation) {
            let frame = raw_frame.or_else(|| {
                self.frames
                    .latest(generation)
                    .ok()
                    .filter(|frame| frame.key() == meta.key)
            });
            if let Some(frame) = frame
                && let Some(overlay) = self.frame_overlay(&frame)
            {
                self.emit(overlay);
            }
        }
    }

    fn device_status_dynamic(
        &self,
        state: &Devices,
        controller: Option<ControllerOutput>,
    ) -> DynamicDeviceStatus {
        let generation = self.frames.generation();
        let video = if state.current_video.is_none() {
            VideoWireState::Disconnected
        } else if let Some(error) = &state.video_error {
            VideoWireState::Error(error.clone())
        } else {
            match self.frames.status(generation) {
                Ok(CaptureStatus::WaitingForFirstFrame | CaptureStatus::Idle) => {
                    VideoWireState::Connecting
                }
                Ok(CaptureStatus::Live) => match self.frames.latest_meta(generation) {
                    Ok(frame) => VideoWireState::Connected {
                        generation,
                        width: frame.width,
                        height: frame.height,
                    },
                    Err(_) => VideoWireState::LiveWithoutMeta,
                },
                Ok(CaptureStatus::NoFrames) => VideoWireState::Error("NO_FRAMES".to_owned()),
                Ok(CaptureStatus::Failed(error)) | Err(error) => {
                    VideoWireState::Error(error.to_string())
                }
            }
        };
        let controller = controller.unwrap_or_else(|| self.controller.output());
        let easycon = if state.port_opening {
            EasyConWireStatus::Connecting
        } else if controller.baud_rate.is_some() {
            EasyConWireStatus::Connected
        } else if state.port.is_some() {
            EasyConWireStatus::Error
        } else {
            EasyConWireStatus::Disconnected
        };
        // SPEC-LOCK: 倒计时可能无动作租约，设备状态仍要显示自动任务占用。
        // 火红叶绿准备期也预留控制器（FR-27），按脚本占用显示。
        let busy_by = if controller.automation_reserved && self.frlg_busy().is_some() {
            Some(BusyByWire::Editor)
        } else if controller.automation_reserved {
            self.automation_kind().map(|kind| {
                if kind == bdsp_ledger::TaskKind::Tid {
                    BusyByWire::Tid
                } else {
                    BusyByWire::Hunt
                }
            })
        } else if controller.lease_active {
            Some(self.activity_controller_owner_kind())
        } else {
            None
        };
        DynamicDeviceStatus {
            video,
            easycon,
            busy_by,
        }
    }

    fn devices_wire(&self, state: &Devices, controller: Option<ControllerOutput>) -> Value {
        let dynamic = self.device_status_dynamic(state, controller);
        build_devices_wire(state, &dynamic)
    }

    fn activity_controller_owner_kind(&self) -> BusyByWire {
        let ledger = self.ledger.snapshot();
        if let Some(round) = ledger.active() {
            return if round.summary.kind == bdsp_ledger::TaskKind::Tid {
                BusyByWire::Tid
            } else {
                BusyByWire::Hunt
            };
        }
        if self.script_runtime_state().status != ecs_runtime::ScriptStatus::Idle {
            BusyByWire::Editor
        } else {
            BusyByWire::Ocr
        }
    }

    #[cfg(test)]
    fn activity_controller_owner(&self) -> Value {
        json!(self.activity_controller_owner_kind().as_str())
    }

    /// 显式帧按当前帧、定格、编辑清单和兼容公告依次查找。未命中返回 FRAME_EXPIRED。
    pub(crate) fn lookup_frame(
        &self,
        frame_id: Option<u64>,
        source_id: Option<&str>,
    ) -> Result<Arc<RawFrame>, GatewayError> {
        let generation = self.frames.generation();
        if source_id.is_some_and(|value| value != generation.to_string()) {
            return Err(video_error(video_hub::VideoError::FrameExpired));
        }
        let latest = self.frames.latest(generation);
        let Some(frame_id) = frame_id else {
            return latest.map_err(video_error);
        };
        if let Ok(frame) = latest
            && frame.frame_id == frame_id
        {
            return Ok(frame);
        }
        let key = FrameKey {
            video_generation: generation,
            frame_id,
        };
        if let Ok(frame) = self.frames.get(key) {
            return Ok(frame);
        }
        let state = self.devices.state.lock().unwrap();
        state
            .edits
            .values()
            .flat_map(|sessions| sessions.iter())
            .filter_map(|edit| edit.frames.get(&frame_id))
            .chain(&state.advertised)
            .find(|frame| frame.key() == key)
            .cloned()
            .ok_or_else(|| video_error(video_hub::VideoError::FrameExpired))
    }

    pub(crate) fn sync_controller(&self) {
        let report = self.controller.output().report;
        if report == SwitchReport::NEUTRAL {
            static NEUTRAL: OnceLock<Value> = OnceLock::new();
            self.emit_stable(&NEUTRAL, || controller_wire(&report));
        } else {
            self.emit(controller_wire(&report));
        }
    }

    fn manual_key(&self, payload: Value) -> Result<Value, GatewayError> {
        #[derive(Deserialize)]
        struct Key {
            key: String,
            pressed: bool,
        }
        let Key { key, pressed } = decode(payload)?;
        let name = key.trim().to_ascii_uppercase();
        if let Some(button) = button_from_name(&name) {
            self.manual_edge(ManualInputChange::Button { button, pressed })?;
        } else {
            let direction = direction_name(&name).ok_or_else(|| {
                GatewayError::coded("INVALID_KEY", format!("未知的手柄键：{key}"))
            })?;
            let channel = self.enable_page_input()?;
            let mut state = self.devices.state.lock().unwrap();
            let output = self.controller.output();
            if state.dir_epoch != output.manual_epoch {
                state.directions.clear();
                state.dir_epoch = output.manual_epoch;
            }
            if pressed {
                state.directions.insert(direction);
            } else {
                state.directions.remove(direction);
            }
            self.submit_edge(
                &channel,
                ManualInputChange::Hat(resolve_hat(&state.directions)),
            )?;
        }
        Ok(Value::Null)
    }

    fn manual_stick(&self, payload: Value) -> Result<Value, GatewayError> {
        #[derive(Deserialize)]
        struct Stick {
            side: String,
            x: u8,
            y: u8,
        }
        let Stick { side, x, y } = decode(payload)?;
        let position = StickPos { x, y };
        let change = match side.as_str() {
            "LS" => ManualInputChange::LeftStick(position),
            "RS" => ManualInputChange::RightStick(position),
            _ => {
                return Err(GatewayError::coded(
                    "INVALID_STICK",
                    "摇杆标识须为 LS 或 RS",
                ));
            }
        };
        self.manual_edge(change)?;
        Ok(Value::Null)
    }

    fn manual_edge(&self, change: ManualInputChange) -> Result<(), GatewayError> {
        self.submit_edge(&self.enable_page_input()?, change)
    }

    fn enable_page_input(&self) -> Result<controller_port::ManualChannel, GatewayError> {
        if self.arbiter.state() != arbiter::RunSlotState::Idle
            || self.arbiter.interactive_tools().is_occupied()
        {
            return Err(GatewayError::coded("CONTROLLER_BUSY", "手柄已被任务占用"));
        }
        let channel = self.controller.manual_channel();
        channel
            .set_state(ManualChannelState::Enabled)
            .map_err(GatewayError::from_error)?;
        Ok(channel)
    }

    fn submit_edge(
        &self,
        channel: &controller_port::ManualChannel,
        change: ManualInputChange,
    ) -> Result<(), GatewayError> {
        channel
            .submit(ManualInputEdge {
                connection_generation: self.controller.output().connection_generation,
                edge_seq: self.host.next_manual_edge(),
                observed_at_ms: self.clock.now_ms(),
                change,
            })
            .map_err(GatewayError::from_error)?;
        Ok(())
    }

    fn release_manual(&self) -> Result<(), GatewayError> {
        self.devices.state.lock().unwrap().directions.clear();
        let output = self.controller.output();
        if output.baud_rate.is_none() || output.input_locked() {
            return Ok(());
        }
        match self.controller.send_neutral() {
            NeutralReceipt::Failed { error, .. } => Err(GatewayError::from_error(error)),
            _ => Ok(()),
        }
    }
}

fn build_devices_wire(state: &Devices, dynamic: &DynamicDeviceStatus) -> Value {
    let mut video = json!({"status":"disconnected"});
    if let Some(current) = &state.current_video {
        video["device"] = json!(current.device);
        video["api"] = json!(current.api);
        match &dynamic.video {
            VideoWireState::Disconnected | VideoWireState::LiveWithoutMeta => {}
            VideoWireState::Connecting => {
                video["status"] = json!("connecting");
            }
            VideoWireState::Connected {
                generation,
                width,
                height,
            } => {
                video["status"] = json!("connected");
                video["sourceId"] = json!(generation.to_string());
                video["sourceWidth"] = json!(width);
                video["sourceHeight"] = json!(height);
                video["previewUrl"] = json!(format!("{PREVIEW_ORIGIN}/live/{generation}"));
            }
            VideoWireState::Error(error) => {
                video["status"] = json!("error");
                video["error"] = json!(error);
            }
        }
    }
    let mut easycon = json!({"status": dynamic.easycon.as_str()});
    if let Some(port) = &state.port {
        easycon["port"] = json!(port);
    }
    if let Some(error) = &state.port_error {
        easycon["error"] = json!(error);
    }
    if let Some(busy_by) = dynamic.busy_by {
        easycon["busyBy"] = json!(busy_by.as_str());
    }
    let mut value = json!({ "video":video, "easycon":easycon, "ports":state.ports, "cameras":state.cameras.iter().map(|camera| &camera.name).collect::<Vec<_>>() });
    if let Some(preference) = &state.preference {
        value["videoPreference"] = json!(preference);
    }
    value
}

fn frame_wire(frame: FrameMeta, route: &str) -> Value {
    let generation = frame.key.video_generation;
    let id = frame.key.frame_id;
    json!({"frameId":id.to_string(), "sourceId":generation.to_string(), "ts":frame.captured_at_ms,
        "sourceWidth":frame.width, "sourceHeight":frame.height, "url":format!("{PREVIEW_ORIGIN}/{route}/{generation}/{id}")})
}

fn video_error(error: video_hub::VideoError) -> GatewayError {
    use video_hub::VideoError;
    let code = match error {
        VideoError::FrameExpired => "FRAME_EXPIRED",
        VideoError::NoFrames => "NO_FRAMES",
        VideoError::NoFramesTimeout(_) => "NO_FRAMES_TIMEOUT",
        _ => "VIDEO_ERROR",
    };
    GatewayError::coded(code, error.to_string())
}

fn controller_wire(report: &SwitchReport) -> Value {
    let mut buttons: Vec<&str> = report
        .buttons
        .iter()
        .map(|button| button_name(*button))
        .collect();
    if let Some(hat) = hat_name(report.hat) {
        buttons.push(hat);
    }
    json!({"type":"controller.output", "buttons":buttons, "sticks":{"LS":report.left_stick, "RS":report.right_stick}})
}

const SWITCH_BUTTONS: [SwitchButton; 14] = [
    SwitchButton::A,
    SwitchButton::B,
    SwitchButton::X,
    SwitchButton::Y,
    SwitchButton::L,
    SwitchButton::R,
    SwitchButton::Zl,
    SwitchButton::Zr,
    SwitchButton::Minus,
    SwitchButton::Plus,
    SwitchButton::LStick,
    SwitchButton::RStick,
    SwitchButton::Home,
    SwitchButton::Capture,
];

fn button_from_name(name: &str) -> Option<SwitchButton> {
    SWITCH_BUTTONS
        .into_iter()
        .find(|button| button_name(*button) == name)
}

fn button_name(button: SwitchButton) -> &'static str {
    use SwitchButton::*;
    match button {
        A => "A",
        B => "B",
        X => "X",
        Y => "Y",
        L => "L",
        R => "R",
        Zl => "ZL",
        Zr => "ZR",
        Minus => "MINUS",
        Plus => "PLUS",
        LStick => "LCLICK",
        RStick => "RCLICK",
        Home => "HOME",
        Capture => "CAPTURE",
    }
}

fn hat_name(hat: HatDir) -> Option<&'static str> {
    use HatDir::*;
    Some(match hat {
        Up => "UP",
        UpRight => "UP_RIGHT",
        Right => "RIGHT",
        DownRight => "DOWN_RIGHT",
        Down => "DOWN",
        DownLeft => "DOWN_LEFT",
        Left => "LEFT",
        UpLeft => "UP_LEFT",
        Center => return None,
    })
}

fn direction_name(name: &str) -> Option<&'static str> {
    [
        "UP",
        "UP_RIGHT",
        "RIGHT",
        "DOWN_RIGHT",
        "DOWN",
        "DOWN_LEFT",
        "LEFT",
        "UP_LEFT",
    ]
    .into_iter()
    .find(|direction| *direction == name)
}

fn resolve_hat(directions: &BTreeSet<&str>) -> HatDir {
    use HatDir::*;
    let pressed = |axis| {
        directions
            .iter()
            .any(|direction| direction.split('_').any(|part| part == axis))
    };
    let vertical = i8::from(pressed("DOWN")) - i8::from(pressed("UP"));
    let horizontal = i8::from(pressed("RIGHT")) - i8::from(pressed("LEFT"));
    match (vertical, horizontal) {
        (-1, 0) => Up,
        (-1, 1) => UpRight,
        (0, 1) => Right,
        (1, 1) => DownRight,
        (1, 0) => Down,
        (1, -1) => DownLeft,
        (0, -1) => Left,
        (-1, -1) => UpLeft,
        _ => Center,
    }
}

#[cfg(windows)]
fn enumerate_cameras(api: VideoApi) -> Vec<Camera> {
    use video_hub::{dshow, msmf, wgc};
    if api == VideoApi::Obs {
        return wgc::enumerate_windows()
            .unwrap_or_default()
            .into_iter()
            .map(|window| Camera {
                id: format!("obs:{}:{}", window.process_id, window.hwnd),
                name: window.title.clone(),
                api,
                window: Some(window),
            })
            .collect();
    }
    let mut cameras = Vec::new();
    if matches!(api, VideoApi::Auto | VideoApi::Mf) {
        cameras.extend(
            msmf::enumerate_devices(OPEN_MS)
                .unwrap_or_default()
                .into_iter()
                .map(|device| Camera {
                    id: device.id,
                    name: device.name,
                    api: VideoApi::Mf,
                    window: None,
                }),
        );
    }
    if matches!(api, VideoApi::Auto | VideoApi::Dshow) {
        let known: BTreeSet<_> = cameras.iter().map(|device| device.name.clone()).collect();
        cameras.extend(
            dshow::enumerate_devices(OPEN_MS)
                .unwrap_or_default()
                .into_iter()
                .filter(|device| !known.contains(&device.name))
                .map(|device| Camera {
                    id: device.id,
                    name: device.name,
                    api: VideoApi::Dshow,
                    window: None,
                }),
        );
    }
    cameras
}

#[cfg(not(windows))]
fn enumerate_cameras(_: VideoApi) -> Vec<Camera> {
    Vec::new()
}

#[cfg(windows)]
fn open_camera(camera: Camera, generation: u64) -> Result<Box<dyn CaptureSource>, GatewayError> {
    use video_hub::{dshow, msmf, wgc};
    let capture: Box<dyn CaptureSource> = match camera.api {
        VideoApi::Mf => {
            Box::new(msmf::open(camera.id, None, generation, OPEN_MS).map_err(video_error)?)
        }
        VideoApi::Dshow => {
            Box::new(dshow::open(camera.id, None, generation, OPEN_MS).map_err(video_error)?)
        }
        VideoApi::Obs => Box::new(
            wgc::open(
                camera
                    .window
                    .ok_or_else(|| GatewayError::new("OBS 投影已经关闭"))?,
                generation,
                OPEN_MS,
            )
            .map_err(video_error)?,
        ),
        VideoApi::Auto => return Err(GatewayError::new("视频设备缺少实际采集后端")),
    };
    Ok(capture)
}

#[cfg(not(windows))]
fn open_camera(_: Camera, _: u64) -> Result<Box<dyn CaptureSource>, GatewayError> {
    Err(GatewayError::coded(
        "VIDEO_BACKEND_UNAVAILABLE",
        "原生视频后端需要 Windows",
    ))
}

#[cfg(test)]
mod bench;

#[cfg(test)]
mod retention_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_dto_merges_hat_and_uses_frontend_names() {
        let report = SwitchReport {
            buttons: vec![SwitchButton::LStick, SwitchButton::RStick, SwitchButton::Zl],
            hat: HatDir::UpRight,
            left_stick: StickPos { x: 0, y: 255 },
            ..SwitchReport::NEUTRAL
        };
        assert_eq!(
            controller_wire(&report),
            json!({"type":"controller.output", "buttons":["LCLICK", "RCLICK", "ZL", "UP_RIGHT"], "sticks":{"LS":{"x":0,"y":255}, "RS":{"x":128,"y":128}}})
        );
        assert_eq!(
            controller_wire(&SwitchReport::NEUTRAL)["buttons"],
            json!([])
        );
    }
}
