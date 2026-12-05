//! 宿主的 `bdsp-preview` 二进制预览协议。
//!
//! Windows 使用 `http://bdsp-preview.localhost`，Wry 会在进入回调前还原为
//! `bdsp-preview://localhost`。`sourceId` 是十进制连接代数，换源或重连后不可复用。
//! Tauri 2 的协议响应体是一次性缓冲区，`live` 每次请求返回一张 JPEG；连续刷新使用
//! 新请求。`frame` 只返回指定帧号的 JPEG，`pinned` 和 `draft` 返回原尺寸 PNG。

use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use bdsp_config_store::seed_config::{SeedStore, TemplateDraft};
use tauri::{
    Manager,
    http::{Method, Request, Response, StatusCode, Uri, header},
};
use video_hub::{
    CaptureStatus, FrameHub, FrameKey, LatestFrameHub, PinnedFrames, PixelFormat,
    PreviewSubscription, RawFrame, VideoCapture, VideoError,
};
use vision_ops::pixel::{self, ImageView, Plane, RgbaImage};

const SCHEME: &str = "bdsp-preview";
const WINDOWS_AUTHORITY: &str = "bdsp-preview.localhost";
const DEFAULT_JPEG_QUALITY: u8 = 80;
// 与草稿池容量相同。这里只保存元数据，PNG 的生命期由配置库维护。
const MAX_DRAFTS: usize = 16;
const MAX_IN_FLIGHT: usize = 4;
const LIVE_WAIT: Duration = Duration::from_millis(1100);
const LIVE_POLL: Duration = Duration::from_millis(5);

#[derive(Clone, Copy)]
struct FrameStamp {
    generation: u64,
    seq: u64,
}

/// 同一宿主内共享的视频会话、定格池与 Seed 配置库。
#[derive(Clone)]
pub struct ProtocolState {
    capture: Arc<Mutex<VideoCapture>>,
    hub: Arc<LatestFrameHub>,
    seed_store: Arc<Mutex<SeedStore>>,
    draft_stamps: Arc<Mutex<VecDeque<(u64, FrameStamp)>>>,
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
            seed_store,
            draft_stamps: Arc::default(),
            in_flight: Arc::default(),
        }
    }

    /// 创建未连接的会话。定格容量 8 张，预览限速 15 FPS，JPEG 质量 80。
    /// 无法启动预览线程时返回 `VideoError`，无读者时线程休眠。
    pub fn empty(seed_store: Arc<Mutex<SeedStore>>) -> Result<Self, VideoError> {
        let capture = VideoCapture::new(NonZeroUsize::new(8).unwrap(), 15, DEFAULT_JPEG_QUALITY)?;
        Ok(Self::new(Arc::new(Mutex::new(capture)), seed_store))
    }

    /// 返回当前共享采集会话。宿主可持锁启停或取得帧总线，释放锁后再等待读帧。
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
    /// 应在释放配置库锁后调用。旧代、已移除草稿或标识不匹配返回 `FrameExpired`。
    pub fn bind_draft(&self, draft: &TemplateDraft, frame: &RawFrame) -> Result<(), VideoError> {
        let id = decimal_id(&draft.draft_id).ok_or(VideoError::FrameExpired)?;
        let generation = frame.video_generation;
        if draft.frame_id != frame.frame_id || decimal_id(&draft.source_id) != Some(generation) {
            return Err(VideoError::FrameExpired);
        }
        let store = self
            .seed_store
            .lock()
            .map_err(|_| VideoError::Backend("草稿池状态不可用".into()))?;
        let mut stamps = self
            .draft_stamps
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
                seq: frame.frame_seq,
            },
        ));
        Ok(())
    }

    /// 在工作线程处理只读请求。`live` 最多等待约 1.1 秒取得 JPEG。
    /// 旧代、失效定格或草稿返回 `409 FRAME_EXPIRED`，暂时无实时帧返回 `503 NO_FRAMES`。
    /// 每张成功图片带十进制帧序号、连接代数及 `Cache-Control: no-store`。
    pub fn respond<T>(&self, request: &Request<T>) -> Response<Vec<u8>> {
        let response = self.read(request).unwrap_or_else(|error| error.response());
        with_origin(request, response)
    }

    fn read<T>(&self, request: &Request<T>) -> Result<Response<Vec<u8>>, ProtocolError> {
        if request.method() != Method::GET {
            return Err(ProtocolError::Method);
        }
        match Route::parse(request.uri()).ok_or(ProtocolError::Route)? {
            Route::Live(generation) => self.live(generation),
            Route::Frame(key) => {
                self.require_current(key.video_generation)?;
                let frame = self
                    .hub
                    .latest(key.video_generation)
                    .ok()
                    .filter(|frame| frame.key() == key)
                    .map_or_else(|| self.hub.get(key), Ok)
                    .map_err(|_| ProtocolError::Expired)?;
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
            Route::Draft(id, name) => {
                let store = self
                    .seed_store
                    .lock()
                    .map_err(|_| ProtocolError::Internal)?;
                let stamp = self
                    .draft_stamps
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
                Ok(image_response("image/png", stamp, bytes))
            }
        }
    }

    fn live(&self, generation: u64) -> Result<Response<Vec<u8>>, ProtocolError> {
        let mut subscription = {
            // 与启停使用同一短锁，旧代请求不能订阅或唤醒新代的 JPEG 编码器。
            let capture = self.capture.lock().map_err(|_| ProtocolError::Internal)?;
            match self.hub.status(generation) {
                Ok(CaptureStatus::Live) => capture.subscribe_preview(),
                Ok(CaptureStatus::Failed(_)) | Err(_) => return Err(ProtocolError::Expired),
                Ok(_) => return Err(ProtocolError::NoFrames),
            }
        };
        // 请求结束便释放订阅，编码器随后停止安排工作。其他窗口可持有自己的读者。
        let started = Instant::now();
        loop {
            match self.hub.status(generation) {
                Ok(CaptureStatus::Live) => {}
                Ok(CaptureStatus::Failed(_)) | Err(_) => return Err(ProtocolError::Expired),
                Ok(_) => return Err(ProtocolError::NoFrames),
            }
            if let Some(frame) = subscription
                .try_next()
                .map_err(|_| ProtocolError::Expired)?
            {
                let bytes = frame.bytes.to_vec();
                self.require_current(generation)?;
                return Ok(image_response(
                    "image/jpeg",
                    FrameStamp {
                        generation,
                        seq: frame.frame_seq,
                    },
                    bytes,
                ));
            }
            let remaining = LIVE_WAIT.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(ProtocolError::NoFrames);
            }
            thread::sleep(LIVE_POLL.min(remaining));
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
        // 编码期间允许切换源。若代数已改变，丢弃编码结果并提示前端重新取帧。
        self.require_current(frame.video_generation)?;
        Ok(image_response(
            mime,
            FrameStamp {
                generation: frame.video_generation,
                seq: frame.frame_seq,
            },
            bytes,
        ))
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
        tauri::async_runtime::spawn_blocking(move || {
            let _slot = slot;
            responder.respond(state.respond(&request));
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
            header::HeaderValue::from_static("X-Frame-Seq, X-Stream-Gen"),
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

enum Route<'a> {
    Live(u64),
    Frame(FrameKey),
    Pinned(FrameKey),
    Draft(u64, &'a str),
}

impl<'a> Route<'a> {
    fn parse(uri: &'a Uri) -> Option<Self> {
        let authority = uri.authority()?.as_str();
        let mut parts = uri.path().strip_prefix('/')?.split('/');
        let route = match uri.scheme_str()? {
            "http" | "https" if authority.eq_ignore_ascii_case(WINDOWS_AUTHORITY) => {
                parts.next()?
            }
            SCHEME if authority.eq_ignore_ascii_case("localhost") => parts.next()?,
            SCHEME if matches!(authority, "live" | "frame" | "pinned" | "draft") => authority,
            _ => return None,
        };
        let name = parts.next()?;
        let id = decimal_id(name)?;
        let parsed = match route {
            "live" => Self::Live(id),
            "draft" => Self::Draft(id, name),
            "frame" | "pinned" => {
                let key = FrameKey {
                    video_generation: id,
                    frame_id: decimal_id(parts.next()?)?,
                };
                if route == "frame" {
                    Self::Frame(key)
                } else {
                    Self::Pinned(key)
                }
            }
            _ => return None,
        };
        parts.next().is_none().then_some(parsed)
    }
}

fn decimal_id(value: &str) -> Option<u64> {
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

fn image_response(mime: &'static str, stamp: FrameStamp, bytes: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-frame-seq", stamp.seq.to_string())
        .header("x-stream-gen", stamp.generation.to_string())
        .body(bytes)
        .expect("固定响应头与十进制序号")
}
