# vision_ops

`pixel::ImageView::new` 接收只读像素缓冲区与每个平面的字节偏移、步长。YUV 默认采用 BT.601 limited range，可用 `with_yuv_color` 指定采集端色彩参数。`crop_rgba` 和 `crop_gray` 返回紧密图像。`NccTemplate::find_frame` 对比当前和上一帧的灰度 ROI，重复时返回 `DuplicateFrame`。匹配位置以输入图像左上角为原点，调用方可加回 ROI 的原点换算为帧坐标。

模板匹配按成本模型在 f64 实数打包 2D FFT 互相关（两行打包、半频谱列变换并复用线程内工作缓冲）与逐块整数点积之间自动选择：FFT 路径将结果取整为精确 `u64` 整数点积并在误差上界超限时退回逐块整数点积（每块至多 65,536 个字节对），`NccTemplate` 缓存最近一次搜索尺寸的模板半频谱。积分图按灰度或 RGB 保存各通道的和及一个总平方和，去均值和归一化使用 `f64`。相同分数取从上到下、从左到右扫描时的首个位置。可用 `cargo test --release -p vision_ops --lib -- --ignored --nocapture paired` 对照参照、直接点积与自动选择实现。

`image_label::match_image_label` 使用已解码模板，返回相对搜索范围的像素坐标与评分点。图像方法按归档原生适配器向上取整，非归一化方法可超出 0–100。方法 6–9 和 13 需要 `ExtendedMode::Enabled`，方法 7 使用调用方提供的随机种子以便重放。方法 107 使用 `score_text_label`，乘以识别置信度后向零截断。

方法 14 的含义取决于运行器版本。`match_image_label` 按经典伊机控求值，没有这个算子，返回零分。`match_image_label_in` 传 `LabelDialect::EasyCon164a` 时按伊机控 1.6.4a 求值：模板的透明通道非零处为遮罩，三通道整数求和得到归一化平方差，取光栅顺序上的首个最小值，分数为 `(1 − 最小值) × 100` 向上取整，不钳位；非有限值按 1 处理。合成样本与 OpenCV 4.12 `TM_SQDIFF_NORMED` 带遮罩的结果对拍，见 `tests/masked.rs`。全透明模板没有参与比较的像素，直接返回左上角、0 分。`pixel::decode_image_with_alpha` 解码一次，同时给出编码文件本身是否带透明通道；`pixel::image_has_alpha` 只要后者，同样完整解码，截断的 JPEG 报 `Codec`。

## OCR 接入

用 `OrtPaddleOcrEngine::open(model_dir, runtime_library, preferred_backend)` 打开 `det.onnx`、`rec.onnx` 及同版本 UTF-8 字典 `dict.txt`。`ort` 动态加载 ONNX Runtime API 24，Windows x64 的 `onnxruntime.dll` 应支持该 API。启用 DirectML 时提供支持 DirectML 的运行时和配套 `DirectML.dll`。工作线程串行接收 ROI，DirectML 探测或推理失败时切换到 CPU。读数中的 `backend` 显示选用的执行提供程序，`timing` 分别记录排队及推理时间。`RecOnly` 适用于已定位的单行，`DetRec` 处理多行区域。第一次 `DetRec` 推理包含管线初始化时间。

通过 `OcrEngine::recognize` 传入置信度下限与约束。比如六位数字使用 `DigitsOnly { min_len: 6, max_len: 6 }`，数字读数保留前导零。识别内容不满足约束时返回 `Unreadable`。`MockOcrEngine` 可用于离线执行相同的约束和评分。

## 验证

从 Rust 工作区执行。

```powershell
cargo test -p vision_ops --all-features
cargo clippy -p vision_ops --all-features -- -D warnings
```

真实模型测试可在提供模型和两张 PNG/JPEG ROI 后运行。用换行符分隔多行期望文本。

```powershell
$env:VISION_TEST_ORT_LIB = 'C:\OCR 运行时\onnxruntime.dll'
$env:VISION_TEST_MODEL_DIR = 'C:\OCR 模型'
$env:VISION_TEST_LINE = 'C:\OCR 样本\line.png'
$env:VISION_TEST_LINE_TEXT = '123456'
$env:VISION_TEST_PAGE = 'C:\OCR 样本\page.png'
$env:VISION_TEST_PAGE_TEXT = "123456`n987654"
$env:VISION_TEST_EXPECT_BACKEND = 'cpu'
cargo test -p vision_ops --all-features --test vision real_onnx_inference -- --ignored --nocapture
```

设置 `VISION_TEST_DIRECTML=1` 可请求 DirectML。用 `VISION_TEST_EXPECT_BACKEND=directml` 检查设备是否实际选用了该 provider，或者用 `cpu` 验证 CPU 降级。

Windows x64 调试构建已用 ONNX Runtime 1.30.0 和 PP-OCRv6 small 对含中文及空格的模型路径运行真实推理。单行 280×72 样本热运行约 74–84 ms，两行 280×144 样本约 250–253 ms，字面输出均一致。样本为渲染的数字图，实机采集帧的读数、阈值和 DirectML GPU 性能需单独验收。

`real_onnx_inference` 对每张 ROI 连续做三对借用与所有权转移请求，逐一核对期望文本、原文和实际后端。`queue` 仅计入队到工作线程接收，`inference` 包含输入转换、预处理和模型调用。首个 `DetRec` 会初始化管线。用 `cargo test --release -p vision_ops owned_ocr_submission_preserves_reading_and_measures_copy_savings -- --nocapture` 单独比较每轮八张 1080p 图像的复制及 RGB 转换。两项均不测 WebView 绘制或 Switch 时序。
