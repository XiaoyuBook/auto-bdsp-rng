//! 进程内文本识别、约束后处理与可替换测试引擎。

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender, TrySendError},
    time::{Duration, Instant},
};

use oar_ocr::{
    core::config::{OrtExecutionProvider, OrtSessionConfig},
    oarocr::{OAROCR, OAROCRBuilder},
    predictors::TextRecognitionPredictor,
};

use crate::{image_label::normalized_levenshtein, pixel::RgbaImage};

/// OCR 路径。输入均为调用方裁剪的 ROI，单位为像素。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OcrPath {
    /// 一张已定位的单行图，只运行识别模型。
    RecOnly,
    /// 先检测文本区域，再逐行识别并按阅读顺序合并。
    DetRec,
}

/// 业务约束由调用方注入。识别引擎不持有任何领域字典。
#[derive(Clone, Copy, Debug)]
pub enum OcrConstraint<'a> {
    /// 接受 ASCII 或全角十进制数字。长度为字符数，区间两端包含。
    DigitsOnly { min_len: usize, max_len: usize },
    /// 返回唯一最佳候选。相似度低于 0.6 或最高分并列时返回 `Unreadable`。
    DictionaryFuzzy { candidates: &'a [&'a str] },
    /// 返回去除首尾空白的文字，保留内部空格与换行。
    FreeText,
}

/// 生产推理后端。选择 DirectML 时允许自动降级到 CPU。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OcrBackend {
    Cpu,
    DirectMl,
}

/// 专用线程的计时，排队和推理使用单调时钟，单位由 `Duration` 表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrTiming {
    pub queue: Duration,
    /// 包括输入转换、模型预处理、推理及降级重试。
    pub inference: Duration,
}

/// OCR 读数。置信度为 `0..=1` 的模型原始置信度，模糊匹配不会提高它。
#[derive(Clone, Debug, PartialEq)]
pub struct OcrReading {
    pub text: String,
    pub raw_text: String,
    pub confidence: f64,
    /// 成功完成本次推理所用后端。Mock 无生产后端。
    pub backend: Option<OcrBackend>,
    pub timing: Option<OcrTiming>,
}

/// OCR 错误。`Unreadable` 表示模型完成但未得到符合约束的可信文字。
#[derive(Clone, Debug, PartialEq)]
pub enum OcrError {
    ModelNotFound { path: PathBuf },
    ModelIo { path: PathBuf, message: String },
    Runtime(String),
    Inference(String),
    InvalidOptions,
    Unreadable,
    Cancelled,
    Busy,
    WorkerStopped,
}

impl std::fmt::Display for OcrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ModelNotFound { path } => write!(f, "找不到 OCR 模型或字典：{}", path.display()),
            Self::ModelIo { path, message } => {
                write!(f, "无法读取 OCR 模型或字典 {}：{message}", path.display())
            }
            Self::Runtime(message) => write!(f, "OCR 运行时初始化失败：{message}"),
            Self::Inference(message) => write!(f, "OCR 推理失败：{message}"),
            Self::InvalidOptions => f.write_str("OCR 选项无效"),
            Self::Unreadable => f.write_str("文字为空、置信度不足或不满足读取约束"),
            Self::Cancelled => f.write_str("OCR 预热已取消"),
            Self::Busy => f.write_str("OCR 队列已满"),
            Self::WorkerStopped => f.write_str("OCR 工作线程已停止"),
        }
    }
}
impl std::error::Error for OcrError {}

/// 可跨线程共享的 OCR 接口。一个请求读取一张 RGBA 图并返回一份结构化结果。
pub trait OcrEngine: Send + Sync {
    /// 同步读取裁剪后的图像。实现可返回 `Busy` 表示需要延后重试。
    /// `min_confidence` 为 `0..=1` 的包含下界，低于该值或结果不符合约束时返回 `Unreadable`。
    fn recognize(
        &self,
        image: &RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        min_confidence: f64,
    ) -> Result<OcrReading, OcrError>;

    /// 同步读取并转移一张 RGBA 图的所有权。
    /// 默认实现借用后处理，生产引擎可覆盖此方法以避免跨线程请求队列中的整图复制。
    /// 输入单位为像素，失败结果与 [`Self::recognize`] 相同。
    fn recognize_owned(
        &self,
        image: RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        min_confidence: f64,
    ) -> Result<OcrReading, OcrError> {
        self.recognize(&image, path, constraint, min_confidence)
    }

    /// 构造 DetRec 会话但不读取业务图像。回调返回 `true` 时立即取消，生产引擎应在
    /// 队列等待和模型初始化边界检查该状态。默认引擎无需预热。
    fn warm_up_det_rec(&self, cancelled: &dyn Fn() -> bool) -> Result<(), OcrError> {
        if cancelled() {
            Err(OcrError::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn validate_options(constraint: OcrConstraint<'_>, min_confidence: f64) -> Result<(), OcrError> {
    if !(0.0..=1.0).contains(&min_confidence) {
        return Err(OcrError::InvalidOptions);
    }
    match constraint {
        OcrConstraint::DigitsOnly { min_len, max_len } if min_len == 0 || min_len > max_len => {
            Err(OcrError::InvalidOptions)
        }
        OcrConstraint::DictionaryFuzzy { candidates }
            if candidates.is_empty() || candidates.iter().any(|c| c.trim().is_empty()) =>
        {
            Err(OcrError::InvalidOptions)
        }
        _ => Ok(()),
    }
}

/// 对真实或回放的模型原始输出应用相同的约束和置信度下限。
/// 长度和字典比较均以 Unicode 码点为单位。空文本、非有限模型置信度或候选歧义返回 `Unreadable`。
pub fn apply_constraint(
    raw_text: String,
    confidence: f64,
    constraint: OcrConstraint<'_>,
    min_confidence: f64,
) -> Result<OcrReading, OcrError> {
    validate_options(constraint, min_confidence)?;
    let trimmed = raw_text.trim();
    if trimmed.is_empty() || !(min_confidence..=1.0).contains(&confidence) {
        return Err(OcrError::Unreadable);
    }
    let text = match constraint {
        OcrConstraint::FreeText => trimmed.to_owned(),
        OcrConstraint::DigitsOnly { min_len, max_len } => {
            let digits: Option<String> = trimmed
                .chars()
                .map(|c| match c {
                    '0'..='9' => Some(c),
                    '０'..='９' => {
                        char::from_u32(u32::from(c) - u32::from('０') + u32::from('0'))
                    }
                    _ => None,
                })
                .collect();
            digits
                .filter(|s| (min_len..=max_len).contains(&s.len()))
                .ok_or(OcrError::Unreadable)?
        }
        OcrConstraint::DictionaryFuzzy { candidates } => {
            let mut best = None;
            let mut best_score = f64::NEG_INFINITY;
            let mut tie = false;
            for &candidate in candidates {
                let score = normalized_levenshtein(trimmed, candidate);
                if score > best_score {
                    best = Some(candidate);
                    best_score = score;
                    tie = false;
                } else if score == best_score && best != Some(candidate) {
                    tie = true;
                }
            }
            best.filter(|_| best_score >= 0.6 && !tie)
                .ok_or(OcrError::Unreadable)?
                .to_owned()
        }
    };
    Ok(OcrReading {
        text,
        raw_text,
        confidence,
        backend: None,
        timing: None,
    })
}

type MockRead = dyn Fn(&RgbaImage, OcrPath) -> Result<(String, f64), OcrError> + Send + Sync;

/// 可注入的离线引擎。回调提供原始文字、置信度或错误，后处理与生产共用。
pub struct MockOcrEngine {
    read: Box<MockRead>,
    warmup: Option<Box<dyn Fn(&dyn Fn() -> bool) -> Result<(), OcrError> + Send + Sync>>,
}

impl MockOcrEngine {
    /// 注册可跨线程调用的回调，回调参数为输入图像和请求路径。
    pub fn new(
        read: impl Fn(&RgbaImage, OcrPath) -> Result<(String, f64), OcrError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            read: Box::new(read),
            warmup: None,
        }
    }

    /// 构造对所有输入给出同一原始读数的引擎。无效置信度由共用后处理返回错误。
    pub fn fixed(text: impl Into<String>, confidence: f64) -> Self {
        let text = text.into();
        Self::new(move |_, _| Ok((text.clone(), confidence)))
    }

    /// 为自动化预热注入可控回调，测试可验证调用次数、取消和失败传播。
    pub fn with_warmup(
        mut self,
        warmup: impl Fn(&dyn Fn() -> bool) -> Result<(), OcrError> + Send + Sync + 'static,
    ) -> Self {
        self.warmup = Some(Box::new(warmup));
        self
    }
}

impl OcrEngine for MockOcrEngine {
    fn recognize(
        &self,
        image: &RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        min_confidence: f64,
    ) -> Result<OcrReading, OcrError> {
        validate_options(constraint, min_confidence)?;
        let (text, confidence) = (self.read)(image, path)?;
        apply_constraint(text, confidence, constraint, min_confidence)
    }

    fn warm_up_det_rec(&self, cancelled: &dyn Fn() -> bool) -> Result<(), OcrError> {
        if let Some(warmup) = &self.warmup {
            warmup(cancelled)
        } else if cancelled() {
            Err(OcrError::Cancelled)
        } else {
            Ok(())
        }
    }
}

struct ModelPaths {
    det: PathBuf,
    rec: PathBuf,
    dict: PathBuf,
}

impl ModelPaths {
    fn check(dir: &Path) -> Result<Self, OcrError> {
        let paths = Self {
            det: dir.join("det.onnx"),
            rec: dir.join("rec.onnx"),
            dict: dir.join("dict.txt"),
        };
        for path in [&paths.det, &paths.rec, &paths.dict] {
            match std::fs::metadata(path) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => return Err(OcrError::ModelNotFound { path: path.clone() }),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(OcrError::ModelNotFound { path: path.clone() });
                }
                Err(err) => {
                    return Err(OcrError::ModelIo {
                        path: path.clone(),
                        message: err.to_string(),
                    });
                }
            }
        }
        Ok(paths)
    }
}

struct RawReading {
    text: String,
    confidence: f64,
    backend: OcrBackend,
    timing: OcrTiming,
}
enum RequestOp {
    Infer { image: RgbaImage, path: OcrPath },
    Warmup,
}

enum RequestResult {
    Reading(RawReading),
    Warmed,
}

struct Request {
    op: RequestOp,
    queued_at: Instant,
    reply: mpsc::Sender<Result<RequestResult, OcrError>>,
}

/// PP-OCR ONNX 生产引擎。每个实例拥有一个串行工作线程和 4 个等待槽。
/// 克隆调用方的共享引用即可并发提交。最后一份引用释放后，线程关闭并释放会话。
pub struct OrtPaddleOcrEngine {
    sender: SyncSender<Request>,
}

impl OrtPaddleOcrEngine {
    /// 加载 `model_dir` 中的 `det.onnx`、`rec.onnx` 和对应 UTF-8 字典 `dict.txt`。
    /// `runtime_library` 是 ONNX Runtime 动态库路径。第一个成功加载的运行时在进程中复用。
    /// 创建时在专用线程初始化单行识别会话，首次 `DetRec` 请求再初始化检测识别管线。
    /// 缺文件优先返回 `ModelNotFound`。DirectML 初始化或推理失败时永久切换 CPU，并重试当前请求。
    pub fn open(
        model_dir: impl AsRef<Path>,
        runtime_library: impl AsRef<Path>,
        preferred: OcrBackend,
    ) -> Result<Self, OcrError> {
        let paths = ModelPaths::check(model_dir.as_ref())?;
        ort::init_from(runtime_library.as_ref())
            .map_err(|err| OcrError::Runtime(err.to_string()))?;
        let (sender, requests) = mpsc::sync_channel::<Request>(4);
        let (ready, startup) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("vision-ocr".into())
            .spawn(move || {
                // 普通 provider 注册失败时上游允许静默回退。先严格探测，确保结果标记实际后端。
                let allowed = if preferred == OcrBackend::DirectMl
                    && OrtSessionConfig::auto()
                        .resolve_auto()
                        .get_execution_providers()
                        .iter()
                        .any(|provider| matches!(provider, OrtExecutionProvider::DirectML { .. }))
                {
                    OcrBackend::DirectMl
                } else {
                    OcrBackend::Cpu
                };
                let mut sessions = match Sessions::new(&paths, allowed).or_else(|err| {
                    if allowed == OcrBackend::DirectMl {
                        Sessions::new(&paths, OcrBackend::Cpu)
                    } else {
                        Err(err)
                    }
                }) {
                    Ok(sessions) => sessions,
                    Err(err) => {
                        let _ = ready.send(Err(err));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                for request in requests {
                    let started = Instant::now();
                    let timing_queue = started.saturating_duration_since(request.queued_at);
                    let result = match request.op {
                        RequestOp::Warmup => sessions
                            .warm_up(&paths)
                            .or_else(|err| {
                                if sessions.backend == OcrBackend::DirectMl
                                    && err != OcrError::Unreadable
                                {
                                    sessions = Sessions::new(&paths, OcrBackend::Cpu)?;
                                    sessions.warm_up(&paths)
                                } else {
                                    Err(err)
                                }
                            })
                            .map(|()| RequestResult::Warmed),
                        RequestOp::Infer { image, path } => sessions
                            .infer(&paths, path, &image)
                            .or_else(|err| {
                                if sessions.backend == OcrBackend::DirectMl
                                    && err != OcrError::Unreadable
                                {
                                    // 单个 DML 会话不能并发 Run。仅工作线程替换会话，再重试当前 ROI。
                                    sessions = Sessions::new(&paths, OcrBackend::Cpu)?;
                                    sessions.infer(&paths, path, &image)
                                } else {
                                    Err(err)
                                }
                            })
                            .map(|(text, confidence)| {
                                RequestResult::Reading(RawReading {
                                    text,
                                    confidence,
                                    backend: sessions.backend,
                                    timing: OcrTiming {
                                        queue: timing_queue,
                                        inference: started.elapsed(),
                                    },
                                })
                            }),
                    };
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|err| OcrError::Runtime(err.to_string()))?;
        startup.recv().map_err(|_| OcrError::WorkerStopped)??;
        Ok(Self { sender })
    }
}

impl OcrEngine for OrtPaddleOcrEngine {
    fn recognize(
        &self,
        image: &RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        min_confidence: f64,
    ) -> Result<OcrReading, OcrError> {
        self.recognize_owned(image.clone(), path, constraint, min_confidence)
    }

    fn recognize_owned(
        &self,
        image: RgbaImage,
        path: OcrPath,
        constraint: OcrConstraint<'_>,
        min_confidence: f64,
    ) -> Result<OcrReading, OcrError> {
        validate_options(constraint, min_confidence)?;
        let (reply, result) = mpsc::channel();
        // SPEC-27：ROI 已由调用方裁剪且只交给一个串行工作线程，直接转移所有权避免整图 clone。
        self.sender
            .try_send(Request {
                op: RequestOp::Infer { image, path },
                queued_at: Instant::now(),
                reply,
            })
            .map_err(|err| match err {
                TrySendError::Full(_) => OcrError::Busy,
                TrySendError::Disconnected(_) => OcrError::WorkerStopped,
            })?;
        let raw = result.recv().map_err(|_| OcrError::WorkerStopped)??;
        let RequestResult::Reading(raw) = raw else {
            return Err(OcrError::WorkerStopped);
        };
        let mut reading = apply_constraint(raw.text, raw.confidence, constraint, min_confidence)?;
        reading.backend = Some(raw.backend);
        reading.timing = Some(raw.timing);
        Ok(reading)
    }

    fn warm_up_det_rec(&self, cancelled: &dyn Fn() -> bool) -> Result<(), OcrError> {
        if cancelled() {
            return Err(OcrError::Cancelled);
        }
        let (reply, result) = mpsc::channel();
        self.sender
            .try_send(Request {
                op: RequestOp::Warmup,
                queued_at: Instant::now(),
                reply,
            })
            .map_err(|err| match err {
                TrySendError::Full(_) => OcrError::Busy,
                TrySendError::Disconnected(_) => OcrError::WorkerStopped,
            })?;
        loop {
            if cancelled() {
                return Err(OcrError::Cancelled);
            }
            match result.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => {
                    result?;
                    return Ok(());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(OcrError::WorkerStopped),
            }
        }
    }
}

/// 将生产 OCR 输入从 RGBA 紧密转换为模型要求的 RGB，逐像素保留前三个通道。
/// 输入已由裁剪路径校验尺寸，尺寸异常时返回推理错误而不静默截断。
fn rgba_to_rgb(image: &RgbaImage) -> Result<image::RgbImage, OcrError> {
    let rgb_bytes = image
        .bytes()
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    image::RgbImage::from_raw(image.width(), image.height(), rgb_bytes)
        .ok_or_else(|| OcrError::Inference("输入图像尺寸无效".into()))
}

struct Sessions {
    backend: OcrBackend,
    rec: TextRecognitionPredictor,
    det_rec: Option<OAROCR>,
}

impl Sessions {
    fn config(backend: OcrBackend) -> OrtSessionConfig {
        let mut config = OrtSessionConfig::new();
        config.intra_threads = Some(2);
        config.inter_threads = Some(1);
        config.parallel_execution = Some(false);
        config.enable_mem_pattern = Some(backend == OcrBackend::Cpu);
        config.execution_providers = Some(vec![match backend {
            OcrBackend::Cpu => OrtExecutionProvider::CPU,
            OcrBackend::DirectMl => OrtExecutionProvider::DirectML { device_id: Some(0) },
        }]);
        config
    }

    fn new(paths: &ModelPaths, backend: OcrBackend) -> Result<Self, OcrError> {
        let rec = TextRecognitionPredictor::builder()
            .dict_path(&paths.dict)
            .with_ort_config(Self::config(backend))
            .build(paths.rec.clone())
            .map_err(|err| OcrError::Runtime(err.to_string()))?;
        Ok(Self {
            backend,
            rec,
            det_rec: None,
        })
    }

    fn infer(
        &mut self,
        paths: &ModelPaths,
        path: OcrPath,
        image: &RgbaImage,
    ) -> Result<(String, f64), OcrError> {
        let rgb = rgba_to_rgb(image)?;
        match path {
            OcrPath::RecOnly => {
                let result = self
                    .rec
                    .predict(vec![rgb])
                    .map_err(|err| OcrError::Inference(err.to_string()))?;
                result
                    .texts
                    .into_iter()
                    .zip(result.scores)
                    .next()
                    .map(|(text, score)| (text, f64::from(score)))
                    .ok_or(OcrError::Unreadable)
            }
            OcrPath::DetRec => {
                self.warm_up(paths)?;
                let pipeline = self.det_rec.as_mut().expect("DetRec 预热后会话存在");
                let result = pipeline
                    .predict_with_rows(vec![rgb])
                    .map_err(|err| OcrError::Inference(err.to_string()))?;
                let reading = result.first().ok_or(OcrError::Unreadable)?;
                let text = reading
                    .page
                    .text_by_rows(&reading.row_ids)
                    .map_err(|err| OcrError::Inference(err.to_string()))?;
                let (mut weighted, mut len) = (0.0, 0);
                for region in reading.page.confident_text_regions() {
                    if let (Some(text), Some(score)) = (&region.text, region.confidence) {
                        let chars = text.trim().chars().count();
                        weighted += chars as f64 * f64::from(score);
                        len += chars;
                    }
                }
                if len == 0 {
                    return Err(OcrError::Unreadable);
                }
                Ok((text, weighted / len as f64))
            }
        }
    }

    fn warm_up(&mut self, paths: &ModelPaths) -> Result<(), OcrError> {
        if self.det_rec.is_none() {
            self.det_rec = Some(
                OAROCRBuilder::new(paths.det.clone(), paths.rec.clone(), paths.dict.clone())
                    .ort_session(Self::config(self.backend))
                    .image_batch_size(1)
                    .region_batch_size(1)
                    .build()
                    .map_err(|err| OcrError::Runtime(err.to_string()))?,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::{ImageView, PixelFormat, Plane, Rect};

    #[test]
    #[ignore = "OCR 输入转换耗时和临时 RGB 容量，使用 release 运行"]
    fn bench_dialog_ocr_conversion() {
        for (width, height) in [(280, 72), (280, 144), (1920, 1080)] {
            let bytes = (0..width * height * 4).map(|i| (i * 13) as u8).collect();
            let rgba = RgbaImage::new(width, height, bytes).unwrap();
            let run = || rgba_to_rgb(std::hint::black_box(&rgba)).unwrap();
            let capacity = run().into_raw().capacity();
            let mut times = [0.0; 15];
            for time in &mut times {
                let start = Instant::now();
                std::hint::black_box(run());
                *time = start.elapsed().as_secs_f64() * 1000.0;
            }
            times.sort_by(f64::total_cmp);
            println!(
                "dialog_ocr_conversion {width}x{height} n=15 median={:.3}ms max={:.3}ms rgb_B={capacity}",
                times[7], times[14]
            );
        }
    }

    /// 用确定性生成器覆盖尺寸、颜色、行填充和裁剪区域，验证生产 RGBA→RGB 路径逐字节等价。
    #[test]
    fn rgba_to_rgb_preserves_every_cropped_pixel() {
        let mut state = 0x9e37_79b9_u32;
        for width in 1..=9_u32 {
            for height in 1..=7_u32 {
                let stride = width as usize * 4 + 5;
                let offset = 3;
                let mut bytes = vec![0xA5; offset + stride * height as usize];
                for y in 0..height {
                    for x in 0..width {
                        for channel in 0..4 {
                            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            bytes[offset + y as usize * stride + x as usize * 4 + channel] =
                                (state >> 24) as u8;
                        }
                    }
                }
                let view = ImageView::new(
                    &bytes,
                    width,
                    height,
                    PixelFormat::Rgba8,
                    Plane { offset, stride },
                    None,
                )
                .unwrap();
                for y in 0..height {
                    for x in 0..width {
                        for crop_width in 1..=width - x {
                            for crop_height in 1..=height - y {
                                let cropped = view
                                    .crop_rgba(Rect {
                                        x,
                                        y,
                                        width: crop_width,
                                        height: crop_height,
                                    })
                                    .unwrap();
                                let rgb = rgba_to_rgb(&cropped).unwrap();
                                let mut expected = Vec::new();
                                for row in y..y + crop_height {
                                    let row_start = offset + row as usize * stride + x as usize * 4;
                                    for pixel in bytes
                                        [row_start..row_start + crop_width as usize * 4]
                                        .chunks_exact(4)
                                    {
                                        expected.extend_from_slice(&pixel[..3]);
                                    }
                                }
                                assert_eq!(rgb.as_raw(), &expected);
                            }
                        }
                    }
                }
            }
        }
    }
}
