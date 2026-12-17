//! Seed 配置、眼睛模板草稿和源像素预览。

use std::{
    io::Cursor,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bdsp_actions::{
    blink::{BlinkSample, EyeTemplate},
    timing::frame_image,
};
use bdsp_config_store::{
    Rect,
    seed_config::{PixelFormat, SaveMode, SeedConfig, SeedKind, SeedStore, SourceFrame},
};
use bdsp_rng::{
    SeedPair64,
    blink::{BlinkMode, is_blink_score},
};
use serde::Deserialize;
use serde_json::{Value, json};
use video_hub::RawFrame;
use vision_ops::{
    pixel::{GrayImage, Rect as VisionRect, RgbaImage, rgb_to_gray},
    template::NccTemplate,
};

use crate::{CoreGateway, GatewayError, decode, encode};

/// 采集期实时识别框推送间隔（~30 fps，与前端实时预览帧率对齐）；闭眼状态切换不受此限频延迟。
const LIVE_OVERLAY_INTERVAL: Duration = Duration::from_millis(33);

pub(crate) struct SeedState(Mutex<SeedSession>);

struct SeedSession {
    store: SeedStore,
    preview: Option<SeedPreview>,
    active: Option<(u64, SeedPreview)>,
    live_sample: Option<LiveSampleOverlay>,
    last_successful_seed: Option<Value>,
}

struct LiveSampleOverlay {
    generation: u64,
    config_id: Option<String>,
    sample: BlinkSample,
    emitted_at: Instant,
}

#[derive(Clone)]
struct SeedPreview {
    id: String,
    kind: SeedKind,
    roi: Rect,
    threshold: f64,
    template: Result<(Arc<NccTemplate>, u32, u32), String>,
}

pub(crate) struct ResolvedSeed {
    pub(crate) config: SeedConfig,
    pub(crate) template: EyeTemplate,
    pub(crate) template_size: (u32, u32),
    overlay: SeedPreview,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveRequest {
    config: SeedConfig,
    mode: SeedSaveMode,
    template_draft_id: Option<String>,
    copy_template_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum SeedSaveMode {
    Create,
    Update,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TemplateRequest {
    config_id: String,
    rect: Rect,
    frame_id: crate::devices::FrameId,
    source_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewRequest {
    config_id: String,
    roi: Rect,
    threshold: f64,
    template_draft_id: Option<String>,
}

impl SeedState {
    pub(crate) fn new(config_dir: &Path, legacy_root: Option<&Path>) -> Self {
        Self(Mutex::new(SeedSession {
            store: SeedStore::new(config_dir, legacy_root),
            preview: None,
            active: None,
            live_sample: None,
            last_successful_seed: None,
        }))
    }

    /// 读取有效的草稿 PNG，过期或清空后返回 `None`。
    pub(crate) fn draft_png(&self, id: &str) -> Option<Arc<[u8]>> {
        self.0.lock().unwrap().store.drafts().png(id).map(Arc::from)
    }
}

impl CoreGateway {
    pub(crate) fn request_seed(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "config.listSeed" => {
                let (configs, _) = self
                    .seed
                    .0
                    .lock()
                    .unwrap()
                    .store
                    .list_seed()
                    .map_err(GatewayError::from_error)?;
                encode(configs)
            }
            "config.saveSeed" => {
                // SPEC-03/15/9C：界面的具名 ROI 和补偿参数不能按位置补零。磁盘中的
                // Project_Xs view、crop 四元数组仍由 SeedStore 按原格式处理。
                crate::gateway::check_object(&payload, &[], &["mode"])?;
                crate::gateway::check_object(&payload["config"], &["roi", "advanced"], &["kind"])?;
                let request: SaveRequest = decode(payload)?;
                let mut session = self.seed.0.lock().unwrap();
                let saved = session
                    .store
                    .save_seed(
                        &request.config,
                        match request.mode {
                            SeedSaveMode::Create => SaveMode::Create,
                            SeedSaveMode::Update => SaveMode::Update,
                        },
                        request.template_draft_id.as_deref(),
                        request.copy_template_from.as_deref(),
                    )
                    .map_err(GatewayError::from_error)?;
                session.preview = None;
                drop(session);
                self.publish_current_overlay();
                encode(saved)
            }
            "config.captureTemplate" => {
                // SPEC-15：创建草稿前与保存时使用相同的源像素对象契约。
                crate::gateway::check_object(&payload, &["rect"], &[])?;
                let request: TemplateRequest = decode(payload)?;
                let frame =
                    self.lookup_frame(Some(request.frame_id.0), request.source_id.as_deref())?;
                if !(2..=512).contains(&request.rect.w) || !(2..=512).contains(&request.rect.h) {
                    return Err(GatewayError::new("眼睛模板的宽和高必须在 2–512 像素之间。"));
                }
                let rgba = crop_template_pixels(&frame, request.rect)?;
                NccTemplate::new(rgba.to_gray()).map_err(GatewayError::from_error)?;
                let pixels: Vec<u8> = rgba
                    .bytes()
                    .chunks_exact(4)
                    .flat_map(|rgb| [rgb[0], rgb[1], rgb[2]])
                    .collect();
                let source = SourceFrame {
                    frame_id: frame.frame_id,
                    source_id: &frame.source_id,
                    width: request.rect.w,
                    height: request.rect.h,
                    stride: request.rect.w as usize * 3,
                    format: PixelFormat::Rgb24,
                    pixels: &pixels,
                };
                // 视频源可为 YUV 或四通道。只转换实际选区，再还原草稿的源像素坐标。
                let local_rect = Rect {
                    x: 0,
                    y: 0,
                    ..request.rect
                };
                let mut session = self.seed.0.lock().unwrap();
                let mut draft = session
                    .store
                    .capture_template(&request.config_id, &source, local_rect)
                    .map_err(GatewayError::from_error)?;
                draft.rect = request.rect;
                draft.url = format!("{}/draft/{}", crate::PREVIEW_ORIGIN, draft.draft_id);
                encode(draft)
            }
            "config.previewRoi" => {
                let mut session = self.seed.0.lock().unwrap();
                if payload.get("clear").and_then(Value::as_bool) == Some(true) {
                    // SPEC-03/15：收起编辑卡时主窗和独立监看都要撤下旧框，但切回原槽仍需保存已截模板。
                    // 显式取消与旧版 clear 请求沿用原行为，释放本次编辑的全部模板草稿。
                    if payload.get("keepDrafts").and_then(Value::as_bool) != Some(true) {
                        session
                            .store
                            .select_config(None)
                            .map_err(GatewayError::from_error)?;
                    }
                    session.preview = None;
                } else {
                    crate::gateway::check_object(&payload, &["roi"], &[])?;
                    let request: PreviewRequest = decode(payload)?;
                    if !(0.0..=1.0).contains(&request.threshold) {
                        return Err(GatewayError::new("匹配阈值必须在 0–1 之间。"));
                    }
                    session
                        .store
                        .select_config(Some(&request.config_id))
                        .map_err(GatewayError::from_error)?;
                    let template = seed_image(
                        &session.store,
                        &request.config_id,
                        request.template_draft_id.as_deref(),
                    )
                    .and_then(|image| {
                        let (w, h) = (image.width(), image.height());
                        NccTemplate::new(image)
                            .map(|template| (Arc::new(template), w, h))
                            .map_err(GatewayError::from_error)
                    })
                    .map_err(|error| error.to_string());
                    let kind = session
                        .store
                        .get(&request.config_id)
                        .ok()
                        .flatten()
                        .map_or(SeedKind::Normal, |cfg| cfg.kind);
                    session.preview = Some(SeedPreview {
                        id: request.config_id,
                        kind,
                        roi: request.roi,
                        threshold: request.threshold,
                        template,
                    });
                }
                drop(session);
                self.publish_current_overlay();
                Ok(Value::Null)
            }
            _ => Err(GatewayError::new("未知的 Seed 配置命令。")),
        }
    }

    /// 冻结已保存的 Seed 参数和模板；试测缺少配置时返回先保存提示。
    pub(crate) fn resolve_seed(&self, id: &str, probe: bool) -> Result<ResolvedSeed, GatewayError> {
        let session = self.seed.0.lock().unwrap();
        // SPEC-15: 试测和正式流程读取同一份磁盘快照；编辑器的 ROI、模板与参数草稿只用于预览。
        let config = session
            .store
            .get(id)
            .map_err(GatewayError::from_error)?
            .ok_or_else(|| {
                if probe {
                    save_before_probe_error()
                } else {
                    GatewayError::new("找不到 Seed 配置。")
                }
            })?;
        if probe && config.needs_template_capture {
            return Err(save_before_probe_error());
        }
        let image = saved_seed_image(&config)?;
        let template_size = (image.width(), image.height());
        let matcher = NccTemplate::new(image.clone()).map_err(GatewayError::from_error)?;
        let overlay = SeedPreview {
            id: config.id.clone(),
            kind: config.kind,
            roi: config.roi,
            threshold: config.threshold,
            template: Ok((Arc::new(matcher), template_size.0, template_size.1)),
        };
        let template = EyeTemplate::new(image).map_err(GatewayError::from_error)?;
        Ok(ResolvedSeed {
            config,
            template,
            template_size,
            overlay,
        })
    }

    /// 记录一次成功的测种或配置试测，并通知已打开的工具页；来源区分入口，不属于 Seed 数据。
    pub(crate) fn record_last_successful_seed(&self, seed: SeedPair64, source: &str) {
        // SPEC-15: 手动、试测与自动入口共享一个回填槽，失败和停止均不覆盖它。
        let seed = json!({"seed0":format!("{:016X}", seed.0),"seed1":format!("{:016X}", seed.1),"source":source});
        let mut session = self.seed.0.lock().unwrap();
        session.last_successful_seed = Some(seed.clone());
        self.emit(json!({"type":"capture.lastSuccessfulSeed","lastSuccessfulSeed":seed}));
    }

    pub(crate) fn last_successful_seed(&self) -> Option<Value> {
        self.seed.0.lock().unwrap().last_successful_seed.clone()
    }

    pub(crate) fn set_capture_overlay(&self, generation: u64, seed: Option<&ResolvedSeed>) {
        let mut session = self.seed.0.lock().unwrap();
        session.active = seed.map(|seed| (generation, seed.overlay.clone()));
        if seed.is_none()
            && session
                .live_sample
                .as_ref()
                .is_some_and(|live| live.generation == generation)
        {
            session.live_sample = None;
        }
    }

    /// 将采集循环产出的实时眼睛匹配直接推送到画面覆盖层（~30 fps 限频，闭眼状态切换立即发送）。
    /// 仅当 `generation` 与当前视频代一致时生效，避免旧任务残留覆盖新视频源。
    pub(crate) fn publish_blink_sample(
        &self,
        generation: u64,
        config_id: Option<&str>,
        sample: BlinkSample,
    ) {
        if self.frames.generation() != generation {
            return;
        }
        let now = Instant::now();
        let should_emit = {
            let mut session = self.seed.0.lock().unwrap();
            let prev = session
                .live_sample
                .as_ref()
                .filter(|live| live.generation == generation);
            // SPEC-15: 闭眼切换立即推送，常规帧限频 ~30 fps，既不漏掉短促闭眼又不淹没事件通道。
            let emit = match prev {
                None => true,
                Some(live) => {
                    live.sample.blinking != sample.blinking
                        || live.sample.roi != sample.roi
                        || (live.sample.threshold - sample.threshold).abs() > f64::EPSILON
                        || now.saturating_duration_since(live.emitted_at) >= LIVE_OVERLAY_INTERVAL
                }
            };
            if emit {
                session.live_sample = Some(LiveSampleOverlay {
                    generation,
                    config_id: config_id.map(str::to_owned),
                    sample,
                    emitted_at: now,
                });
            } else if let Some(live) = session.live_sample.as_mut() {
                live.sample = sample;
            }
            emit
        };
        if should_emit {
            self.emit(blink_sample_overlay_wire(config_id, sample));
        }
    }

    /// 清除采集期实时眼睛覆盖层并立即回退到草稿预览或空覆盖层。
    pub(crate) fn clear_blink_sample(&self, generation: Option<u64>) {
        let cleared = {
            let mut session = self.seed.0.lock().unwrap();
            match &session.live_sample {
                Some(live) if generation.is_none_or(|g| live.generation == g) => {
                    session.live_sample = None;
                    true
                }
                _ => false,
            }
        };
        if cleared {
            self.publish_current_overlay();
        }
    }

    pub(crate) fn publish_current_overlay(&self) {
        let current_gen = self.frames.generation();
        let live_event = {
            let session = self.seed.0.lock().unwrap();
            session
                .live_sample
                .as_ref()
                .filter(|live| live.generation == current_gen)
                .map(|live| blink_sample_overlay_wire(live.config_id.as_deref(), live.sample))
        };
        let event = live_event.unwrap_or_else(|| {
            self.lookup_frame(None, None)
                .ok()
                .and_then(|frame| self.frame_overlay(&frame))
                .unwrap_or_else(|| json!({"type":"overlay","overlay":{}}))
        });
        self.emit(event);
    }

    /// 判断指定视频代当前是否需要计算眼睛匹配覆盖层，避免无覆盖层时提前物化待解码帧。
    pub(crate) fn overlay_wanted(&self, generation: u64) -> bool {
        let session = self.seed.0.lock().unwrap();
        if session
            .live_sample
            .as_ref()
            .is_some_and(|live| live.generation == generation)
        {
            return false;
        }
        session
            .active
            .as_ref()
            .is_some_and(|(active_gen, _)| *active_gen == generation)
            || session.preview.is_some()
    }

    /// 为指定原始帧生成眼睛匹配事件。采集期间优先由 `publish_blink_sample` 直接驱动，空闲时显示编辑草稿。
    pub(crate) fn frame_overlay(&self, frame: &RawFrame) -> Option<Value> {
        let (preview, editing) = {
            let session = self.seed.0.lock().unwrap();
            // 采集循环已直接上报逐帧 NCC 匹配结果时跳过 8 Hz 轮询重算，避免重复计算并防止旧数据覆盖。
            if session
                .live_sample
                .as_ref()
                .is_some_and(|live| live.generation == frame.video_generation)
            {
                return None;
            }
            // SPEC-15: 试测覆盖层须与实际采集一致，不能显示未保存的草稿位置或阈值。
            if let Some((_, active)) = session
                .active
                .as_ref()
                .filter(|(generation, _)| *generation == frame.video_generation)
            {
                (active.clone(), false)
            } else {
                (session.preview.as_ref()?.clone(), true)
            }
        };
        let mut overlay = json!({"matchConfigId":preview.id,"matchRoi":preview.roi,"threshold":preview.threshold,"matchPreview":editing});
        let result = preview
            .template
            .map_err(GatewayError::new)
            .and_then(|(template, w, h)| {
                let image = frame_image(frame)
                    .map_err(GatewayError::from_error)?
                    .crop_gray(vision_rect(preview.roi))
                    .map_err(GatewayError::from_error)?;
                template
                    .find(&image)
                    .map(|hit| (hit, w, h))
                    .map_err(GatewayError::from_error)
            });
        match result {
            Ok((hit, w, h)) => {
                overlay["matchScore"] = json!(hit.score.clamp(0.0, 1.0));
                overlay["blinking"] = json!(is_blink_score(
                    blink_mode_of(preview.kind),
                    hit.score,
                    preview.threshold
                ));
                // 预览框须展示模板范围，NCC 返回的是裁剪图中的左上角。
                overlay["matchAt"] = json!(Rect {
                    x: preview.roi.x + hit.x,
                    y: preview.roi.y + hit.y,
                    w,
                    h
                });
            }
            Err(error) => overlay["matchReason"] = json!(error.to_string()),
        }
        Some(json!({"type":"overlay","overlay":overlay}))
    }
}

pub(crate) fn save_before_probe_error() -> GatewayError {
    GatewayError::coded("SEED_CONFIG_SAVE_REQUIRED", "请先保存 Seed 配置后再试测。")
}

fn saved(store: &SeedStore, id: &str) -> Result<SeedConfig, GatewayError> {
    store
        .get(id)
        .map_err(GatewayError::from_error)?
        .ok_or_else(|| GatewayError::new("找不到 Seed 配置。"))
}

fn seed_image(store: &SeedStore, id: &str, draft: Option<&str>) -> Result<GrayImage, GatewayError> {
    if let Some(draft) = draft {
        return decode_template(
            store
                .drafts()
                .png(draft)
                .ok_or_else(|| GatewayError::new("模板草稿已失效，请重新截图。"))?,
        );
    }
    saved_seed_image(&saved(store, id)?)
}

fn saved_seed_image(config: &SeedConfig) -> Result<GrayImage, GatewayError> {
    let data = config
        .template_url
        .as_deref()
        .and_then(|url| url.strip_prefix("data:image/png;base64,"))
        .ok_or_else(|| GatewayError::new("请先截取并保存眼睛模板。"))?;
    let bytes = STANDARD.decode(data).map_err(GatewayError::from_error)?;
    decode_template(&bytes)
}

fn decode_template(bytes: &[u8]) -> Result<GrayImage, GatewayError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(GatewayError::from_error)?;
    let (width, height) = reader.info().size();
    if !(2..=512).contains(&width) || !(2..=512).contains(&height) {
        return Err(GatewayError::new("眼睛模板的宽和高必须在 2–512 像素之间。"));
    }
    let mut data = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| GatewayError::new("模板尺寸无效。"))?
    ];
    let info = reader
        .next_frame(&mut data)
        .map_err(GatewayError::from_error)?;
    let data = &data[..info.buffer_size()];
    let pixels = match info.color_type {
        png::ColorType::Grayscale => data.to_vec(),
        png::ColorType::GrayscaleAlpha => data.chunks_exact(2).map(|color| color[0]).collect(),
        png::ColorType::Rgb => data
            .chunks_exact(3)
            .map(|color| rgb_to_gray(color[0], color[1], color[2]))
            .collect(),
        png::ColorType::Rgba => data
            .chunks_exact(4)
            .map(|color| rgb_to_gray(color[0], color[1], color[2]))
            .collect(),
        png::ColorType::Indexed => return Err(GatewayError::new("无法解析眼睛模板的调色板。")),
    };
    GrayImage::new(width, height, pixels).map_err(GatewayError::from_error)
}

/// 只转换实际选区，保留源像素和可用的颜色通道。越界或空选区返回错误。
pub(crate) fn crop_template_pixels(
    frame: &RawFrame,
    rect: Rect,
) -> Result<RgbaImage, GatewayError> {
    frame_image(frame)
        .map_err(GatewayError::from_error)?
        .crop_rgba(vision_rect(rect))
        .map_err(GatewayError::from_error)
}

pub(crate) fn vision_rect(rect: Rect) -> VisionRect {
    VisionRect {
        x: rect.x,
        y: rect.y,
        width: rect.w,
        height: rect.h,
    }
}

fn blink_mode_of(kind: SeedKind) -> BlinkMode {
    if matches!(kind, SeedKind::Tid) {
        BlinkMode::Pokemon
    } else {
        BlinkMode::Player
    }
}

fn blink_sample_overlay_wire(config_id: Option<&str>, sample: BlinkSample) -> Value {
    let mut overlay = json!({
        "matchRoi": Rect {
            x: sample.roi.x,
            y: sample.roi.y,
            w: sample.roi.width,
            h: sample.roi.height,
        },
        "matchAt": Rect {
            x: sample.hit.x,
            y: sample.hit.y,
            w: sample.hit.width,
            h: sample.hit.height,
        },
        "matchScore": sample.score.clamp(0.0, 1.0),
        "threshold": sample.threshold,
        "blinking": sample.blinking,
        "matchPreview": false,
    });
    if let Some(id) = config_id {
        overlay["matchConfigId"] = json!(id);
    }
    json!({"type": "overlay", "overlay": overlay})
}
