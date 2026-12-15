use std::sync::Arc;

use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};

use crate::{PixelFormat, PlaneLayout, RawFrame, VideoError, worker::backend};

#[cfg(windows)]
mod wic;

#[derive(Clone)]
pub(crate) struct Pixels {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: PixelFormat,
    pub(crate) planes: Vec<PlaneLayout>,
    pub(crate) bytes: Arc<[u8]>,
}

impl Pixels {
    pub(crate) fn frame(&self, source_id: &str, seq: u64, generation: u64, at_ms: u64) -> RawFrame {
        RawFrame {
            source_id: source_id.into(),
            frame_id: seq,
            frame_seq: seq,
            video_generation: generation,
            captured_at_ms: at_ms,
            width: self.width,
            height: self.height,
            pixel_format: self.format,
            planes: self.planes.clone(),
            bytes: self.bytes.clone(),
        }
    }

    pub(crate) fn from_image(data: &[u8], format: Option<ImageFormat>) -> Result<Self, VideoError> {
        let rgba = match format {
            Some(format) => image::load_from_memory_with_format(data, format),
            None => image::load_from_memory(data),
        }
        .map_err(backend)?
        .into_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Self {
            width,
            height,
            format: PixelFormat::Rgba8,
            planes: vec![PlaneLayout {
                offset: 0,
                stride: width as usize * 4,
            }],
            bytes: rgba.into_raw().into(),
        })
    }
}

fn yuv(y: u8, u: u8, v: u8) -> [u8; 3] {
    // 视频范围 BT.601。精度与一阶取整足以用于预览，原始帧字节保持原样。
    let y = (i32::from(y) - 16) * 298;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    [y + 409 * v, y - 100 * u - 208 * v, y + 516 * u].map(|c| ((c + 128) >> 8).clamp(0, 255) as u8)
}

fn rgb_at_size(frame: &RawFrame, out_width: u32, out_height: u32) -> Result<Vec<u8>, VideoError> {
    frame.validate_layout()?;
    let width = out_width as usize;
    let height = out_height as usize;
    // 预览按目标像素中心采样，尤其对 YUV 只转换会显示的像素；原尺寸时坐标恒等。
    let sample = |i: usize, src: u32, dst: u32| {
        ((2 * i as u64 + 1) * u64::from(src) / (2 * u64::from(dst))) as usize
    };
    let columns: Vec<_> = (0..width)
        .map(|i| sample(i, frame.width, out_width))
        .collect();
    let capacity = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(3))
        .ok_or(VideoError::InvalidFrame)?;
    let mut output = Vec::new();
    output.try_reserve_exact(capacity).map_err(backend)?;
    let row = |plane: usize, y: usize| frame.planes[plane].offset + y * frame.planes[plane].stride;
    for i in 0..height {
        let y = sample(i, frame.height, out_height);
        let first = row(0, y);
        for &x in &columns {
            let data = &frame.bytes;
            let pixel = match frame.pixel_format {
                PixelFormat::Bgra8 => {
                    let i = first + x * 4;
                    [data[i + 2], data[i + 1], data[i]]
                }
                PixelFormat::Rgba8 => {
                    let i = first + x * 4;
                    [data[i], data[i + 1], data[i + 2]]
                }
                PixelFormat::Gray8 => [data[first + x]; 3],
                PixelFormat::Yuy2 => {
                    let i = first + (x / 2) * 4;
                    yuv(data[i + (x % 2) * 2], data[i + 1], data[i + 3])
                }
                PixelFormat::Nv12 => {
                    let i = row(1, y / 2) + (x / 2) * 2;
                    yuv(data[first + x], data[i], data[i + 1])
                }
            };
            output.extend_from_slice(&pixel);
        }
    }
    Ok(output)
}

/// 返回实时 JPEG 的像素尺寸。原图以等比例缩至最长边 1280，小图保持源尺寸。
pub(crate) fn preview_size(width: u32, height: u32) -> (u32, u32) {
    const MAX: u32 = 1280;
    let longest = width.max(height);
    if longest <= MAX {
        return (width, height);
    }
    let scale = |side| {
        ((u64::from(side) * u64::from(MAX) + u64::from(longest / 2)) / u64::from(longest)).max(1)
            as u32
    };
    (scale(width), scale(height))
}

/// 按预览尺寸编码共享帧。`quality` 为 1–100；布局错误或编码失败时丢弃本次预览。
pub(crate) fn preview_jpeg(frame: &RawFrame, quality: u8) -> Result<Arc<[u8]>, VideoError> {
    frame.validate_layout()?;
    let (width, height) = preview_size(frame.width, frame.height);
    #[cfg(windows)]
    if let Ok(bytes) = wic::encode(frame, width, height, quality) {
        return Ok(bytes);
    }
    // 未安装 Windows 编码组件的环境沿用跨平台实现，仍满足预览尺寸约定。
    portable_jpeg(frame, width, height, quality)
}

fn portable_jpeg(
    frame: &RawFrame,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Arc<[u8]>, VideoError> {
    let mut output = Vec::new();
    JpegEncoder::new_with_quality(&mut output, quality)
        .encode(
            &rgb_at_size(frame, width, height)?,
            width,
            height,
            ExtendedColorType::Rgb8,
        )
        .map_err(backend)?;
    Ok(output.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 带非零偏移、行填充和缺省末行填充的测试帧；图案含渐变及清晰边界。
    fn sample_frame(format: PixelFormat, w: usize, h: usize) -> RawFrame {
        let channels = match format {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => 4,
            PixelFormat::Yuy2 => 2,
            _ => 1,
        };
        let stride = w * channels + 16;
        let mut planes = vec![PlaneLayout { offset: 4, stride }];
        let mut bytes = vec![0; 4 + h * stride - 16];
        for y in 0..h {
            for x in 0..w {
                let i = 4 + y * stride + x * channels;
                let r = (x / 7 + y / 3) as u8;
                let g = (x / 9 + y / 2) as u8;
                let b = if (x / 41 + y / 19) % 2 == 0 { 219 } else { 28 };
                match format {
                    PixelFormat::Bgra8 => bytes[i..i + 4].copy_from_slice(&[b, g, r, 0]),
                    PixelFormat::Rgba8 => bytes[i..i + 4].copy_from_slice(&[r, g, b, 0]),
                    PixelFormat::Gray8 | PixelFormat::Nv12 => bytes[i] = r,
                    PixelFormat::Yuy2 => {
                        bytes[i] = r;
                        bytes[i + 1] = if x % 2 == 0 { 112 } else { 160 };
                    }
                }
            }
        }
        if format == PixelFormat::Nv12 {
            let offset = bytes.len() + 5;
            let stride = w + 8;
            bytes.resize(offset + (h / 2) * stride - 8, 0);
            for y in 0..h / 2 {
                for x in (0..w).step_by(2) {
                    let i = offset + y * stride + x;
                    bytes[i..i + 2].copy_from_slice(&[112, 160]);
                }
            }
            planes.push(PlaneLayout { offset, stride });
        }
        Pixels {
            width: w as u32,
            height: h as u32,
            format,
            planes,
            bytes: bytes.into(),
        }
        .frame("bench", 1, 1, 0)
    }

    #[test]
    fn preview_dimensions_and_colors_follow_padded_sources() {
        assert_eq!(preview_size(1920, 1080), (1280, 720));
        assert_eq!(preview_size(1080, 1920), (720, 1280));
        assert_eq!(preview_size(2, 8000), (1, 1280));
        assert_eq!(preview_size(41, 81), (41, 81));
        for format in [
            PixelFormat::Bgra8,
            PixelFormat::Rgba8,
            PixelFormat::Gray8,
            PixelFormat::Yuy2,
            PixelFormat::Nv12,
        ] {
            let frame = sample_frame(format, 1440, 90);
            let (w, h) = preview_size(frame.width, frame.height);
            let reference = rgb_at_size(&frame, w, h).unwrap();
            let check = |bytes: Arc<[u8]>| {
                let preview = image::load_from_memory(&bytes).unwrap().to_rgb8();
                assert_eq!(preview.dimensions(), (w, h));
                for (x, y) in [(3, 3), (27, 6), (85, 47), (780, 20)] {
                    let i = ((y * w + x) * 3) as usize;
                    let expected = &reference[i..i + 3];
                    let values = preview.get_pixel(x, y).0;
                    assert!(
                        values
                            .iter()
                            .zip(expected)
                            .all(|(a, b)| a.abs_diff(*b) < 16),
                        "{format:?} ({x},{y}): {values:?} != {expected:?}"
                    );
                }
            };
            check(portable_jpeg(&frame, w, h, 85).unwrap());
            #[cfg(windows)]
            check(wic::encode(&frame, w, h, 85).unwrap());
        }
    }

    #[test]
    fn rejects_invalid_plane_before_calling_native_encoder() {
        let mut frame = sample_frame(PixelFormat::Nv12, 16, 8);
        frame.planes[1].offset -= 16;
        assert_eq!(preview_jpeg(&frame, 80), Err(VideoError::InvalidFrame));
    }

    #[test]
    #[ignore = "本机 1080p 合成预览 30/60 FPS 五轮测试，请以 --release --ignored --nocapture 运行"]
    fn benchmark_preview_1080p_30_60_fps_five_rounds() {
        use std::time::{Duration, Instant};

        #[cfg(windows)]
        fn process_metrics() -> (u64, usize) {
            use windows::Win32::System::{
                ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
                Threading::{GetCurrentProcess, GetProcessTimes},
            };
            let process = unsafe { GetCurrentProcess() };
            let mut creation = windows::Win32::Foundation::FILETIME::default();
            let mut exit = windows::Win32::Foundation::FILETIME::default();
            let mut kernel = windows::Win32::Foundation::FILETIME::default();
            let mut user = windows::Win32::Foundation::FILETIME::default();
            let cpu_100ns = unsafe {
                GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user)
                    .ok()
                    .map(|_| {
                        (u64::from(user.dwHighDateTime) << 32 | u64::from(user.dwLowDateTime))
                            + (u64::from(kernel.dwHighDateTime) << 32
                                | u64::from(kernel.dwLowDateTime))
                    })
                    .unwrap_or_default()
            };
            let mut counters = PROCESS_MEMORY_COUNTERS {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            let working_set = unsafe {
                GetProcessMemoryInfo(
                    process,
                    &mut counters,
                    std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
                .ok()
                .map(|_| counters.PeakWorkingSetSize)
                .unwrap_or_default()
            };
            (cpu_100ns, working_set)
        }

        #[cfg(not(windows))]
        fn process_metrics() -> (u64, usize) {
            (0, 0)
        }

        let frame = sample_frame(PixelFormat::Bgra8, 1920, 1080);
        for fps in [30_u32, 60] {
            let mut deliveries = Vec::new();
            let mut cpu_ms = Vec::new();
            let mut peak_mb = Vec::new();
            for round in 0..5 {
                let (cpu_before, _) = process_metrics();
                let started = Instant::now();
                let duration = Duration::from_secs(2);
                let period = Duration::from_secs_f64(1.0 / f64::from(fps));
                let mut count = 0_u64;
                let mut next = started;
                while started.elapsed() < duration {
                    if let Some(wait) = next.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                        continue;
                    }
                    let _ = std::hint::black_box(preview_jpeg(&frame, 80).unwrap());
                    count += 1;
                    next += period;
                }
                let elapsed = started.elapsed().as_secs_f64();
                let (cpu_after, peak) = process_metrics();
                deliveries.push(count as f64 / elapsed);
                cpu_ms.push((cpu_after.saturating_sub(cpu_before)) as f64 / 10_000.0);
                peak_mb.push(peak as f64 / (1024.0 * 1024.0));
                println!(
                    "preview fps={fps} round={} delivered_fps={:.2} cpu_ms={:.1} peak_working_set_mb={:.1}",
                    round + 1,
                    deliveries[round],
                    cpu_ms[round],
                    peak_mb[round]
                );
            }
            let mut sorted = deliveries.clone();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[2];
            let min = sorted[0];
            let max = sorted[4];
            println!("preview fps={fps} n=5 median={median:.2} min={min:.2} max={max:.2}");
            println!("preview fps={fps} cpu_ms rounds={cpu_ms:?}");
            println!("preview fps={fps} peak_mb rounds={peak_mb:?}");
        }
    }

    #[test]
    #[ignore = "本机 1080p JPEG 编码耗时测试，请以 --release --ignored --nocapture 运行"]
    fn benchmark_preview_1080p() {
        use std::time::Instant;
        fn measure<T: AsRef<[u8]>>(
            format: PixelFormat,
            name: &str,
            encode: impl Fn() -> Result<T, VideoError>,
        ) {
            let bytes = encode().unwrap().as_ref().len();
            #[cfg(windows)]
            let heap = {
                let (_, calls, size) = crate::capture_bench::allocations(|| encode().unwrap());
                format!(" allocs={calls} alloc_B={size}")
            };
            #[cfg(not(windows))]
            let heap = "";
            let mut times = [0.0; 15];
            for sample in &mut times {
                let begin = Instant::now();
                std::hint::black_box(encode().unwrap());
                *sample = begin.elapsed().as_secs_f64() * 1000.0;
            }
            times.sort_by(f64::total_cmp);
            println!(
                "{format:?} {name} q=80 n={} median={:.3}ms max={:.3}ms bytes={bytes}{heap}",
                times.len(),
                times[7],
                times[14]
            );
        }
        for format in [
            PixelFormat::Bgra8,
            PixelFormat::Nv12,
            PixelFormat::Yuy2,
            PixelFormat::Rgba8,
            PixelFormat::Gray8,
        ] {
            let frame = sample_frame(format, 1920, 1080);
            let (w, h) = preview_size(frame.width, frame.height);
            // 单测 YUV 目标尺寸采样，区分像素转换和整条编码路径的成本。
            if matches!(format, PixelFormat::Nv12 | PixelFormat::Yuy2) {
                measure(format, "RGB preview", || rgb_at_size(&frame, w, h));
            }
            measure(format, "image 1080p", || {
                portable_jpeg(&frame, frame.width, frame.height, 80)
            });
            measure(format, "image preview", || portable_jpeg(&frame, w, h, 80));
            #[cfg(windows)]
            measure(format, "WIC preview", || wic::encode(&frame, w, h, 80));
        }
    }

    fn rgb(frame: &RawFrame) -> Result<Vec<u8>, VideoError> {
        rgb_at_size(frame, frame.width, frame.height)
    }

    #[test]
    fn padded_bgra_yuy2_and_nv12() {
        let make = |format, planes, bytes: &[u8]| {
            Pixels {
                width: 2,
                height: 2,
                format,
                planes,
                bytes: Arc::from(bytes),
            }
            .frame("test", 1, 1, 0)
        };
        let bgra = make(
            PixelFormat::Bgra8,
            vec![PlaneLayout {
                offset: 0,
                stride: 10,
            }],
            &[1, 2, 3, 0, 4, 5, 6, 0, 99, 99, 7, 8, 9, 0, 10, 11, 12, 0],
        );
        assert_eq!(rgb(&bgra).unwrap(), [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
        let yuy2 = make(
            PixelFormat::Yuy2,
            vec![PlaneLayout {
                offset: 0,
                stride: 6,
            }],
            &[16, 128, 235, 128, 5, 4, 235, 128, 16, 128],
        );
        assert_eq!(
            rgb(&yuy2).unwrap(),
            [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0]
        );
        let nv12 = make(
            PixelFormat::Nv12,
            vec![
                PlaneLayout {
                    offset: 0,
                    stride: 4,
                },
                PlaneLayout {
                    offset: 8,
                    stride: 4,
                },
            ],
            &[81, 81, 8, 9, 81, 81, 4, 5, 90, 240],
        );
        assert_eq!(rgb(&nv12).unwrap(), [255, 0, 0].repeat(4));
    }
}
