//! 宿主的 `bdsp-preview` 二进制预览协议。
//!
//! Windows 使用 `http://bdsp-preview.localhost`，Wry 会在进入回调前还原为
//! `bdsp-preview://localhost`。`sourceId` 是十进制连接代数，换源或重连后不可复用。
//! Tauri 2 的协议响应体是一次性缓冲区，`live` 每次请求返回一张 JPEG；连续刷新使用
//! 新请求。`frame` 只返回指定帧号的 JPEG，`pinned`、`draft` 和 `label` 返回原尺寸 PNG。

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
use bdsp_core_gateway::CoreGateway;
use percent_encoding::percent_decode_str;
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
// 首次 1080p JPEG 转码在低性能设备或调试构建中可能超过 1 秒。
const LIVE_WAIT: Duration = Duration::from_millis(2500);
const LIVE_POLL: Duration = Duration::from_millis(5);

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

    /// 创建未连接的会话。定格容量 8 张，预览限速 15 FPS，JPEG 质量 80。
    /// 无法启动预览线程时返回 `VideoError`，无读者时线程休眠。
    pub fn empty(seed_store: Arc<Mutex<SeedStore>>) -> Result<Self, VideoError> {
        let capture = VideoCapture::new(NonZeroUsize::new(8).unwrap(), 15, DEFAULT_JPEG_QUALITY)?;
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

    /// 在工作线程处理只读请求。`live` 最多等待约 1.1 秒取得 JPEG。
    /// 旧代、失效定格或草稿返回 `409 FRAME_EXPIRED`，暂时无实时帧返回 `503 NO_FRAMES`。
    /// 所有响应均禁用缓存。视频帧和独立模式的草稿带十进制帧序号和连接代数，网关草稿返回 PNG。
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
            Route::Label(name) => {
                let PreviewSource::Gateway(gateway) = &self.source else {
                    return Err(ProtocolError::Route);
                };
                let name = percent_decode_str(name)
                    .decode_utf8()
                    .map_err(|_| ProtocolError::Route)?;
                let png = gateway
                    .label_preview_png(&name)
                    .map_err(|_| ProtocolError::Route)?;
                Ok(image_response("image/png", None, png))
            }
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
                if let PreviewSource::Gateway(gateway) = &self.source {
                    let raw = subscription
                        .raw_frame(&frame)
                        .map_err(|_| ProtocolError::Expired)?;
                    gateway
                        .retain_live_frame(raw)
                        .map_err(|_| ProtocolError::Expired)?;
                }
                self.require_current(generation)?;
                return Ok(image_response(
                    "image/jpeg",
                    Some(FrameStamp {
                        generation,
                        id: frame.key.frame_id,
                        seq: frame.frame_seq,
                    }),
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
            Some(FrameStamp {
                generation: frame.video_generation,
                id: frame.frame_id,
                seq: frame.frame_seq,
            }),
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
            header::HeaderValue::from_static("X-Frame-Key, X-Frame-Seq, X-Stream-Gen"),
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
    Label(&'a str),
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
            SCHEME if matches!(authority, "live" | "frame" | "pinned" | "draft" | "label") => {
                authority
            }
            _ => return None,
        };
        let name = parts.next()?;
        let parsed = match route {
            "label" if !name.is_empty() => Self::Label(name),
            "live" => Self::Live(decimal_id(name)?),
            "draft" => Self::Draft(decimal_id(name)?, name),
            "frame" | "pinned" => {
                let key = FrameKey {
                    video_generation: decimal_id(name)?,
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
            bytes: Arc::from([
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
        let live = get(&state, &live_url);
        assert_frame(&live, "image/jpeg", &latest);
        assert!(live.body().starts_with(&[0xff, 0xd8]));
        let next = publish(&hub, u64::MAX - 80, u64::MAX);
        gateway
            .request(
                "devices.pinFrame",
                json!({
                    "frameId": live.headers()["x-frame-key"].to_str().unwrap(),
                    "sourceId": generation.to_string(),
                }),
            )
            .unwrap();
        use video_hub::PinnedFrames;
        let original = gateway.pinned_frames().get(latest.key()).unwrap();
        assert!(Arc::ptr_eq(&original, &latest));
        assert_eq!(original.bytes, latest.bytes);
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
    fn gateway_label_template_serves_png_by_unicode_name() {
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
        let url = saved["templateUrl"].as_str().unwrap();
        let preview = get(&state, url);
        assert_eq!(preview.status(), StatusCode::OK);
        assert_eq!(preview.headers()[header::CONTENT_TYPE], "image/png");
        assert!(preview.body().starts_with(b"\x89PNG"));
        assert_expired(get(&state, draft_url));
        assert_eq!(
            get(&state, &format!("{PREVIEW_ORIGIN}/label/%2e%2e%2fX")).status(),
            StatusCode::NOT_FOUND
        );
        gateway
            .request("labels.delete", json!({"name": name}))
            .unwrap();
        assert_eq!(get(&state, url).status(), StatusCode::NOT_FOUND);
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
}
