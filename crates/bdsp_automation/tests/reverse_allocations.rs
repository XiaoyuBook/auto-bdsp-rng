//! SPEC-19：在独立测试进程测实际候选合表，计量器只跟踪执行合表的线程。

#[path = "support/allocations.rs"]
pub mod allocations;
#[path = "../src/hunt/candidate.rs"]
mod candidate;

use bdsp_automation::ports;
use bdsp_ledger::{Candidate, CandidateColumns, CandidateSource, CandidateTable, TargetFilter};
use bdsp_rng::{
    SeedPair64,
    generator::{Lead, StaticRequest, generate_static},
    species::{GameVersion, encounter},
};

fn fixture() -> Candidate {
    let filter = TargetFilter::default();
    let request = StaticRequest {
        seed: SeedPair64(1, 2),
        range: Default::default(),
        encounter: *encounter(493, GameVersion::Bdsp).unwrap(),
        profile: Default::default(),
        lead: Lead::None,
    };
    let row = generate_static(&request, &[candidate::rng_filter(&filter).unwrap()], None)
        .unwrap()
        .remove(0);
    assert!(candidate::matches_extra(&filter, &row));
    candidate::candidate_row(
        &row,
        1,
        "1:1:1",
        Lead::None,
        CandidateSource::Normal,
        None,
        false,
    )
}

fn compare_allocations(count: usize, hits: usize) -> (allocations::Stats, allocations::Stats) {
    let row = fixture();
    let search = (count != 0).then(|| {
        let data = CandidateColumns::from_rows((0..count).map(|i| {
            let mut next = row.clone();
            next.adv = i as u64;
            next.id = format!("1:{i}").into();
            next
        }));
        CandidateTable::new(data.search_view(vec![true; count], Some(0), None, (1, 1, "1:1:1")))
            .unwrap()
    });
    let appended = (0..hits)
        .map(|i| {
            let mut hit = row.clone();
            hit.id = format!("1:reverse:{i}:0").into();
            hit.source = Some(CandidateSource::Reverse);
            hit
        })
        .collect::<Vec<_>>();
    let (old, before) = allocations::measured(|| {
        let mut columns = CandidateColumns::default();
        if let Some(search) = &search {
            for row in search.table().rows() {
                columns.push(row);
            }
        }
        for row in appended.iter().cloned() {
            columns.push(row);
        }
        columns
    });
    let (new, after) = allocations::measured(|| {
        candidate::merge_reverse_rows(search.as_ref(), appended.iter().cloned())
    });
    let old = CandidateTable::new(old).unwrap();
    let new = CandidateTable::new(new).unwrap();
    assert!(old.table().rows().eq(new.table().rows()));
    assert_eq!(after.reallocations, 0, "count={count} hits={hits}");
    assert!(after.bytes <= before.bytes);
    (before, after)
}

#[test]
fn spec19_reverse_columns_allocate_once_per_column_with_or_without_search() {
    for count in [0, 1, 17, 257, 8192] {
        for hits in [1, 2, 17] {
            let (before, after) = compare_allocations(count, hits);
            if count + hits > 8 {
                assert!(before.reallocations > 0);
                assert!(after.bytes * 10 < before.bytes * 9);
            }
        }
    }
}

#[test]
#[ignore = "Release 二十万候选合表分配计数"]
fn bench_reverse_allocations() {
    let mut bytes = [0; 5];
    let mut original = [0; 5];
    let mut old_realloc = [0; 5];
    let mut new_realloc = [0; 5];
    for i in 0..5 {
        let (before, after) = compare_allocations(200_000, 1);
        original[i] = before.bytes;
        bytes[i] = after.bytes;
        old_realloc[i] = before.reallocations;
        new_realloc[i] = after.reallocations;
    }
    original.sort_unstable();
    bytes.sort_unstable();
    old_realloc.sort_unstable();
    new_realloc.sort_unstable();
    println!(
        "reverse_columns n=5 rows=200000 hits=1 B(median,max) old=({}, {}) new=({}, {}) realloc=({}, {})→({}, {})",
        original[2],
        original[4],
        bytes[2],
        bytes[4],
        old_realloc[2],
        old_realloc[4],
        new_realloc[2],
        new_realloc[4]
    );
}

#[test]
fn prop_merge_reverse_rows_matches_legacy_with_locked_replacement_and_same_adv() {
    use bdsp_ledger::CandidateTag;

    let base_row = fixture();
    let mut state = 0xC2_5EED_9999_u64;
    let mut next_u64 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        state
    };

    for (count, origin_round, current_round, use_replacement, hits) in [
        (16usize, 1u32, 1u32, false, 1usize),
        (32, 1, 3, true, 3),
        (64, 2, 5, true, 10),
    ] {
        let mut data = CandidateColumns::with_capacity(count);
        let mut reachable = Vec::with_capacity(count);
        for i in 0..count {
            let v = next_u64();
            let mut r = base_row.clone();
            r.adv = (i as u64) * 2;
            let synced = (v & 1) == 1;
            let id: Box<str> = if synced {
                format!("{origin_round}:{}:sync", r.adv).into()
            } else {
                format!("{origin_round}:{}", r.adv).into()
            };
            r.id = id.clone();
            r.row_id = Some(id);
            r.snapshot_id = Some(format!("run:{origin_round}:1").into());
            r.ec = format!("{:08X}", v as u32).into();
            r.pid = format!("{:08X}", (v >> 32) as u32).into();
            data.push(r);
            reachable.push((v >> 2) & 1 == 1);
        }
        let locked = Some(count / 3);
        let replacement = use_replacement.then(|| {
            let mut rep = base_row.clone();
            rep.adv = 9999;
            rep.id = format!("{origin_round}:9999").into();
            rep.row_id = Some(rep.id.clone());
            rep.snapshot_id = Some(format!("run:{origin_round}:1").into());
            (count - 1, count / 3, rep)
        });
        let snapshot_id = format!("run:{current_round}:1");
        let search = CandidateTable::new(data.search_view(
            reachable,
            locked,
            replacement,
            (origin_round, current_round, &snapshot_id),
        ))
        .unwrap();

        let appended: Vec<Candidate> = (0..hits)
            .map(|idx| {
                let mut hit = base_row.clone();
                // 故意覆盖与锁定行/普通行相同的 Adv。
                hit.adv = if idx == 0 {
                    search.table().row(locked.unwrap()).unwrap().adv
                } else {
                    (idx as u64) * 2
                };
                let row_id = format!("reverse:{idx}:{}", hit.adv);
                hit.id = format!("{current_round}:{row_id}").into();
                hit.row_id = Some(row_id.into());
                hit.snapshot_id = Some(snapshot_id.as_str().into());
                hit.source = Some(CandidateSource::Reverse);
                hit.tags = Some(Box::from([if hits == 1 {
                    CandidateTag::Unique
                } else {
                    CandidateTag::Matched
                }]));
                hit
            })
            .collect();

        let expected = CandidateTable::new(CandidateColumns::from_rows(
            search.table().rows().chain(appended.iter().cloned()),
        ))
        .unwrap();
        let actual =
            CandidateTable::new(candidate::merge_reverse_rows(Some(&search), appended.iter().cloned()))
                .unwrap();

        assert_eq!(actual.table().len(), expected.table().len());
        for i in 0..expected.table().len() {
            let left = serde_json::to_string(&actual.table().row(i).unwrap()).unwrap();
            let right = serde_json::to_string(&expected.table().row(i).unwrap()).unwrap();
            assert_eq!(left, right, "count={count} hits={hits} index={i}");
        }
        for i in 0..expected.table().len() {
            let row = expected.table().row(i).unwrap();
            assert_eq!(actual.find_id(&row.id), expected.find_id(&row.id));
            if let Some(row_id) = row.row_id.as_deref() {
                assert_eq!(
                    actual.find_row(Some(&snapshot_id), row_id),
                    expected.find_row(Some(&snapshot_id), row_id)
                );
                assert_eq!(
                    actual.find_row(None, row_id),
                    expected.find_row(None, row_id)
                );
            }
        }
        assert_eq!(actual.find_id("999:0"), None);
        assert_eq!(actual.find_row(Some("wrong-snap"), "reverse:0:0"), None);
    }
}

#[test]
#[ignore = "Release 二十万候选表增量追加 1-10 条反查行耗时对比"]
fn bench_merge_reverse_rows() {
    use std::time::Instant;

    let row = fixture();
    let count = 200_000usize;
    let data = CandidateColumns::from_rows((0..count).map(|i| {
        let mut next = row.clone();
        next.adv = i as u64;
        next.id = format!("1:{i}").into();
        next.row_id = Some(next.id.clone());
        next
    }));
    let search =
        CandidateTable::new(data.search_view(vec![true; count], Some(0), None, (1, 1, "1:1:1")))
            .unwrap();

    for hits in [1usize, 10] {
        let appended: Vec<Candidate> = (0..hits)
            .map(|i| {
                let mut hit = row.clone();
                let row_id = format!("reverse:{i}:{}", i * 3);
                hit.adv = (i * 3) as u64;
                hit.id = format!("1:{row_id}").into();
                hit.row_id = Some(row_id.into());
                hit.source = Some(CandidateSource::Reverse);
                hit
            })
            .collect();
        let mut old_us = [0u128; 5];
        let mut new_us = [0u128; 5];
        for sample in 0..5 {
            let t0 = Instant::now();
            let old = CandidateColumns::from_rows(
                search.table().rows().chain(appended.iter().cloned()),
            );
            old_us[sample] = t0.elapsed().as_micros();
            std::hint::black_box(old);

            let t1 = Instant::now();
            let new = candidate::merge_reverse_rows(Some(&search), appended.iter().cloned());
            new_us[sample] = t1.elapsed().as_micros();
            std::hint::black_box(new);
        }
        old_us.sort_unstable();
        new_us.sort_unstable();
        println!(
            "merge_reverse_rows rows={count} hits={hits} n=5 us(median,max) old=({}, {}) new=({}, {})",
            old_us[2], old_us[4], new_us[2], new_us[4]
        );
    }
}
