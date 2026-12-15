# 视频采集、预览与判眼性能基线

基于 `b6fa84e1`，Windows release，合成 1920×1080 像素缓冲。以下数据取补齐五种预览格式后的一次完整运行。测试使用单个测试线程，耗时受同机负载影响。除帧率测试外，每项预热后测 15 轮，表中耗时为中位数 / 最大值。成批计时的项目先按批内调用次数取平均。

```powershell
cargo test --release --manifest-path crates/Cargo.toml --locked --all-features -p video_hub -p vision_ops -p bdsp_actions -- --ignored --nocapture --test-threads=1 bench
```

## 从采集缓冲到共享帧

[bench_msmf_capture_1080p](../../crates/video_hub/src/msmf.rs)、[bench_dshow_capture_1080p](../../crates/video_hub/src/dshow.rs) 和 [bench_wgc_capture_1080p](../../crates/video_hub/src/wgc/native.rs) 从后端的内存入口计至 `Arc<RawFrame>` 构造完成。MF 每行留 64 B，WGC 客户区左右各留 32 B，DirectShow 用紧密缓冲，RGB24 从底行读起。MJPG 由质量 80 的合成 JPEG 送入两种设备后端共用的解码路径。计时范围在驱动锁定或 GPU 映射之后，发布之前。

| 后端与格式 | ms/帧 | 堆申请次数 | 申请 B/帧 | 像素拷贝 B/帧 |
| --- | ---: | ---: | ---: | ---: |
| MF NV12 | 0.971 / 1.655 | 7 | 6,428,421 | 6,324,480 |
| MF YUY2 | 1.247 / 1.613 | 6 | 8,432,821 | 8,363,520 |
| MF RGB32 | 3.340 / 9.236 | 6 | 16,727,221 | 16,657,920 |
| DirectShow NV12 | 0.369 / 0.434 | 7 | 3,110,693 | 3,110,400 |
| DirectShow YUY2 | 0.472 / 1.901 | 6 | 4,147,397 | 4,147,200 |
| DirectShow RGB24 | 5.349 / 16.078 | 6 | 16,588,981 | 8,294,400 |
| DirectShow MJPG | 9.526 / 13.016 | 14 | 23,134,500 | 8,294,400 |
| WGC BGRA | 1.971 / 2.223 | 6 | 16,588,981 | 16,588,800 |

[计量代码](../../crates/video_hub/src/capture_bench.rs)在计时外单独统计一次调用线程的 Rust 堆申请，包含帧头及 `realloc` 新容量。像素拷贝按代码路径核算，MF 和 WGC 先逐行复制有效像素，再按完整缓冲长度复制进 `Arc`。DirectShow 的 NV12、YUY2 直接复制切片，RGB24 与 MJPG 分别在展宽和解码后复制进 `Arc`。清零、格式转换写入、解码器内部搬运与显存复制均排除在拷贝列之外。

## 预览编码

[benchmark_preview_1080p](../../crates/video_hub/src/pixels.rs) 使用有偏移和填充的合成帧，质量 80。实时图为 1280×720。堆申请只计调用线程的 Rust 分配，排除 WIC 内部使用的系统堆。

| 来源 | WIC 预览 ms | WIC 申请次数 / B | JPEG B | image 预览 ms | image 原尺寸 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| BGRA | 6.362 / 12.395 | 2 / 340,304 | 170,144 | 22.016 / 48.924 | 46.648 / 56.430 |
| NV12 | 8.467 / 9.446 | 4 / 2,862,590 | 43,766 | 26.147 / 47.936 | 79.149 / 100.243 |
| YUY2 | 8.268 / 9.364 | 4 / 2,862,590 | 43,766 | 21.156 / 41.507 | 58.034 / 67.949 |
| RGBA | 8.230 / 21.450 | 2 / 340,304 | 170,144 | 27.009 / 38.997 | 46.114 / 74.658 |
| Gray8 | 4.412 / 7.688 | 2 / 74,665 | 37,321 | 20.342 / 40.528 | 49.505 / 62.941 |

单独运行 `rgb_at_size`，NV12 为 5.380 / 7.307 ms，YUY2 为 4.524 / 5.994 ms。两者每帧各申请 2 次，共 2,775,040 B，其中 2,764,800 B 为 RGB 像素，10,240 B 为列坐标。

[benchmark_preview_1080p_30_60_fps_five_rounds](../../crates/video_hub/src/pixels.rs) 对同一 BGRA 帧每档编码 5 轮，每轮 2 秒。目标 30 FPS 实交中位 29.99 FPS，进程 CPU 用时中位 312.5 ms、最大 328.125 ms。目标 60 FPS 实交中位 60.00 FPS，CPU 用时中位 640.625 ms、最大 656.25 ms。

## 裁剪、匹配与动作循环

[视觉算子基准](../../crates/vision_ops/tests/bench.rs)和[判眼回放](../../crates/bdsp_actions/tests/bench_blink.rs)取[样例配置](../../frontend/src/sample/backend.ts)的 `config_cave.json` 搜索区 `(840, 392, 250, 128)` 与 `EYE_TEMPLATE` 模板 `(884, 426, 156, 63)`。小框 `(487, 446, 32, 44)` 来自[配置语料](../../crates/test_corpus/config/legacy_config_and_delay_qsettings.json)的 `view`，覆盖奇数横坐标。像素按固定初值 42 生成。

| 基准与每轮调用数 | NV12 | YUY2 | BGRA |
| --- | ---: | ---: | ---: |
| `bench_crop_gray_and_resize` 250×128，32 次，µs | 34.881 / 40.712 | 79.800 / 95.156 | 32.684 / 45.434 |
| 同上 32×44，256 次，µs | 2.752 / 6.752 | 2.775 / 3.787 | 1.166 / 1.637 |
| `bench_blink_capture` 3 帧，ms/帧 | 19.451 / 31.895 | 18.786 / 26.266 | 19.306 / 33.293 |

`resize_box` 将 250×128 RGBA 缩至 125×64，每轮 32 次，109.666 / 158.150 µs。`bench_ncc` 每轮运行一次 `NccTemplate::find`，命中坐标为 `(44, 34)`。点积、积分图的和与平方和均以 `u64` 累加，去均值和归一化使用浮点运算。

| 搜索区 / 模板 | 窗口数 | 每帧点积乘法次数 | ms/帧 |
| --- | ---: | ---: | ---: |
| 250×128 / 156×63 | 6,270 | 61,621,560 | 14.460 / 15.393 |
| 384×216 / 156×63 | 35,266 | 346,594,248 | 81.898 / 84.916 |

动作回放通过虚拟时钟在 0、1,020、1,740 ms 发布睁眼、半遮挡、睁眼帧，运行 `capture_player_blinks`，检查三个 `Sample` 的判定和一次单眨。每帧均经过游标、布局校验、裁剪和匹配。首次三格式试跑的逐帧中位数为 13.133–14.403 ms，完整运行时为 18.786–19.451 ms，跨次计时波动大。

## 标签逐方法基线

`bench_image_label` 采用[艾姆利多在202路.IL](../../script/ImgLabel/艾姆利多在202路.IL)的 75×69 搜索区、25×25 模板和相对位置 `(23, 23)`，从 BGRA 合成帧预裁模板。启用扩展方法，随机种子为 42。每轮调用一次 `match_image_label`，方法 14、107 每轮各调用 1,024 次，仅计保留值与文字方法错误返回。方法 1 另测同尺寸单窗口，每轮 128 次。

| 编号与方法 | µs/次 |
| --- | ---: |
| 0 SqDiff | 2,279.8 / 2,899.5 |
| 1 SqDiffNormed | 2,138.4 / 2,901.7 |
| 2 Ccorr | 2,462.8 / 3,238.5 |
| 3 CcorrNormed | 2,633.1 / 3,172.6 |
| 4 Ccoeff | 2,219.5 / 2,870.9 |
| 5 CcoeffNormed | 2,301.4 / 2,962.2 |
| 6 StrictMatch | 42.5 / 75.0 |
| 7 StrictMatchRandom | 76.2 / 102.4 |
| 8 OpacityDiff | 1,852.1 / 2,275.7 |
| 9 SimilarMatch | 1,853.6 / 2,367.1 |
| 11 EdgeDetectXy | 699.2 / 928.9 |
| 12 EdgeDetectLaplacian | 1,019.6 / 1,200.2 |
| 13 EdgeDetectCanny | 783.5 / 1,219.7 |
| 14 Reserved14 | 0.007 / 0.007 |
| 107 TesserDetect | 0.007 / 0.013 |
| 1 SqDiffNormed 单窗口 | 3.891 / 4.441 |
