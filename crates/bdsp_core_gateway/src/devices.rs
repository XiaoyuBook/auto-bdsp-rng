use std::{
    collections::{BTreeSet, VecDeque},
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
use video_hub::{CaptureSource, CaptureStatus, FrameHub, FrameKey, PinnedFrames, RawFrame};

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
const DELIVERED_FRAMES: usize = 12;

pub(crate) struct DeviceState {
    /// 串行化连接、换代和关闭。帧发布观察只尝试获取此锁，避免等待驱动打开。
    pub(crate) transition: Mutex<()>,
    options: SyntheticOptions,
    state: Mutex<Devices>,
}

impl DeviceState {
    pub(crate) fn new(options: SyntheticOptions) -> Self {
        Self {
            transition: Mutex::default(),
            options,
            state: Mutex::default(),
        }
    }
}

#[derive(Default)]
struct Devices {
    // 仅在未打开视频、控制器未连接且未占用时使用。设备清单、偏好、端口和错误由设备请求统一作废。
    idle_event: OnceLock<Value>,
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
    delivered: VecDeque<Arc<RawFrame>>,
    last_emit: Option<Instant>,
    snapshot: Option<FrameKey>,
    directions: BTreeSet<&'static str>,
    dir_epoch: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct VideoPreference {
    device: String,
    id: String,
    api: VideoApi,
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
struct FrameRequest {
    #[serde(default)]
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
    /// 保留通过实时预览交付的原帧。只保存当前代最近 12 帧，独立于显式定格池。
    pub fn retain_live_frame(&self, frame: Arc<RawFrame>) -> Result<(), video_hub::VideoError> {
        let mut state = self.devices.state.lock().unwrap();
        let generation = self.frames.generation();
        if frame.video_generation != generation {
            return Err(video_hub::VideoError::FrameExpired);
        }
        state
            .delivered
            .retain(|old| old.video_generation == generation && old.key() != frame.key());
        if state.delivered.len() == DELIVERED_FRAMES {
            state.delivered.pop_front();
        }
        state.delivered.push_back(frame);
        Ok(())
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
        // 连接或枚举在返回错误前也可能已更改状态，必须在进入请求前失效。
        self.devices.state.lock().unwrap().idle_event.take();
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
            "devices.pinFrame" | "devices.captureSnapshot" => {
                let req: FrameRequest = decode(payload)?;
                let key = if command == "devices.captureSnapshot" {
                    None
                } else {
                    Some(
                        req.frame_id
                            .ok_or_else(|| GatewayError::coded("INVALID_PAYLOAD", "缺少帧号"))?
                            .0,
                    )
                };
                let frame = self.lookup_frame(key, req.source_id.as_deref())?;
                let key = self.frames.pin(frame.clone()).map_err(video_error)?;
                if command == "devices.captureSnapshot" {
                    let old = self.devices.state.lock().unwrap().snapshot.replace(key);
                    if let Some(old) = old.filter(|old| *old != key) {
                        self.frames.release(old);
                    }
                    Ok(frame_wire(&frame, "pinned"))
                } else {
                    Ok(Value::Null)
                }
            }
            "devices.releaseSnapshot" => {
                if let Some(key) = self.devices.state.lock().unwrap().snapshot.take() {
                    self.frames.release(key);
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
        state.advertised.clear();
        state.delivered.clear();
        state.last_emit = None;
        state.snapshot = None;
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
        let latest = self.frames.latest(self.frames.generation()).ok();
        let mut state = self.devices.state.lock().unwrap();
        // 无视频时先读一次控制器，判定复用与构造正文使用同一份输出。有视频时仍先取视频状态。
        let controller = state
            .current_video
            .is_none()
            .then(|| self.controller.output());
        let idle = controller
            .as_ref()
            .is_some_and(|output| output.baud_rate.is_none() && !output.input_locked());
        let build =
            || json!({"type":"device.status", "devices":self.devices_wire(&state, controller)});
        if idle {
            self.emit_stable(&state.idle_event, build);
        } else {
            self.emit(build());
        }
        let frame = latest.filter(|frame| {
            state
                .last_emit
                .is_none_or(|at| at.elapsed() >= PREVIEW_INTERVAL)
                && state
                    .advertised
                    .back()
                    .is_none_or(|last| last.key() != frame.key())
        });
        if let Some(frame) = frame {
            if state.advertised.len() == RECENT_FRAMES {
                state.advertised.pop_front();
            }
            state.advertised.push_back(frame.clone());
            state.last_emit = Some(Instant::now());
            self.emit(json!({"type":"frame", "frame":frame_wire(&frame, "frame")}));
            drop(state);
            if let Some(overlay) = self.frame_overlay(&frame) {
                self.emit(overlay);
            }
        } else if !state.advertised.is_empty()
            && self.frames.latest(self.frames.generation()).is_err()
        {
            state.advertised.clear();
            state.delivered.clear();
            self.emit(json!({"type":"frame.clear"}));
        }
    }

    fn devices_wire(&self, state: &Devices, controller: Option<ControllerOutput>) -> Value {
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
        let controller = controller.unwrap_or_else(|| self.controller.output());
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

    fn activity_controller_owner(&self) -> Value {
        let ledger = self.ledger.snapshot();
        if let Some(round) = ledger.active() {
            let kind = json!(round.summary.kind);
            return if kind == "tid" { kind } else { json!("hunt") };
        }
        if self.script_runtime_state().status != ecs_runtime::ScriptStatus::Idle {
            json!("editor")
        } else {
            json!("ocr")
        }
    }

    /// 查找当前代的锁帧、最近对界面公布的帧或最新帧。指定帧过期时不静默替换为最新帧。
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
            .advertised
            .iter()
            .chain(&state.delivered)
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

fn frame_wire(frame: &RawFrame, route: &str) -> Value {
    let generation = frame.video_generation;
    let id = frame.frame_id;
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
