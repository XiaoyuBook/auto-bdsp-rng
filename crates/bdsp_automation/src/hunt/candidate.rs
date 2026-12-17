use crate::ports::WorkflowFailure;
use bdsp_ledger::{
    AbilityFilter, Candidate, CandidateColumns, CandidateSource, CandidateTable, CandidateTag,
    Gender, GenderFilter, SearchCandidateRow, Shiny, ShinyFilter, SyncSource, TargetFilter,
};
use bdsp_rng::{
    filter::{ShinyFilter as RngShinyFilter, TargetFilter as RngFilter},
    generator::{Lead, StaticRow},
    species::{CHARACTERISTICS, NATURES},
};

pub(super) fn lexicon_index<const N: usize>(words: &[&str; N], word: &str) -> Option<u8> {
    words
        .iter()
        .position(|known| *known == word.trim())
        .map(|index| index as u8)
}

pub(super) fn rng_filter(filter: &TargetFilter) -> Result<RngFilter, WorkflowFailure> {
    let shiny = match filter.shiny.unwrap_or(ShinyFilter::Any) {
        ShinyFilter::Any => RngShinyFilter::Any,
        ShinyFilter::None => RngShinyFilter::None,
        ShinyFilter::Star => RngShinyFilter::Star,
        ShinyFilter::Square => RngShinyFilter::Square,
        ShinyFilter::Either => RngShinyFilter::Either,
    };
    let natures = filter
        .natures
        .iter()
        .map(|nature| {
            lexicon_index(&NATURES, nature)
                .ok_or_else(|| WorkflowFailure::script(format!("未知性格：{nature}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // SPEC-21：与预检和独立表共用编号优先规则，旧名称不能扩展已选集合。
    let characteristics = bdsp_rng::species::filter_characteristic_ids(
        &filter.characteristic_ids,
        &filter.characteristics,
    )
    .map_err(WorkflowFailure::script)?;
    Ok(RngFilter {
        shiny,
        natures,
        characteristics,
        iv_min: filter.iv_min,
        iv_max: filter.iv_max,
        stat_min: filter.stat_min.unwrap_or_default(),
        stat_max: filter.stat_max.unwrap_or_default(),
        height: filter.height,
        weight: filter.weight,
    })
}

pub(super) fn has_extra_filter(filter: &TargetFilter) -> bool {
    matches!(filter.ability, Some(AbilityFilter::Index(_)))
        || !matches!(filter.gender.unwrap_or(GenderFilter::Any), GenderFilter::Any)
}

pub(super) fn matches_extra_fields(filter: &TargetFilter, ability: u8, gender: u8) -> bool {
    let ability_ok = match filter.ability {
        Some(AbilityFilter::Index(index)) => ability == index,
        _ => true,
    };
    ability_ok
        && match filter.gender.unwrap_or(GenderFilter::Any) {
            GenderFilter::Any => true,
            GenderFilter::Male => gender == 0,
            GenderFilter::Female => gender == 1,
            GenderFilter::Genderless => gender == 2,
        }
}

pub(super) fn matches_extra(filter: &TargetFilter, row: &StaticRow) -> bool {
    matches_extra_fields(filter, row.ability, row.gender)
}

pub(super) fn search_candidate_row<'a>(
    row: &StaticRow,
    round: u32,
    snapshot: &'a str,
    lead: Lead,
    source: CandidateSource,
    reachable: Option<bool>,
    locked: bool,
) -> SearchCandidateRow<'a> {
    let synced = matches!(lead, Lead::Synchronize(_));
    SearchCandidateRow {
        round,
        synced,
        snapshot_id: Some(snapshot),
        source: Some(if synced && source == CandidateSource::Normal {
            CandidateSource::Sync
        } else {
            source
        }),
        reachable,
        adv: row.advances,
        species: row.species,
        shiny: match row.shiny {
            1 => Shiny::Star,
            2 => Shiny::Square,
            _ => Shiny::None,
        },
        nature: NATURES[usize::from(row.nature)],
        characteristic: Some(CHARACTERISTICS[usize::from(row.characteristic)]),
        characteristic_id: Some(u16::from(row.characteristic)),
        ivs: row.ivs,
        ability: row.ability,
        gender: match row.gender {
            0 => Gender::Male,
            1 => Gender::Female,
            _ => Gender::Genderless,
        },
        ec: row.ec,
        pid: row.pid,
        height: row.height,
        weight: row.weight,
        tags: locked.then_some(&[CandidateTag::Locked][..]),
        sync_source: Some(if synced {
            SyncSource::Sync
        } else {
            SyncSource::NoSync
        }),
    }
}

pub(super) fn candidate_row(
    row: &StaticRow,
    round: u32,
    snapshot: &str,
    lead: Lead,
    source: CandidateSource,
    reachable: Option<bool>,
    locked: bool,
) -> Candidate {
    search_candidate_row(row, round, snapshot, lead, source, reachable, locked)
        .into_candidate(Some(row.matched_groups.iter().map(|group| group as u32)))
}

// SPEC-19/21：复用已有静态列与搜索快照视图状态，仅将反查行增量追加到尾部，
// 按原快照视图顺序保留原行、可达、锁定及替换状态，同 Adv 的反查行独立追加。
pub(super) fn merge_reverse_rows(
    search: Option<&CandidateTable>,
    appended: impl ExactSizeIterator<Item = Candidate>,
) -> CandidateColumns {
    match search {
        Some(search) => search.table().columns().append_rows(appended),
        None => CandidateColumns::from_rows(appended),
    }
}
