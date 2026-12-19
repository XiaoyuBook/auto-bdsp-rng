use std::{
    fmt, fs,
    num::NonZeroUsize,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use arbiter::{AutomationRunSlot, Clock, DrainFailure, FlushHook, NeutralOperation, RunSlotState};
use bdsp_automation::ports::AutomationSleeper;
use bdsp_config_store::configs::ConfigStore;
use bdsp_ledger::RunLedger;
use controller_port::{ControllerPort, NeutralReceipt};
use notifier::{MemorySecretCipher, SecretCipher, TerminalEvent};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use table_and_logs::{LogHub, LogLevel, LogMessage};
use video_hub::{FrameHub, LatestFrameHub, PreviewSubscription, VideoCapture};
use vision_ops::ocr::{OcrBackend, OcrEngine, OrtPaddleOcrEngine};

use crate::{
    ControllerSnapshot, CoreSnapshot, GatewayEventEnvelope, GatewaySnapshotBundle, SliceEnvelope,
    SyntheticOptions, VideoSnapshot, automation::AutomationState, capture::CaptureState,
    data::DataState, devices::DeviceState, events::EventHub, labels::LabelState,
    notifications::NotificationState, ocr::OcrState, script::ScriptState, seed::SeedState,
};

/// Windows WebView2 自定义协议的 HTTP 源。源代数和帧号均以十进制编码。
pub const PREVIEW_ORIGIN: &str = "http://bdsp-preview.localhost";
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// 桌面命令的可展示失败。可选字段提供机器可读错误码和表格大小限制。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayError {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

impl GatewayError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            limit: None,
            view_total: None,
            guidance: None,
        }
    }

    pub fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: Some(code.into()),
            ..Self::new(message)
        }
    }

    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GatewayError {}

/// SPEC-9C：按名称接收的对象不能用位置数组替代，枚举选项也不能以外部标签对象激活。
/// 只检查指定字段的形状。缺省、数值、旧别名及允许为空的字段仍交给原解码器判断。
pub(crate) fn check_object(
    value: &Value,
    objects: &[&str],
    options: &[&str],
) -> Result<(), GatewayError> {
    if !value.is_object()
        || objects
            .iter()
            .any(|key| value.get(key).is_some_and(|field| !field.is_object()))
        || options
            .iter()
            .any(|key| value.get(key).is_some_and(Value::is_object))
    {
        return Err(GatewayError::coded(
            "INVALID_PAYLOAD",
            "配置对象或选项格式无效，原配置未修改。",
        ));
    }
    Ok(())
}

pub(crate) fn decode<T: DeserializeOwned>(payload: Value) -> Result<T, GatewayError> {
    serde_json::from_value(payload)
        .map_err(|error| GatewayError::coded("INVALID_PAYLOAD", error.to_string()))
}

pub(crate) fn encode<T: Serialize>(value: T) -> Result<Value, GatewayError> {
    serde_json::to_value(value).map_err(GatewayError::from_error)
}

pub(crate) fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 由桌面宿主实现的系统能力。方法从工作线程调用；原生对话框可由宿主调度到 UI 线程。
pub trait GatewayHostPorts: Send + Sync + 'static {
    /// 写入文本剪贴板。失败保留原生错误信息。
    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError>;
    /// 按含扩展名的推荐文件名选择目标。用户取消返回 `Ok(None)`。
    fn save_path(&self, suggested_name: &str) -> Result<Option<PathBuf>, GatewayError>;
    /// 显示系统通知。此钩子可在通知线程调用。
    fn toast(&self, event: &TerminalEvent) -> Result<(), GatewayError>;
    /// 返回宿主的密钥加解密实现，例如 Windows DPAPI。应在本会话内复用。
    fn secret_cipher(&self) -> Arc<dyn SecretCipher>;
    /// 硬件任务接管前切换键盘到待机。网关随后停止录制。失败应阻止任务发送输入。
    fn takeover(&self) -> Result<(), GatewayError> {
        Ok(())
    }
    /// 手动输入边沿的全局编号。使用控制器手动通道的宿主键盘也应使用同一编号器。
    fn next_manual_edge(&self) -> u64 {
        next_manual_edge()
    }
    /// 可选覆盖 QQ 鉴权与 API 根地址（`(auth_base_url, api_base_url)`），仅用于本地回环 HTTP 测试接收端；
    /// 生产宿主返回 `None`，继续使用 `notifier::QqSettings` 的官方默认地址。
    fn qq_endpoints(&self) -> Option<(String, String)> {
        None
    }
}

/// 分配同一进程的手动输入边沿号，供直接使用手动通道的宿主输入器共享。
pub fn next_manual_edge() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 无头实现。剪贴板在内存中，保存对话框返回取消，测试密钥只在当前进程有效。
#[derive(Default)]
pub struct HeadlessHostPorts {
    clipboard: Mutex<String>,
    cipher: Arc<MemorySecretCipher>,
}

impl HeadlessHostPorts {
    /// 读取最近一次复制的内容，供集成测试断言。
    pub fn clipboard(&self) -> String {
        self.clipboard.lock().unwrap().clone()
    }
}

impl GatewayHostPorts for HeadlessHostPorts {
    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
        text.clone_into(&mut self.clipboard.lock().unwrap());
        Ok(())
    }
    fn save_path(&self, _: &str) -> Result<Option<PathBuf>, GatewayError> {
        Ok(None)
    }
    fn toast(&self, _: &TerminalEvent) -> Result<(), GatewayError> {
        Ok(())
    }
    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.cipher.clone()
    }
}

/// 业务入口的构造参数。目录为具体文件系统位置；时钟须与视频单调毫秒处于同一时间域。
pub struct GatewayOptions {
    pub config_dir: PathBuf,
    pub scripts_dir: PathBuf,
    /// 只读应用资源根目录，可包含 `ocr/`。
    pub resource_dir: Option<PathBuf>,
    pub legacy_root: Option<PathBuf>,
    pub synthetic: SyntheticOptions,
    /// 使用 `/live` 取图时事件只公告元数据。默认保留直连事件消费者的四张原图。
    pub live_preview: bool,
    pub clock: Option<Arc<dyn Clock>>,
    /// 与回放时钟配套，在等待期限已确定后接收本次等待时长和取消信号。缺省沿用可取消的真实等待。
    pub automation_sleeper: Option<Arc<AutomationSleeper<'static>>>,
    pub ocr: Option<Arc<dyn OcrEngine>>,
    pub host: Arc<dyn GatewayHostPorts>,
    /// 差分回放在每次输入后主动执行同一轮观察，避免后台扫描抢先发布增量。
    #[cfg(test)]
    pub(crate) manual_scan: bool,
}

impl GatewayOptions {
    /// 指定配置目录和随包脚本目录，其他能力使用无头默认实现。
    pub fn new(config_dir: impl Into<PathBuf>, scripts_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            scripts_dir: scripts_dir.into(),
            resource_dir: None,
            legacy_root: None,
            synthetic: SyntheticOptions::default(),
            live_preview: false,
            clock: None,
            automation_sleeper: None,
            ocr: None,
            host: Arc::new(HeadlessHostPorts::default()),
            #[cfg(test)]
            manual_scan: false,
        }
    }
}

/// 草稿 PNG 只读入口。草稿失效或未找到时返回 `None`。
#[derive(Clone)]
pub struct TemplateDrafts(CoreGateway);

impl TemplateDrafts {
    pub fn png(&self, draft_id: &str) -> Option<Arc<[u8]>> {
        self.0
            .seed
            .draft_png(draft_id)
            .or_else(|| self.0.labels.draft_png(draft_id))
    }
}

/// 前端统一业务入口。克隆复用同一设备、任务仲裁器、配置和会话水位。
#[derive(Clone)]
pub struct CoreGateway {
    pub(crate) inner: Arc<GatewayInner>,
}

#[doc(hidden)]
pub struct GatewayInner {
    pub(crate) config_dir: PathBuf,
    pub(crate) scripts_dir: PathBuf,
    pub(crate) config: Arc<ConfigStore>,
    pub(crate) ledger: Arc<RunLedger>,
    pub(crate) logs: Arc<LogHub>,
    pub(crate) arbiter: Arc<AutomationRunSlot>,
    pub(crate) frames: Arc<LatestFrameHub>,
    pub(crate) video: Arc<Mutex<VideoCapture>>,
    pub(crate) devices: DeviceState,
    pub(crate) controller: Arc<ControllerPort>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) automation_sleeper: Option<Arc<AutomationSleeper<'static>>>,
    pub(crate) ocr: Option<Arc<dyn OcrEngine>>,
    pub(crate) host: Arc<dyn GatewayHostPorts>,
    pub(crate) data: DataState,
    pub(crate) automation: AutomationState,
    pub(crate) notifications: NotificationState,
    pub(crate) seed: SeedState,
    pub(crate) script: ScriptState,
    pub(crate) labels: LabelState,
    pub(crate) capture: CaptureState,
    pub(crate) ocr_state: OcrState,
    pub(crate) frlg: crate::frlg::FrlgState,
    events: EventHub,
    workers: Mutex<Vec<JoinHandle<()>>>,
    shutdown: Mutex<Option<ShutdownState>>,
    closing: AtomicBool,
    stopped: AtomicBool,
}

impl Deref for CoreGateway {
    type Target = GatewayInner;
    fn deref(&self) -> &GatewayInner {
        &self.inner
    }
}

struct ShutdownState {
    result: Result<(), GatewayError>,
    retry_logs: bool,
    resources_released: bool,
}

impl CoreGateway {
    /// 打开生产服务，完成终态订阅后才返回可用入口。构造时不打开视频或串口。
    /// 若提供了 OCR 注入则优先采用它。配置目录下发现完整模型和运行时后加载本地 OCR。
    pub fn new(options: GatewayOptions) -> Result<Self, GatewayError> {
        let GatewayOptions {
            config_dir,
            scripts_dir,
            resource_dir,
            legacy_root,
            synthetic,
            live_preview,
            clock,
            automation_sleeper,
            ocr,
            host,
            #[cfg(test)]
            manual_scan,
        } = options;
        fs::create_dir_all(&config_dir).map_err(GatewayError::from_error)?;
        let video = VideoCapture::new(NonZeroUsize::new(12).unwrap(), 30, 80)
            .map_err(GatewayError::from_error)?;
        let frames = video.hub();
        let logs = Arc::new(LogHub::new(10_000));
        let exe = std::env::current_exe().ok();
        let roots = std::iter::once(config_dir.as_path())
            .chain(resource_dir.as_deref())
            .chain(exe.as_deref().and_then(Path::parent));
        let ocr = ocr.or_else(|| {
            if synthetic.enabled && synthetic.scenario.as_deref() == Some("starter") {
                // 显式测试场景允许在没有发行模型的机器上走御三家预检及脚本。
                Some(
                    Arc::new(vision_ops::ocr::MockOcrEngine::fixed("草苗龟", 1.0))
                        as Arc<dyn OcrEngine>,
                )
            } else {
                load_ocr(roots, &logs)
            }
        });
        let controller = Arc::new(ControllerPort::new());
        let script = ScriptState::new(controller.subscribe_manual_tap());
        let gateway = Self {
            inner: Arc::new(GatewayInner {
                config: Arc::new(ConfigStore::new(&config_dir)),
                seed: SeedState::new(&config_dir, legacy_root.as_deref()),
                config_dir,
                scripts_dir,
                frames,
                video: Arc::new(Mutex::new(video)),
                devices: DeviceState::new(synthetic, live_preview),
                controller,
                clock: clock.unwrap_or_else(|| Arc::new(bdsp_automation::ports::VideoClock)),
                automation_sleeper,
                ocr,
                host,
                logs,
                ledger: Arc::default(),
                arbiter: Arc::default(),
                data: DataState::default(),
                automation: AutomationState::default(),
                notifications: NotificationState::default(),
                script,
                labels: LabelState::default(),
                capture: CaptureState::default(),
                ocr_state: OcrState::default(),
                frlg: crate::frlg::FrlgState::default(),
                events: EventHub::new()?,
                workers: Mutex::default(),
                shutdown: Mutex::default(),
                closing: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
            }),
        };
        gateway.start_terminal_bridge()?;
        gateway.emit(json!({"type":"hello", "sample":false, "version":env!("CARGO_PKG_VERSION")}));
        gateway.emit(gateway.script_snapshot_event());
        gateway.emit(json!({"type":"logs.settings", "settings":gateway.log_settings_wire()}));
        gateway.sync_devices();
        gateway.sync_controller();
        gateway.sync_activity();
        #[cfg(test)]
        if manual_scan {
            return Ok(gateway);
        }
        gateway.start_observer()?;
        Ok(gateway)
    }

    /// 执行前端业务命令，接受原始请求对象或空值。失败返回结构化线协议。
    /// 原生文件对话框等能力通过宿主回调，命令本身可能阻塞，应从工作线程调用。
    pub fn request(&self, command: &str, payload: Value) -> Result<Value, GatewayError> {
        if self.closing.load(Ordering::Acquire) && command != "app.activity" {
            return Err(GatewayError::coded("SHUTTING_DOWN", "业务入口正在排空"));
        }
        // SPEC-9C/LOOP：直连网关也应遵守宿主的对象契约。保留旧调用空值代表无参数，
        // 避免 Serde 将位置数组解析为清空样本、删除预设或写入设置的操作。
        let payload = match payload {
            Value::Null => json!({}),
            Value::Object(_) => payload,
            _ => {
                return Err(GatewayError::coded(
                    "INVALID_PAYLOAD",
                    "请求参数必须是对象。",
                ));
            }
        };
        let group = command.split('.').next().unwrap_or_default();
        let result = match group {
            "devices" | "controller" => self.request_device(command, payload),
            "config" => self.request_seed(command, payload),
            "saves" => self.request_automation(command, payload),
            "scripts" => self.request_script(command, payload),
            "labels" => self.request_labels(command, payload),
            "capture" => self.request_capture(command, payload),
            "ocr" => self.request_ocr(command, payload),
            "records" | "static" | "iv" | "transfer" | "logs" => {
                self.request_data(command, payload)
            }
            "tid" if command == "tid.rows" || command.starts_with("tid.table.") => {
                self.request_data(command, payload)
            }
            "hunt" | "tid" | "task" => self.request_automation(command, payload),
            "notify" => self.request_notifications(command, payload),
            "frlg" => self.request_frlg(command, payload),
            "app" if command == "app.activity" => Ok(self.activity()),
            _ => Err(Self::unknown(command)),
        };
        self.sync_activity();
        result
    }

    pub(crate) fn unknown(command: &str) -> GatewayError {
        GatewayError::coded("UNKNOWN_COMMAND", format!("不支持的业务命令：{command}"))
    }

    /// 同一采集会话的帧总线，读帧需携带当前源代数。
    pub fn frame_hub(&self) -> Arc<LatestFrameHub> {
        self.frames.clone()
    }
    /// 定格池与总线共享同一代数，重连后旧 `FrameKey` 失效。
    pub fn pinned_frames(&self) -> Arc<LatestFrameHub> {
        self.frames.clone()
    }
    /// 获取只读的草稿 PNG 访问入口。
    pub fn template_drafts(&self) -> TemplateDrafts {
        TemplateDrafts(self.clone())
    }
    /// 共享视频会话，供宿主自定义协议连接 JPEG 编码池。设备连接命令由网关管理。
    pub fn video_capture(&self) -> Arc<Mutex<VideoCapture>> {
        self.video.clone()
    }
    /// 获取当前代的预览 JPEG 订阅（默认最长边 1280 像素）。丢弃订阅后停止为该订阅编码。
    pub fn preview_reader(&self) -> PreviewSubscription {
        self.video.lock().unwrap().subscribe_preview()
    }
    /// 按指定最长边像素档位获取当前代的预览 JPEG 订阅。丢弃订阅后停止为该订阅编码。
    pub fn preview_reader_sized(&self, max_edge: u32) -> PreviewSubscription {
        self.video
            .lock()
            .unwrap()
            .subscribe_preview_with_max_edge(max_edge)
    }
    /// 按已发布的帧键读取预览原图。旧代或在短期缓存中找不到的帧返回 `FRAME_EXPIRED`。
    pub fn preview_frame(
        &self,
        key: video_hub::FrameKey,
    ) -> Result<Arc<video_hub::RawFrame>, GatewayError> {
        self.lookup_frame(Some(key.frame_id), Some(&key.video_generation.to_string()))
    }
    /// 获取真实控制器与当前连接代数，用于宿主全局键盘输入。
    pub fn controller_port(&self) -> ControllerPort {
        self.controller.as_ref().clone()
    }
    /// 先订阅，再调用 `snapshot_bundle`。接收器析构时自动从下一次广播移除。
    pub fn subscribe_events(&self) -> mpsc::Receiver<GatewayEventEnvelope> {
        self.events.subscribe()
    }
    /// 读取回放事件与这些事件共同的水位。与并发事件发布使用同一短时锁。
    pub fn snapshot_bundle(&self) -> GatewaySnapshotBundle {
        self.events.snapshot(&self.logs)
    }
    /// 读取旧版 Specta 快照。`snapshot_bundle` 是完整桌面会话使用的重放协议。
    pub fn core_snapshot(&self) -> CoreSnapshot {
        let watermarks = self.events.watermarks();
        let active = self.frames.latest(self.frames.generation()).ok();
        let output = self.controller.output();
        let ledger = self.ledger.snapshot();
        let terminal = ledger
            .last_terminal()
            .map(|event| crate::notifications::terminal_for(event));
        CoreSnapshot {
            video: SliceEnvelope {
                seq: watermarks.devices,
                data: active.map(|frame| VideoSnapshot {
                    source_id: frame.video_generation.to_string(),
                    source_width: frame.width,
                    source_height: frame.height,
                    pixel_format: frame.pixel_format,
                }),
            },
            controller: SliceEnvelope {
                seq: watermarks.controller,
                data: ControllerSnapshot {
                    manual_channel: output.manual_state,
                    output: output.baud_rate.map(|_| output.report),
                },
            },
            run: SliceEnvelope {
                seq: watermarks.run,
                data: self.arbiter.state(),
            },
            script: SliceEnvelope {
                seq: watermarks.script,
                data: self.script_runtime_state(),
            },
            terminal: SliceEnvelope {
                seq: ledger.last_terminal().map_or(0, |event| event.seq),
                data: terminal,
            },
        }
    }

    /// 请求活动自动化与火红叶绿运行（准备中或运行中）取消。活动运行的归中由其持有的租约负责。
    pub fn emergency_stop(&self) {
        self.stop_automation_current();
        self.stop_frlg_current();
    }
    /// 浮窗关闭时停止手动录制。调用可重复，归中由改变键盘通道状态的宿主负责。
    pub fn gamepad_closed(&self, generation: u64) {
        self.close_recording_pad(generation);
    }

    /// 禁止新任务，取消并等待活动任务、确认当前串口归中、刷新日志并释放视频。
    /// 默认排空预算为 5 秒。若设备或持久化失败，则返回可展示的错误。
    pub fn shutdown_drain(&self) -> Result<(), GatewayError> {
        self.shutdown_until(Instant::now() + DEFAULT_DRAIN_TIMEOUT)
    }

    /// 用户已看到第一次排空失败并再次请求退出。保留首次结果，禁止重新开放硬件。
    /// 仅在设备与后台任务均已释放时重试尚可恢复的刷盘步骤。
    pub fn confirm_shutdown_exit(&self) -> Result<(), GatewayError> {
        let mut shutdown = self.shutdown.lock().unwrap();
        let state = shutdown
            .as_mut()
            .ok_or_else(|| GatewayError::new("尚未执行首次排空。"))?;
        if !state.resources_released {
            return state.result.clone();
        }
        if state.retry_logs && self.retry_shutdown_flush()? {
            state.retry_logs = false;
        }
        Ok(())
    }

    /// 使用给定真实单调截止时刻排空。虚拟测试时钟不会延长设备 I/O 的时间预算。
    pub fn shutdown_until(&self, deadline: Instant) -> Result<(), GatewayError> {
        let mut previous = self.shutdown.lock().unwrap();
        if let Some(result) = previous.as_ref() {
            return result.result.clone();
        }
        self.closing.store(true, Ordering::Release);
        self.sync_activity();
        // FR-27：准备中的火红叶绿运行也要取消，否则它占着工具槽与控制器预留直到排空超时。
        self.stop_frlg_current();
        let _device_fence = self.devices.transition.lock().unwrap();
        self.stop_recording();
        self.stop_capture_live();
        let log_gateway = self.clone();
        let controller = self.controller.clone();
        let output = controller.output();
        let neutral = output.baud_rate.map(|_| {
            let generation = output.connection_generation;
            NeutralOperation::new(generation, move |ctx| {
                // SPEC-LOCK: 关窗归中需等自动任务预留与动作租约都释放，避免与停机保护争抢串口。
                loop {
                    let state = controller.output();
                    if state.connection_generation != generation || ctx.remaining().is_zero() {
                        return arbiter::NeutralReceipt::Failed {
                            connection_generation: generation,
                            failure: DrainFailure::new(
                                "controller",
                                "neutral_unconfirmed",
                                "未能确认当前串口归中",
                            ),
                        };
                    }
                    if !state.input_locked() {
                        break;
                    }
                    thread::park_timeout(ctx.remaining().min(Duration::from_millis(5)));
                }
                match controller.send_neutral() {
                    NeutralReceipt::SerialWrite {
                        connection_generation,
                    } => arbiter::NeutralReceipt::SerialWrite {
                        connection_generation,
                    },
                    NeutralReceipt::DeviceAck {
                        connection_generation,
                    } => arbiter::NeutralReceipt::DeviceAck {
                        connection_generation,
                    },
                    NeutralReceipt::Failed {
                        connection_generation,
                        error,
                    } => arbiter::NeutralReceipt::Failed {
                        connection_generation,
                        failure: DrainFailure::new(
                            "controller",
                            "neutral_failed",
                            error.to_string(),
                        ),
                    },
                }
            })
        });
        let drained = self.arbiter.drain_gate().drain(
            deadline,
            neutral,
            vec![FlushHook::new("logs", move |_| {
                log_gateway
                    .flush_logs()
                    .map_err(|error| DrainFailure::new("logs", "flush_failed", error.to_string()))
            })],
        );
        let mut failures: Vec<_> = drained
            .report
            .failures
            .iter()
            .map(|failure| failure.message.clone())
            .collect();
        let mut resources_released = !drained.report.timed_out;
        // SPEC-06/15：手动送帧时 stop 没有运行中的采集器可换代，排空也要回收窗口持有的原图。
        self.clear_preview_frames();
        if let Err(error) = self.video.lock().unwrap().stop(remaining_ms(deadline)) {
            resources_released = false;
            failures.push(error.to_string());
        }
        self.controller.disconnect();
        self.stopped.store(true, Ordering::Release);
        self.events.sync_logs(&self.logs);
        let handles = std::mem::take(&mut *self.workers.lock().unwrap());
        for handle in handles {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::park_timeout(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(5)),
                );
            }
            if !handle.is_finished() {
                resources_released = false;
                failures.push("后台任务未在排空期限内退出".into());
            } else if handle.join().is_err() {
                failures.push("后台任务异常退出".into());
            }
        }
        let result = if failures.is_empty() {
            Ok(())
        } else {
            Err(GatewayError::coded("DRAIN_FAILED", failures.join("；")))
        };
        let retry_logs = drained
            .report
            .failures
            .iter()
            .any(|failure| failure.resource == "logs");
        *previous = Some(ShutdownState {
            result: result.clone(),
            retry_logs,
            resources_released,
        });
        result
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub(crate) fn closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    pub(crate) fn sync_logs(&self) {
        self.events.sync_logs(&self.logs);
    }

    pub(crate) fn emit(&self, event: Value) {
        #[cfg(all(test, windows))]
        bench::count_status(&event);
        self.events.emit(event, self.ledger.snapshot().epoch());
    }

    /// 只复用同一输入的状态正文。是否重发仍由事件中心根据当前快照判定。
    pub(crate) fn emit_stable(&self, slot: &OnceLock<Value>, build: impl FnOnce() -> Value) {
        #[cfg(all(test, windows))]
        if bench::REFERENCE.get() {
            let event = build();
            bench::count_status(&event);
            self.events
                .emit_reference(event, self.ledger.snapshot().epoch());
            return;
        }
        let event = slot.get_or_init(|| {
            let event = build();
            #[cfg(all(test, windows))]
            bench::count_status(&event);
            event
        });
        self.events.emit_event(
            std::borrow::Cow::Borrowed(event),
            self.ledger.snapshot().epoch(),
        );
    }

    /// 复用已按输入键校验过的状态正文；测试基准参照模式下强制重建并走参照路径。
    pub(crate) fn emit_cached(
        &self,
        cached: Option<&Value>,
        build: impl FnOnce() -> Value,
        store: impl FnOnce(Value),
    ) {
        #[cfg(all(test, windows))]
        if bench::REFERENCE.get() {
            let event = build();
            bench::count_status(&event);
            self.events
                .emit_reference(event, self.ledger.snapshot().epoch());
            return;
        }
        if let Some(event) = cached {
            self.events.emit_event(
                std::borrow::Cow::Borrowed(event),
                self.ledger.snapshot().epoch(),
            );
            return;
        }
        let event = build();
        #[cfg(all(test, windows))]
        bench::count_status(&event);
        self.events.emit_event(
            std::borrow::Cow::Borrowed(&event),
            self.ledger.snapshot().epoch(),
        );
        store(event);
    }

    pub(crate) fn spawn(
        &self,
        name: &str,
        worker: impl FnOnce() + Send + 'static,
    ) -> Result<(), GatewayError> {
        let mut workers = self.workers.lock().unwrap();
        if self.closing() {
            return Err(GatewayError::coded("SHUTTING_DOWN", "业务入口正在排空"));
        }
        workers.retain(|worker| !worker.is_finished());
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(worker)
            .map_err(GatewayError::from_error)?;
        workers.push(thread);
        Ok(())
    }

    pub(crate) fn takeover(&self) -> Result<(), GatewayError> {
        self.host.takeover()?;
        self.stop_recording();
        Ok(())
    }

    fn start_observer(&self) -> Result<(), GatewayError> {
        let weak = Arc::downgrade(&self.inner);
        self.spawn("gateway-observer", move || {
            loop {
                // 外部事件源的订阅不持有网关所有权，最后一个调用者离开后线程自行退出。
                let Some(inner) = weak.upgrade() else { break };
                let gateway = Self { inner };
                if gateway.stopping() {
                    break;
                }
                gateway.sync_manual_taps();
                gateway.sync_controller();
                gateway.sync_devices();
                gateway.sync_activity();
                gateway.events.sync_logs(&gateway.logs);
                gateway.persist_logs();
                drop(gateway);
                #[cfg(all(test, windows))]
                idle::before_wait();
                thread::park_timeout(Duration::from_millis(16));
            }
        })
    }

    pub(crate) fn sync_activity(&self) {
        let blockers = self.activity_blockers();
        let closing = self.closing();
        let idle = blockers.is_empty() && !closing;
        let build = || json!({"type":"app.activity", "activity":activity_wire(blockers, closing)});
        if idle {
            // SPEC-LOCK：只有预留、租约对应的阻塞项和后台作业均已清空，且未关窗时才复用。
            static IDLE: OnceLock<Value> = OnceLock::new();
            self.emit_stable(&IDLE, build);
        } else {
            self.emit(build());
        }
    }

    fn activity(&self) -> Value {
        activity_wire(self.activity_blockers(), self.closing())
    }

    fn activity_blockers(&self) -> Vec<Value> {
        let mut blockers = Vec::new();
        let frlg = self.frlg_busy();
        match self.arbiter.state() {
            RunSlotState::Idle => {
                // SPEC-LOCK: 紧急停止会先令槽位空闲，在收尾保护真正释放任务预留前仍应保持忙碌状态。
                // 火红叶绿的控制器预留归脚本项显示（FR-27）。
                if self.controller.output().automation_reserved && frlg.is_none() {
                    blockers.push(json!({"id":"automation", "kind":"run", "label":"自动化任务", "stage":"saving", "cancellable":false}));
                }
            }
            RunSlotState::Preparing => blockers.push(json!({"id":"automation", "kind":"prepare", "label":"正在准备自动化", "stage":"preparing", "cancellable":true})),
            state => blockers.push(json!({"id":"automation", "kind":"run", "label":"自动化任务", "stage":if state == RunSlotState::Stopping { "saving" } else { "running" }, "cancellable":state == RunSlotState::Running})),
        }
        if self.arbiter.interactive_tools().is_occupied() {
            let script = self.script_runtime_state();
            // 火红叶绿准备期单独标为 preparing，前端据此在生成工程期间锁住游戏切换（FR-34）。
            let preparing = frlg == Some("preparing");
            let (kind, label) = if preparing {
                ("script", "火红叶绿准备中")
            } else if !matches!(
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
            let stage = if preparing { "preparing" } else { "running" };
            blockers.push(json!({"id":"interactive", "kind":kind, "label":label, "stage":stage, "cancellable":true}));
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
        blockers
    }
}

fn activity_wire(blockers: Vec<Value>, closing: bool) -> Value {
    json!({"busy":!blockers.is_empty(), "mode":if closing { "shuttingDown" } else { "normal" }, "blockers":blockers})
}

fn remaining_ms(deadline: Instant) -> u64 {
    deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u64
}

const OCR_RUNTIME_NAME: &str = if cfg!(target_os = "windows") {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

fn load_ocr<'a>(
    roots: impl Iterator<Item = &'a Path>,
    logs: &LogHub,
) -> Option<Arc<dyn OcrEngine>> {
    #[cfg(all(test, windows))]
    let _probe = bench::OcrProbe::start();
    discover_ocr(roots, logs, |dir| {
        OrtPaddleOcrEngine::open(dir, dir.join(OCR_RUNTIME_NAME), OcrBackend::DirectMl)
            .map(|engine| Arc::new(engine) as Arc<dyn OcrEngine>)
            .map_err(|error| error.to_string())
    })
}

fn discover_ocr<'a, T>(
    roots: impl Iterator<Item = &'a Path>,
    logs: &LogHub,
    open: impl Fn(&Path) -> Result<T, String>,
) -> Option<T> {
    let mut checked = Vec::new();
    let mut failures = Vec::new();
    for dir in roots.map(|root| root.join("ocr")) {
        let key = ocr_dir_dedup_key(&dir);
        if checked.contains(&key) {
            continue;
        }
        checked.push(key);
        let display_dir = display_ocr_dir(&dir);
        let errors: Vec<_> = ["det.onnx", "rec.onnx", "dict.txt", OCR_RUNTIME_NAME]
            .into_iter()
            .filter_map(|name| match fs::metadata(dir.join(name)) {
                Ok(info) if info.is_file() && info.len() != 0 => None,
                Ok(_) => Some(format!("{name} 空文件或无效文件")),
                Err(error) => Some(format!("{name}: {error}")),
            })
            .collect();
        let result = if errors.is_empty() {
            open(&dir)
        } else {
            Err(errors.join("，"))
        };
        match result {
            Ok(engine) => {
                if !failures.is_empty() {
                    logs.publish(LogMessage::new(
                        wall_ms(),
                        LogLevel::Warn,
                        "ocr",
                        format!("OCR 已从 {display_dir} 加载；跳过 {}", failures.join("；")),
                    ));
                }
                return Some(engine);
            }
            Err(error) => failures.push(format!("{display_dir}: {error}")),
        }
    }
    logs.publish(LogMessage::new(
        wall_ms(),
        LogLevel::Warn,
        "ocr",
        format!("本地 OCR 不可用；{}", failures.join("；")),
    ));
    None
}

/// 规范化 OCR 候选目录用于去重：
/// Windows 下 Tauri `resource_dir()` 常带 `\\?\` 扩展前缀，而 `current_exe().parent()` 为普通盘符路径，
/// 保持底层文件访问使用原始路径（兼容超长路径），去重和日志展示则归一为同一标准形式，避免重复检查与重复报错。
fn ocr_dir_dedup_key(dir: &Path) -> String {
    #[cfg(windows)]
    {
        normalize_windows_ocr_dir(dir)
            .to_string_lossy()
            .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        dir.components()
            .filter(|component| !matches!(component, std::path::Component::CurDir))
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    }
}

fn display_ocr_dir(dir: &Path) -> String {
    #[cfg(windows)]
    {
        normalize_windows_ocr_dir(dir).display().to_string()
    }
    #[cfg(not(windows))]
    {
        dir.display().to_string()
    }
}

#[cfg(windows)]
fn normalize_windows_ocr_dir(dir: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = dir.components().peekable();
    let mut normalized = PathBuf::new();
    if let Some(Component::Prefix(prefix)) = components.peek().copied() {
        components.next();
        let rewritten = match prefix.kind() {
            Prefix::VerbatimDisk(drive) | Prefix::Disk(drive) => {
                if matches!(components.peek(), Some(Component::RootDir)) {
                    components.next();
                    Some(format!("{}:\\", drive as char))
                } else {
                    Some(format!("{}:", drive as char))
                }
            }
            Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => {
                if matches!(components.peek(), Some(Component::RootDir)) {
                    components.next();
                }
                Some(format!(
                    r"\\{}\{}\",
                    server.to_string_lossy(),
                    share.to_string_lossy()
                ))
            }
            _ => None,
        };
        match rewritten {
            Some(base) => normalized.push(base),
            None => normalized.push(prefix.as_os_str()),
        }
    }
    for component in components {
        if !matches!(component, Component::CurDir) {
            normalized.push(component.as_os_str());
        }
    }
    normalized
}

#[cfg(all(test, windows))]
#[path = "../tests/support/idle.rs"]
mod idle;

#[cfg(all(test, windows))]
mod bench;

#[cfg(test)]
mod ocr_discovery_tests {
    use super::*;

    #[test]
    fn fresh_ocr_directory_reports_all_missing_assets_and_uses_chinese_resource_path() {
        let path = std::env::temp_dir().join(format!("bdsp-ocr-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let writable = path.join("新用户");
        let resources = path.join("应用资源");
        let exe = path.join("程序目录");
        fs::create_dir_all(&writable).unwrap();
        let roots = [&writable, &resources, &exe].map(PathBuf::as_path);
        let logs = LogHub::new(10);
        assert!(
            discover_ocr::<()>(roots.into_iter(), &logs, |_| panic!(
                "缺失文件时不得启动运行时"
            ))
            .is_none()
        );
        let entries = logs.query(Default::default()).entries;
        let diagnostic = &entries.last().unwrap().message.summary;
        for name in ["det.onnx", "rec.onnx", "dict.txt", OCR_RUNTIME_NAME] {
            assert!(diagnostic.contains(name), "{diagnostic}");
        }
        assert!(diagnostic.contains("新用户"));
        for root in [&writable, &resources] {
            fs::create_dir_all(root.join("ocr")).unwrap();
            for name in ["det.onnx", "rec.onnx", "dict.txt", OCR_RUNTIME_NAME] {
                fs::write(root.join("ocr").join(name), "fixture").unwrap();
            }
        }
        fs::write(writable.join("ocr/det.onnx"), []).unwrap();
        let selected = discover_ocr(roots.into_iter(), &logs, |dir| Ok(dir.to_path_buf())).unwrap();
        assert_eq!(selected, resources.join("ocr"));
        assert!(
            logs.query(Default::default())
                .entries
                .last()
                .unwrap()
                .message
                .summary
                .contains("det.onnx 空文件")
        );
        fs::write(writable.join("ocr/det.onnx"), "fixture").unwrap();
        let selected = discover_ocr(roots.into_iter(), &logs, |dir| {
            if dir.starts_with(&writable) {
                Err("rec.onnx 损坏".into())
            } else {
                Ok(dir.to_path_buf())
            }
        })
        .unwrap();
        assert_eq!(selected, resources.join("ocr"));
        assert!(
            logs.query(Default::default())
                .entries
                .last()
                .unwrap()
                .message
                .summary
                .contains("rec.onnx 损坏")
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_verbatim_and_plain_ocr_roots_deduplicate_in_diagnostics() {
        let path =
            std::env::temp_dir().join(format!("bdsp-ocr-verbatim-dedup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let plain = path.join("TargetDir");
        let verbatim = PathBuf::from(format!(r"\\?\{}", plain.display()));
        let lower_slash = PathBuf::from(
            plain
                .display()
                .to_string()
                .replace('\\', "/")
                .to_lowercase(),
        );
        let roots = [&verbatim, &plain, &lower_slash].map(PathBuf::as_path);
        let logs = LogHub::new(10);
        assert!(
            discover_ocr::<()>(roots.into_iter(), &logs, |_| panic!(
                "缺失文件时不得启动运行时"
            ))
            .is_none()
        );
        let entries = logs.query(Default::default()).entries;
        let diagnostic = &entries.last().unwrap().message.summary;
        let expected_dir = plain.join("ocr").display().to_string();
        assert!(!diagnostic.contains(r"\\?\"), "{diagnostic}");
        assert_eq!(diagnostic.matches(&expected_dir).count(), 1, "{diagnostic}");
    }
}
