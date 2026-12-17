//! SPEC-09/21：保留每帧完整计算后才筛选的定点生成参照。

use super::*;
use crate::{filter::ShinyFilter, species::ENCOUNTERS};

fn draw_static(
    advances: u64,
    mut rng: Xorshift128,
    request: &StaticRequest,
    info: PersonalInfo,
    sampling: GeneratorPersonal,
) -> StaticRow {
    let entry = request.encounter;
    let ec = static_draw(&mut rng);
    let mut roamer = Xoroshiro128Plus::from_bdsp_seed(u64::from(ec));
    let mut draw = || {
        if entry.roamer {
            roamer.next_high_u32()
        } else {
            static_draw(&mut rng)
        }
    };
    let sidtid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let original_pid = if entry.roamer {
        draw() % u32::MAX
    } else {
        draw()
    };
    let mut shiny = shiny_code(original_pid, xor_halves(sidtid));
    if !entry.roamer {
        if entry.shiny == 1 {
            shiny = 0;
        } else if entry.fateful && shiny != 0 {
            shiny = 2;
        }
    }
    let pid = adjust_pid(
        original_pid,
        request.profile.tid ^ request.profile.sid,
        shiny,
    );
    let mut next = |bound| {
        let value = draw();
        if bound == 0 { value } else { value % bound }
    };
    let ivs = ivs(&mut next, if entry.roamer { 3 } else { entry.iv_count });
    let ability = if entry.roamer {
        next(2) as u8
    } else {
        match entry.ability {
            fixed @ (0 | 1) => fixed,
            2 => {
                next(0);
                2
            }
            _ => next(u32::from(sampling.ability_slots)) as u8,
        }
    };
    let gender = if entry.roamer {
        if entry.species == 488 { 1 } else { 2 }
    } else {
        gender(&mut next, request.lead, sampling.gender_ratio)
    };
    let nature = nature(&mut next, request.lead);
    let height = (next(129) + next(128)) as u8;
    let weight = (next(129) + next(128)) as u8;
    StaticRow {
        advances,
        ec,
        sidtid,
        pid,
        ivs,
        ability,
        gender,
        level: entry.level,
        nature,
        shiny,
        height,
        weight,
        species: entry.species,
        characteristic: characteristic(ec, ivs),
        stats: compute_stats(
            entry.species,
            info.base_stats,
            entry.level,
            nature,
            ivs,
            [0; 6],
        ),
        matched_groups: MatchedGroups::new(),
    }
}

/// 扫描静态、御三家或漫游候选。组与组之间按 OR 筛选，空组列表保留全部结果。
/// Rayon 按连续帧分块，结果严格按 Adv 升序。`cancel` 置位时整次扫描返回 `Cancelled`。
pub fn generate_static(
    request: &StaticRequest,
    filters: &[TargetFilter],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<StaticRow>, ScanError> {
    generate_static_with(request, cancel, |mut row| {
        row.matched_groups = matching_groups(&row, filters);
        (filters.is_empty() || !row.matched_groups.is_empty()).then_some(row)
    })
}

fn generate_static_with(
    request: &StaticRequest,
    cancel: Option<&AtomicBool>,
    accept: impl Fn(StaticRow) -> Option<StaticRow> + Sync,
) -> Result<Vec<StaticRow>, ScanError> {
    let entry = request.encounter;
    if !(1..=100).contains(&entry.level)
        || entry.iv_count > 6
        || !matches!(entry.ability, 0..=2 | 255)
        || matches!(request.lead, Lead::Synchronize(25..))
    {
        return Err(ScanError::InvalidRequest);
    }
    let info = personal(entry.species, entry.form).ok_or(ScanError::InvalidRequest)?;
    // PokeFinder 为随机特性抽取两个普通槽位，即使它们映射到同一个实际特性。
    let sampling = GeneratorPersonal {
        gender_ratio: info.gender_ratio,
        ability_slots: 2,
    };
    scan(request.seed, request.range, cancel, |advances, rng| {
        accept(draw_static(advances, rng, request, info, sampling))
    })
}

fn request() -> StaticRequest {
    StaticRequest {
        seed: SeedPair64(0x123456789abcdef0, 0x1111111122222222),
        range: ScanRange::default(),
        encounter: *crate::species::encounter(493, GameVersion::Bdsp).unwrap(),
        profile: TrainerProfile::default(),
        lead: Lead::None,
    }
}

fn filter(shiny: ShinyFilter) -> TargetFilter {
    TargetFilter {
        shiny,
        ..Default::default()
    }
}

#[test]
fn spec21_prefilter_keeps_all_matching_groups_and_draws() {
    use ShinyFilter::{Any, Either, Square, Star};

    // 闪光枚举的完整真值表也覆盖自定义 StaticRow 的无效编码。
    for code in 0..=u8::MAX {
        assert_eq!(
            [Any, ShinyFilter::None, Star, Square, Either].map(|kind| kind.matches(code)),
            [true, code == 0, code == 1, code == 2, matches!(code, 1 | 2)]
        );
    }
    let mut random = Xorshift128::new(request().seed);
    for (i, &encounter) in ENCOUNTERS.iter().enumerate() {
        let request = StaticRequest {
            seed: random.state().into(),
            range: ScanRange {
                initial_adv: u64::from(random.next_u32()),
                extra_adv: [0, 63, 64, 4095, 4096, 8192][i % 6],
                offset: u64::from(random.next_u32() % 256),
            },
            encounter,
            profile: TrainerProfile {
                version: [GameVersion::Bdsp, GameVersion::Bd, GameVersion::Sp][i % 3],
                tid: random.next_u32() as u16,
                sid: random.next_u32() as u16,
            },
            lead: [
                Lead::None,
                Lead::Synchronize((i % 25) as u8),
                Lead::CuteCharmMale,
                Lead::CuteCharmFemale,
            ][i % 4],
        };
        let mut constrained = filter(Any);
        constrained.natures = vec![random.next_u32() as u8 % 25];
        constrained.height = Some([55, 192]);
        constrained.iv_min = Some([10; 6]);
        for filters in [
            vec![],
            vec![filter(ShinyFilter::None)],
            vec![filter(Star)],
            vec![filter(Square)],
            vec![filter(Star), filter(Either), filter(Square)],
            vec![filter(Either), constrained, filter(Any)],
        ] {
            assert_eq!(
                super::generate_static(&request, &filters, None),
                generate_static(&request, &filters, None),
                "{request:?} {filters:?}"
            );
            // 轻量键扫描与完整行扫描在有无附加判定下均逐帧一致。
            let expected_rows = super::generate_static(&request, &filters, None).unwrap();
            let expected_keys: Vec<StaticKey> = expected_rows
                .iter()
                .map(|r| StaticKey {
                    advances: r.advances,
                    ec: r.ec,
                    pid: r.pid,
                })
                .collect();
            let actual_keys =
                super::generate_static_keys(&request, &filters, false, |_, _, _| true, None)
                    .unwrap();
            assert_eq!(actual_keys, expected_keys, "keys no-extra {request:?} {filters:?}");
            if !filters.is_empty() {
                let extra = |group: usize, ability: u8, gender: u8| {
                    ((group + usize::from(ability) + usize::from(gender)) & 1) == 0
                };
                let expected_extra: Vec<StaticKey> = expected_rows
                    .iter()
                    .filter(|r| {
                        r.matched_groups
                            .iter()
                            .any(|g| extra(g, r.ability, r.gender))
                    })
                    .map(|r| StaticKey {
                        advances: r.advances,
                        ec: r.ec,
                        pid: r.pid,
                    })
                    .collect();
                let actual_extra =
                    super::generate_static_keys(&request, &filters, true, extra, None).unwrap();
                assert_eq!(actual_extra, expected_extra, "keys extra {request:?} {filters:?}");
            }
        }
    }
}

#[test]
fn spec21_prefilter_preserves_scan_failures() {
    let request = request();
    let mut overflow = request;
    overflow.range.initial_adv = u64::MAX;
    overflow.range.offset = 1;
    let mut invalid = request;
    invalid.encounter.iv_count = 7;
    let filters = [filter(ShinyFilter::Either)];
    for input in [
        request,
        overflow,
        invalid,
        StaticRequest {
            seed: SeedPair64(0, 0),
            ..request
        },
        StaticRequest {
            lead: Lead::Synchronize(25),
            ..request
        },
    ] {
        for cancelled in [true, false] {
            let flag = AtomicBool::new(cancelled);
            assert_eq!(
                super::generate_static(&input, &filters, Some(&flag)),
                generate_static(&input, &filters, Some(&flag)),
                "{input:?} {cancelled}"
            );
        }
    }
}

#[test]
#[ignore = "Release 自动定点分块配对基准"]
fn bench_static_prefilter() {
    let filters = [filter(ShinyFilter::Either)];
    for frames in [100_000, 1_000_000, 10_000_000] {
        let run = |prefilter| {
            let mut request = request();
            let mut hits = Vec::new();
            for from in (0..frames).step_by(16_384) {
                request.range.initial_adv = from;
                request.range.extra_adv = (frames - from).min(16_384) - 1;
                let rows = if prefilter {
                    super::generate_static(&request, &filters, None)
                } else {
                    generate_static(&request, &filters, None)
                };
                hits.extend(rows.unwrap());
            }
            hits
        };
        crate::bench_pair(
            &format!("static_prefilter {frames}"),
            || run(false),
            || run(true),
        );
    }
}
