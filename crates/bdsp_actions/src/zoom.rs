//! Switch 缩放检测及双 HOME 恢复。两次检测和两次退出复核均读取独立帧。

use std::fmt;

use controller_port::{ControllerLease, SwitchButton, SwitchReport};
use video_hub::RawFrame;
use vision_ops::{
    ocr::{OcrConstraint, OcrEngine, OcrError, OcrPath},
    pixel::{Connectivity, GrayImage, Rect, connected_components},
};

use crate::timing::{ActionContext, ActionError, FrameCursor, frame_image};

/// 相邻确认帧之间的最短采集间隔，单位毫秒。
pub const ZOOM_CONFIRM_MS: u64 = 100;

const BEFORE_HOME_MS: u64 = 2_000;
const HOME_HOLD_MS: u64 = 100;
const HOME_GAP_MS: u64 = 50;
const AFTER_HOME_MS: u64 = 1_000;

/// Switch 缩放恢复结果，未确认缩放时不会驱动手柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomOutcome {
    NotDetected,
    Recovered,
}

/// 视频、手柄、停止、OCR 或退出复核的失败结果。
#[derive(Debug, Clone, PartialEq)]
pub enum ZoomError {
    Action(ActionError),
    Ocr(OcrError),
    StillZoomed,
    /// 双 HOME 后未及时收到复核帧，无法确认已退出缩放。
    VerificationTimedOut,
}

impl fmt::Display for ZoomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Action(err) => err.fmt(f),
            Self::Ocr(err) => err.fmt(f),
            Self::StillZoomed => f.write_str("双 HOME 后仍检测到缩放模式"),
            Self::VerificationTimedOut => f.write_str("双 HOME 后未收到缩放复验帧"),
        }
    }
}
impl std::error::Error for ZoomError {}
impl From<ActionError> for ZoomError {
    fn from(error: ActionError) -> Self {
        Self::Action(error)
    }
}

/// 识别归档兼容的简繁缩放指示词，忽略识别插入的空白。
pub fn contains_zoom_overlay_text(text: &str) -> bool {
    let text: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    ["缩放", "縮放", "锁定", "鎖定", "重新调整", "重新調整"]
        .iter()
        .any(|word| text.contains(word))
}

/// 在整帧检测黑边与高对比度指示框。单纯黑屏或给视频加的黑边不足以确认。
/// 几何检测使用原帧像素和相对尺寸，OCR 可在边框未被采集时提供归档兼容路径。
pub fn detect_zoom_geometry(frame: &RawFrame) -> Result<bool, ActionError> {
    let (w, h) = (frame.width, frame.height);
    let gray = frame_image(frame)?.crop_gray(Rect::full(w, h))?;
    if w < 32 || h < 24 {
        return Ok(false);
    }
    let stride = w as usize;
    let luma = |x: u32, y: u32| gray.bytes()[y as usize * stride + x as usize];
    let mirrored_dark = |length: u32, depth: u32, sample: &dyn Fn(u32, u32) -> (u8, u8)| {
        let mut dark = [0_u64; 2];
        for i in length / 10..length - length / 10 {
            for j in 0..depth {
                let (first, last) = sample(i, j);
                dark[0] += u64::from(first <= 24);
                dark[1] += u64::from(last <= 24);
            }
        }
        let pixels = u64::from(length - 2 * (length / 10)) * u64::from(depth);
        dark.iter().all(|count| *count * 10 >= pixels * 9)
    };
    let has_bars = mirrored_dark(h, (w / 32).max(2), &|y, x| (luma(x, y), luma(w - 1 - x, y)))
        || mirrored_dark(w, (h / 32).max(2), &|x, y| (luma(x, y), luma(x, h - 1 - y)));
    if !has_bars {
        return Ok(false);
    }

    let bright = GrayImage::new(
        w,
        h,
        gray.bytes()
            .iter()
            .map(|&v| u8::from(v >= 210) * 255)
            .collect(),
    )?;
    for component in connected_components(&bright, Connectivity::Four, 20) {
        let Rect {
            x,
            y,
            width,
            height,
        } = component.bounds;
        if width < (w / 16).max(8) || height < (h / 24).max(5) || width > w / 2 || height > h / 2 {
            continue;
        }
        let dark_center = luma(x + width / 2, y + height / 2) <= 160;
        let row = |row_y| (x..x + width).filter(|&px| luma(px, row_y) >= 210).count();
        let col = |col_x| (y..y + height).filter(|&py| luma(col_x, py) >= 210).count();
        let horizontal = [row(y), row(y + height - 1)];
        let vertical = [col(x), col(x + width - 1)];
        if dark_center
            && horizontal
                .iter()
                .all(|&edge| edge * 5 >= width as usize * 4)
            && vertical.iter().all(|&edge| edge * 5 >= height as usize * 4)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 先检测画面黑边和指示框，未命中且有 OCR 时按整帧搜索缩放关键词。
/// 未读出文字等价于未找到关键词，推理或设备错误返回给上层。
pub fn detect_zoom_overlay(
    frame: &RawFrame,
    ocr: Option<&dyn OcrEngine>,
) -> Result<bool, ZoomError> {
    if detect_zoom_geometry(frame)? {
        return Ok(true);
    }
    let Some(engine) = ocr else { return Ok(false) };
    detect_zoom_ocr(frame, engine)
}

// 按整帧识别缩放关键词，未读出文字视为未确认，其他识别失败交由调用方处理。
fn detect_zoom_ocr(frame: &RawFrame, engine: &dyn OcrEngine) -> Result<bool, ZoomError> {
    let image = frame_image(frame)?
        .crop_rgba(Rect::full(frame.width, frame.height))
        .map_err(ActionError::from)?;
    match engine.recognize(&image, OcrPath::DetRec, OcrConstraint::FreeText, 0.0) {
        Ok(reading) => Ok(contains_zoom_overlay_text(&reading.text)),
        Err(OcrError::Unreadable) => Ok(false),
        Err(err) => Err(ZoomError::Ocr(err)),
    }
}

/// 断流后在原控制器连接的独占租约内归中并返回 Switch 桌面。`ctx` 只检查停机取消，不能依赖视频在线。
/// 只有 OCR 确认 `last_valid_frame` 处于缩放时才双 HOME 退出。保持和间隔均以毫秒计。
/// 串口或取消错误中止动作；OCR 失败时仍尝试单 HOME，成功后返回识别告警。
pub fn park_to_switch_home_after_video_fault(
    ctx: ActionContext<'_>,
    lease: &ControllerLease,
    last_valid_frame: Option<&RawFrame>,
    ocr: Option<&dyn OcrEngine>,
) -> Result<Option<ZoomError>, ActionError> {
    // SPEC-06: 断流后先放开全部游戏按键，即使 OCR 慢也不让失去画面的游戏继续收到按住状态。
    lease.send_report(SwitchReport::NEUTRAL)?;
    ctx.check()?;
    // SPEC-06: 断流只剩一张缓存帧，无法间隔 100 ms 做几何确认或退出复验，误判会盲发双 HOME。
    // 仅末帧经 OCR 确认缩放才双按退出；无帧、无 OCR 或识别失败时只单按回桌面。
    let detected = match (last_valid_frame, ocr) {
        (Some(frame), Some(engine)) => detect_zoom_ocr(frame, engine),
        _ => Ok(false),
    };
    if matches!(detected, Ok(true)) {
        // SPEC-06: 双按间隔 100 ms，退出缩放后等待 500 ms 再按 HOME，防止第三键并入缩放手势。
        ctx.tap_button(lease, SwitchButton::Home, HOME_HOLD_MS)?;
        ctx.wait_ms(100)?;
        ctx.tap_button(lease, SwitchButton::Home, HOME_HOLD_MS)?;
        ctx.wait_ms(500)?;
    }
    ctx.tap_button(lease, SwitchButton::Home, HOME_HOLD_MS)?;
    Ok(detected.err())
}

/// 连续两张独立帧确认缩放后，以已归中的租约发送两组 HOME 按下、松开，随后再读两帧复核。
/// `frame_timeout_ms` 为每次等待目标帧的时间预算。等待与按键前后检查停止，写入同步完成才开始计算保持时长。
/// 接受检测回调，可传 `|frame| detect_zoom_overlay(frame, ocr)`。
pub fn recover_zoom_overlay(
    ctx: ActionContext<'_>,
    cursor: &mut FrameCursor<'_>,
    lease: &ControllerLease,
    frame_timeout_ms: u64,
    mut detect: impl FnMut(&RawFrame) -> Result<bool, ZoomError>,
) -> Result<ZoomOutcome, ZoomError> {
    let mut check_frame = |earliest_ms: u64| -> Result<(bool, u64), ZoomError> {
        let ready = earliest_ms.max(ctx.now_ms());
        let frame = cursor.next(ctx, earliest_ms, ready.saturating_add(frame_timeout_ms))?;
        let zoomed = detect(&frame);
        ctx.check()?;
        Ok((zoomed?, frame.captured_at_ms))
    };
    let (first, first_ms) = check_frame(0)?;
    if !first || !check_frame(first_ms.saturating_add(ZOOM_CONFIRM_MS))?.0 {
        return Ok(ZoomOutcome::NotDetected);
    }

    ctx.wait_ms(BEFORE_HOME_MS)?;
    let pressed = SwitchReport {
        buttons: vec![SwitchButton::Home],
        ..SwitchReport::NEUTRAL
    };
    ctx.tap_report(lease, pressed.clone(), HOME_HOLD_MS)?;
    ctx.wait_ms(HOME_GAP_MS)?;
    ctx.tap_report(lease, pressed, HOME_HOLD_MS)?;
    ctx.wait_ms(AFTER_HOME_MS)?;

    // SPEC-01: 双 HOME 已改变玩家画面，必须收到复核帧才能继续运行测种脚本。
    let mut verify_frame = |earliest_ms| {
        check_frame(earliest_ms).map_err(|error| match error {
            ZoomError::Action(ActionError::TimedOut) => ZoomError::VerificationTimedOut,
            other => other,
        })
    };
    let (first, first_ms) = verify_frame(ctx.now_ms())?;
    if first || verify_frame(first_ms.saturating_add(ZOOM_CONFIRM_MS))?.0 {
        return Err(ZoomError::StillZoomed);
    }
    Ok(ZoomOutcome::Recovered)
}
