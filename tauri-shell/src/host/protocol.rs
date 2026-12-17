//! 宿主的 `bdsp-preview` 二进制预览协议。
//!
//! Windows 使用 `http://bdsp-preview.localhost`，Wry 会在进入回调前还原为
//! `bdsp-preview://localhost`。`sourceId` 是十进制连接代数，换源或重连后不可复用。
//! Tauri 2 的协议响应体是一次性缓冲区，`live` 每次请求返回一张 JPEG；连续刷新使用
//! 新请求，`?after=<接收游标>` 在同帧时返回空的 204。编辑请求另带会话、请求号和保留清单。
//! `frame` 只返回指定帧号的 JPEG，`pinned` 和 `draft` 返回原尺寸 PNG。

use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bdsp_config_store::seed_config::{SeedStore, TemplateDraft};
use bdsp_core_gateway::CoreGateway;
use tauri::{
    Manager,
    http::{Method, Request, Response, StatusCode, Uri, header},
};
use video_hub::{
    CaptureStatus, DEFAULT_PREVIEW_MAX_EDGE, FrameHub, FrameKey, LatestFrameHub, PinnedFrames,
    PixelFormat, PreviewSubscription, RawFrame, VideoCapture, VideoError, parse_preview_max_edge,
};
use vision_ops::pixel::{self, ImageView, Plane, RgbaImage};

const SCHEME: &str = "bdsp-preview";
const WINDOWS_AUTHORITY: &str = "bdsp-preview.localhost";
const DEFAULT_JPEG_QUALITY: u8 = 80;
// 与草稿池容量相同。这里只保存元数据，PNG 的生命期由配置库维护。
const MAX_DRAFTS: usize = 16;
const MAX_IN_FLIGHT: usize = 4;
// 首次 1080p JPEG 转码在低性能设备或调试构建中可能超过 1 秒。
const LIVE_WAIT: Duration = Duration::from_millis(2500);

#[cfg(test)]
thread_local! {
    // respond 同步处理一次请求，只计当前测试线程在 /live 路径实际触发的操作。
    static LIVE_SUBSCRIPTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LIVE_COPY_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // 在订阅已建立、交付尚未完成的边界阻塞指定请求，其他线程正常获取 JPEG。
    static WAIT_GATE: std::cell::Cell<Option<Arc<std::sync::Barrier>>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy)]
struct FrameStamp {
    generation: u64,
    id: u64,
    seq: u64,
}

#[derive(Clone)]
enum PreviewSource {
    Gateway(Arc<CoreGateway>),
    Standalone {
        seed_store: Arc<Mutex<SeedStore>>,
        draft_stamps: Arc<Mutex<VecDeque<(u64, FrameStamp)>>>,
    },
}

/// 同一宿主内共享的视频会话、定格池与草稿来源。
#[derive(Clone)]
pub struct ProtocolState {
    capture: Arc<Mutex<VideoCapture>>,
    hub: Arc<LatestFrameHub>,
    source: PreviewSource,
    in_flight: Arc<AtomicUsize>,
}

impl ProtocolState {
    /// 复用指定采集会话与配置库，构造时不订阅视频或读取文件。
    /// 每次换源由同一个 `VideoCapture` 停止旧代并开始新代。
    pub fn new(capture: Arc<Mutex<VideoCapture>>, seed_store: Arc<Mutex<SeedStore>>) -> Self {
        let hub = capture.lock().expect("采集会话初始化锁已损坏").hub();
        Self {
            capture,
            hub,
            source: PreviewSource::Standalone {
                seed_store,
                draft_stamps: Arc::default(),
            },
            in_flight: Arc::default(),
        }
    }

    /// 复用网关的采集会话、定格池和草稿池，构造时不打开设备或创建视频订阅。
    pub fn from_gateway(gateway: Arc<CoreGateway>) -> Self {
        Self {
            capture: gateway.video_capture(),
            hub: gateway.frame_hub(),
            source: PreviewSource::Gateway(gateway),
            in_flight: Arc::default(),
        }
    }

    /// 创建未连接的会话。定格容量 8 张，预览限速 30 FPS，JPEG 质量 80。
    /// 无法启动预览线程时返回 `VideoError`，无读者时线程休眠。
    pub fn empty(seed_store: Arc<Mutex<SeedStore>>) -> Result<Self, VideoError> {
        let capture = VideoCapture::new(NonZeroUsize::new(8).unwrap(), 30, DEFAULT_JPEG_QUALITY)?;
        Ok(Self::new(Arc::new(Mutex::new(capture)), seed_store))
    }

    /// 返回共享采集会话。独立模式由宿主持锁启停，网关模式由网关负责设备切换。
    pub fn capture(&self) -> &Arc<Mutex<VideoCapture>> {
        &self.capture
    }

    /// 创建显式预览读者。读者可定格自己收到的 JPEG 对应的原帧，析构时撤销订阅。
    /// 采集会话锁已损坏时返回 `VideoError::Backend`。
    pub fn preview_reader(&self) -> Result<PreviewSubscription, VideoError> {
        let capture = self
            .capture
            .lock()
            .map_err(|_| VideoError::Backend("采集会话状态不可用".into()))?;
        Ok(capture.subscribe_preview())
    }

    /// 将刚通过 `SeedStore::capture_template` 生成的 PNG 绑定到经宿主验证的原始帧。
    /// `draft.source_id` 使用帧的十进制代数。草稿的帧号为 `frame_id`，响应头为 `frame_seq`。
    /// 适用于独立模式，应在释放配置库锁后调用。网关模式、旧代、已移除草稿或标识不匹配返回 `FrameExpired`。
    pub fn bind_draft(&self, draft: &TemplateDraft, frame: &RawFrame) -> Result<(), VideoError> {
        let PreviewSource::Standalone {
            seed_store,
            draft_stamps,
        } = &self.source
        else {
            return Err(VideoError::FrameExpired);
        };
        let id = decimal_id(&draft.draft_id).ok_or(VideoError::FrameExpired)?;
        let generation = frame.video_generation;
        if draft.frame_id != frame.frame_id || decimal_id(&draft.source_id) != Some(generation) {
            return Err(VideoError::FrameExpired);
        }
        let store = seed_store
            .lock()
            .map_err(|_| VideoError::Backend("草稿池状态不可用".into()))?;
        let mut stamps = draft_stamps
            .lock()
            .map_err(|_| VideoError::Backend("草稿元数据状态不可用".into()))?;
        if store.drafts().png(&draft.draft_id).is_none() || !self.is_current(generation) {
            return Err(VideoError::FrameExpired);
        }
        stamps.retain(|(old_id, stamp)| *old_id != id && stamp.generation == generation);
        if stamps.len() == MAX_DRAFTS {
            stamps.pop_front();
        }
        stamps.push_back((
            id,
            FrameStamp {
                generation,
                id: frame.frame_id,
                seq: frame.frame_seq,
            },
        ));
        Ok(())
    }

    /// 在工作线程处理只读请求。`live` 最多等待 2.5 秒取得 JPEG；同代同帧的 `after` 请求立即返回 204。
    /// 旧代、失效定格或草稿返回 `409 FRAME_EXPIRED`，暂时无实时帧返回 `503 NO_FRAMES`。
    /// 所有响应均禁用缓存。视频帧和独立模式的草稿带十进制帧序号和连接代数，网关草稿返回 PNG。
    pub fn respond<T>(&self, request: &Request<T>) -> Response<Vec<u8>> {
        self.respond_for(super::windows::MAIN, request)
    }

    /// 使用协议上下文的窗口标签处理一次请求。旧编辑会话和重复请求号返回 409。
    pub fn respond_for<T>(&self, window: &str, request: &Request<T>) -> Response<Vec<u8>> {
        let response = self
            .read(window, request)
            .unwrap_or_else(|error| error.response());
        with_origin(request, response)
    }

    fn read<T>(
        &self,
        window: &str,
        request: &Request<T>,
    ) -> Result<Response<Vec<u8>>, ProtocolError> {
        if request.method() != Method::GET {
            return Err(ProtocolError::Method);
        }
        match Route::parse(request.uri())? {
            Route::Live(generation, after, edit, max_edge) => {
                self.live(window, generation, after, edit, max_edge)
            }
            Route::Frame(key) => {
                self.require_current(key.video_generation)?;
                let frame = match &self.source {
                    // 界面收到的 frame 事件可能已落后于最新帧，按网关公布的帧键读取。
                    PreviewSource::Gateway(gateway) => gateway
                        .preview_frame(key)
                        .map_err(|_| ProtocolError::Expired)?,
                    PreviewSource::Standalone { .. } => self
                        .hub
                        .latest(key.video_generation)
                        .ok()
                        .filter(|frame| frame.key() == key)
                        .map_or_else(|| self.hub.get(key), Ok)
                        .map_err(|_| ProtocolError::Expired)?,
                };
                let bytes = pixel::encode_jpeg(&rgba(&frame)?, DEFAULT_JPEG_QUALITY)
                    .map_err(|_| ProtocolError::Encode)?;
                self.frame_response(&frame, "image/jpeg", bytes)
            }
            Route::Pinned(key) => {
                self.require_current(key.video_generation)?;
                let frame = self.hub.get(key).map_err(|_| ProtocolError::Expired)?;
                let bytes = pixel::encode_png(&rgba(&frame)?).map_err(|_| ProtocolError::Encode)?;
                self.frame_response(&frame, "image/png", bytes)
            }
            Route::Draft(id, name) => self.draft(id, name),
        }
    }

    fn draft(&self, id: u64, name: &str) -> Result<Response<Vec<u8>>, ProtocolError> {
        match &self.source {
            PreviewSource::Gateway(gateway) => {
                // 网关编辑会话控制草稿有效期，草稿接口仅返回 PNG 字节。
                let bytes = gateway
                    .template_drafts()
                    .png(name)
                    .ok_or(ProtocolError::Expired)?;
                Ok(image_response("image/png", None, bytes.to_vec()))
            }
            PreviewSource::Standalone {
                seed_store,
                draft_stamps,
            } => {
                let store = seed_store.lock().map_err(|_| ProtocolError::Internal)?;
                let stamp = draft_stamps
                    .lock()
                    .map_err(|_| ProtocolError::Internal)?
                    .iter()
                    .find_map(|(draft, stamp)| (*draft == id).then_some(*stamp))
                    .ok_or(ProtocolError::Expired)?;
                self.require_current(stamp.generation)?;
                let bytes = store
                    .drafts()
                    .png(name)
                    .ok_or(ProtocolError::Expired)?
                    .to_vec();
                self.require_current(stamp.generation)?;
                Ok(image_response("image/png", Some(stamp), bytes))
            }
        }
    }

    fn live(
        &self,
        window: &str,
        generation: u64,
        after: Option<u64>,
        edit: Option<EditRequest>,
        max_edge: u32,
    ) -> Result<Response<Vec<u8>>, ProtocolError> {
        // SPEC-27：监看请求可能在切入编辑后才到达，只有匹配会话的新请求可以裁剪清单。
        let editor = match (&self.source, &edit) {
            (PreviewSource::Gateway(gateway), Some(edit)) => {
                gateway
                    .confirm_frame_edit(window, generation, edit.session, edit.request, &edit.keep)
                    .map_err(|_| ProtocolError::Expired)?;
                Some((gateway, edit))
            }
            (_, Some(_)) => return Err(ProtocolError::Expired),
            (_, None) => None,
        };
        let (subscription, min_seq) = {
            // 与启停使用同一短锁，旧代请求不能唤醒新代的编码器。
            let capture = self.capture.lock().map_err(|_| ProtocolError::Internal)?;
            self.require_live(generation)?;
            let meta = self
                .hub
                .latest_meta(generation)
                .map_err(|_| ProtocolError::Expired)?;
            if after == Some(meta.frame_seq) {
                return Ok(Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Vec::new())
                    .expect("固定响应头"));
            }
            #[cfg(test)]
            LIVE_SUBSCRIPTIONS.set(LIVE_SUBSCRIPTIONS.get() + 1);
            (
                capture.subscribe_preview_with_max_edge(max_edge),
                meta.frame_seq,
            )
        };
        // 其他窗口可能已取得同帧，也可能正在编码。请求只等待一份共享结果。
        #[cfg(test)]
        if let Some(gate) = WAIT_GATE.take() {
            gate.wait();
            gate.wait();
        }
        let ready = subscription
            .wait_at_least(min_seq, LIVE_WAIT)
            .map_err(|_| ProtocolError::Expired)?;
        // 等待期间源仍可能断开或进入无帧状态，即使超时也应返回对应的故障。
        self.require_live(generation)?;
        let frame = ready.ok_or(ProtocolError::NoFrames)?;
        // 仅编辑会话需要保留全分辨率原图，纯预览路径不触发 MJPG 全尺寸解码。
        if let Some((gateway, edit)) = editor {
            let raw = subscription
                .raw_frame(&frame)
                .map_err(|_| ProtocolError::Expired)?;
            drop(subscription);
            gateway
                .retain_live_frame(window, edit.session, edit.request, raw)
                .map_err(|_| ProtocolError::Expired)?;
        } else {
            drop(subscription);
        }
        #[cfg(test)]
        LIVE_COPY_BYTES.set(LIVE_COPY_BYTES.get() + frame.bytes.len());
        let mut response = self.stamped_frame_response(
            FrameStamp {
                generation: frame.key.video_generation,
                id: frame.key.frame_id,
                seq: frame.frame_seq,
            },
            "image/jpeg",
            frame.bytes.to_vec(),
        )?;
        // SPEC-15/27：WGC 同代可变尺寸，坐标必须取自对应原图，JPEG 和设备通知都可能与之不同。
        response
            .headers_mut()
            .insert("x-source-width", frame.source_width.into());
        response
            .headers_mut()
            .insert("x-source-height", frame.source_height.into());
        Ok(response)
    }

    fn require_live(&self, generation: u64) -> Result<(), ProtocolError> {
        match self.hub.status(generation) {
            Ok(CaptureStatus::Live) => Ok(()),
            Ok(CaptureStatus::Failed(_)) | Err(_) => Err(ProtocolError::Expired),
            Ok(_) => Err(ProtocolError::NoFrames),
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        self.hub
            .status(generation)
            .is_ok_and(|status| !matches!(status, CaptureStatus::Failed(_)))
    }

    fn require_current(&self, generation: u64) -> Result<(), ProtocolError> {
        self.is_current(generation)
            .then_some(())
            .ok_or(ProtocolError::Expired)
    }

    fn frame_response(
        &self,
        frame: &RawFrame,
        mime: &'static str,
        bytes: Vec<u8>,
    ) -> Result<Response<Vec<u8>>, ProtocolError> {
        self.stamped_frame_response(
            FrameStamp {
                generation: frame.video_generation,
                id: frame.frame_id,
                seq: frame.frame_seq,
            },
            mime,
            bytes,
        )
    }

    fn stamped_frame_response(
        &self,
        stamp: FrameStamp,
        mime: &'static str,
        bytes: Vec<u8>,
    ) -> Result<Response<Vec<u8>>, ProtocolError> {
        // 编码期间允许切换源。若代数已改变，丢弃编码结果并提示前端重新取帧。
        self.require_current(stamp.generation)?;
        Ok(image_response(mime, Some(stamp), bytes))
    }
}

/// 登记异步协议。在 Tauri `setup` 中通过 `app.manage` 注入 `ProtocolState`。
/// 等待和编码由工作线程完成，最多同时接受 4 个请求。超限返回 `503 PREVIEW_BUSY`。
#[must_use]
pub fn register_managed<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.register_asynchronous_uri_scheme_protocol(SCHEME, |ctx, request, responder| {
        let Some(state) = ctx.app_handle().try_state::<ProtocolState>() else {
            responder.respond(with_origin(&request, ProtocolError::Internal.response()));
            return;
        };
        let slots = &state.in_flight;
        if slots
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_IN_FLIGHT).then_some(count + 1)
            })
            .is_err()
        {
            responder.respond(with_origin(&request, ProtocolError::Busy.response()));
            return;
        }
        let slot = RequestSlot(slots.clone());
        let state = state.inner().clone();
        let window = ctx.webview_label().to_owned();
        tauri::async_runtime::spawn_blocking(move || {
            let _slot = slot;
            responder.respond(state.respond_for(&window, &request));
        });
    })
}

fn with_origin<T>(request: &Request<T>, mut response: Response<Vec<u8>>) -> Response<Vec<u8>> {
    // 只授权桌面主应用的来源读取跨源响应和帧头。普通 img 加载不要求 Origin。
    let headers = response.headers_mut();
    headers.insert(header::VARY, header::HeaderValue::from_static("Origin"));
    if let Some(origin) = request.headers().get(header::ORIGIN)
        && matches!(
            origin.as_bytes(),
            b"http://tauri.localhost" | b"https://tauri.localhost" | b"tauri://localhost"
        )
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            header::HeaderValue::from_static(
                "X-Frame-Key, X-Frame-Seq, X-Stream-Gen, X-Source-Width, X-Source-Height",
            ),
        );
    }
    response
}

struct RequestSlot(Arc<AtomicUsize>);

impl Drop for RequestSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct EditRequest {
    session: u64,
    request: u64,
    keep: Vec<u64>,
}

enum Route<'a> {
    Live(u64, Option<u64>, Option<EditRequest>, u32),
    Frame(FrameKey),
    Pinned(FrameKey),
    Draft(u64, &'a str),
}

impl<'a> Route<'a> {
    fn parse(uri: &'a Uri) -> Result<Self, ProtocolError> {
        let authority = uri.authority().ok_or(ProtocolError::Route)?.as_str();
        let mut parts = uri
            .path()
            .strip_prefix('/')
            .ok_or(ProtocolError::Route)?
            .split('/');
        let route = match uri.scheme_str().ok_or(ProtocolError::Route)? {
            "http" | "https" if authority.eq_ignore_ascii_case(WINDOWS_AUTHORITY) => {
                parts.next().ok_or(ProtocolError::Route)?
            }
            SCHEME if authority.eq_ignore_ascii_case("localhost") => {
                parts.next().ok_or(ProtocolError::Route)?
            }
            SCHEME if matches!(authority, "live" | "frame" | "pinned" | "draft") => authority,
            _ => return Err(ProtocolError::Route),
        };
        let name = parts.next().ok_or(ProtocolError::Route)?;
        let parsed = match route {
            "live" => {
                let generation = decimal_id(name).ok_or(ProtocolError::Route)?;
                if parts.next().is_some() {
                    return Err(ProtocolError::Route);
                }
                let mut after = None;
                let mut session = None;
                let mut request = None;
                let mut keep = None;
                let mut max_edge = None;
                // 保留已有的缓存破坏参数等未知查询项。游标只接受单个十进制 u64，maxEdge 只接受约定档位。
                for pair in uri.query().unwrap_or_default().split('&') {
                    let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                    match key {
                        "after" if after.is_none() && value.bytes().all(|b| b.is_ascii_digit()) => {
                            after = Some(value.parse().map_err(|_| ProtocolError::Route)?);
                        }
                        "sessionId" if session.is_none() => {
                            session = Some(decimal_id(value).ok_or(ProtocolError::Route)?);
                        }
                        "requestId" if request.is_none() => {
                            request = Some(decimal_id(value).ok_or(ProtocolError::Route)?);
                        }
                        "keep" if keep.is_none() => {
                            keep = Some(if value.is_empty() {
                                Vec::new()
                            } else {
                                value
                                    .split(',')
                                    .map(decimal_id)
                                    .collect::<Option<Vec<_>>>()
                                    .ok_or(ProtocolError::Route)?
                            });
                        }
                        "maxEdge" if max_edge.is_none() => {
                            let parsed = decimal_id(value)
                                .and_then(|n| u32::try_from(n).ok())
                                .and_then(parse_preview_max_edge)
                                .ok_or(ProtocolError::InvalidParam)?;
                            max_edge = Some(parsed);
                        }
                        "maxEdge" => return Err(ProtocolError::InvalidParam),
                        "after" | "sessionId" | "requestId" | "keep" => {
                            return Err(ProtocolError::Route);
                        }
                        _ => {}
                    }
                }
                let edit = match (session, request, keep) {
                    (None, None, None) => None,
                    (Some(session), Some(request), Some(keep)) => Some(EditRequest {
                        session,
                        request,
                        keep,
                    }),
                    _ => return Err(ProtocolError::Route),
                };
                return Ok(Self::Live(
                    generation,
                    after,
                    edit,
                    max_edge.unwrap_or(DEFAULT_PREVIEW_MAX_EDGE),
                ));
            }
            "draft" => Self::Draft(decimal_id(name).ok_or(ProtocolError::Route)?, name),
            "frame" | "pinned" => {
                let key = FrameKey {
                    video_generation: decimal_id(name).ok_or(ProtocolError::Route)?,
                    frame_id: decimal_id(parts.next().ok_or(ProtocolError::Route)?)
                        .ok_or(ProtocolError::Route)?,
                };
                if route == "frame" {
                    Self::Frame(key)
                } else {
                    Self::Pinned(key)
                }
            }
            _ => return Err(ProtocolError::Route),
        };
        parts
            .next()
            .is_none()
            .then_some(parsed)
            .ok_or(ProtocolError::Route)
    }
}

pub(crate) fn decimal_id(value: &str) -> Option<u64> {
    if value.starts_with('0') || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn rgba(frame: &RawFrame) -> Result<RgbaImage, ProtocolError> {
    let format = match frame.pixel_format {
        PixelFormat::Bgra8 => pixel::PixelFormat::Bgra8,
        PixelFormat::Rgba8 => pixel::PixelFormat::Rgba8,
        PixelFormat::Gray8 => pixel::PixelFormat::Gray8,
        PixelFormat::Yuy2 => pixel::PixelFormat::Yuy2,
        PixelFormat::Nv12 => pixel::PixelFormat::Nv12,
    };
    let plane = |index| {
        frame
            .planes
            .get(index)
            .map(|p: &video_hub::PlaneLayout| Plane {
                offset: p.offset,
                stride: p.stride,
            })
    };
    ImageView::new(
        &frame.bytes,
        frame.width,
        frame.height,
        format,
        plane(0).ok_or(ProtocolError::Encode)?,
        plane(1),
    )
    .and_then(|view| view.crop_rgba(pixel::Rect::full(frame.width, frame.height)))
    .map_err(|_| ProtocolError::Encode)
}

#[derive(Clone, Copy)]
enum ProtocolError {
    Method,
    InvalidParam,
    Route,
    Expired,
    NoFrames,
    Busy,
    Encode,
    Internal,
}

impl ProtocolError {
    fn response(self) -> Response<Vec<u8>> {
        let (status, code) = match self {
            Self::Method => (StatusCode::METHOD_NOT_ALLOWED, "METHOD_NOT_ALLOWED"),
            Self::InvalidParam => (StatusCode::BAD_REQUEST, "INVALID_PREVIEW_PARAM"),
            Self::Route => (StatusCode::NOT_FOUND, "UNKNOWN_PREVIEW_ROUTE"),
            Self::Expired => (StatusCode::CONFLICT, "FRAME_EXPIRED"),
            Self::NoFrames => (StatusCode::SERVICE_UNAVAILABLE, "NO_FRAMES"),
            Self::Busy => (StatusCode::SERVICE_UNAVAILABLE, "PREVIEW_BUSY"),
            Self::Encode => (StatusCode::INTERNAL_SERVER_ERROR, "PREVIEW_ENCODE_FAILED"),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "PREVIEW_UNAVAILABLE"),
        };
        let mut builder = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store");
        if matches!(self, Self::Method) {
            builder = builder.header(header::ALLOW, "GET");
        }
        builder.body(code.as_bytes().to_vec()).expect("固定响应头")
    }
}

fn image_response(
    mime: &'static str,
    stamp: Option<FrameStamp>,
    bytes: Vec<u8>,
) -> Response<Vec<u8>> {
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(stamp) = stamp {
        response = response
            .header("x-frame-key", stamp.id.to_string())
            .header("x-frame-seq", stamp.seq.to_string())
            .header("x-stream-gen", stamp.generation.to_string());
    }
    response.body(bytes).expect("固定响应头与十进制序号")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_core_gateway::{GatewayOptions, PREVIEW_ORIGIN};
    use serde_json::json;
    use std::time::Instant;
    use video_hub::PlaneLayout;

    fn publish(hub: &LatestFrameHub, frame_id: u64, frame_seq: u64) -> Arc<RawFrame> {
        let frame = Arc::new(RawFrame {
            source_id: "test-video".into(),
            video_generation: hub.generation(),
            frame_id,
            frame_seq,
            captured_at_ms: 0,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Bgra8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 8,
            }],
            bytes: Arc::new(vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
            ]),
        });
        hub.publish(frame.clone()).unwrap();
        frame
    }

    fn get(state: &ProtocolState, url: &str) -> Response<Vec<u8>> {
        state.respond(&Request::get(url).body(()).unwrap())
    }

    fn assert_frame(response: &Response<Vec<u8>>, mime: &str, frame: &RawFrame) {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()["x-frame-key"],
            frame.frame_id.to_string()
        );
        assert_eq!(
            response.headers()["x-frame-seq"],
            frame.frame_seq.to_string()
        );
        assert_eq!(
            response.headers()["x-stream-gen"],
            frame.video_generation.to_string()
        );
    }

    fn assert_expired(response: Response<Vec<u8>>) {
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response.body(), b"FRAME_EXPIRED");
    }

    fn live_gateway(dir: &tempfile::TempDir) -> Arc<CoreGateway> {
        let mut options = GatewayOptions::new(dir.path(), dir.path());
        options.live_preview = true;
        Arc::new(CoreGateway::new(options).unwrap())
    }

    // 在取到订阅、释放采集锁后推进另一个窗口或 IPC，精确控制请求恢复的先后。
    fn while_waiting(
        state: &ProtocolState,
        label: &str,
        url: &str,
        run: impl FnOnce(),
    ) -> Response<Vec<u8>> {
        let gate = Arc::new(std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                WAIT_GATE.set(Some(gate.clone()));
                state.respond_for(label, &Request::get(url).body(()).unwrap())
            });
            gate.wait();
            // 断言失败时也让等待的请求退出，再向测试线程传播原始失败。
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            gate.wait();
            if let Err(error) = result {
                std::panic::resume_unwind(error);
            }
            waiting.join().unwrap()
        })
    }

    #[test]
    fn late_monitors_and_replaced_edits_cannot_change_the_current_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = live_gateway(&dir);
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let generation = hub.generation();
        let url = format!("{PREVIEW_ORIGIN}/live/{generation}");
        let target = publish(&hub, 1, 1);
        let mut session = 0;
        let main = while_waiting(&state, "main", &url, || {
            session = gateway.begin_frame_edit("main", generation).unwrap();
            let preview = while_waiting(&state, "preview", &url, || {
                let edit = get(
                    &state,
                    &format!("{url}?sessionId={session}&requestId=1&keep="),
                );
                assert_frame(&edit, "image/jpeg", &target);
            });
            assert_frame(&preview, "image/jpeg", &target);
        });
        assert_frame(&main, "image/jpeg", &target);
        publish(&hub, 2, 2);
        assert!(Arc::ptr_eq(
            &gateway.preview_frame(target.key()).unwrap(),
            &target
        ));
        let draft = gateway
            .request(
                "labels.captureTemplate",
                json!({
                    "frameId":"1","sourceId":generation.to_string(),"rect":{"x":0,"y":0,"w":2,"h":2}
                }),
            )
            .unwrap();
        assert_eq!(draft["frameId"], target.frame_id);

        for (replace, id) in [(false, 3), (true, 5)] {
            let old_frame = publish(&hub, id, id);
            let old = gateway.begin_frame_edit("main", generation).unwrap();
            let edit = format!("{url}?sessionId={old}&requestId=1&keep=");
            let late = while_waiting(&state, "main", &edit, || {
                if replace {
                    session = gateway.begin_frame_edit("main", generation).unwrap();
                } else {
                    gateway.end_frame_edit("main", old);
                }
            });
            if replace {
                // F3：同窗新会话不清空旧会话的保留集，旧请求仍可完成并取得自己的首帧。
                assert_frame(&late, "image/jpeg", &old_frame);
                // 相同 requestId 的重复请求仍拒绝，不能把旧会话重新推进。
                assert_expired(get(&state, &edit));
            } else {
                assert_expired(late);
                assert_expired(get(&state, &edit));
            }
            publish(&hub, old_frame.frame_id + 1, old_frame.frame_seq + 1);
            if replace {
                assert_eq!(
                    gateway.preview_frame(old_frame.key()).unwrap().frame_id,
                    old_frame.frame_id
                );
            } else {
                assert_eq!(
                    gateway
                        .preview_frame(old_frame.key())
                        .unwrap_err()
                        .code
                        .as_deref(),
                    Some("FRAME_EXPIRED")
                );
            }
            if replace {
                let current = get(
                    &state,
                    &format!("{url}?sessionId={session}&requestId=1&keep="),
                );
                assert_eq!(current.status(), StatusCode::OK);
            }
        }
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn edit_queries_acknowledge_204_and_reject_duplicate_or_invalid_ids() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = live_gateway(&dir);
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let generation = hub.generation();
        let session = gateway.begin_frame_edit("main", generation).unwrap();
        let base = format!("{PREVIEW_ORIGIN}/live/{generation}?sessionId={session}");
        let first = get(&state, &format!("{base}&requestId=1&keep="));
        assert_eq!(first.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(first.body(), b"NO_FRAMES");
        let target = publish(&hub, 10, 1);
        let edit = format!("{base}&requestId=2&keep=&v=3");
        let response = state.respond(
            &Request::get(&edit)
                .header(header::ORIGIN, "http://tauri.localhost")
                .body(())
                .unwrap(),
        );
        assert_frame(&response, "image/jpeg", &target);
        assert_eq!(response.headers()["x-source-width"], "2");
        assert_eq!(response.headers()["x-source-height"], "2");
        let exposed = response.headers()[header::ACCESS_CONTROL_EXPOSE_HEADERS]
            .to_str()
            .unwrap();
        assert!(exposed.contains("X-Source-Width") && exposed.contains("X-Source-Height"));
        assert_expired(get(&state, &edit));
        for invalid in [
            "requestId=3",
            "requestId=0&keep=",
            "requestId=3&keep=10,",
            "requestId=3&keep=10&keep=",
            "requestId=3&keep=-1",
            "requestId=3&sessionId=1&keep=",
            "requestId=18446744073709551616&keep=",
            "requestId=3&keep=18446744073709551616",
        ] {
            assert_eq!(
                get(&state, &format!("{base}&{invalid}")).status(),
                StatusCode::NOT_FOUND
            );
        }
        let ack = format!("{base}&requestId=3&keep=10,{}&after=1", u64::MAX);
        assert_eq!(get(&state, &ack).status(), StatusCode::NO_CONTENT);
        publish(&hub, 11, 2);
        assert!(Arc::ptr_eq(
            &gateway.preview_frame(target.key()).unwrap(),
            &target
        ));
        let ack = format!("{base}&requestId={}&keep=&after=2", u64::MAX);
        assert_eq!(get(&state, &ack).status(), StatusCode::NO_CONTENT);
        assert_eq!(
            gateway
                .preview_frame(target.key())
                .unwrap_err()
                .code
                .as_deref(),
            Some("FRAME_EXPIRED")
        );
        assert_expired(get(&state, &ack));
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    #[ignore = "1080p 协议请求成本，独立统计新帧、另一窗口同帧和 204"]
    fn bench_live_request_cost() {
        use video_hub::{
            CaptureSource,
            synthetic::{Fault, SyntheticSource},
        };

        let dir = tempfile::tempdir().unwrap();
        let gateway = live_gateway(&dir);
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let generation = hub.generation();
        let url = format!("{PREVIEW_ORIGIN}/live/{generation}");
        let mut source =
            SyntheticSource::color_bars("bars", generation, 1920, 1080, 30, Fault::None).unwrap();
        const N: usize = 21;
        #[derive(Default)]
        struct Costs {
            time_ns: [usize; N],
            copies: [usize; N],
            subscriptions: [usize; N],
        }
        let mut samples: [Costs; 3] = Default::default();
        let mut after = None;
        // 由同一线程依次请求新帧、另一个窗口读取同帧、带相同游标查询。每张原帧只编码一次。
        for index in 0..N {
            let frame = source.next_frame(1_000).unwrap();
            hub.publish(frame.clone()).unwrap();
            let first = after.map_or_else(|| url.clone(), |seq| format!("{url}?after={seq}"));
            let same = format!("{url}?after={}", frame.frame_seq);
            let mut jpeg = None;
            for (case, path) in [&first, &url, &same].into_iter().enumerate() {
                let request = Request::get(path.as_str()).body(()).unwrap();
                let start = Instant::now();
                let response = state.respond(&request);
                let sample = &mut samples[case];
                sample.time_ns[index] = start.elapsed().as_nanos() as usize;
                sample.copies[index] = LIVE_COPY_BYTES.take();
                sample.subscriptions[index] = LIVE_SUBSCRIPTIONS.take();
                if case == 2 {
                    assert_eq!(response.status(), StatusCode::NO_CONTENT);
                    assert!(response.body().is_empty());
                } else {
                    assert_frame(&response, "image/jpeg", &frame);
                    assert!(response.body().starts_with(b"\xff\xd8\xff"));
                    if let Some(first) = &jpeg {
                        assert_eq!(first, response.body());
                    }
                    jpeg = Some(response.into_body());
                }
            }
            after = Some(frame.frame_seq);
        }
        assert_eq!(state.capture().lock().unwrap().preview_encodes(), N as u64);
        for (case, sample) in ["new", "second-window", "204"]
            .into_iter()
            .zip(&mut samples)
        {
            sample.time_ns.sort_unstable();
            sample.copies.sort_unstable();
            sample.subscriptions.sort_unstable();
            println!(
                "live {case} n={N} median/max time_ns={}/{} copied_bytes={}/{} subscriptions={}/{}",
                sample.time_ns[N / 2],
                sample.time_ns[N - 1],
                sample.copies[N / 2],
                sample.copies[N - 1],
                sample.subscriptions[N / 2],
                sample.subscriptions[N - 1]
            );
        }
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn gateway_serves_live_advertised_and_pinned_frames() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Arc::new(
            CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap(),
        );
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let generation = hub.generation();
        let live_url = format!("{PREVIEW_ORIGIN}/live/{generation}?v=3");
        let idle = get(&state, &live_url);
        assert_eq!(idle.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(idle.body(), b"NO_FRAMES");
        let events = gateway.subscribe_events();
        let advertised = publish(&hub, 4, u64::MAX - 2);
        // 等待网关公布第一帧，再发布新帧，复现窗口消费较旧事件的情况。
        let deadline = Instant::now() + Duration::from_secs(5);
        let advertised_url = loop {
            let event = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("网关未公布测试帧")
                .event;
            if event["type"] == "frame"
                && event["frame"]["frameId"].as_str().and_then(decimal_id)
                    == Some(advertised.frame_id)
            {
                break event["frame"]["url"].as_str().unwrap().to_owned();
            }
        };
        let latest = publish(&hub, u64::MAX - 81, u64::MAX - 1);
        let still = get(&state, &advertised_url);
        assert_frame(&still, "image/jpeg", &advertised);
        assert!(still.body().starts_with(&[0xff, 0xd8]));
        assert_expired(get(
            &state,
            &format!("{PREVIEW_ORIGIN}/pinned/{generation}/4"),
        ));
        let session = gateway.begin_frame_edit("main", generation).unwrap();
        let live = get(
            &state,
            &format!("{live_url}&sessionId={session}&requestId=1&keep="),
        );
        assert_frame(&live, "image/jpeg", &latest);
        assert!(live.body().starts_with(&[0xff, 0xd8]));
        let next = publish(&hub, u64::MAX - 80, u64::MAX);
        // 最新帧已前进，仍按 200 响应的十进制大帧号查到同一个原图缓冲区。
        let original = gateway
            .preview_frame(FrameKey {
                video_generation: generation,
                frame_id: decimal_id(live.headers()["x-frame-key"].to_str().unwrap()).unwrap(),
            })
            .unwrap();
        assert!(Arc::ptr_eq(&original, &latest));
        assert_eq!(original.bytes, latest.bytes);
        gateway.end_frame_edit("main", session);
        let snapshot = gateway
            .request("devices.captureSnapshot", json!({}))
            .unwrap();
        let pinned_url = snapshot["url"].as_str().unwrap();
        let pinned = get(&state, pinned_url);
        assert_frame(&pinned, "image/png", &next);
        assert!(pinned.body().starts_with(b"\x89PNG"));
        gateway
            .request("devices.releaseSnapshot", json!({}))
            .unwrap();
        assert_expired(get(&state, pinned_url));

        hub.advance_generation();
        assert_expired(get(&state, &live_url));
        assert_expired(get(&state, &advertised_url));
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn pinned_snapshot_remains_available_after_latest_advances() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Arc::new(
            CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap(),
        );
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let frame = publish(&hub, 42, 42);
        let first = gateway
            .request("devices.captureSnapshot", json!({}))
            .unwrap();
        let second = gateway
            .request("devices.captureSnapshot", json!({}))
            .unwrap();
        gateway
            .request(
                "devices.releaseSnapshot",
                json!({
                    "snapshotId": first["snapshotId"],
                    "frameId": first["frameId"],
                    "sourceId": first["sourceId"],
                }),
            )
            .unwrap();
        gateway
            .request(
                "devices.releaseSnapshot",
                json!({
                    "snapshotId": second["snapshotId"],
                    "frameId": second["frameId"],
                    "sourceId": "wrong-source",
                }),
            )
            .unwrap();
        publish(&hub, 43, 43);
        let url = format!("{PREVIEW_ORIGIN}/pinned/{}/42", hub.generation());
        assert_frame(&get(&state, &url), "image/png", &frame);
        gateway
            .request(
                "devices.releaseSnapshot",
                json!({
                    "snapshotId": second["snapshotId"],
                    "frameId": second["frameId"],
                    "sourceId": second["sourceId"],
                }),
            )
            .unwrap();
        assert_expired(get(&state, &url));
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn gateway_label_draft_uses_preview_protocol_until_saved() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Arc::new(
            CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap(),
        );
        let state = ProtocolState::from_gateway(gateway.clone());
        let frame = publish(&gateway.frame_hub(), 3, 17);
        let rect = json!({"x": 0, "y": 0, "w": 2, "h": 2});
        let draft = gateway.request("labels.captureTemplate", json!({
            "frameId": frame.frame_id, "sourceId": frame.video_generation.to_string(), "rect": rect,
        })).unwrap();
        let draft_url = draft["url"].as_str().unwrap();
        assert_eq!(get(&state, draft_url).status(), StatusCode::OK);
        let name = "搜图_1";
        let saved = gateway
            .request(
                "labels.save",
                json!({
                    "mode": "create", "templateDraftId": draft["draftId"],
                    "label": {"name": name, "method": 1, "target": rect, "range": rect},
                }),
            )
            .unwrap();
        assert!(
            saved["templateUrl"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        assert_expired(get(&state, draft_url));
        gateway
            .request("labels.delete", json!({"name": name}))
            .unwrap();
        assert_eq!(
            gateway.request("labels.list", json!({})).unwrap(),
            json!([])
        );
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn gateway_draft_obeys_editor_lifetime_and_protocol_checks() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Arc::new(
            CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap(),
        );
        let state = ProtocolState::from_gateway(gateway.clone());
        let frame = publish(&gateway.frame_hub(), 3, 17);
        let draft = gateway
            .request(
                "config.captureTemplate",
                json!({
                    "configId": "config_preview.json",
                    "frameId": frame.frame_id,
                    "sourceId": frame.video_generation.to_string(),
                    "rect": {"x": 0, "y": 0, "w": 2, "h": 2}
                }),
            )
            .unwrap();
        let id = draft["draftId"].as_str().unwrap();
        let url = draft["url"].as_str().unwrap();
        let bytes = gateway.template_drafts().png(id).unwrap();
        let draft_image = state.respond(
            &Request::get(url)
                .header(header::ORIGIN, "http://tauri.localhost")
                .body(())
                .unwrap(),
        );
        assert_eq!(draft_image.status(), StatusCode::OK);
        assert_eq!(draft_image.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(draft_image.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            draft_image.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "http://tauri.localhost"
        );
        assert_eq!(draft_image.body().as_slice(), bytes.as_ref());
        let foreign_origin = state.respond(
            &Request::get(url)
                .header(header::ORIGIN, "https://tauri.localhost.invalid")
                .body(())
                .unwrap(),
        );
        assert!(
            !foreign_origin
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
        let post = state.respond(&Request::post(url).body(()).unwrap());
        assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(post.headers()[header::ALLOW], "GET");
        let malformed = get(&state, &format!("{PREVIEW_ORIGIN}/draft/0{id}"));
        assert_eq!(malformed.status(), StatusCode::NOT_FOUND);

        gateway
            .request("config.previewRoi", json!({"clear": true}))
            .unwrap();
        assert_expired(get(&state, url));
        gateway.shutdown_drain().unwrap();
    }

    #[test]
    fn live_max_edge_validates_tiers_and_matches_default_1280_bytes() {
        use video_hub::{
            CaptureSource,
            synthetic::{Fault, SyntheticSource},
        };

        let dir = tempfile::tempdir().unwrap();
        let gateway = live_gateway(&dir);
        let state = ProtocolState::from_gateway(gateway.clone());
        let hub = gateway.frame_hub();
        let generation = hub.generation();
        let base = format!("{PREVIEW_ORIGIN}/live/{generation}");

        // 非法 maxEdge 返回 400 并沿用纯文本错误响应格式。
        for invalid in [
            "maxEdge=",
            "maxEdge",
            "maxEdge=0",
            "maxEdge=0480",
            "maxEdge=abc",
            "maxEdge=-800",
            "maxEdge=500",
            "maxEdge=720",
            "maxEdge=1080",
            "maxEdge=1281",
            "maxEdge=1920",
            "maxEdge=18446744073709551616",
            "maxEdge=800&maxEdge=1280",
            "maxEdge=800&maxEdge=800",
        ] {
            let response = get(&state, &format!("{base}?{invalid}"));
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.body(), b"INVALID_PREVIEW_PARAM");
        }

        fn jpeg_dimensions(bytes: &[u8]) -> (u32, u32) {
            assert!(bytes.starts_with(&[0xff, 0xd8]));
            let mut i = 2;
            while i + 9 < bytes.len() {
                while i < bytes.len() && bytes[i] != 0xff {
                    i += 1;
                }
                while i < bytes.len() && bytes[i] == 0xff {
                    i += 1;
                }
                let marker = bytes[i];
                i += 1;
                if matches!(marker, 0xc0 | 0xc1 | 0xc2) {
                    let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]);
                    let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
                    return (u32::from(width), u32::from(height));
                }
                let len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                i += len;
            }
            panic!("JPEG 缺少 SOF 尺寸段");
        }

        let mut source =
            SyntheticSource::color_bars("bars", generation, 1920, 1080, 30, Fault::None).unwrap();
        let f1 = source.next_frame(1_000).unwrap();
        hub.publish(f1.clone()).unwrap();

        // 缺省 maxEdge 等于 1280，且字节与显式 maxEdge=1280 完全一致。
        let default_resp = get(&state, &base);
        let explicit_1280 = get(&state, &format!("{base}?maxEdge=1280"));
        assert_frame(&default_resp, "image/jpeg", &f1);
        assert_frame(&explicit_1280, "image/jpeg", &f1);
        assert_eq!(default_resp.body(), explicit_1280.body());
        assert_eq!(default_resp.headers()["x-source-width"], "1920");
        assert_eq!(default_resp.headers()["x-source-height"], "1080");
        assert_eq!(jpeg_dimensions(default_resp.body()), (1280, 720));

        // 单独请求 maxEdge=800 时按 800×450 编码，响应头仍保留原图 1920×1080。
        let mut f2 = (*source.next_frame(1_000).unwrap()).clone();
        f2.frame_id = 2;
        f2.frame_seq = 2;
        let f2 = Arc::new(f2);
        hub.publish(f2.clone()).unwrap();
        let resp_800 = get(&state, &format!("{base}?maxEdge=800"));
        assert_frame(&resp_800, "image/jpeg", &f2);
        assert_eq!(resp_800.headers()["x-source-width"], "1920");
        assert_eq!(resp_800.headers()["x-source-height"], "1080");
        assert_eq!(jpeg_dimensions(resp_800.body()), (800, 450));
        gateway.shutdown_drain().unwrap();
    }
}
