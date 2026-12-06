//! 搜图标签的编辑命令、模板预览和定格帧试匹配。

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::Instant,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use bdsp_actions::timing::frame_image;
use bdsp_config_store::{Rect, seed_config::TemplateDraftPool};
use ecs_assets::{ImageLabel, LabelRect};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use table_and_logs::{LogLevel, LogMessage};
use video_hub::RawFrame;
use vision_ops::{
    image_label::{ExtendedMode, SearchMethod, match_image_label, score_text_label},
    ocr::{OcrConstraint, OcrError, OcrPath},
    pixel::{RgbaImage, decode_image, encode_png},
    template::TemplateError,
};

use crate::{
    CoreGateway, GatewayError, PREVIEW_ORIGIN, decode,
    devices::FrameId,
    encode,
    seed::{crop_template_pixels, vision_rect},
    wall_ms,
};

#[derive(Default)]
pub(crate) struct LabelState {
    files: Mutex<()>,
    drafts: Mutex<TemplateDraftPool>,
}

impl LabelState {
    // 脚本打包与改名串行，避免读取到新旧文件同时存在的中间状态。
    pub(crate) fn lock_files(&self) -> MutexGuard<'_, ()> {
        self.files.lock().unwrap()
    }

    pub(crate) fn draft_png(&self, id: &str) -> Option<Arc<[u8]>> {
        self.drafts.lock().unwrap().png(id).map(Arc::from)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabelInput {
    name: String,
    method: u16,
    range: Rect,
    target: Rect,
    text: Option<String>,
    match_degree: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameRequest {
    frame_id: FrameId,
    source_id: Option<String>,
}

#[derive(Deserialize)]
struct CaptureRequest {
    rect: Rect,
    #[serde(flatten)]
    frame: FrameRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestRequest {
    label: LabelInput,
    template_draft_id: Option<String>,
    #[serde(flatten)]
    frame: FrameRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveRequest {
    label: LabelInput,
    mode: SaveMode,
    previous_name: Option<String>,
    template_draft_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum SaveMode {
    Create,
    Update,
}

#[derive(Deserialize)]
struct NameRequest {
    name: String,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct TestResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    elapsed_ms: u64,
}

impl CoreGateway {
    pub(crate) fn request_labels(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "labels.list" => {
                let _files = self.labels.lock_files();
                let mut labels = Vec::new();
                let entries = self.script_repository().list_labels().map_err(file_error)?;
                for (filename, entry) in entries {
                    match entry.map_err(file_error).and_then(|label| {
                        let template = saved_template(&label)?;
                        label_wire(&label, template.as_ref())
                    }) {
                        Ok(label) => labels.push(label),
                        Err(error) => {
                            self.logs.publish(LogMessage::new(
                                wall_ms(),
                                LogLevel::Warn,
                                "script",
                                format!("跳过搜图标签 {filename}：{error}"),
                            ));
                        }
                    };
                }
                encode(labels)
            }
            "labels.captureTemplate" => {
                let request: CaptureRequest = decode(payload)?;
                let frame = self.label_frame(request.frame)?;
                let image = crop_template_pixels(&frame, request.rect)?;
                let png = encode_png(&image).map_err(GatewayError::from_error)?;
                let mut draft = self.labels.drafts.lock().unwrap().insert_png(
                    frame.frame_id,
                    &frame.video_generation.to_string(),
                    request.rect,
                    png,
                );
                draft.url = format!("{PREVIEW_ORIGIN}/draft/{}", draft.draft_id);
                encode(draft)
            }
            "labels.test" => {
                let request: TestRequest = decode(payload)?;
                let frame = self.label_frame(request.frame)?;
                let started = Instant::now();
                let mut result = self
                    .test_label(&request.label, request.template_draft_id.as_deref(), &frame)
                    .unwrap_or_else(|error| TestResult {
                        reason: Some(error.message),
                        ..Default::default()
                    });
                result.elapsed_ms = started.elapsed().as_millis() as u64;
                encode(result)
            }
            "labels.save" => self.save_label(decode(payload)?),
            "labels.delete" => {
                let request: NameRequest = decode(payload)?;
                validate_name(&request.name)?;
                let _files = self.labels.lock_files();
                self.script_repository()
                    .delete_label(&request.name)
                    .map_err(file_error)?;
                Ok(Value::Null)
            }
            _ => Err(Self::unknown(command)),
        }
    }

    fn label_frame(&self, request: FrameRequest) -> Result<Arc<RawFrame>, GatewayError> {
        self.lookup_frame(Some(request.frame_id.0), request.source_id.as_deref())
    }

    /// 读取当前可见标签的原尺寸 PNG。坏文件、文字标签和不存在的标签返回错误。
    pub fn label_preview_png(&self, name: &str) -> Result<Vec<u8>, GatewayError> {
        validate_name(name)?;
        let _files = self.labels.lock_files();
        let label = self
            .script_repository()
            .read_label(name)
            .map_err(file_error)?;
        let image = saved_template(&label)?
            .ok_or_else(|| GatewayError::coded("LABEL_NOT_FOUND", "该标签没有模板。"))?;
        encode_png(&image).map_err(GatewayError::from_error)
    }

    fn test_label(
        &self,
        label: &LabelInput,
        draft: Option<&str>,
        frame: &RawFrame,
    ) -> Result<TestResult, GatewayError> {
        let method = validate_geometry(label)?;
        let range = vision_rect(label.range);
        if !range.fits(frame.width, frame.height) {
            return Err(invalid("搜索范围超出当前画面。"));
        }
        if method == SearchMethod::TesserDetect {
            let expected = expected_text(label)?;
            let image = crop_template_pixels(frame, label.target)?;
            let ocr = self
                .ocr
                .as_ref()
                .ok_or_else(|| invalid("OCR 引擎未就绪。"))?;
            let (score, text) =
                match ocr.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0) {
                    Ok(reading) => {
                        let score =
                            score_text_label(expected, &reading.raw_text, reading.confidence)
                                .map_err(GatewayError::from_error)?;
                        (i32::from(score.points()), reading.raw_text)
                    }
                    Err(OcrError::Unreadable) => (0, String::new()),
                    Err(error) => return Err(GatewayError::from_error(error)),
                };
            return Ok(TestResult {
                score: Some(score),
                text: Some(text),
                ..Default::default()
            });
        }

        let template = if let Some(id) = draft {
            decode_image(&self.label_draft(id)?).map_err(GatewayError::from_error)?
        } else {
            validate_name(&label.name)?;
            let stored = {
                let _files = self.labels.lock_files();
                self.script_repository()
                    .read_label(&label.name)
                    .map_err(file_error)?
            };
            saved_template(&stored)?.ok_or_else(missing_template)?
        };
        template_fits(&template, label.range)?;
        let image = frame_image(frame).map_err(GatewayError::from_error)?;
        let hit = match_image_label(image, range, &template, method, ExtendedMode::Compatible)
            .map_err(GatewayError::from_error)?;
        let score = hit
            .ecs_value(method)
            .map_err(|_| invalid("图像标签分数超出 ECS 有符号整数范围。"))?;
        let (x, y) = hit.location;
        let at = (x >= 0 && y >= 0).then(|| Rect {
            x: label.range.x + x as u32,
            y: label.range.y + y as u32,
            w: template.width(),
            h: template.height(),
        });
        Ok(TestResult {
            score: Some(score),
            at,
            ..Default::default()
        })
    }

    fn label_draft(&self, id: &str) -> Result<Arc<[u8]>, GatewayError> {
        self.labels
            .draft_png(id)
            .ok_or_else(|| invalid("模板草稿已失效，请重新截取。"))
    }

    fn save_label(&self, request: SaveRequest) -> Result<Value, GatewayError> {
        let input = request.label;
        validate_name(&input.name)?;
        let method = validate_geometry(&input)?;
        let _files = self.labels.lock_files();
        let repo = self.script_repository();
        let previous = match request.mode {
            SaveMode::Create => None,
            SaveMode::Update => Some(request.previous_name.as_deref().unwrap_or(&input.name)),
        };
        let old = previous
            .map(|name| {
                validate_name(name)?;
                repo.read_label(name).map_err(file_error)
            })
            .transpose()?;
        let (image_base64, template) = if method == SearchMethod::TesserDetect {
            (expected_text(&input)?.to_owned(), None)
        } else if let Some(id) = &request.template_draft_id {
            let png = self.label_draft(id)?;
            let image = decode_image(&png).map_err(GatewayError::from_error)?;
            template_fits(&image, input.range)?;
            (STANDARD.encode(png), Some(image))
        } else {
            let old = old.as_ref().ok_or_else(missing_template)?;
            let image = saved_template(old)?.ok_or_else(missing_template)?;
            template_fits(&image, input.range)?;
            (old.image_base64.clone(), Some(image))
        };
        let mut extra = old.map(|label| label.extra).unwrap_or_default();
        if let Some(degree) = input.match_degree {
            extra.insert("matchDegree".into(), json!(degree));
        }
        let label = ImageLabel {
            name: input.name.clone(),
            search_method: i32::from(input.method),
            image_base64,
            range_x: input.range.x as i32,
            range_y: input.range.y as i32,
            range_width: input.range.w as i32,
            range_height: input.range.h as i32,
            target_x: input.target.x as i32,
            target_y: input.target.y as i32,
            target_width: input.target.w as i32,
            target_height: input.target.h as i32,
            extra,
        };
        let wire = label_wire(&label, template.as_ref())?;
        repo.write_label(&label, previous).map_err(file_error)?;
        if let Some(id) = request.template_draft_id {
            self.labels.drafts.lock().unwrap().remove(&id);
        }
        Ok(wire)
    }
}

fn validate_name(name: &str) -> Result<(), GatewayError> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[\p{L}\p{N}_]+\z").expect("固定标签名表达式"));
    if !NAME.is_match(name) || name.encode_utf16().count() > 40 {
        return Err(invalid(
            "标签名只能包含文字、数字和下划线，且长度须为 1–40。",
        ));
    }
    Ok(())
}

fn validate_geometry(label: &LabelInput) -> Result<SearchMethod, GatewayError> {
    let method = SearchMethod::try_from(label.method).map_err(GatewayError::from_error)?;
    for rect in [label.range, label.target] {
        if rect.w == 0
            || rect.h == 0
            || [rect.x, rect.y, rect.w, rect.h]
                .iter()
                .any(|&n| n > i32::MAX as u32)
        {
            return Err(invalid("标签矩形的坐标或尺寸无效。"));
        }
    }
    let (range, target) = (label.range, label.target);
    if target.x < range.x
        || target.y < range.y
        || target.x + target.w > range.x + range.w
        || target.y + target.h > range.y + range.h
    {
        return Err(invalid("目标区域必须位于搜索范围内。"));
    }
    Ok(method)
}

fn expected_text(label: &LabelInput) -> Result<&str, GatewayError> {
    label
        .text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid("请填写期望识别的文字。"))
}

fn saved_template(label: &ImageLabel) -> Result<Option<RgbaImage>, GatewayError> {
    if label.search_method == SearchMethod::TesserDetect as i32 {
        return Ok(None);
    }
    // EasyCon 的 Convert.FromBase64String 允许模板数据带空白。
    let encoded: String = label
        .image_base64
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    let bytes = STANDARD.decode(encoded).map_err(GatewayError::from_error)?;
    decode_image(&bytes)
        .map(Some)
        .map_err(GatewayError::from_error)
}

fn template_fits(image: &RgbaImage, range: Rect) -> Result<(), GatewayError> {
    if image.width() > range.w || image.height() > range.h {
        return Err(invalid(TemplateError::TemplateTooLarge.to_string()));
    }
    Ok(())
}

fn label_wire(label: &ImageLabel, template: Option<&RgbaImage>) -> Result<Value, GatewayError> {
    validate_name(&label.name)?;
    let rect = |r: LabelRect| -> Result<Value, GatewayError> {
        if r.x < 0 || r.y < 0 || r.width < 0 || r.height < 0 {
            return Err(invalid("标签矩形的坐标或尺寸无效。"));
        }
        Ok(json!({"x": r.x, "y": r.y, "w": r.width, "h": r.height}))
    };
    let mut wire = json!({
        "name": label.name, "method": label.search_method,
        "range": rect(label.range_rect())?, "target": rect(label.target_rect())?,
    });
    if let Some(image) = template {
        // 内容改变后刷新同名标签的浏览器图片地址。
        let mut version = DefaultHasher::new();
        label.image_base64.hash(&mut version);
        let name = utf8_percent_encode(&label.name, NON_ALPHANUMERIC);
        wire["templateUrl"] = json!(format!(
            "{PREVIEW_ORIGIN}/label/{name}?v={:x}",
            version.finish()
        ));
        wire["templateSize"] = json!({"w": image.width(), "h": image.height()});
    } else {
        wire["text"] = json!(label.image_base64);
    }
    if let Some(degree) = label
        .extra
        .get("matchDegree")
        .filter(|value| value.is_number())
    {
        wire["matchDegree"] = degree.clone();
    }
    Ok(wire)
}

fn missing_template() -> GatewayError {
    invalid("请从当前画面截取模板。")
}

fn invalid(message: impl Into<String>) -> GatewayError {
    GatewayError::coded("LABEL_INVALID", message)
}

fn file_error(error: io::Error) -> GatewayError {
    match error.kind() {
        io::ErrorKind::NotFound => GatewayError::coded("LABEL_NOT_FOUND", error.to_string()),
        io::ErrorKind::AlreadyExists => GatewayError::coded("LABEL_EXISTS", error.to_string()),
        _ => GatewayError::from_error(error),
    }
}
