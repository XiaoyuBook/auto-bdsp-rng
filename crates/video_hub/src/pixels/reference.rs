//! 逐像素中心采样和 BT.601 取整的逐字节对照。

use super::*;

fn yuv(y: u8, u: u8, v: u8) -> [u8; 3] {
    // 视频范围 BT.601。精度与一阶取整足以用于预览，原始帧字节保持原样。
    let y = (i32::from(y) - 16) * 298;
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    [y + 409 * v, y - 100 * u - 208 * v, y + 516 * u].map(|c| ((c + 128) >> 8).clamp(0, 255) as u8)
}

pub(super) fn rgb_at_size(
    frame: &RawFrame,
    out_width: u32,
    out_height: u32,
) -> Result<Vec<u8>, VideoError> {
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
