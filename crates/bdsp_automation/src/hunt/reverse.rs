use super::{
    HuntRound, OCR_MIN_CONFIDENCE, Position, Selection, Terminal, candidate::candidate_row,
};
use crate::ports::{WorkflowEvent, WorkflowFailure};
use bdsp_actions::{
    ocr_panels::{PanelOcr, PanelOcrError, SummaryNavigationTiming},
    timing::FrameCursor,
};
use bdsp_ledger::{
    CandidateColumns, CandidateRef, CandidateSource, CandidateTable, CandidateTag, Phase,
    ReverseMatchKind, ReversePanel, RoundObservation, RoundOutcome, StopCode, Suggestion,
    SuggestionAction, SyncSource,
};
use bdsp_rng::{
    generator::{Lead, ScanRange, StaticRow, reverse_lookup},
    iv_calc::{ObservedPanel, StatObservation},
};
use std::sync::Arc;

impl HuntRound<'_, '_, '_> {
    pub(super) fn reverse(
        &mut self,
        position: &Position,
        selection: &Selection,
    ) -> Result<(Option<Terminal>, bool), WorkflowFailure> {
        let prepared = &self.runner.frozen.prepared;
        if !prepared.scripts.contains_key("reverse") {
            return Ok((None, false));
        }
        self.script("reverse", Phase::Reverse, "运行反查脚本")?;
        let summary = prepared
            .ocr_regions
            .summary
            .as_ref()
            .expect("反查区域已预检");
        let engine = self
            .ctx
            .ocr
            .ok_or_else(|| WorkflowFailure::script("反查需要 OCR 引擎"))?;
        let cancelled = || self.ctx.check().is_err();
        let panel = PanelOcr::new(engine.as_ref(), OCR_MIN_CONFIDENCE, &cancelled)
            .map_err(WorkflowFailure::script)?;
        let mut cursor = FrameCursor::new(self.ctx.frame_hub.as_ref(), self.ctx.expected_video_gen);
        let lease = self.ctx.lease()?;
        let encounter = self.runner.frozen.encounter;
        let adv = selection.candidate.adv;
        let window = u64::from(self.runner.frozen.config.reverse_window);
        let start = adv.saturating_sub(window);
        let range = ScanRange {
            initial_adv: start,
            extra_adv: adv.saturating_add(window) - start,
            offset: 0,
        };
        let request = self.request(position.seed, range, self.selection_lead(selection));
        let mut lookup_error = None;
        // SPEC-27: 读齐能力但反查无匹配也重拍，0%/+12%/+24% 的扩框包住反查。
        let result = panel.read_pokemon_summary_checked_with_lease(
            summary,
            self.ctx.action_context(),
            &mut cursor,
            &lease,
            SummaryNavigationTiming::spec27(1250),
            |summary| {
                let observed = ObservedPanel {
                    observation: StatObservation {
                        level: encounter.level,
                        stats: summary.stats,
                        evs: [0; 6],
                    },
                    nature: summary.nature,
                    characteristic: summary.characteristic,
                    // OCR 判闪可能漏检，反查独立保护两种闪光。
                    shiny: None,
                };
                match reverse_lookup(&request, &observed, None) {
                    Ok(hits) => Ok((!hits.is_empty()).then_some(hits)),
                    Err(error) => {
                        lookup_error =
                            Some(WorkflowFailure::script(format!("定点反查失败：{error:?}")));
                        Err(PanelOcrError::StatsUnreadable)
                    }
                }
            },
        );
        let release = lease.release_neutral();
        self.ctx.check()?;
        release?;
        if let Some(error) = lookup_error {
            return Err(error);
        }
        match result {
            Ok(hits) => {
                let hits = hits.unwrap_or_default();
                // SPEC-19: 无匹配或候选混有闪光都不能作为明确未闪的反查证据。
                let confirmed = !hits.is_empty() && hits.iter().all(|hit| hit.shiny == 0);
                Ok((self.apply_reverse(selection, &hits)?, confirmed))
            }
            Err(error) => {
                self.warning(format!("未读到可反查的双页面板：{error}"))?;
                Ok((self.apply_reverse(selection, &[])?, false))
            }
        }
    }

    fn selection_lead(&self, selection: &Selection) -> Lead {
        if selection.candidate.sync_source == Some(SyncSource::Sync) {
            self.runner.frozen.sync_lead.unwrap_or(Lead::None)
        } else {
            Lead::None
        }
    }

    pub(super) fn apply_reverse(
        &self,
        selection: &Selection,
        hits: &[StaticRow],
    ) -> Result<Option<Terminal>, WorkflowFailure> {
        let snapshot_id = self.snapshot_id.as_ref().expect("反查前已发布快照");
        let evidence_id = format!("{snapshot_id}:reverse");
        let mut columns = CandidateColumns::default();
        let snapshot = self.ctx.ledger.snapshot();
        if let Some(search) = snapshot
            .round(self.key)
            .and_then(|round| round.candidates.as_ref())
        {
            for row in search.table().rows() {
                columns.push(row);
            }
        }
        let match_kind = match hits {
            [] => ReverseMatchKind::None,
            [_] => ReverseMatchKind::Unique,
            _ => ReverseMatchKind::Multiple,
        };
        let mut refs = Vec::with_capacity(hits.len());
        let mut candidate_ids = Vec::with_capacity(hits.len());
        for (index, hit) in hits.iter().enumerate() {
            let mut row = candidate_row(
                hit,
                self.key.round,
                snapshot_id,
                self.selection_lead(selection),
                CandidateSource::Reverse,
                None,
                false,
            );
            let row_id = format!("reverse:{index}:{}", row.adv);
            // SPEC-19：实测可能恰好等于锁定帧。保留快照内的反查行号，运行内的候选 ID
            // 还要区分轮次和来源，避免停机报告按旧接口定位时选中普通候选。
            row.id = format!("{}:{row_id}", self.key.round).into();
            row.row_id = Some(row_id.clone().into());
            row.tags = Some(
                vec![if match_kind == ReverseMatchKind::Unique {
                    CandidateTag::Unique
                } else {
                    CandidateTag::Matched
                }]
                .into_boxed_slice(),
            );
            refs.push(CandidateRef {
                snapshot_id: snapshot_id.clone(),
                row_id,
                evidence_id: Some(evidence_id.clone()),
            });
            candidate_ids.push(row.id.to_string());
            columns.push(row);
        }
        if !hits.is_empty() {
            let table = CandidateTable::new(columns).map_err(WorkflowFailure::script)?;
            self.ctx
                .ledger
                .set_candidates(self.key, Some(snapshot_id.clone()), Arc::new(table))?;
        }
        self.ctx.ledger.set_reverse(
            self.key,
            Some(Arc::new(ReversePanel {
                snapshot_id: snapshot_id.clone(),
                evidence_id,
                match_kind,
                candidates: refs.clone(),
            })),
        )?;
        // Delay 仅统计脚本固有等待结束之后的偏移，故基点为 trigger + `_闪帧`。
        let expected_base = selection
            .candidate
            .adv
            .saturating_sub(self.frozen.delay as u64);
        let mut delays = hits
            .iter()
            .filter_map(|hit| measured_delay(hit.advances, expected_base))
            .collect::<Vec<_>>();
        delays.sort_unstable();
        delays.dedup();
        let delay_saved = if delays.is_empty() {
            Ok(())
        } else {
            self.runner
                .provider
                .record_delay_sample(
                    self.frozen.species,
                    self.runner.frozen.recipe.is_managed(),
                    delays.clone(),
                )
                .map(|(next_estimate, delay_revision)| {
                    self.ctx.sink.on_event(WorkflowEvent::DelayEstimateChanged {
                        species: self.frozen.species,
                        starter: self.runner.frozen.recipe.is_managed(),
                        next_estimate,
                        delay_revision,
                        reason: "reverse".into(),
                    });
                })
        };
        if let [delay] = delays.as_slice() {
            self.ctx.ledger.observe(
                self.key,
                RoundObservation {
                    actual_delay: Some(i64::from(*delay)),
                    ..RoundObservation::default()
                },
            )?;
        }
        self.ctx.round_updated(self.key);
        if !reverse_guard(hits) {
            delay_saved?;
            return Ok(None);
        }
        if let Err(error) = delay_saved {
            self.warning(format!("无法保存反查 Delay：{}", error.message))?;
        }
        let mut report = Terminal::new(
            StopCode::ReverseGuard,
            RoundOutcome::ReverseGuard,
            "反查唯一候选为闪光",
            "已停止自动流程。请人工确认，并检查 OCR 判闪阈值。",
        );
        report.candidate_ids = candidate_ids;
        report.candidate_refs = refs;
        report.suggestions = vec![
            Suggestion {
                label: "查看本轮记录".into(),
                action: SuggestionAction::OpenRecord,
            },
            Suggestion {
                label: "调整判闪阈值".into(),
                action: SuggestionAction::OpenThreshold,
            },
        ];
        self.preserve(&mut report)?;
        Ok(Some(report))
    }
}

fn measured_delay(hit_adv: u64, expected_base: u64) -> Option<u32> {
    u32::try_from(hit_adv.checked_sub(expected_base)?).ok()
}

fn reverse_guard(hits: &[StaticRow]) -> bool {
    matches!(hits, [hit] if matches!(hit.shiny, 1 | 2))
}
