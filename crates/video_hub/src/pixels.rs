use std::sync::Arc;

use image::{ExtendedColorType, ImageFormat, codecs::jpeg::JpegEncoder};

use crate::{PixelFormat, PlaneLayout, RawFrame, VideoError, worker::backend};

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

pub(crate) fn rgb(frame: &RawFrame) -> Result<Vec<u8>, VideoError> {
    frame.validate_layout()?;
    let width = frame.width as usize;
    let height = frame.height as usize;
    let capacity = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(3))
        .ok_or(VideoError::InvalidFrame)?;
    let mut output = Vec::new();
    output.try_reserve_exact(capacity).map_err(backend)?;
    let row = |plane: usize, y: usize| frame.planes[plane].offset + y * frame.planes[plane].stride;
    for y in 0..height {
        let first = row(0, y);
        for x in 0..width {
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

pub(crate) fn jpeg(frame: &RawFrame, quality: u8) -> Result<Arc<[u8]>, VideoError> {
    let mut output = Vec::new();
    JpegEncoder::new_with_quality(&mut output, quality)
        .encode(
            &rgb(frame)?,
            frame.width,
            frame.height,
            ExtendedColorType::Rgb8,
        )
        .map_err(backend)?;
    Ok(output.into())
}

#[cfg(test)]
mod tests {
    use super::*;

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
