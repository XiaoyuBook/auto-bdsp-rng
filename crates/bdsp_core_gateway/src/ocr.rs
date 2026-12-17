//! OCR 区域配置、静帧识别和占用交互槽的双页/判闪调试。

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbiter::CancelToken;
use bdsp_actions::{
    ocr_panels::{
        NotesRegions, OcrMissCache, PanelOcr, SummaryNavigationTiming, TextInk, TextRegion,
    },
    timing::{ActionContext, ClockFns, contains_dialog_keyword, frame_image},
};
use bdsp_config_store::{
    Rect,
    configs::{ConfigStore, OcrRegion, ResolvedOcrRegion},
};
use bdsp_rng::species::{CHARACTERISTICS, NATURES};
use controller_port::{HatDir, SwitchReport};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use video_hub::{FrameHub, RawFrame, RectPx};
use vision_ops::{
    ocr::{OcrConstraint, OcrError, OcrPath},
    pixel::{RgbaImage, rgb_to_hsv},
};

use crate::{CoreGateway, GatewayError, decode, seed::vision_rect};

// SPEC-24: 旧屏幕 TID 框只可能来自磁盘，网关只向玩家开放下列插槽。
const FIELDS: [(&str, &str, &str); 10] = [
    ("nature", "性格", "pokemon"),
    ("characteristic", "个性", "pokemon"),
    ("hp", "HP", "pokemon"),
    ("atk", "攻击", "pokemon"),
    ("def", "防御", "pokemon"),
    ("spa", "特攻", "pokemon"),
    ("spd", "特防", "pokemon"),
    ("spe", "速度", "pokemon"),
    ("shinyDialog", "判闪对话", "shiny"),
    ("starterBattle", "御三家战斗按钮", "shiny"),
];

#[derive(Default)]
pub(crate) struct OcrState(Mutex<OcrSession>);

#[derive(Default)]
struct OcrSession {
    active: Option<CancelToken>,
    results: BTreeMap<String, LastResult>,
    revision: u64,
}

struct LastResult {
    generation: u64,
    rect: Rect,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameRequest {
    frame_id: Option<crate::devices::FrameId>,
    source_id: Option<String>,
}

#[derive(Deserialize)]
struct FieldRequest {
    id: String,
    #[serde(flatten)]
    frame: FrameRequest,
}

#[derive(Deserialize)]
struct SetRequest {
    id: String,
    rect: Rect,
    #[serde(flatten)]
    frame: FrameRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CalibrationRequest {
    #[serde(flatten)]
    frame: FrameRequest,
    starter: Option<bool>,
    timeout_ms: Option<u64>,
}

impl CoreGateway {
    pub(crate) fn request_ocr(&self, command: &str, payload: Value) -> Result<Value, GatewayError> {
        match command {
            "ocr.regions" => self.ocr_region_list(),
            "ocr.setRegion" => {
                // SPEC-27/9C：先确认是具名源像素矩形，错误请求不能改写其它已经校准的框。
                crate::gateway::check_object(&payload, &["rect"], &[])?;
                let request: SetRequest = decode(payload)?;
                let frame = self.ocr_frame(request.frame)?;
                self.write_region(
                    &request.id,
                    Some(OcrRegion {
                        width: frame.width,
                        height: frame.height,
                        rect: request.rect,
                    }),
                )?;
                Ok(Value::Null)
            }
            "ocr.resetRegion" => {
                let request: FieldRequest = decode(payload)?;
                self.write_region(&request.id, None)?;
                Ok(Value::Null)
            }
            "ocr.test" => {
                let request: FieldRequest = decode(payload)?;
                let _read_only = self.arbiter.interactive_tools().read_only();
                let frame = self.ocr_frame(request.frame)?;
                let (revision, regions) = self.ocr_regions_at(&frame)?;
                self.inspect_ocr(&frame, &regions, &request.id, Some(revision), None)
                    .map(text_result)
            }
            "ocr.testAll" => {
                let request: FrameRequest = decode(payload)?;
                self.with_ocr_slot(|token| self.test_ocr_summary(request, token))
            }
            "ocr.calibrateShiny" => {
                let request: CalibrationRequest = decode(payload)?;
                self.with_ocr_slot(|token| self.calibrate_ocr(request, token))
            }
            "ocr.cancel" => {
                if let Some(token) = &self.ocr_state.0.lock().unwrap().active {
                    token.cancel();
                }
                Ok(Value::Null)
            }
            _ => Err(GatewayError::new("未知的 OCR 命令。")),
        }
    }

    pub(crate) fn active_ocr(&self) -> bool {
        self.ocr_state.0.lock().unwrap().active.is_some()
    }

    fn ocr_frame(&self, request: FrameRequest) -> Result<Arc<RawFrame>, GatewayError> {
        self.lookup_frame(
            request.frame_id.map(|id| id.0),
            request.source_id.as_deref(),
        )
    }

    fn write_region(&self, id: &str, region: Option<OcrRegion>) -> Result<(), GatewayError> {
        if !FIELDS.iter().any(|(field, _, _)| *field == id) {
            return Err(GatewayError::new("未知的 OCR 区域插槽。"));
        }
        let mut state = self.ocr_state.0.lock().unwrap();
        ConfigStore::new(&self.config_dir)
            .set_ocr_region(id, region)
            .map_err(GatewayError::from_error)?;
        state.results.remove(id);
        state.revision = state.revision.wrapping_add(1);
        Ok(())
    }

    fn ocr_region_list(&self) -> Result<Value, GatewayError> {
        let frame = self.lookup_frame(None, None).ok();
        let size = frame.as_ref().map(|frame| (frame.width, frame.height));
        let state = self.ocr_state.0.lock().unwrap();
        let resolved = self
            .config
            .ocr_regions(size)
            .map_err(GatewayError::from_error)?;
        let regions = FIELDS.iter().filter_map(|(id, label, group)| {
            let region = resolved.get(*id)?;
            let mut wire = json!({"id":id,"label":label,"group":group,"rect":region.rect,"isDefault":region.is_default});
            if let Some(result) = state.results.get(*id).filter(|read| {
                read.rect == region.rect && frame.as_ref().is_some_and(|frame| read.generation == frame.video_generation)
            }) {
                wire["lastResult"] = json!(result.text);
            }
            Some(wire)
        }).collect::<Vec<_>>();
        Ok(json!(regions))
    }

    fn ocr_regions_at(
        &self,
        frame: &RawFrame,
    ) -> Result<(u64, BTreeMap<String, ResolvedOcrRegion>), GatewayError> {
        let state = self.ocr_state.0.lock().unwrap();
        let mut resolved = self
            .config
            .ocr_regions(Some((frame.width, frame.height)))
            .map_err(GatewayError::from_error)?;
        // SPEC-24: 兼容旧设置文件，但旧 TID 插槽不能再进入静帧测试。
        resolved.retain(|id, _| FIELDS.iter().any(|(field, _, _)| *field == id));
        Ok((state.revision, resolved))
    }

    fn with_ocr_slot(
        &self,
        operation: impl FnOnce(&CancelToken) -> Result<Value, GatewayError>,
    ) -> Result<Value, GatewayError> {
        let permit = self
            .arbiter
            .interactive_tools()
            .try_acquire()
            .map_err(crate::capture::interactive_admission_error)?;
        let token = permit.cancel_token();
        self.ocr_state.0.lock().unwrap().active = Some(token.clone());
        self.sync_activity();
        let result = operation(&token);
        {
            let mut state = self.ocr_state.0.lock().unwrap();
            state.active = None;
            permit.complete();
        }
        self.sync_activity();
        result
    }

    fn inspect_ocr(
        &self,
        frame: &RawFrame,
        regions: &BTreeMap<String, ResolvedOcrRegion>,
        id: &str,
        retain_revision: Option<u64>,
        token: Option<&CancelToken>,
    ) -> Result<String, GatewayError> {
        self.ensure_ocr_current(frame.video_generation, token)?;
        let region = regions
            .get(id)
            .ok_or_else(|| GatewayError::new("未知的 OCR 区域插槽。"))?;
        let engine = self
            .ocr
            .as_ref()
            .ok_or_else(|| GatewayError::coded("OCR_UNAVAILABLE", "OCR 引擎未就绪。"))?;
        let (rect, image, path, constraint) = self.prepare_ocr_image(frame, region, id)?;
        let result =
            self.inspect_ocr_image(frame, engine.as_ref(), image, path, constraint, token)?;
        self.store_ocr_result(frame, id, rect, retain_revision, result)
    }

    fn inspect_ocr_cached(
        &self,
        frame: &RawFrame,
        regions: &BTreeMap<String, ResolvedOcrRegion>,
        id: &str,
        token: Option<&CancelToken>,
        cache: &mut OcrMissCache,
        stage: &str,
    ) -> Result<String, GatewayError> {
        self.ensure_ocr_current(frame.video_generation, token)?;
        let region = regions
            .get(id)
            .ok_or_else(|| GatewayError::new("未知的 OCR 区域插槽。"))?;
        let engine = self
            .ocr
            .as_ref()
            .ok_or_else(|| GatewayError::coded("OCR_UNAVAILABLE", "OCR 引擎未就绪。"))?;
        let (rect, image, path, constraint) = self.prepare_ocr_image(frame, region, id)?;
        if cache.should_skip(
            frame.video_generation,
            &frame.source_id,
            stage,
            rect,
            &image,
        ) {
            return Ok(String::new());
        }
        let result = self.inspect_ocr_image(
            frame,
            engine.as_ref(),
            image.clone(),
            path,
            constraint,
            token,
        )?;
        if result.is_empty() {
            cache.record_miss(
                frame.video_generation,
                &frame.source_id,
                stage,
                rect,
                &image,
            );
        } else {
            cache.clear();
        }
        Ok(result)
    }

    fn prepare_ocr_image(
        &self,
        frame: &RawFrame,
        region: &ResolvedOcrRegion,
        id: &str,
    ) -> Result<(RectPx, RgbaImage, OcrPath, OcrConstraint<'static>), GatewayError> {
        if region.rect.w == 0 || region.rect.h == 0 {
            return Err(GatewayError::new(format!(
                "请先框选并保存 OCR 区域（{id}）。"
            )));
        }
        let rect = RectPx {
            x: region.rect.x,
            y: region.rect.y,
            w: region.rect.w,
            h: region.rect.h,
        };
        let mut image = frame_image(frame)
            .map_err(GatewayError::from_error)?
            .crop_rgba(vision_rect(region.rect))
            .map_err(GatewayError::from_error)?;
        if matches!(id, "nature" | "characteristic") {
            // 笔记页用红字标示字段，将红字转为白底黑字。也允许用户框选原本就是黑字的单行内容。
            image = red_ink(image)?;
        }
        let (path, constraint) = match id {
            "hp" | "atk" | "def" | "spa" | "spd" | "spe" => (
                OcrPath::RecOnly,
                OcrConstraint::DigitsOnly {
                    min_len: 1,
                    max_len: 3,
                },
            ),
            "shinyDialog" | "starterBattle" => (OcrPath::DetRec, OcrConstraint::FreeText),
            _ => (OcrPath::RecOnly, OcrConstraint::FreeText),
        };
        Ok((rect, image, path, constraint))
    }

    fn inspect_ocr_image(
        &self,
        frame: &RawFrame,
        engine: &dyn vision_ops::ocr::OcrEngine,
        image: RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        token: Option<&CancelToken>,
    ) -> Result<String, GatewayError> {
        let result = engine.recognize(&image, path, constraint, 0.5);
        // 引擎同步推理可能与取消、换代并发。结果返回前再次检查，避免把旧画面写入设置。
        self.ensure_ocr_current(frame.video_generation, token)?;
        Ok(match result {
            Ok(reading) => reading.text.trim().to_owned(),
            Err(OcrError::Unreadable) => String::new(),
            Err(error) => return Err(GatewayError::from_error(error)),
        })
    }

    fn store_ocr_result(
        &self,
        frame: &RawFrame,
        id: &str,
        rect: RectPx,
        retain_revision: Option<u64>,
        text: String,
    ) -> Result<String, GatewayError> {
        if let Some(revision) = retain_revision {
            let mut state = self.ocr_state.0.lock().unwrap();
            if state.revision == revision {
                state.results.insert(
                    id.to_owned(),
                    LastResult {
                        generation: frame.video_generation,
                        rect: Rect {
                            x: rect.x,
                            y: rect.y,
                            w: rect.w,
                            h: rect.h,
                        },
                        text: text.clone(),
                    },
                );
            }
        }
        Ok(text)
    }

    fn test_ocr_summary(
        &self,
        request: FrameRequest,
        token: &CancelToken,
    ) -> Result<Value, GatewayError> {
        let notes = self.ocr_frame(request)?;
        let generation = notes.video_generation;
        let (revision, regions) = self.ocr_regions_at(&notes)?;
        // SPEC-27: 默认坐标供现场框选参考。手动测试只处理用户保存且当前画面可用的框。
        let saved_rect = |id: &str| {
            let saved = regions.get(id)?;
            let Rect { x, y, w, h } = saved.rect;
            (!saved.is_default && w > 0 && h > 0).then_some(RectPx { x, y, w, h })
        };
        let note_region = |id| {
            saved_rect(id).map(|region| TextRegion {
                region,
                ink: TextInk::Red,
            })
        };
        let requested_notes = NotesRegions {
            nature: note_region("nature"),
            characteristic: note_region("characteristic"),
            ..NotesRegions::default()
        };
        let requested_stats: [_; 6] = std::array::from_fn(|index| saved_rect(FIELDS[index + 2].0));
        let read_stats = requested_stats.iter().any(Option::is_some);
        if requested_notes.nature.is_none()
            && requested_notes.characteristic.is_none()
            && !read_stats
        {
            return Err(GatewayError::new("请先框选并保存至少 1 个 OCR 区域。"));
        }
        if read_stats && self.controller.output().baud_rate.is_none() {
            return Err(GatewayError::new("请先连接伊机控，以便翻到能力值页。"));
        }
        let engine = self
            .ocr
            .as_deref()
            .ok_or_else(|| GatewayError::coded("OCR_UNAVAILABLE", "OCR 引擎未就绪。"))?;
        let cancelled = || self.ensure_ocr_current(generation, Some(token)).is_err();
        let panel = PanelOcr::new(engine, 0.5, &cancelled).map_err(GatewayError::from_error)?;
        let panel_error = |error| {
            self.ensure_ocr_current(generation, Some(token))
                .err()
                .unwrap_or_else(|| GatewayError::from_error(error))
        };
        // SPEC-27: 同自动反查复用词表、红字及全图兜底，只对已配置笔记框返回读数。
        let (nature, characteristic) = panel
            .read_notes_partial(&notes, requested_notes)
            .map_err(panel_error)?;
        let mut texts = BTreeMap::new();
        for (id, region, reading) in [
            (
                "nature",
                requested_notes.nature,
                nature.map(|n| NATURES[usize::from(n)]),
            ),
            (
                "characteristic",
                requested_notes.characteristic,
                characteristic.map(|n| CHARACTERISTICS[usize::from(n)]),
            ),
        ] {
            if region.is_some() {
                texts.insert(id, reading.unwrap_or_default().to_owned());
            }
        }
        if read_stats {
            let stats = self.flip_to_ocr_stats(generation, token)?;
            // 同代视频可能重报分辨率，旧笔记页的区域不能用在另一种源画面上。
            if (stats.source_id.as_str(), stats.width, stats.height)
                != (notes.source_id.as_str(), notes.width, notes.height)
            {
                return Err(GatewayError::coded("VIDEO_CHANGED", "视频源已断开或切换。"));
            }
            // SPEC-27: 部分能力框也须走原框、+12%、+24% 扩框与掉位防呆。
            let values = panel
                .read_stats_partial(&stats, requested_stats)
                .map_err(panel_error)?;
            for (index, (region, value)) in requested_stats.into_iter().zip(values).enumerate() {
                if region.is_some() {
                    texts.insert(
                        FIELDS[index + 2].0,
                        value.map(|n| n.to_string()).unwrap_or_default(),
                    );
                }
            }
        }
        // 推理和翻页期间可能编辑区域或切换画面。保留结果前复查当前代与版本。
        self.ensure_ocr_current(generation, Some(token))?;
        let mut state = self.ocr_state.0.lock().unwrap();
        let mut output = Map::new();
        for (id, text) in texts {
            if state.revision == revision {
                state.results.insert(
                    id.to_owned(),
                    LastResult {
                        generation,
                        rect: regions[id].rect,
                        text: text.clone(),
                    },
                );
            }
            output.insert(id.to_owned(), text_result(text));
        }
        Ok(json!({"results":output}))
    }

    fn flip_to_ocr_stats(
        &self,
        generation: u64,
        token: &CancelToken,
    ) -> Result<Arc<RawFrame>, GatewayError> {
        self.ensure_ocr_current(generation, Some(token))?;
        self.takeover()?;
        let lease = self
            .controller
            .acquire()
            .map_err(GatewayError::from_error)?;
        let result = (|| {
            let before = self
                .frames
                .latest(generation)
                .map_err(GatewayError::from_error)?;
            let clock = ClockFns {
                now_ms: || self.clock.now_ms(),
                sleep: |duration| {
                    token.wait_cancelled_until(Instant::now() + duration);
                },
            };
            let cancelled = || self.ensure_ocr_current(generation, Some(token)).is_err();
            let ctx = ActionContext::new(&clock, &cancelled);
            let timing = SummaryNavigationTiming::spec27(2000);
            ctx.tap_report(
                &lease,
                SwitchReport {
                    hat: HatDir::Right,
                    ..SwitchReport::NEUTRAL
                },
                timing.right_hold_ms,
            )
            .map_err(GatewayError::from_error)?;
            // SPEC-27: 松开 RIGHT 后等足 2 秒，只接受动画结束后的新帧。
            let ready = ctx.now_ms().saturating_add(timing.settle_ms);
            ctx.wait_until(ready).map_err(GatewayError::from_error)?;
            self.next_ocr_frame(
                &before,
                token,
                Instant::now() + Duration::from_millis(timing.frame_timeout_ms),
                Some(ready),
            )
        })();
        // 翻页失败或被取消也释放原租约，已归中时不再发送一帧。
        if lease.release_neutral().is_err() {
            lease.release_with_deadline(Instant::now() + Duration::from_millis(500));
        }
        result
    }

    fn calibrate_ocr(
        &self,
        request: CalibrationRequest,
        token: &CancelToken,
    ) -> Result<Value, GatewayError> {
        let timeout_ms = request.timeout_ms.unwrap_or(45_000);
        if !(100..=120_000).contains(&timeout_ms) {
            return Err(GatewayError::new(
                "闪光校准的超时时间必须在 100–120000 毫秒之间。",
            ));
        }
        let mut frame = self.ocr_frame(request.frame)?;
        let (_, regions) = self.ocr_regions_at(&frame)?;
        // SPEC-26: 显式选项允许切换，否则用当前定点物种区分两种动画流程。
        let starter = match request.starter {
            Some(starter) => starter,
            None => matches!(
                self.config
                    .hunt()
                    .map_err(GatewayError::from_error)?
                    .target
                    .species,
                387 | 390 | 393
            ),
        };
        let stages: [(&str, &[&str]); 2] = if starter {
            [
                ("shinyDialog", &["去吧", "上吧"]),
                ("starterBattle", &["战斗", "戰鬥"]),
            ]
        } else {
            [
                ("shinyDialog", &["出现了", "出現了"]),
                ("shinyDialog", &["去吧", "上吧"]),
            ]
        };
        // SPEC-26：DetRec 首次构建不占用任一阶段的采样期限，预热后重新确认同代视频。
        self.warm_up_ocr(token)?;
        self.ensure_ocr_current(frame.video_generation, Some(token))?;
        let mut measured = [0; 2];
        for (index, (id, keywords)) in stages.into_iter().enumerate() {
            let mut miss_cache = OcrMissCache::default();
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            if index > 0 {
                frame = self.next_ocr_frame(&frame, token, deadline, None)?;
            }
            loop {
                let text = self.inspect_ocr_cached(
                    &frame,
                    &regions,
                    id,
                    Some(token),
                    &mut miss_cache,
                    id,
                )?;
                if Instant::now() >= deadline {
                    return Err(calibration_timeout());
                }
                if contains_dialog_keyword(&text, keywords) {
                    measured[index] = frame.captured_at_ms;
                    break;
                }
                // 用采集时间限制采样密度，并跳过旧帧，避免 OCR 完成时刻污染量测。
                let earliest = frame.captured_at_ms.saturating_add(100);
                frame = self.next_ocr_frame(&frame, token, deadline, Some(earliest))?;
            }
        }
        let interval_ms = measured[1].saturating_sub(measured[0]);
        // SPEC-26: 按实测秒数乘 1.2 并保留原精度，由玩家确认后写回对应模式。
        Ok(json!({
            "intervalMs": interval_ms,
            "suggestedThresholdSec": interval_ms as f64 / 1000.0 * 1.2,
            "mode": if starter { "starter" } else { "normal" },
        }))
    }

    fn ensure_ocr_current(
        &self,
        generation: u64,
        token: Option<&CancelToken>,
    ) -> Result<(), GatewayError> {
        if token.is_some_and(CancelToken::is_cancelled) || self.stopping() {
            return Err(GatewayError::coded("OCR_CANCELLED", "OCR 已取消。"));
        }
        if self.frames.generation() != generation {
            return Err(GatewayError::coded("VIDEO_CHANGED", "视频源已断开或切换。"));
        }
        Ok(())
    }

    fn warm_up_ocr(&self, token: &CancelToken) -> Result<(), GatewayError> {
        let engine = self
            .ocr
            .as_ref()
            .ok_or_else(|| GatewayError::coded("OCR_UNAVAILABLE", "OCR 引擎未就绪。"))?;
        let cancelled = || token.is_cancelled() || self.stopping();
        match engine.warm_up_det_rec(&cancelled) {
            Ok(()) => Ok(()),
            Err(OcrError::Cancelled) => Err(GatewayError::coded("OCR_CANCELLED", "OCR 已取消。")),
            Err(error) => Err(GatewayError::from_error(error)),
        }
    }

    fn next_ocr_frame(
        &self,
        previous: &RawFrame,
        token: &CancelToken,
        deadline: Instant,
        earliest_ms: Option<u64>,
    ) -> Result<Arc<RawFrame>, GatewayError> {
        let wake = self.frames.frame_wake().expect("实时总线提供帧通知");
        loop {
            let version = wake.version();
            self.ensure_ocr_current(previous.video_generation, Some(token))?;
            if Instant::now() >= deadline {
                return Err(calibration_timeout());
            }
            if let Ok(frame) = self.frames.latest(previous.video_generation)
                && frame.frame_seq > previous.frame_seq
                && earliest_ms.is_none_or(|limit| frame.captured_at_ms >= limit)
            {
                return Ok(frame);
            }
            // SPEC-26/27：到帧或取消即复查，采样间隔与翻页稳定门槛仍按采集时间判断。
            let budget = deadline.saturating_duration_since(Instant::now());
            wake.wait(
                version,
                budget.min(Duration::from_millis(20)),
                token.cancelled(),
            );
        }
    }
}

fn calibration_timeout() -> GatewayError {
    GatewayError::coded(
        "OCR_CALIBRATION_TIMEOUT",
        "未在限时内收到符合要求的新画面。",
    )
}

fn text_result(text: String) -> Value {
    json!({"ok":!text.is_empty(),"text":text})
}

fn red_ink(image: RgbaImage) -> Result<RgbaImage, GatewayError> {
    let mut found = false;
    let mut pixels = Vec::with_capacity(image.bytes().len());
    for pixel in image.bytes().chunks_exact(4) {
        let [h, s, v] = rgb_to_hsv(pixel[0], pixel[1], pixel[2]);
        let red = !(11..=169).contains(&h) && s >= 75 && v >= 60;
        found |= red;
        let value = if red { 0 } else { 255 };
        pixels.extend_from_slice(&[value, value, value, 255]);
    }
    if found {
        RgbaImage::new(image.width(), image.height(), pixels).map_err(GatewayError::from_error)
    } else {
        Ok(image)
    }
}
