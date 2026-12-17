use super::*;

fn lcg_rgb(seed: u32, width: u32, height: u32, gradient: bool) -> Vec<u8> {
    let len = width as usize * height as usize * 3;
    if gradient {
        let mut out = Vec::with_capacity(len);
        for y in 0..height {
            for x in 0..width {
                out.push(((x.wrapping_mul(7) + y.wrapping_mul(3) + seed) & 0xff) as u8);
                out.push(((x.wrapping_mul(11) + y.wrapping_mul(5) + seed * 3) & 0xff) as u8);
                out.push(((x.wrapping_mul(13) + y.wrapping_mul(17) + seed * 7) & 0xff) as u8);
            }
        }
        return out;
    }
    let mut state = seed.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn assert_jpeg_matches_image(jpeg: &[u8], label: &str) {
    let expected_img = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
        .expect(label)
        .into_rgba8();
    let (ew, eh) = expected_img.dimensions();
    let expected = expected_img.into_raw();

    let fast = decode_jpeg_rgba(jpeg).unwrap_or_else(|| panic!("{label}: YCbCr 快速路径应命中"));
    assert_eq!((fast.width, fast.height), (ew, eh), "{label}: 宽高不一致");
    assert_eq!(fast.format, PixelFormat::Rgba8, "{label}: 像素格式不一致");
    assert_eq!(
        fast.planes,
        vec![PlaneLayout {
            offset: 0,
            stride: ew as usize * 4,
        }],
        "{label}: 行距不一致"
    );
    assert_eq!(
        fast.bytes.as_slice(),
        expected.as_slice(),
        "{label}: RGBA 字节不一致"
    );
}

#[test]
fn pa1_ycbcr_jpeg_fast_path_matches_image_bytes() {
    let qualities = [10u8, 50, 80, 95, 100];
    for seed in 1u32..=48 {
        let width = (seed * 17) % 64 + 1;
        let height = (seed * 29) % 64 + 1;
        let quality = qualities[seed as usize % qualities.len()];
        for gradient in [false, true] {
            let rgb = lcg_rgb(seed, width, height, gradient);
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode(&rgb, width, height, ExtendedColorType::Rgb8)
                .unwrap();
            assert_jpeg_matches_image(
                &jpeg,
                &format!("PA1 seed={seed} {width}x{height} q={quality} grad={gradient}"),
            );
        }
    }

    // 1920x1080 典型采集分辨率。
    let rgb = lcg_rgb(42, 1920, 1080, true);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode(&rgb, 1920, 1080, ExtendedColorType::Rgb8)
        .unwrap();
    assert_jpeg_matches_image(&jpeg, "PA1 1920x1080 q=80");
}

#[cfg(windows)]
fn wic_encode_subsampling(
    rgb: &[u8],
    width: u32,
    height: u32,
    subsampling: u8,
) -> Result<Vec<u8>, String> {
    use std::ptr;
    use windows::{
        Win32::{
            Foundation::HGLOBAL,
            Graphics::Imaging::*,
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_END, STREAM_SEEK_SET,
                    StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2},
                },
                Variant::{VARIANT, VT_UI1},
            },
        },
        core::{PWSTR, w},
    };
    let _apartment = crate::worker::Apartment::enter().map_err(|e| format!("{e:?}"))?;
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())?;
        let bitmap = factory
            .CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat24bppRGB, width * 3, rgb)
            .map_err(|e| e.to_string())?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(|e| e.to_string())?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())
            .map_err(|e| e.to_string())?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| e.to_string())?;
        let (mut target, mut options) = (None, None);
        encoder
            .CreateNewFrame(&mut target, &mut options)
            .map_err(|e| e.to_string())?;
        let options = options.ok_or_else(|| "missing options".to_string())?;
        let property = PROPBAG2 {
            pstrName: PWSTR(w!("JpegYCrCbSubsampling").as_ptr().cast_mut()),
            vt: VT_UI1,
            ..Default::default()
        };
        let _ = options.Write(1, &property, &VARIANT::from(subsampling));
        let target = target.ok_or_else(|| "missing target".to_string())?;
        target.Initialize(&options).map_err(|e| e.to_string())?;
        target.SetSize(width, height).map_err(|e| e.to_string())?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        target
            .SetPixelFormat(&mut format)
            .map_err(|e| e.to_string())?;
        let converted = WICConvertBitmapSource(&format, &bitmap).map_err(|e| e.to_string())?;
        target
            .WriteSource(&converted, ptr::null())
            .map_err(|e| e.to_string())?;
        target.Commit().map_err(|e| e.to_string())?;
        encoder.Commit().map_err(|e| e.to_string())?;
        let mut size = 0u64;
        stream
            .Seek(0, STREAM_SEEK_END, Some(&mut size))
            .map_err(|e| e.to_string())?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| e.to_string())?;
        let size = u32::try_from(size).map_err(|e| e.to_string())?;
        let mut bytes = vec![0u8; size as usize];
        let mut read = 0u32;
        stream
            .Read(bytes.as_mut_ptr().cast(), size, Some(&mut read))
            .ok()
            .map_err(|e| e.to_string())?;
        assert_eq!(read, size);
        Ok(bytes)
    }
}

#[cfg(windows)]
#[test]
fn pa2_wic_subsampling_modes_match_image_bytes() {
    for (width, height) in [(17, 13), (32, 24), (63, 45)] {
        let rgb = lcg_rgb(width * 31 + height, width, height, false);
        for subsampling in [1u8, 2, 3, 4] {
            let jpeg = wic_encode_subsampling(&rgb, width, height, subsampling).unwrap();
            assert_jpeg_matches_image(
                &jpeg,
                &format!("PA2 WIC subsampling={subsampling} {width}x{height}"),
            );
        }
    }
}

#[test]
fn pa3_grayscale_and_corrupt_jpeg_fall_back_to_image_identically() {
    let luma: Vec<u8> = (0..19 * 13).map(|i| (i * 29) as u8).collect();
    let mut gray_jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut gray_jpeg, 80)
        .encode(&luma, 19, 13, ExtendedColorType::L8)
        .unwrap();
    assert!(
        decode_jpeg_rgba(&gray_jpeg).is_none(),
        "灰度 JPEG 必须返回 None 退回 image"
    );
    let fallback = Pixels::from_image(&gray_jpeg, Some(ImageFormat::Jpeg)).unwrap();
    let expected = image::load_from_memory_with_format(&gray_jpeg, ImageFormat::Jpeg)
        .unwrap()
        .into_rgba8()
        .into_raw();
    assert_eq!(fallback.bytes.as_slice(), expected.as_slice());

    // 损坏数据与头部截断均保留 image 原始错误；扫描中段截断在非严格模式下与 image 结论一致。
    let rgb = lcg_rgb(7, 32, 24, false);
    let mut valid = Vec::new();
    JpegEncoder::new_with_quality(&mut valid, 80)
        .encode(&rgb, 32, 24, ExtendedColorType::Rgb8)
        .unwrap();
    let truncated_header = &valid[..16.min(valid.len() / 4)];
    for broken in [&[0xffu8, 0xd8, 0xff][..], truncated_header] {
        assert!(decode_jpeg_rgba(broken).is_none());
        let expected_err =
            backend(image::load_from_memory_with_format(broken, ImageFormat::Jpeg).unwrap_err());
        let actual_err = Pixels::from_image(broken, Some(ImageFormat::Jpeg))
            .err()
            .expect("损坏 JPEG 必须返回错误");
        assert_eq!(actual_err, expected_err);
    }
    let truncated_body = &valid[..valid.len() / 2];
    let expected_body = image::load_from_memory_with_format(truncated_body, ImageFormat::Jpeg)
        .map(|img| img.into_rgba8().into_raw())
        .map_err(backend);
    let actual_body =
        Pixels::from_image(truncated_body, Some(ImageFormat::Jpeg)).map(|p| p.bytes.to_vec());
    assert_eq!(actual_body, expected_body);
}
