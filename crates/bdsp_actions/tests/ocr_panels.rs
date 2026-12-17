use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use bdsp_actions::ocr_panels::{
    NotesRegions, OcrMissCache, PanelGender, PanelOcr, PanelOcrError, ShinyMark, SummaryPage,
    SummaryRegions, TextInk, TextRegion,
};
use bdsp_rng::species::{CHARACTERISTICS, NATURES};
use video_hub::{
    CaptureSource, PixelFormat, PlaneLayout, RawFrame, RectPx,
    synthetic::{Fault, SyntheticSource},
};
use vision_ops::ocr::{MockOcrEngine, OcrError, OcrPath};

fn rect(x: u32, y: u32, w: u32, h: u32) -> RectPx {
    RectPx { x, y, w, h }
}

fn frame(seq: u64, draw: impl Fn(u32, u32) -> [u8; 3]) -> Arc<RawFrame> {
    let (width, height) = (200, 160);
    let mut bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let [r, g, b] = draw(x, y);
            bytes.extend_from_slice(&[b, g, r, 255]);
        }
    }
    Arc::new(RawFrame {
        source_id: "录制的面板".to_owned(),
        frame_id: seq,
        frame_seq: seq,
        video_generation: 4,
        captured_at_ms: 50 * seq,
        width,
        height,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: width as usize * 4,
        }],
        bytes: bytes.into(),
    })
}

fn summary_regions() -> SummaryRegions {
    SummaryRegions {
        notes: NotesRegions::default(),
        stats: std::array::from_fn(|i| rect(20 + 20 * i as u32, 30, 10, 10)),
        ability: None,
        gender: None,
        shiny_mark: None,
    }
}

#[test]
fn reads_red_notes_and_flips_once_then_rephotographs_for_expansion_and_digit_drop() {
    // 场景语料双页 OCR 行序及六维 ROI。先重放掉位结果，再重放切边，最后恢复完整值。
    let notes = frame(1, |x, y| {
        if (4..12).contains(&x) && (10..22).contains(&y) {
            [220, 20, 30] // 红色上端（HSV 色相接近 179）
        } else if (4..12).contains(&x) && (110..122).contains(&y) {
            [220, 30, 20] // 红色下端（HSV 色相接近 0）
        } else {
            [255; 3]
        }
    });
    let stats1 = frame(2, |_, _| [2; 3]);
    let stats2 = frame(3, |_, _| [3; 3]);
    let stats3 = frame(4, |x, y| {
        if (61..66).contains(&y) && x == 161 {
            [0, 40, 210]
        } else {
            [4; 3]
        }
    });
    let mut regions = summary_regions();
    regions.notes.panel = Some(rect(0, 0, 100, 140));
    regions.ability = Some(TextRegion {
        region: rect(140, 60, 10, 10),
        ink: TextInk::Any,
    });
    regions.gender = Some(TextRegion {
        region: rect(160, 60, 10, 10),
        ink: TextInk::Blue,
    });
    regions.shiny_mark = Some(TextRegion {
        region: rect(180, 60, 10, 10),
        ink: TextInk::Any,
    });
    let reads = Arc::new(AtomicUsize::new(0));
    let engine = MockOcrEngine::new({
        let reads = reads.clone();
        move |image, path| {
            let index = reads.fetch_add(1, Ordering::Relaxed);
            let (width, height) = (image.width(), image.height());
            let text = match index {
                0 => {
                    assert_eq!((width, height, path), (100, 16, OcrPath::RecOnly));
                    assert_eq!(&image.bytes()[..4], &[255; 4]);
                    let mark = (2 * width as usize + 4) * 4;
                    assert_eq!(&image.bytes()[mark..mark + 4], &[0, 0, 0, 255]);
                    "自大的性格。"
                }
                1 => {
                    assert_eq!((width, height, path), (100, 110, OcrPath::DetRec));
                    "自大的性格。\n命中注定般地遇見了當時Lv.30的它。\n經常睡午覺。"
                }
                2..=7 => {
                    assert_eq!(
                        (width, height, path, image.bytes()[0]),
                        (10, 10, OcrPath::RecOnly, 2)
                    );
                    ["108", "6", "65", "74", "74", "9"][index - 2]
                }
                8 => {
                    assert_eq!((width, height, image.bytes()[0]), (18, 18, 3));
                    "" // 左边数字缺失，必须重拍。
                }
                9..=14 => {
                    assert_eq!((width, height, image.bytes()[0]), (26, 26, 4));
                    [
                        "HP １０１／１０８",
                        "攻擊66",
                        "防禦65",
                        "特攻74",
                        "特防74",
                        "速度79",
                    ][index - 9]
                }
                15 => "特性：茂盛",
                16 => {
                    assert_eq!(&image.bytes()[..4], &[255; 4]);
                    assert_eq!(&image.bytes()[44..48], &[0, 0, 0, 255]);
                    "♂"
                }
                17 => "★",
                _ => panic!("出现额外的 OCR 请求"),
            };
            Ok((text.to_owned(), 0.99))
        }
    });
    let events = RefCell::new(Vec::new());
    let result = PanelOcr::new(&engine, 0.8, &|| false)
        .unwrap()
        .read_pokemon_summary(
            &regions,
            |page, after| {
                events.borrow_mut().push((page, after.map(|f| f.frame_seq)));
                Ok(match (page, after.map(|f| f.frame_seq)) {
                    (SummaryPage::Notes, None) => notes.clone(),
                    (SummaryPage::Stats, Some(1)) => stats1.clone(),
                    (SummaryPage::Stats, Some(2)) => stats2.clone(),
                    (SummaryPage::Stats, Some(3)) => stats3.clone(),
                    _ => panic!("出现额外截图"),
                })
            },
            || {
                assert_eq!(reads.load(Ordering::Relaxed), 2);
                assert_eq!(*events.borrow(), [(SummaryPage::Notes, None)]);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        *events.borrow(),
        [
            (SummaryPage::Notes, None),
            (SummaryPage::Stats, Some(1)),
            (SummaryPage::Stats, Some(2)),
            (SummaryPage::Stats, Some(3)),
        ]
    );
    assert_eq!(reads.load(Ordering::Relaxed), 18);
    assert_eq!(result.notes_frame, notes.key());
    assert_eq!(result.stats_frame, stats3.key());
    assert_eq!(result.stats, [108, 66, 65, 74, 74, 79]);
    assert_eq!(result.nature.map(|n| NATURES[n as usize]), Some("自大"));
    assert_eq!(
        result.characteristic.map(|c| CHARACTERISTICS[c as usize]),
        Some("经常睡午觉")
    );
    assert_eq!(result.ability.as_deref(), Some("茂盛"));
    assert_eq!(result.gender, Some(PanelGender::Male));
    assert_eq!(result.shiny_mark, Some(ShinyMark::Present));
}

#[test]
fn supports_configured_note_rois_and_low_level_stats_after_expansion() {
    let mut regions = summary_regions();
    // 首框贴住左上角，扩框只向右侧和下侧生长。
    regions.stats[0] = rect(0, 0, 10, 10);
    regions.notes.nature = Some(TextRegion {
        region: rect(1, 1, 10, 10),
        ink: TextInk::Red,
    });
    regions.notes.characteristic = Some(TextRegion {
        region: rect(1, 15, 10, 10),
        ink: TextInk::Any,
    });
    let engine = MockOcrEngine::new({
        let reads = AtomicUsize::new(0);
        move |image, path| {
            assert_eq!(path, OcrPath::RecOnly);
            let index = reads.fetch_add(1, Ordering::Relaxed);
            let text = match index {
                0 => " 內 斂的性格 ",
                1 => "經常睡午。", // 缺一字仍可吸附到唯一词表候选。
                2 => "18 20",      // 被裁坏的 HP 不能合并为一个值。
                3..=8 => {
                    let size = if index == 3 { 14 } else { 18 };
                    assert_eq!((image.width(), image.height()), (size, size));
                    ["HP 18/20", "攻击11", "防御10", "特攻11", "特防9", "速度11"][index - 3]
                }
                _ => panic!("额外 OCR 请求"),
            };
            Ok((text.to_owned(), 0.99))
        }
    });
    let result = PanelOcr::new(&engine, 0.8, &|| false)
        .unwrap()
        .read_pokemon_summary(
            &regions,
            |_, after| {
                Ok(frame(after.map_or(1, |f| f.frame_seq + 1), |_, _| {
                    [220, 20, 30]
                }))
            },
            || Ok(()),
        )
        .unwrap();
    assert_eq!(result.stats, [20, 11, 10, 11, 9, 11]);
    assert_eq!(result.nature.map(|n| NATURES[n as usize]), Some("内敛"));
    assert_eq!(
        result.characteristic.map(|c| CHARACTERISTICS[c as usize]),
        Some("经常睡午觉")
    );
    assert_eq!(result.stats_frame.frame_id, 3);
}

#[test]
fn falls_back_to_note_line_order_without_red() {
    let mut regions = summary_regions();
    regions.notes.panel = Some(rect(0, 0, 100, 140));
    let engine = MockOcrEngine::new(|_, path| {
        let text = match path {
            OcrPath::DetRec => "冷靜的性格。\n遇見了它。\n經常睡午覺。\n喜歡苦味。",
            OcrPath::RecOnly => "11",
        };
        Ok((text.to_owned(), 0.99))
    });
    let result = PanelOcr::new(&engine, 0.8, &|| false)
        .unwrap()
        .read_pokemon_summary(
            &regions,
            |_, after| Ok(frame(after.map_or(1, |f| f.frame_seq + 1), |_, _| [120; 3])),
            || Ok(()),
        )
        .unwrap();
    assert_eq!(result.nature.map(|n| NATURES[n as usize]), Some("冷静"));
    assert_eq!(
        result.characteristic.map(|c| CHARACTERISTICS[c as usize]),
        Some("经常睡午觉")
    );
}

#[test]
fn retry_is_bounded_and_rejects_stale_or_reconnected_frames() {
    let mut source =
        SyntheticSource::color_bars("能力页回放", 4, 200, 160, 1000, Fault::None).unwrap();
    let calls = Cell::new(0);
    let engine = MockOcrEngine::fixed("", 0.99);
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    assert_eq!(
        ocr.read_pokemon_summary(
            &summary_regions(),
            |_, _| {
                calls.set(calls.get() + 1);
                Ok(source.next_frame(100)?)
            },
            || Ok(()),
        ),
        Err(PanelOcrError::StatsUnreadable)
    );
    assert_eq!(calls.get(), 4);
    let notes = source.next_frame(100).unwrap();
    assert_eq!(
        ocr.read_pokemon_summary(&summary_regions(), |_, _| Ok(notes.clone()), || Ok(())),
        Err(PanelOcrError::StaleFrame)
    );
    let mut next = source.next_frame(100).unwrap();
    Arc::make_mut(&mut next).video_generation += 1;
    assert_eq!(
        ocr.read_pokemon_summary(
            &summary_regions(),
            |page, _| Ok(if page == SummaryPage::Notes {
                notes.clone()
            } else {
                next.clone()
            }),
            || Ok(()),
        ),
        Err(PanelOcrError::VideoChanged)
    );
}

#[test]
fn cancellation_during_notes_ocr_prevents_navigation() {
    let stopped = Arc::new(AtomicBool::new(false));
    let engine = MockOcrEngine::new({
        let stopped = stopped.clone();
        move |_, _| {
            stopped.store(true, Ordering::Relaxed);
            Ok(("固执".to_owned(), 0.99))
        }
    });
    let mut regions = summary_regions();
    regions.notes.nature = Some(TextRegion {
        region: rect(1, 1, 10, 10),
        ink: TextInk::Any,
    });
    let calls = Cell::new(0);
    assert_eq!(
        PanelOcr::new(&engine, 0.8, &|| stopped.load(Ordering::Relaxed))
            .unwrap()
            .read_pokemon_summary(
                &regions,
                |_, _| {
                    calls.set(calls.get() + 1);
                    Ok(frame(1, |_, _| [0; 3]))
                },
                || panic!("停止后仍翻页"),
            ),
        Err(PanelOcrError::Cancelled)
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn cancellation_during_navigation_prevents_stats_capture() {
    let cancelled = Cell::new(false);
    let engine = MockOcrEngine::new(|_, _| panic!("停止后仍识别"));
    assert_eq!(
        PanelOcr::new(&engine, 0.8, &|| cancelled.get())
            .unwrap()
            .read_pokemon_summary(
                &summary_regions(),
                |page, _| {
                    assert_eq!(page, SummaryPage::Notes);
                    Ok(frame(1, |_, _| [0; 3]))
                },
                || {
                    cancelled.set(true);
                    Ok(())
                },
            ),
        Err(PanelOcrError::Cancelled)
    );
}

#[test]
fn navigation_failure_keeps_original_error_and_prevents_stats_capture() {
    let engine = MockOcrEngine::new(|_, _| panic!("翻页失败后仍识别"));
    let error = PanelOcrError::Navigation("手柄已断开".to_owned());
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    assert_eq!(
        ocr.read_pokemon_summary(
            &summary_regions(),
            |page, _| {
                assert_eq!(page, SummaryPage::Notes);
                Ok(frame(1, |_, _| [0; 3]))
            },
            || Err(error.clone()),
        ),
        Err(error)
    );
}

#[test]
fn dialogue_uses_detection_and_preserves_model_errors() {
    let frame = frame(1, |_, _| [255; 3]);
    let roi = rect(20, 100, 140, 30);
    let engine = MockOcrEngine::new(|_, path| {
        assert_eq!(path, OcrPath::DetRec);
        Ok(("出现了！\n去吧！".to_owned(), 0.95))
    });
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    assert_eq!(
        ocr.read_dialog_text(&frame, roi).unwrap().as_deref(),
        Some("出现了！\n去吧！")
    );
    let engine = MockOcrEngine::new(|_, _| Err(OcrError::WorkerStopped));
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    assert_eq!(
        ocr.read_dialog_text(&frame, roi),
        Err(PanelOcrError::Ocr(OcrError::WorkerStopped))
    );
}

#[test]
fn cached_dialogue_checks_cancel_before_a_cached_miss_is_returned() {
    let source = frame(1, |_, _| [255; 3]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let engine = MockOcrEngine::new(|_, _| Err(OcrError::Unreadable));
    let ocr = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    let mut cache = OcrMissCache::default();
    assert_eq!(
        ocr.read_dialog_text_cached(&source, rect(0, 0, 10, 10), "first", &mut cache),
        Ok(None)
    );

    cancelled.store(true, Ordering::Relaxed);
    let is_cancelled = || cancelled.load(Ordering::Relaxed);
    let ocr = PanelOcr::new(&engine, 0.8, &is_cancelled).unwrap();
    assert_eq!(
        ocr.read_dialog_text_cached(&source, rect(0, 0, 10, 10), "first", &mut cache),
        Err(PanelOcrError::Cancelled)
    );

    let checks = Arc::new(AtomicUsize::new(0));
    let seen = checks.clone();
    let cancel_after_crop = move || seen.fetch_add(1, Ordering::Relaxed) >= 1;
    let ocr = PanelOcr::new(&engine, 0.8, &cancel_after_crop).unwrap();
    let mut cache = OcrMissCache::default();
    assert_eq!(
        ocr.read_dialog_text_cached(&source, rect(0, 0, 10, 10), "second", &mut cache),
        Err(PanelOcrError::Cancelled)
    );
}

#[test]
fn dialogue_miss_cache_invalidates_on_pixels_region_stage_source_generation_hits_and_errors() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let engine = MockOcrEngine::new(move |_, _| {
        let call = seen.fetch_add(1, Ordering::Relaxed);
        match call {
            0..=5 => Err(OcrError::Unreadable),
            6..=7 => Ok(("命中".into(), 0.99)),
            8 => Err(OcrError::WorkerStopped),
            _ => Err(OcrError::Unreadable),
        }
    });
    let reader = PanelOcr::new(&engine, 0.8, &|| false).unwrap();
    let base = frame(1, |_, _| [255; 3]);
    let pixel_changed = frame(2, |_, _| [254; 3]);
    let mut source_changed = (*base).clone();
    source_changed.source_id = "另一来源".into();
    source_changed.frame_seq = 3;
    let mut generation_changed = (*base).clone();
    generation_changed.video_generation = 5;
    generation_changed.frame_seq = 4;
    let mut cache = OcrMissCache::default();
    let region = rect(0, 0, 10, 10);
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        reader.read_dialog_text_cached(&pixel_changed, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(
        reader.read_dialog_text_cached(&base, rect(1, 0, 10, 10), "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "other", &mut cache),
        Ok(None)
    );
    assert_eq!(
        reader.read_dialog_text_cached(&source_changed, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(
        reader.read_dialog_text_cached(&generation_changed, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 6);
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Ok(Some("命中".into()))
    );
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Ok(Some("命中".into()))
    );
    assert_eq!(calls.load(Ordering::Relaxed), 8);
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Err(PanelOcrError::Ocr(OcrError::WorkerStopped))
    );
    assert_eq!(
        reader.read_dialog_text_cached(&base, region, "stage", &mut cache),
        Ok(None)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 10);
}

#[test]
fn leased_navigation_waits_for_a_post_settle_frame_and_writes_right_once() {
    use bdsp_actions::{
        controller_port::{ControllerPort, HatDir, MockEasyConTransport, SwitchReport},
        ocr_panels::SummaryNavigationTiming,
        timing::{ActionContext, ClockFns, FrameCursor},
    };
    use std::{num::NonZeroUsize, sync::atomic::AtomicU64, time::Duration};
    use video_hub::{FrameHub, LatestFrameHub};

    let hub = LatestFrameHub::new(NonZeroUsize::new(1).unwrap());
    for _ in 1..4 {
        hub.advance_generation();
    }
    hub.publish(frame(1, |_, _| [1; 3])).unwrap();
    let transition = frame(2, |_, _| [2; 3]);
    let complete = frame(3, |_, _| [3; 3]);
    let now = AtomicU64::new(50);
    let clock = ClockFns {
        now_ms: || now.load(Ordering::Relaxed),
        sleep: |delay: Duration| {
            let advance = delay.as_millis() as u64;
            let previous = now.fetch_add(advance, Ordering::Relaxed);
            for frame in [&transition, &complete] {
                if (previous + 1..=previous + advance).contains(&frame.captured_at_ms) {
                    hub.publish(Arc::clone(frame)).unwrap();
                }
            }
        },
    };
    let cancelled = || false;
    let ctx = ActionContext::new(&clock, &cancelled);
    let mock = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM23", Box::new(mock.clone())).unwrap();
    let lease = port.acquire().unwrap();
    let report_start = mock.reports().len();
    let engine = MockOcrEngine::new(|image, _| {
        assert_eq!(image.bytes()[0], 3);
        Ok(("66".into(), 0.99))
    });
    let reader = PanelOcr::new(&engine, 0.5, &cancelled).unwrap();
    let summary = reader
        .read_pokemon_summary_with_lease(
            &summary_regions(),
            ctx,
            &mut FrameCursor::new(&hub, 4),
            &lease,
            SummaryNavigationTiming {
                right_hold_ms: 20,
                settle_ms: 40,
                frame_timeout_ms: 100,
            },
        )
        .unwrap();
    assert_eq!(summary.stats_frame, complete.key());
    assert_eq!(summary.stats, [66; 6]);
    assert_eq!(
        &mock.reports()[report_start..],
        &[
            SwitchReport {
                hat: HatDir::Right,
                ..SwitchReport::NEUTRAL
            },
            SwitchReport::NEUTRAL,
        ]
    );
}
