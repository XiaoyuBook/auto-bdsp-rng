//! SPEC-14/22：六位文本生成参照，用于逐行对照数值入口及公开筛选入口。

use super::*;

pub fn generate_ids(
    seed: SeedPair64,
    range: ScanRange,
    filter: IdFilter,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<IdRow>, ScanError> {
    scan(seed, range, cancel, |advances, mut rng| {
        let mut sidtid = static_draw(&mut rng);
        while sidtid == 0 {
            sidtid = static_draw(&mut rng);
        }
        let tid = sidtid as u16;
        let sid = (sidtid >> 16) as u16;
        let tsv = (tid ^ sid) >> 4;
        let display_tid = sidtid % 1_000_000;
        if filter.tid.is_some_and(|value| value != tid)
            || filter.sid.is_some_and(|value| value != sid)
            || filter.tsv.is_some_and(|value| value != tsv)
            || filter.display_tid.is_some_and(|value| value != display_tid)
        {
            return None;
        }
        Some(IdRow {
            advances,
            tid,
            sid,
            tsv,
            display_tid,
            display_tid_text: format!("{display_tid:06}"),
        })
    })
}

fn numbers(row: &IdRow) -> NumericIdRow {
    NumericIdRow {
        advances: row.advances,
        tid: row.tid,
        sid: row.sid,
        tsv: row.tsv,
        display_tid: row.display_tid,
    }
}

#[test]
fn spec22_numeric_ids_match_filtered_text_and_all_fields() {
    let mut random = Xorshift128::new(SeedPair64(0x1111111122222222, 0x3333333344444444));
    for i in 0..48 {
        let seed = random.state().into();
        let range = ScanRange {
            initial_adv: u64::from(random.next_u32()),
            extra_adv: [0, 63, 64, 4095, 4096, 8191, 8192, 8193][i % 8],
            offset: u64::from(random.next_u32()),
        };
        let expected = generate_ids(seed, range, IdFilter::default(), None).unwrap();
        let actual = generate_numeric_ids(seed, range, None).unwrap();
        assert_eq!(
            actual,
            expected.iter().map(numbers).collect::<Vec<_>>(),
            "{seed:?} {range:?}"
        );
        let row = actual[i % actual.len()];
        let exact = IdFilter {
            tid: Some(row.tid),
            sid: Some(row.sid),
            tsv: Some(row.tsv),
            display_tid: Some(row.display_tid),
        };
        for filter in [
            IdFilter::default(),
            exact,
            IdFilter {
                tsv: Some(row.tsv.wrapping_add(1)),
                ..exact
            },
        ] {
            assert_eq!(
                super::generate_ids(seed, range, filter, None),
                generate_ids(seed, range, filter, None),
                "{seed:?} {range:?} {filter:?}"
            );
        }
    }
}

#[test]
fn spec22_zero_redraw_leading_zero_and_failure_paths() {
    let range = ScanRange {
        extra_adv: 1,
        ..Default::default()
    };
    for value in [0, 42] {
        let mut rng = Xorshift128::new(SeedState32([1, 2, 3, 0x8000_0000 + value]));
        rng.previous_u32();
        let seed = rng.state().into();
        assert_eq!(static_draw(&mut rng), value);
        let rows = generate_numeric_ids(seed, range, None).unwrap();
        let text = super::generate_ids(seed, range, IdFilter::default(), None).unwrap();
        assert_eq!(
            text,
            generate_ids(seed, range, IdFilter::default(), None).unwrap()
        );
        assert_eq!(rows, text.iter().map(numbers).collect::<Vec<_>>());
        if value == 0 {
            assert_eq!(
                rows[0],
                NumericIdRow {
                    advances: 0,
                    ..rows[1]
                }
            );
        } else {
            assert_eq!(text[0].display_tid_text, "000042");
        }
    }
    let overflow = ScanRange {
        initial_adv: u64::MAX,
        ..range
    };
    for (seed, range) in [
        (SeedPair64(0, 0), range),
        (SeedPair64(1, 2), overflow),
        (SeedPair64(1, 2), range),
    ] {
        for cancel in [false, true] {
            let flag = AtomicBool::new(cancel);
            let original = generate_ids(seed, range, IdFilter::default(), Some(&flag));
            assert_eq!(
                generate_numeric_ids(seed, range, Some(&flag)),
                original.map(|rows| rows.iter().map(numbers).collect())
            );
        }
    }
}

#[test]
#[ignore = "Release 百万帧 ID 分块配对基准"]
fn bench_numeric_ids() {
    use std::hint::black_box;

    // 计时包含每块的释放。字段的逐一对照由上面的差分测试执行。
    let seed = SeedPair64(0x1111111122222222, 0x3333333344444444);
    let run = |numeric| {
        let mut count = 0;
        for from in (0..1_000_000u64).step_by(8192) {
            let range = ScanRange {
                initial_adv: from,
                extra_adv: (1_000_000 - from).min(8192) - 1,
                offset: 0,
            };
            count += if numeric {
                black_box(generate_numeric_ids(seed, range, None).unwrap()).len()
            } else {
                black_box(generate_ids(seed, range, IdFilter::default(), None).unwrap()).len()
            };
        }
        count
    };
    crate::bench_pair("numeric_ids 1000000", || run(false), || run(true));
}
