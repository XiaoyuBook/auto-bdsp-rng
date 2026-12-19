//! EasyCon 脚本的设备适配。控制器和视频均绑定到运行开始时的代数。

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use controller_port::{
    ControllerError, ControllerLease, HatDir, NeutralReceipt, SERIAL_TIMEOUT, StickPos,
    SwitchButton, SwitchReport,
};
use ecs_runtime::{
    AdapterError, GamepadSink, ImageLabel, LabelEvaluator, ScriptInput, ScriptLocation, StickSide,
};
use video_hub::{FrameHub, RawFrame, VideoError};
use vision_ops::{
    image_label::{
        ExtendedMode, LabelDialect, SearchMethod, match_image_label_in, method_executable,
        score_text_label,
    },
    ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath},
    pixel::{ImageView, PixelError, Rect, RgbaImage, decode_image, image_has_alpha},
};

use crate::timing::frame_image;

/// 将一个脚本运行的按键和摇杆动作转换为同一租约的完整 EasyCon 报文。
/// 暂停发送中立报文并保留租约，继续由运行时按原顺序重发持续输入。
pub struct LeaseGamepadSink {
    lease: Arc<ControllerLease>,
    report: SwitchReport,
    directions: u8,
    report_confirmed: bool,
}

impl LeaseGamepadSink {
    /// 接管本次脚本运行专用的中立租约。可传入租约或其 `Arc`。
    /// 终态由本适配器释放租约。同一租约的其他持有者可协同停止，不能并行发送输入。
    pub fn new(lease: impl Into<Arc<ControllerLease>>) -> Self {
        Self {
            lease: lease.into(),
            report: SwitchReport::NEUTRAL,
            directions: 0,
            report_confirmed: true,
        }
    }
}

impl GamepadSink for LeaseGamepadSink {
    fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError> {
        let mut report = self.report.clone();
        match input {
            ScriptInput::Button { key, pressed } => {
                if let Some(bits) = ecs_runtime::direction_bits(key) {
                    // SPEC-29/30：归档 EasyCon 保存四个开关，反向同时按住只在输出时抵消。
                    // 松开其中一个后另一个仍有效，不能由报文里的中立方向反推按住状态。
                    if *pressed {
                        self.directions |= bits;
                    } else {
                        self.directions &= !bits;
                    }
                    report.hat = direction(self.directions);
                } else {
                    let button = button(key).ok_or_else(|| {
                        adapter_error("SCRIPT_INPUT", format!("未知手柄按键 {key}"))
                    })?;
                    if *pressed {
                        if !report.buttons.contains(&button) {
                            report.buttons.push(button);
                        }
                    } else {
                        report.buttons.retain(|held| *held != button);
                    }
                }
            }
            ScriptInput::Stick { side, x, y } => {
                let pos = StickPos { x: *x, y: *y };
                match side {
                    StickSide::Left => report.left_stick = pos,
                    StickSide::Right => report.right_stick = pos,
                }
            }
        }
        // 即使状态相同也发送。未确认的写入可能已到设备，终态须等待归中确认。
        self.report_confirmed = false;
        self.lease
            .send_report(report.clone())
            .map_err(controller_error)?;
        self.report = report;
        self.report_confirmed = true;
        Ok(())
    }

    fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
        self.report_confirmed = false;
        neutral_result(self.lease.neutral_keep_lease())?;
        // 运行时持有持续输入快照。清除物理状态，恢复才会依次发出原按下边沿。
        self.report = SwitchReport::NEUTRAL;
        self.directions = 0;
        self.report_confirmed = true;
        Ok(())
    }

    fn release_after_run(
        &mut self,
        attempted_input: bool,
        neutral: bool,
    ) -> Result<(), AdapterError> {
        if !attempted_input {
            // 首键门禁拒绝时没有写入，静默释放也会封存旧租约，Drop 不再补发归中。
            return self.lease.release_neutral().map_err(controller_error);
        }
        if neutral && self.report_confirmed && self.report == SwitchReport::NEUTRAL {
            match self.lease.release_neutral() {
                // 外层可能已开始停止。等待原租约的同一次归中，而不是把暂时忙误报为失败。
                Err(ControllerError::Busy) => {}
                result => return result.map_err(controller_error),
            }
        }
        neutral_result(
            self.lease
                .release_with_deadline(Instant::now() + SERIAL_TIMEOUT),
        )
    }
}

fn direction(bits: u8) -> HatDir {
    match (bits & 3, bits & 12) {
        (1, 4) => HatDir::UpLeft,
        (1, 8) => HatDir::UpRight,
        (2, 4) => HatDir::DownLeft,
        (2, 8) => HatDir::DownRight,
        (1, _) => HatDir::Up,
        (2, _) => HatDir::Down,
        (_, 4) => HatDir::Left,
        (_, 8) => HatDir::Right,
        _ => HatDir::Center,
    }
}

fn button(key: &str) -> Option<SwitchButton> {
    Some(match key {
        "A" => SwitchButton::A,
        "B" => SwitchButton::B,
        "X" => SwitchButton::X,
        "Y" => SwitchButton::Y,
        "L" => SwitchButton::L,
        "R" => SwitchButton::R,
        "ZL" => SwitchButton::Zl,
        "ZR" => SwitchButton::Zr,
        "MINUS" => SwitchButton::Minus,
        "PLUS" => SwitchButton::Plus,
        "LS" | "LCLICK" => SwitchButton::LStick,
        "RS" | "RCLICK" => SwitchButton::RStick,
        "HOME" => SwitchButton::Home,
        "CAPTURE" => SwitchButton::Capture,
        _ => return None,
    })
}

fn neutral_result(receipt: NeutralReceipt) -> Result<(), AdapterError> {
    match receipt {
        NeutralReceipt::SerialWrite { .. } | NeutralReceipt::DeviceAck { .. } => Ok(()),
        NeutralReceipt::Failed { error, .. } => Err(controller_error(error)),
    }
}

fn controller_error(error: ControllerError) -> AdapterError {
    let code = match error {
        ControllerError::ControllerLost => "CONTROLLER_LOST",
        ControllerError::LeaseExpired => "LEASE_EXPIRED",
        ControllerError::Busy => "CONTROLLER_BUSY",
        ControllerError::TimedOut => "CONTROLLER_TIMEOUT",
        ControllerError::WriteFailed(_) => "CONTROLLER_WRITE_FAILED",
    };
    adapter_error(code, error.to_string())
}

/// 标签在给定运行器版本、扩展模式与画面尺寸下能否执行（FR-23）。检查与运行时共用：
/// 方法须有算子（见 [`method_executable`]），实际读取的区域须在画面内——图像方法读搜索范围，
/// 方法 107 按目标矩形裁剪，目标还不能大于搜索范围。模板本身（Base64、透明通道、尺寸）另由调用方检查。
pub fn check_label_executable(
    label: &ImageLabel,
    dialect: LabelDialect,
    mode: ExtendedMode,
    frame_width: u32,
    frame_height: u32,
) -> Result<(), String> {
    let method = u16::try_from(label.search_method)
        .ok()
        .and_then(|method| SearchMethod::try_from(method).ok())
        .ok_or_else(|| format!("未知标签方法 {}", label.search_method))?;
    if !method_executable(method, mode, dialect) {
        return Err(format!(
            "方法 {} 在当前运行器中没有算子，只会得零分",
            label.search_method
        ));
    }
    let range = rect(
        label.range_x,
        label.range_y,
        label.range_width,
        label.range_height,
    )
    .map_err(|error| error.message)?;
    if !range.fits(frame_width, frame_height) {
        return Err(format!("搜索范围超出 {frame_width}×{frame_height} 画面"));
    }
    if method == SearchMethod::TesserDetect {
        let target = rect(
            label.target_x,
            label.target_y,
            label.target_width,
            label.target_height,
        )
        .map_err(|error| error.message)?;
        if target.width > range.width || target.height > range.height {
            return Err("OCR 目标尺寸大于搜索范围".into());
        }
        if !target.fits(frame_width, frame_height) {
            return Err(format!(
                "OCR 目标区域超出 {frame_width}×{frame_height} 画面"
            ));
        }
    }
    Ok(())
}

/// 按需从固定视频代数读取最新帧，计算 `.IL` 搜图及文字标签的脚本得分。
/// 构造和配置阶段不读取帧。实际求值时读取一次，不缓存或跨代沿用原始帧。
pub struct VisionLabelEvaluator<'a> {
    hub: &'a dyn FrameHub,
    video_generation: u64,
    labels: &'a BTreeMap<String, ImageLabel>,
    templates: BTreeMap<&'a str, RgbaImage>,
    ocr: Option<&'a dyn OcrEngine>,
    mode: ExtendedMode,
    dialect: LabelDialect,
}

impl<'a> VisionLabelEvaluator<'a> {
    /// 绑定视频总线、当前视频代数与脚本包的标签表。按原名称解析标签。
    /// 默认使用 EasyCon 兼容图像算子，文字标签需要通过 [`Self::with_ocr`] 提供引擎。
    pub fn new(
        hub: &'a dyn FrameHub,
        video_generation: u64,
        labels: &'a BTreeMap<String, ImageLabel>,
    ) -> Self {
        Self {
            hub,
            video_generation,
            labels,
            templates: BTreeMap::new(),
            ocr: None,
            mode: ExtendedMode::Compatible,
            dialect: LabelDialect::Classic,
        }
    }

    /// 配置方法 107 的 OCR 引擎。未读到文字返回零分，其他 OCR 错误由运行时在标签所在行报告。
    pub fn with_ocr(mut self, ocr: &'a dyn OcrEngine) -> Self {
        self.ocr = Some(ocr);
        self
    }

    /// 配置方法编号的运行器版本。伊机控 1.6.4a 的方法 14 要求模板文件自带透明通道，
    /// 缺少时该标签报 `LABEL_INVALID`，不会当作零分继续。
    pub fn with_dialect(mut self, dialect: LabelDialect) -> Self {
        self.dialect = dialect;
        self
    }

    /// 配置图像方法的扩展模式。随机匹配使用模式内的种子，便于相同输入重放。
    pub fn with_extended_mode(mut self, mode: ExtendedMode) -> Self {
        self.mode = mode;
        self
    }

    fn score(&mut self, name: &str) -> Result<i32, AdapterError> {
        let (name, label) = self
            .labels
            .get_key_value(name)
            .ok_or_else(|| adapter_error("LABEL_NOT_FOUND", "脚本包中没有该标签"))?;
        // 伊机控 1.6.4a 脚本（火红叶绿）：恒为零分或无法裁剪的组合直接报错，与运行前检查一致。
        // 经典编号的编辑器脚本保持原来的零分行为。
        if self.dialect == LabelDialect::EasyCon164a {
            let frame = self
                .hub
                .latest_meta(self.video_generation)
                .map_err(video_error)?;
            check_label_executable(label, self.dialect, self.mode, frame.width, frame.height)
                .map_err(|reason| adapter_error("LABEL_INVALID", reason))?;
        }
        let method = u16::try_from(label.search_method)
            .ok()
            .and_then(|method| SearchMethod::try_from(method).ok())
            .ok_or_else(|| {
                adapter_error(
                    "LABEL_INVALID",
                    format!("未知标签方法 {}", label.search_method),
                )
            })?;
        let range = rect(
            label.range_x,
            label.range_y,
            label.range_width,
            label.range_height,
        )?;
        if method == SearchMethod::TesserDetect {
            let target = rect(
                label.target_x,
                label.target_y,
                label.target_width,
                label.target_height,
            )?;
            if target.width > range.width || target.height > range.height {
                return Err(adapter_error("LABEL_INVALID", "OCR 目标尺寸大于搜索范围"));
            }
            let ocr = self
                .ocr
                .ok_or_else(|| adapter_error("LABEL_OCR_UNAVAILABLE", "未配置 OCR 引擎"))?;
            let frame = self
                .hub
                .latest(self.video_generation)
                .map_err(video_error)?;
            if !range.fits(frame.width, frame.height) {
                return Err(adapter_error(
                    "LABEL_INVALID",
                    PixelError::InvalidRegion.to_string(),
                ));
            }
            // EasyCon 方法 107 读取目标坐标，ImgBase64 字段保存待匹配原文。
            let image = frame_view(&frame)?
                .crop_rgba(target)
                .map_err(|error| adapter_error("LABEL_INVALID", error.to_string()))?;
            let reading = match ocr.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0)
            {
                Ok(reading) => reading,
                Err(OcrError::Unreadable) => return Ok(0),
                Err(error) => return Err(adapter_error("LABEL_OCR_FAILED", error.to_string())),
            };
            return score_text_label(&label.image_base64, &reading.raw_text, reading.confidence)
                .map(|score| i32::from(score.points()))
                .map_err(|error| adapter_error("LABEL_OCR_FAILED", error.to_string()));
        }

        let template = match self.templates.entry(name.as_str()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                // 兼容 Convert.FromBase64String 接受的空白，模板按标签惰性解码。
                let encoded: String = label
                    .image_base64
                    .chars()
                    .filter(|ch| !ch.is_ascii_whitespace())
                    .collect();
                let bytes = STANDARD.decode(encoded).map_err(|error| {
                    adapter_error("LABEL_INVALID", format!("模板 Base64 无效：{error}"))
                })?;
                // 1.6.4a 的方法 14 以透明通道为遮罩；没有透明通道的模板在原运行器中直接报错。
                if self.dialect == LabelDialect::EasyCon164a
                    && method == SearchMethod::Reserved14
                    && !image_has_alpha(&bytes)
                        .map_err(|error| adapter_error("LABEL_INVALID", error.to_string()))?
                {
                    return Err(adapter_error("LABEL_INVALID", "方法 14 的模板缺少透明通道"));
                }
                entry.insert(
                    decode_image(&bytes)
                        .map_err(|error| adapter_error("LABEL_INVALID", error.to_string()))?,
                )
            }
        };
        let frame = self
            .hub
            .latest(self.video_generation)
            .map_err(video_error)?;
        let score = match_image_label_in(
            frame_view(&frame)?,
            range,
            template,
            method,
            self.mode,
            self.dialect,
        )
        .map_err(|error| adapter_error("LABEL_INVALID", error.to_string()))?;
        score
            .ecs_value(method)
            .map_err(|_| adapter_error("LABEL_INVALID", "图像标签分数超出 ECS 有符号整数范围"))
    }
}

impl LabelEvaluator for VisionLabelEvaluator<'_> {
    fn evaluate(&mut self, label: &str, _location: &ScriptLocation) -> Result<i32, AdapterError> {
        self.score(label).map_err(|mut error| {
            error.message = format!("标签 {label}：{}", error.message);
            error
        })
    }
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> Result<Rect, AdapterError> {
    if x < 0 || y < 0 || width <= 0 || height <= 0 {
        return Err(adapter_error("LABEL_INVALID", "标签矩形的坐标或尺寸无效"));
    }
    Ok(Rect {
        x: x as u32,
        y: y as u32,
        width: width as u32,
        height: height as u32,
    })
}

fn frame_view(frame: &RawFrame) -> Result<ImageView<'_>, AdapterError> {
    frame_image(frame).map_err(|error| adapter_error("INVALID_FRAME", error.to_string()))
}

fn video_error(error: VideoError) -> AdapterError {
    let code = match error {
        VideoError::NoFrames => "NO_FRAMES",
        VideoError::NoFramesTimeout(_) => "NO_FRAMES_TIMEOUT",
        VideoError::FrameExpired => "FRAME_EXPIRED",
        VideoError::InvalidFrame => "INVALID_FRAME",
        _ => "LABEL_VIDEO_FAILED",
    };
    adapter_error(code, error.to_string())
}

fn adapter_error(code: &str, message: impl Into<String>) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroUsize;
    use video_hub::{LatestFrameHub, PixelFormat, PlaneLayout};

    fn label(method: i32, target_x: i32) -> ImageLabel {
        serde_json::from_value(serde_json::json!({
            "name": "x", "searchMethod": method, "ImgBase64": "",
            "RangeX": 100, "RangeY": 100, "RangeWidth": 200, "RangeHeight": 100,
            "TargetX": target_x, "TargetY": 120, "TargetWidth": 50, "TargetHeight": 20,
        }))
        .unwrap()
    }

    /// FR-23 属性：检查结论与算子是否存在一致，覆盖全部编号、两种运行器版本与两种扩展模式；
    /// 方法 107 另按目标矩形判断。
    #[test]
    fn executability_matches_the_operator_table() {
        let modes = [
            ExtendedMode::Compatible,
            ExtendedMode::Enabled { random_seed: 7 },
        ];
        for number in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 107] {
            let method = SearchMethod::try_from(number as u16).unwrap();
            for dialect in [LabelDialect::Classic, LabelDialect::EasyCon164a] {
                for mode in modes {
                    let result =
                        check_label_executable(&label(number, 120), dialect, mode, 1920, 1080);
                    assert_eq!(
                        result.is_ok(),
                        method_executable(method, mode, dialect),
                        "{number} {dialect:?} {mode:?}: {result:?}"
                    );
                }
            }
        }
        // 方法 107：目标从 1919 起越出画面；目标大于搜索范围；未知编号。
        let dialect = LabelDialect::EasyCon164a;
        let mode = ExtendedMode::Compatible;
        assert!(check_label_executable(&label(107, 1919), dialect, mode, 1920, 1080).is_err());
        let mut wide = label(107, 120);
        wide.target_width = 201;
        assert!(check_label_executable(&wide, dialect, mode, 1920, 1080).is_err());
        assert!(check_label_executable(&label(10, 120), dialect, mode, 1920, 1080).is_err());
    }

    /// 运行时与检查一致：伊机控 1.6.4a 下方法 6 报 `LABEL_INVALID`，经典编号仍为零分。
    #[test]
    fn easycon164a_evaluator_rejects_methods_without_an_operator() {
        let hub = LatestFrameHub::new(NonZeroUsize::MIN);
        hub.publish(Arc::new(RawFrame {
            source_id: "t".into(),
            frame_id: 1,
            frame_seq: 1,
            video_generation: hub.generation(),
            captured_at_ms: 0,
            width: 1920,
            height: 1080,
            pixel_format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: 1920 * 4,
            }],
            bytes: Arc::new(vec![0; 1920 * 1080 * 4]),
        }))
        .unwrap();
        // 1×1 PNG 模板。
        let mut entry = label(6, 120);
        entry.image_base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".into();
        let labels = BTreeMap::from([("x".to_owned(), entry)]);
        let mut classic = VisionLabelEvaluator::new(&hub, hub.generation(), &labels);
        assert_eq!(classic.score("x").unwrap(), 0);
        let mut frlg = VisionLabelEvaluator::new(&hub, hub.generation(), &labels)
            .with_dialect(LabelDialect::EasyCon164a);
        let error = frlg.score("x").unwrap_err();
        assert_eq!(error.code, "LABEL_INVALID");
        assert!(error.message.contains("没有算子"), "{}", error.message);
    }
}
