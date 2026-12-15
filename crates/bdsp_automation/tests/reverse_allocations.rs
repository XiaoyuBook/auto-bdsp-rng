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
