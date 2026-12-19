//! 伊机控 1.6.4a 方法 14（带透明遮罩的归一化平方差）与 OpenCV 4.12 对拍及属性。
//! 夹具由 OpenCV `matchTemplate(..., TM_SQDIFF_NORMED, mask)` 生成，图像由下方同一 LCG 重建。

use serde_json::Value;
use vision_ops::{image_label::*, pixel::*};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u8 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 56) as u8
    }
}

struct Case {
    template: Vec<u8>,
    search: Vec<u8>,
    tw: u32,
    th: u32,
    sw: u32,
    sh: u32,
}

/// 与夹具生成脚本逐字节相同的图像。
fn build(case: &Value, index: usize) -> Case {
    let get = |key: &str| case[key].as_u64().unwrap() as u32;
    let (tw, th, sw, sh) = (get("tw"), get("th"), get("sw"), get("sh"));
    let mut g = Lcg(case["seed"].as_u64().unwrap());
    let mut template = Vec::new();
    for _ in 0..tw * th {
        let (r, gg, b, a) = (g.next(), g.next(), g.next(), g.next());
        let alpha = if a < 70 {
            0
        } else if a < 90 {
            1
        } else {
            a
        };
        template.extend([r, gg, b, alpha]);
    }
    let mut search = Vec::new();
    for _ in 0..sw * sh {
        search.extend([g.next(), g.next(), g.next(), 255]);
    }
    if case["paste"].as_bool().unwrap() {
        let (ox, oy) = (index as u32 % (sw - tw + 1), index as u32 % (sh - th + 1));
        for y in 0..th {
            for x in 0..tw {
                let t = ((y * tw + x) * 4) as usize;
                if template[t + 3] != 0 {
                    let s = (((oy + y) * sw + ox + x) * 4) as usize;
                    search[s..s + 3].copy_from_slice(&template[t..t + 3]);
                }
            }
        }
    }
    if case["all_transparent"].as_bool().unwrap() {
        template.chunks_exact_mut(4).for_each(|p| p[3] = 0);
    }
    if case["black_search"].as_bool().unwrap() {
        search.chunks_exact_mut(4).for_each(|p| p[..3].fill(0));
    }
    Case {
        template,
        search,
        tw,
        th,
        sw,
        sh,
    }
}

fn run(case: &Case, dialect: LabelDialect) -> ImageLabelMatch {
    let view = ImageView::new(
        &case.search,
        case.sw,
        case.sh,
        PixelFormat::Rgba8,
        Plane {
            offset: 0,
            stride: case.sw as usize * 4,
        },
        None,
    )
    .unwrap();
    let template = RgbaImage::new(case.tw, case.th, case.template.clone()).unwrap();
    let range = Rect {
        x: 0,
        y: 0,
        width: case.sw,
        height: case.sh,
    };
    match_image_label_in(
        view,
        range,
        &template,
        SearchMethod::Reserved14,
        ExtendedMode::Compatible,
        dialect,
    )
    .unwrap()
}

#[test]
fn method_14_matches_opencv_masked_sqdiff_normed() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/masked-sqdiff-opencv.json")).unwrap();
    for (index, case) in fixture["cases"].as_array().unwrap().iter().enumerate() {
        let built = build(case, index);
        let result = run(&built, LabelDialect::EasyCon164a);
        let expected = case["degree"].as_f64().unwrap();
        // OpenCV 以单精度累加，整数精确求值与其差异远小于一个分数点。
        assert!(
            (result.score - expected).abs() < 1e-3,
            "第 {index} 组：{result:?} 对 OpenCV {expected}"
        );
        assert_eq!(
            result.location,
            (case["x"].as_i64().unwrap(), case["y"].as_i64().unwrap()),
            "第 {index} 组位置"
        );
        // 经典编号没有方法 14，保留既有脚本的零分语义。
        assert_eq!(
            run(&built, LabelDialect::Classic),
            ImageLabelMatch {
                location: (-1, -1),
                score: 0.0
            }
        );
    }
}

#[test]
fn transparent_pixels_never_change_the_score() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/masked-sqdiff-opencv.json")).unwrap();
    for (index, case) in fixture["cases"].as_array().unwrap().iter().enumerate() {
        let base = build(case, index);
        let before = run(&base, LabelDialect::EasyCon164a);
        for salt in 0..8u64 {
            // 改写模板透明像素的颜色：遮罩外的像素不参与，分数和位置都不变。
            let mut noisy = Case {
                template: base.template.clone(),
                search: base.search.clone(),
                ..base
            };
            let mut g = Lcg(salt * 7919 + index as u64);
            for pixel in noisy.template.chunks_exact_mut(4) {
                if pixel[3] == 0 {
                    pixel[..3].copy_from_slice(&[g.next(), g.next(), g.next()]);
                }
            }
            assert_eq!(
                run(&noisy, LabelDialect::EasyCon164a),
                before,
                "第 {index} 组"
            );
        }
    }
}

#[test]
fn pasted_opaque_template_scores_exactly_100_and_shifted_copy_scores_less() {
    let mut g = Lcg(42);
    for size in [(5u32, 4u32), (17, 9), (40, 30)] {
        let (tw, th) = size;
        let template: Vec<u8> = (0..tw * th)
            .flat_map(|_| [g.next(), g.next(), g.next(), 255])
            .collect();
        let (sw, sh) = (tw + 2, th + 2);
        let mut search = vec![0u8; (sw * sh * 4) as usize];
        for y in 0..th {
            for x in 0..tw {
                let t = ((y * tw + x) * 4) as usize;
                let s = (((y + 1) * sw + x + 1) * 4) as usize;
                search[s..s + 4].copy_from_slice(&template[t..t + 4]);
            }
        }
        let case = Case {
            template,
            search,
            tw,
            th,
            sw,
            sh,
        };
        let hit = run(&case, LabelDialect::EasyCon164a);
        assert_eq!((hit.location, hit.script_value()), ((1, 1), 100));
        // 普通与闪光模板互换：另一张模板的分数严格更低。
        let other = Case {
            template: case.template.iter().map(|v| v.wrapping_add(97)).collect(),
            search: case.search.clone(),
            ..case
        };
        assert!(run(&other, LabelDialect::EasyCon164a).score < hit.score);
    }
}

#[test]
fn alpha_presence_follows_the_encoded_file() {
    let image = RgbaImage::new(1, 1, vec![1, 2, 3, 255]).unwrap();
    assert!(image_has_alpha(&encode_png(&image).unwrap()).unwrap());
    assert!(!image_has_alpha(&encode_jpeg(&image, 90).unwrap()).unwrap());
    assert!(image_has_alpha(b"not an image").is_err());
}

/// FR-43：一次解码同时给出像素与透明通道，与分开调用的结果相同；截断的 JPEG 不再只凭文件头当作“无透明”。
#[test]
fn single_decode_reports_the_same_pixels_and_alpha_and_rejects_truncated_jpeg() {
    let mut g = Lcg(43);
    for trial in 0..40 {
        let (w, h) = (1 + u32::from(g.next() % 9), 1 + u32::from(g.next() % 9));
        let pixels: Vec<u8> = (0..w * h * 4)
            .map(|i| {
                if i % 4 == 3 && trial % 2 == 0 {
                    255
                } else {
                    g.next()
                }
            })
            .collect();
        let image = RgbaImage::new(w, h, pixels).unwrap();
        for bytes in [
            encode_png(&image).unwrap(),
            encode_jpeg(&image, 90).unwrap(),
        ] {
            let (decoded, alpha) = decode_image_with_alpha(&bytes).unwrap();
            assert_eq!(decoded, decode_image(&bytes).unwrap(), "{trial}");
            assert_eq!(alpha, image_has_alpha(&bytes).unwrap(), "{trial}");
        }
    }
    let image = RgbaImage::new(8, 8, vec![7; 256]).unwrap();
    let jpeg = encode_jpeg(&image, 90).unwrap();
    // 修复前：只看文件头，截断的 JPEG 返回 Ok(false)。
    let truncated = &jpeg[..jpeg.len() / 2];
    assert!(image_has_alpha(truncated).is_err());
    assert!(decode_image_with_alpha(truncated).is_err());
}

/// FR-43：全透明模板直接给出左上角、0 分，与逐位置计算的结果相同（每个位置都按最差值）。
#[test]
fn fully_transparent_template_scores_zero_at_the_origin() {
    let mut g = Lcg(14);
    for (sw, sh, tw, th) in [(3, 3, 1, 1), (40, 30, 5, 4), (1920, 1080, 64, 64)] {
        let case = Case {
            template: (0..tw * th * 4)
                .map(|i| if i % 4 == 3 { 0 } else { g.next() })
                .collect(),
            search: (0..sw * sh * 4).map(|_| g.next()).collect(),
            tw,
            th,
            sw,
            sh,
        };
        let hit = run(&case, LabelDialect::EasyCon164a);
        assert_eq!((hit.location, hit.score), ((0, 0), 0.0), "{sw}x{sh}");
    }
}
