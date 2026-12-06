//! OCR 区域配置、静帧识别和占用交互槽的双页/判闪调试。

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use arbiter::CancelToken;
use bdsp_actions::timing::{ActionContext, ClockFns, contains_dialog_keyword, frame_image};
use bdsp_config_store::{
    Rect,
    configs::{ConfigStore, OcrRegion, ResolvedOcrRegion},
};
use controller_port::{HatDir, SwitchReport};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use video_hub::{FrameHub, RawFrame};
use vision_ops::{
    ocr::{OcrConstraint, OcrError, OcrPath},
    pixel::{RgbaImage, rgb_to_hsv},
};

use crate::{CoreGateway, GatewayError, decode, seed::vision_rect};

const FIELDS: [(&str, &str, &str); 11] = [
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
    ("displayTid", "Display TID", "tid"),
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
    #[serde(default)]
    starter: bool,
    timeout_ms: Option<u64>,
}

impl CoreGateway {
    pub(crate) fn request_ocr(&self, command: &str, payload: Value) -> Result<Value, GatewayError> {
        match command {
            "ocr.regions" => self.ocr_region_list(),
            "ocr.setRegion" => {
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
        let resolved = self
            .config
            .ocr_regions(Some((frame.width, frame.height)))
            .map_err(GatewayError::from_error)?;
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
        if region.rect.w == 0 || region.rect.h == 0 {
            return Err(GatewayError::new(format!(
                "请先框选并保存 OCR 区域（{id}）。"
            )));
        }
        let engine = self
            .ocr
            .as_ref()
            .ok_or_else(|| GatewayError::coded("OCR_UNAVAILABLE", "OCR 引擎未就绪。"))?;
        let mut image = frame_image(frame)
            .map_err(GatewayError::from_error)?
            .crop_rgba(vision_rect(region.rect))
            .map_err(GatewayError::from_error)?;
        if matches!(id, "nature" | "characteristic") {
            // 笔记页用红字标示字段，将红字转为白底黑字。也允许用户框选原本就是黑字的单行内容。
            image = red_ink(image)?;
        }
        let (path, constraint) = match id {
            "displayTid" => (
                OcrPath::RecOnly,
                OcrConstraint::DigitsOnly {
                    min_len: 6,
                    max_len: 6,
                },
            ),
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
        let result = engine.recognize(&image, path, constraint, 0.5);
        // 引擎同步推理可能与取消、换代并发。结果返回前再次检查，避免把旧画面写入设置。
        self.ensure_ocr_current(frame.video_generation, token)?;
        let text = match result {
            Ok(reading) => reading.text.trim().to_owned(),
            Err(OcrError::Unreadable) => String::new(),
            Err(error) => return Err(GatewayError::from_error(error)),
        };
        if let Some(revision) = retain_revision {
            let mut state = self.ocr_state.0.lock().unwrap();
            if state.revision == revision {
                state.results.insert(
                    id.to_owned(),
                    LastResult {
                        generation: frame.video_generation,
                        rect: region.rect,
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
        for (id, _, _) in &FIELDS[..8] {
            let rect = regions.get(*id).expect("已定义的 OCR 插槽").rect;
            if rect.w == 0 || rect.h == 0 {
                return Err(GatewayError::new(format!(
                    "请先框选并保存 OCR 区域（{id}）。"
                )));
            }
        }
        if self.controller.output().baud_rate.is_none() {
            return Err(GatewayError::new("请先连接伊机控，以便翻到能力值页。"));
        }
        let mut output = Map::new();
        for (id, _, _) in &FIELDS[..2] {
            let text = self.inspect_ocr(&notes, &regions, id, Some(revision), Some(token))?;
            output.insert((*id).to_owned(), text_result(text));
        }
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
            let cancelled = || token.is_cancelled() || self.frames.generation() != generation;
            let ctx = ActionContext::new(&clock, &cancelled);
            ctx.tap_report(
                &lease,
                SwitchReport {
                    hat: HatDir::Right,
                    ..SwitchReport::NEUTRAL
                },
                100,
            )
            .map_err(GatewayError::from_error)?;
            ctx.wait_ms(250).map_err(GatewayError::from_error)?;
            let stats = self.next_ocr_frame(
                &before,
                token,
                Instant::now() + Duration::from_secs(2),
                Some(ctx.now_ms()),
            )?;
            for (id, _, _) in &FIELDS[2..8] {
                let text = self.inspect_ocr(&stats, &regions, id, Some(revision), Some(token))?;
                output.insert((*id).to_owned(), text_result(text));
            }
            Ok(json!({"results":output}))
        })();
        // 无论翻页或识别失败都释放原租约。已归中时走静默释放，避免再发一帧。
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
        let stages: [(&str, &[&str]); 2] = if request.starter {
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
        let mut measured = [0; 2];
        for (index, (id, keywords)) in stages.into_iter().enumerate() {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            if index > 0 {
                frame = self.next_ocr_frame(&frame, token, deadline, None)?;
            }
            loop {
                let text = self.inspect_ocr(&frame, &regions, id, None, Some(token))?;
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
        Ok(json!({"intervalMs":measured[1].saturating_sub(measured[0])}))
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

    fn next_ocr_frame(
        &self,
        previous: &RawFrame,
        token: &CancelToken,
        deadline: Instant,
        earliest_ms: Option<u64>,
    ) -> Result<Arc<RawFrame>, GatewayError> {
        loop {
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
            token.wait_cancelled_until(deadline.min(Instant::now() + Duration::from_millis(20)));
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
