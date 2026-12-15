//! SPEC-19：原始逐行扩列与证据发布，用于差分回放和 20 万行配对计时。

use super::*;
use bdsp_ledger::CandidateColumns;

impl HuntRound<'_, '_, '_> {
    pub(in crate::hunt) fn apply_reverse_reference(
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
