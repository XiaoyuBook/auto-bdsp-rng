use crate::ports::WorkflowFailure;
use bdsp_ledger::{
    AbilityFilter, Candidate, CandidateColumns, CandidateSource, CandidateTable, CandidateTag,
    Gender, GenderFilter, Shiny, ShinyFilter, SyncSource, TargetFilter,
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

pub(super) fn matches_extra(filter: &TargetFilter, row: &StaticRow) -> bool {
    let ability_ok = match filter.ability {
        Some(AbilityFilter::Index(index)) => row.ability == index,
        _ => true,
    };
    ability_ok
        && match filter.gender.unwrap_or(GenderFilter::Any) {
            GenderFilter::Any => true,
            GenderFilter::Male => row.gender == 0,
            GenderFilter::Female => row.gender == 1,
            GenderFilter::Genderless => row.gender == 2,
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
    let synced = matches!(lead, Lead::Synchronize(_));
    let id = if synced {
        format!("{round}:{}:sync", row.advances)
    } else {
        format!("{round}:{}", row.advances)
    };
    Candidate {
        id: id.clone().into(),
        row_id: Some(id.into()),
        snapshot_id: Some(snapshot.into()),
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
        nature: NATURES[usize::from(row.nature)].into(),
        characteristic: Some(CHARACTERISTICS[usize::from(row.characteristic)].into()),
        characteristic_id: Some(u16::from(row.characteristic)),
        ivs: row.ivs,
        ability: row.ability,
        gender: match row.gender {
            0 => Gender::Male,
            1 => Gender::Female,
            _ => Gender::Genderless,
        },
        ec: format!("{:08X}", row.ec).into(),
        pid: format!("{:08X}", row.pid).into(),
        height: row.height,
        weight: row.weight,
        tags: locked.then(|| Box::from([CandidateTag::Locked]) as Box<[_]>),
        sync_source: Some(if synced {
            SyncSource::Sync
        } else {
            SyncSource::NoSync
        }),
        matched_groups: Some(
            row.matched_groups
                .iter()
                .map(|&group| group as u32)
                .collect(),
        ),
    }
}

// SPEC-19/21：按快照视图顺序保留原行及锁定标记。同 Adv 的反查行独立追加。
// 两个分支均保留迭代器的精确长度，让每一列一次分配到位。
pub(super) fn merge_reverse_rows(
    search: Option<&CandidateTable>,
    appended: impl ExactSizeIterator<Item = Candidate>,
) -> CandidateColumns {
    match search {
        Some(search) => CandidateColumns::from_rows(search.table().rows().chain(appended)),
        None => CandidateColumns::from_rows(appended),
    }
}
