use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bdsp_actions::ocr_panels::{
    NotesRegions, PanelOcr, PanelOcrError, SummaryNavigationTiming, SummaryPage, SummaryRegions,
    TextInk, TextRegion,
};
use bdsp_rng::species::{CHARACTERISTICS, NATURES};
use video_hub::{PixelFormat, PlaneLayout, RawFrame, RectPx};
use vision_ops::ocr::{MockOcrEngine, OcrPath};

fn rect(x: u32, y: u32, w: u32, h: u32) -> RectPx {
    RectPx { x, y, w, h }
}

fn frame(seq: u64, width: u32, height: u32) -> Arc<RawFrame> {
    Arc::new(RawFrame {
        source_id: "OCR 回放".to_owned(),
        frame_id: seq,
        frame_seq: seq,
        video_generation: 1,
        captured_at_ms: seq * 50,
        width,
        height,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: width as usize * 4,
        }],
        bytes: vec![seq as u8; width as usize * height as usize * 4].into(),
    })
}

fn regions() -> SummaryRegions {
    SummaryRegions {
        notes: NotesRegions::default(),
        stats: [rect(20, 20, 10, 10); 6],
        ability: None,
        gender: None,
        shiny_mark: None,
    }
}

#[test]
fn note_crop_missing_characteristic_uses_full_frame_without_overwriting_nature() {
    // SPEC-27: 相遇地点换行后个性离开固定框，仍须从同一张笔记页补回。
    let mut regions = regions();
    regions.notes.nature = Some(TextRegion {
        region: rect(3, 4, 12, 6),
        ink: TextInk::Any,
    });
    regions.notes.characteristic = Some(TextRegion {
        region: rect(3, 20, 14, 6),
        ink: TextInk::Any,
    });
    let engine = MockOcrEngine::new(|image, _| {
        let text = match image.width() {
            12 => "固执",
            14 => "遇见了它",
            64 => "训练家笔记\n自大的性格\n在草丛里\n经常睡午觉",
            10 => "90",
            width => panic!("意外 OCR 图像宽度 {width}"),
        };
        Ok((text.into(), 0.99))
    });
    let summary = PanelOcr::new(&engine, 0.8, &|| false)
        .unwrap()
        .read_pokemon_summary(
            &regions,
            |_, last| Ok(frame(last.map_or(1, |last| last.frame_seq + 1), 64, 64)),
            || Ok(()),
        )
        .unwrap();
    assert_eq!(summary.nature.map(|i| NATURES[i as usize]), Some("固执"));
    assert_eq!(
        summary.characteristic.map(|i| CHARACTERISTICS[i as usize]),
        Some("经常睡午觉")
    );
}

#[test]
fn small_frame_expansion_never_passes_a_full_image_to_stat_ocr() {
    // SPEC-27: 能力值扩框即使在小画面贴边，也不得把等级或 PP 等数字带入全图识别。
    let mut regions = regions();
    regions.stats = [rect(6, 6, 12, 12); 6];
    let captures = Cell::new(0);
    let engine = MockOcrEngine::new(|image, _| {
        assert_ne!((image.width(), image.height()), (24, 24));
        Ok((String::new(), 0.99))
    });
    assert_eq!(
        PanelOcr::new(&engine, 0.8, &|| false)
            .unwrap()
            .read_pokemon_summary(
                &regions,
                |_, last| {
                    captures.set(captures.get() + 1);
                    Ok(frame(last.map_or(1, |last| last.frame_seq + 1), 24, 24))
                },
                || Ok(()),
            ),
        Err(PanelOcrError::StatsUnreadable)
    );
    assert_eq!(captures.get(), 4);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Attempt {
    Unreadable,
    DigitDrop,
    Rejected,
    Accepted,
}

#[derive(Debug, PartialEq)]
enum Step {
    Capture(SummaryPage, Option<u64>),
    Right,
    Wait(u64),
    Lookup(u64),
}

#[test]
fn retries_ocr_and_reverse_lookup_in_one_bounded_loop() {
    use Attempt::*;
    // SPEC-27: 每种失败都只重拍能力页，取得新帧，且必须等满 500 ms。
    for first in [Unreadable, DigitDrop, Rejected, Accepted] {
        for second in [Unreadable, DigitDrop, Rejected, Accepted] {
            for third in [Unreadable, DigitDrop, Rejected, Accepted] {
                let attempts = [first, second, third];
                let events = RefCell::new(Vec::new());
                let reads = AtomicUsize::new(0);
                let engine = MockOcrEngine::new(move |image, path| {
                    let level = usize::from(image.bytes()[0]) - 2;
                    assert_eq!(path, OcrPath::RecOnly);
                    let side = [10, 18, 26][level];
                    assert_eq!((image.width(), image.height()), (side, side));
                    let index = reads.fetch_add(1, Ordering::Relaxed);
                    let text = match attempts[level] {
                        Unreadable => "",
                        DigitDrop => ["120", "8", "90", "95", "85", "80"][index % 6],
                        Rejected => "86",
                        Accepted => "88",
                    };
                    if attempts[level] == Unreadable {
                        reads.fetch_sub(1, Ordering::Relaxed);
                    }
                    Ok((text.into(), 0.99))
                });
                let result = PanelOcr::new(&engine, 0.8, &|| false)
                    .unwrap()
                    .read_pokemon_summary_checked(
                        &regions(),
                        |page, last| {
                            events
                                .borrow_mut()
                                .push(Step::Capture(page, last.map(|f| f.frame_seq)));
                            Ok(frame(last.map_or(1, |last| last.frame_seq + 1), 64, 64))
                        },
                        || {
                            events.borrow_mut().push(Step::Right);
                            Ok(())
                        },
                        |ms| {
                            events.borrow_mut().push(Step::Wait(ms));
                            Ok(())
                        },
                        |summary| {
                            assert_eq!(summary.notes_frame.frame_id, 1);
                            let id = summary.stats_frame.frame_id;
                            events.borrow_mut().push(Step::Lookup(id));
                            Ok((summary.stats == [88; 6]).then_some(id))
                        },
                    );
                let mut expected = vec![Step::Capture(SummaryPage::Notes, None), Step::Right];
                let mut expected_result = Err(PanelOcrError::StatsUnreadable);
                for (index, attempt) in attempts.into_iter().enumerate() {
                    let id = index as u64 + 2;
                    if index != 0 {
                        expected.push(Step::Wait(500));
                    }
                    expected.push(Step::Capture(SummaryPage::Stats, Some(id - 1)));
                    match attempt {
                        Accepted => {
                            expected.push(Step::Lookup(id));
                            expected_result = Ok(Some(id));
                            break;
                        }
                        Rejected => {
                            expected.push(Step::Lookup(id));
                            expected_result = Ok(None);
                        }
                        Unreadable | DigitDrop => {}
                    }
                }
                assert_eq!(result, expected_result, "{attempts:?}");
                assert_eq!(events.into_inner(), expected, "{attempts:?}");
            }
        }
    }
}

#[test]
fn partial_notes_skip_unconfigured_fields_and_reject_ambiguous_fallback() {
    let note = TextRegion {
        region: rect(4, 4, 12, 6),
        ink: TextInk::Any,
    };
    let input = frame(1, 64, 64);
    let reads = AtomicUsize::new(0);
    let engine = MockOcrEngine::new(move |image, path| {
        assert_eq!((image.width(), path), (12, OcrPath::RecOnly));
        assert_eq!(reads.fetch_add(1, Ordering::Relaxed), 0);
        Ok(("内敛".into(), 0.99))
    });
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    assert_eq!(
        ocr.read_notes_partial(&input, NotesRegions::default())
            .unwrap(),
        (None, None)
    );
    let result = ocr
        .read_notes_partial(
            &input,
            NotesRegions {
                nature: Some(note),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(result.0.map(|i| NATURES[i as usize]), Some("内敛"));
    assert_eq!(result.1, None);

    // SPEC-27: 全图只认唯一且高置信度的标准个性词，重复命中同一个词没有歧义。
    for (text, confidence, expected) in [
        (
            "自大的性格\n遇见了它\n經常睡午覺。\n經常睡午覺。",
            0.99,
            Some("经常睡午觉"),
        ),
        ("經常睡午覺。\n喜歡胡鬧。", 0.99, None),
        ("經常睡午覺。", 0.5, None),
        ("經常睡午", 0.99, None),
    ] {
        let engine = MockOcrEngine::new(move |image, path| {
            assert_eq!((image.width(), path), (64, OcrPath::DetRec));
            Ok((text.into(), confidence))
        });
        let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
        let result = ocr
            .read_notes_partial(
                &input,
                NotesRegions {
                    // 灰底没有红字，不能只因识别框已配置就认定其内容可信。
                    characteristic: Some(TextRegion {
                        ink: TextInk::Red,
                        ..note
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(result.0, None);
        assert_eq!(result.1.map(|i| CHARACTERISTICS[i as usize]), expected);
    }

    let engine = MockOcrEngine::new(|image, path| {
        let text = match (image.width(), path) {
            (45, OcrPath::DetRec) => "相遇地点\n其他信息",
            (64, OcrPath::DetRec) => "训练家笔记\n温和的性格。\n有一点点固执。",
            _ => panic!("出现额外笔记识别"),
        };
        Ok((text.into(), 0.99))
    });
    let result = PanelOcr::new(&engine, 0.8, &|| false)
        .unwrap()
        .read_notes_partial(
            &input,
            NotesRegions {
                panel: Some(rect(0, 0, 45, 45)),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(result.0.map(|i| NATURES[i as usize]), Some("温和"));
    assert_eq!(
        result.1.map(|i| CHARACTERISTICS[i as usize]),
        Some("有一点点固执")
    );
}

#[test]
fn partial_stats_test_every_subset_without_requiring_six_boxes() {
    // SPEC-27: 手动输入的任何框子集都只读取已配置项，HP 仍取斜线后的最大值。
    let input = frame(1, 120, 120);
    for mask in 0_u8..64 {
        let regions = std::array::from_fn(|index| {
            (mask & (1 << index) != 0).then_some(rect(20 + index as u32, 20, 10 + index as u32, 10))
        });
        let engine = MockOcrEngine::new(move |image, path| {
            assert_eq!(path, OcrPath::RecOnly);
            let index = image.width() - 10;
            assert!(mask & (1 << index) != 0);
            let value = if index == 0 {
                "HP 20/120".into()
            } else {
                (50 + index).to_string()
            };
            Ok((value, 0.99))
        });
        let actual = PanelOcr::new(&engine, 0.8, &|| false)
            .unwrap()
            .read_stats_partial(&input, regions)
            .unwrap();
        let expected = std::array::from_fn(|index| {
            regions[index].map(|_| if index == 0 { 120 } else { 50 + index as u16 })
        });
        assert_eq!(actual, expected, "{mask:06b}");
    }
}

#[test]
fn expansions_respect_each_edge_and_never_ocr_the_entire_stats_frame() {
    // SPEC-27: 覆盖最小像素与比例扩框、左上和右下贴边及可能扩至全图的 ROI。
    for (width, height) in [(24_u32, 24_u32), (100, 130), (260, 240)] {
        let input = frame(1, width, height);
        for w in [1, 10, 34, 50, width - 1]
            .into_iter()
            .filter(|w| *w < width)
        {
            for h in [1, 17, 33, 58, height - 1]
                .into_iter()
                .filter(|h| *h < height)
            {
                for (x, y) in [
                    (0, 0),
                    (width - w, 0),
                    (0, height - h),
                    (width - w, height - h),
                    ((width - w) / 2, (height - h) / 2),
                ] {
                    let calls = AtomicUsize::new(0);
                    let engine = MockOcrEngine::new(move |image, path| {
                        let level = calls.fetch_add(1, Ordering::Relaxed) as u32;
                        assert_eq!(path, OcrPath::RecOnly);
                        let (part, min_px) = [(0, 0), (12, 4), (24, 8)][level as usize];
                        let dx = (w * part).div_ceil(100).max(min_px);
                        let dy = (h * part).div_ceil(100).max(min_px);
                        let max_w = w + x.min(dx) + (width - x - w).min(dx);
                        let max_h = h + y.min(dy) + (height - y - h).min(dy);
                        let read = (image.width(), image.height());
                        assert_ne!(read, (width, height));
                        if (max_w, max_h) == (width, height) {
                            assert!((w..=max_w).contains(&read.0));
                            assert!((h..=max_h).contains(&read.1));
                        } else {
                            assert_eq!(read, (max_w, max_h));
                        }
                        Ok((if level == 2 { "120" } else { "" }.into(), 0.99))
                    });
                    let mut rois = [None; 6];
                    rois[0] = Some(rect(x, y, w, h));
                    let actual = PanelOcr::new(&engine, 0.8, &|| false)
                        .unwrap()
                        .read_stats_partial(&input, rois)
                        .unwrap();
                    assert_eq!(actual, [Some(120), None, None, None, None, None]);
                }
            }
        }
        let engine = MockOcrEngine::new(|_, _| panic!("能力页不允许用全图"));
        let roi = rect(0, 0, width, height);
        let result = PanelOcr::new(&engine, 0.8, &|| false)
            .unwrap()
            .read_stats_partial(&input, [Some(roi), None, None, None, None, None]);
        assert_eq!(result, Err(PanelOcrError::InvalidRegion(roi)));
    }
}

#[test]
fn standard_lease_timing_rejects_frames_taken_before_each_deadline() {
    use bdsp_actions::{
        controller_port::{ControllerPort, HatDir, MockEasyConTransport, SwitchReport},
        timing::{ActionContext, ClockFns, FrameCursor},
    };
    use std::{num::NonZeroUsize, sync::atomic::AtomicU64, time::Duration};
    use video_hub::{FrameHub, LatestFrameHub};

    let hub = LatestFrameHub::new(NonZeroUsize::new(1).unwrap());
    let now = AtomicU64::new(0);
    let reports_at_neutral = AtomicU64::new(0);
    let mock = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM23", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let start = mock.reports().len();
    // SPEC-27: 稳定前一毫秒的在途画面应丢弃；反查 0 候选后从等待终点重新取帧。
    let mut frames = Vec::new();
    for (i, time) in [999, 1000, 3199, 3200, 3699, 3700].into_iter().enumerate() {
        let mut image = frame(i as u64 + 1, 64, 64);
        Arc::make_mut(&mut image).captured_at_ms = time;
        frames.push(image);
    }
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |delay: Duration| {
            let previous = now.fetch_add(delay.as_millis() as u64, Ordering::Relaxed);
            if mock.reports().len() == start + 2 && reports_at_neutral.load(Ordering::Relaxed) == 0
            {
                reports_at_neutral.store(previous, Ordering::Relaxed);
            }
            let current = now.load(Ordering::Relaxed);
            for frame in &frames {
                if (previous + 1..=current).contains(&frame.captured_at_ms) {
                    hub.publish(Arc::clone(frame)).unwrap();
                }
            }
        },
    };
    let first = frames[1].key();
    let ctx = ActionContext::new(&clock, &|| false);
    let engine = MockOcrEngine::fixed("80", 0.99);
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    let mut checked = Vec::new();
    let result = ocr
        .read_pokemon_summary_checked_with_lease(
            &regions(),
            ctx,
            &mut FrameCursor::new(&hub, 1),
            &lease,
            SummaryNavigationTiming::spec27(1250),
            |summary| {
                assert_eq!(summary.notes_frame, first);
                checked.push((ctx.now_ms(), summary.stats_frame.frame_id));
                Ok((checked.len() == 2).then_some(summary.stats))
            },
        )
        .unwrap();
    assert_eq!(result, Some([80; 6]));
    assert_eq!(checked, [(3200, 4), (3700, 6)]);
    assert_eq!(reports_at_neutral.load(Ordering::Relaxed), 1200);
    assert_eq!(
        &mock.reports()[start..],
        [
            SwitchReport {
                hat: HatDir::Right,
                ..SwitchReport::NEUTRAL
            },
            SwitchReport::NEUTRAL
        ]
    );
}
