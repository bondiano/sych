//! Pure, deterministic comparison of one `DIFF_BASE` and one `HEAD` runtime observation report.

use std::collections::{BTreeMap, BTreeSet};

use crate::{EvidenceId, Redactor, SchemaVersion, SourceSide};

use super::{
    ComparisonGap, ComparisonGapCode, DiffBounds, EventDiffKind, EventSequenceDiff,
    ObservationComparison, ObservationComparisonStatus, ObservationDiff, ObservationIdentity,
    ObservedEvent, RuntimeObservationReport, ScalarDiff, ScalarValue, ScenarioObservation,
    clean_event, clean_scalar, clean_text,
};

/// Inputs for [`compare_observations`].
pub struct CompareInput<'a> {
    pub base: Option<&'a RuntimeObservationReport>,
    pub head: Option<&'a RuntimeObservationReport>,
    pub base_evidence_id: Option<EvidenceId>,
    pub head_evidence_id: Option<EvidenceId>,
    /// Pre-existing execution or parse gaps (e.g. `BaseExecutionFailed`, `BaseParseFailed`).
    pub extra_gaps: &'a [ComparisonGap],
    pub bounds: &'a DiffBounds,
    pub redactor: &'a Redactor,
}

/// Compares one `DIFF_BASE` and one `HEAD` [`RuntimeObservationReport`] purely in memory.
///
/// Refuses to produce misleading diffs when sides, scenario IDs, profiles, runner images, input
/// digests, environment digests, or seeds disagree. Never alters merge policy or verdicts.
#[must_use]
pub fn compare_observations(input: &CompareInput<'_>) -> ObservationComparison {
    let mut gaps: Vec<ComparisonGap> = input
        .extra_gaps
        .iter()
        .map(|g| ComparisonGap {
            code: g.code,
            observation_id: g
                .observation_id
                .as_deref()
                .map(|id| clean_text(input.redactor, id)),
            detail: clean_text(input.redactor, &g.detail),
        })
        .collect();
    let mut truncation_notes = Vec::new();
    let mut truncated = false;

    let base_identity = input.base.map(|b| b.identity.clean(input.redactor));
    let head_identity = input.head.map(|h| h.identity.clean(input.redactor));

    collect_report_truncation(
        input.base,
        "diff_base",
        &mut truncated,
        &mut truncation_notes,
        input.redactor,
    );
    collect_report_truncation(
        input.head,
        "head",
        &mut truncated,
        &mut truncation_notes,
        input.redactor,
    );

    let (Some(base), Some(head)) = (input.base, input.head) else {
        add_missing_side_gaps(input.base.is_some(), input.head.is_some(), &mut gaps);
        return incomplete_comparison(
            input,
            base_identity,
            head_identity,
            gaps,
            truncated,
            truncation_notes,
        );
    };

    let identity_gaps = check_identities(&base.identity, &head.identity, input.redactor);
    if !identity_gaps.is_empty() {
        gaps.extend(identity_gaps);
        return incomplete_comparison(
            input,
            base_identity,
            head_identity,
            gaps,
            truncated,
            truncation_notes,
        );
    }

    let diffs = compare_observation_sets(
        &base.observations,
        &head.observations,
        input.bounds,
        input.redactor,
        &mut gaps,
        &mut truncated,
        &mut truncation_notes,
    );
    let status = if !gaps.is_empty() {
        ObservationComparisonStatus::Incomplete
    } else if !diffs.is_empty() {
        ObservationComparisonStatus::Changed
    } else {
        ObservationComparisonStatus::Identical
    };

    ObservationComparison {
        schema_version: SchemaVersion,
        status,
        base_identity,
        head_identity,
        base_evidence_id: input.base_evidence_id,
        head_evidence_id: input.head_evidence_id,
        diffs,
        gaps,
        truncated,
        truncation_notes,
    }
}

fn incomplete_comparison(
    input: &CompareInput<'_>,
    base_identity: Option<ObservationIdentity>,
    head_identity: Option<ObservationIdentity>,
    gaps: Vec<ComparisonGap>,
    truncated: bool,
    truncation_notes: Vec<String>,
) -> ObservationComparison {
    ObservationComparison {
        schema_version: SchemaVersion,
        status: ObservationComparisonStatus::Incomplete,
        base_identity,
        head_identity,
        base_evidence_id: input.base_evidence_id,
        head_evidence_id: input.head_evidence_id,
        diffs: Vec::new(),
        gaps,
        truncated,
        truncation_notes,
    }
}

fn compare_observation_sets(
    base_obs: &[ScenarioObservation],
    head_obs: &[ScenarioObservation],
    bounds: &DiffBounds,
    redactor: &Redactor,
    gaps: &mut Vec<ComparisonGap>,
    truncated: &mut bool,
    truncation_notes: &mut Vec<String>,
) -> Vec<ObservationDiff> {
    let (base_map, base_dups) = index_observations(base_obs, "diff_base", redactor, gaps);
    let (head_map, head_dups) = index_observations(head_obs, "head", redactor, gaps);
    let mut all_ids: BTreeSet<&str> = BTreeSet::new();
    all_ids.extend(base_map.keys().copied());
    all_ids.extend(head_map.keys().copied());

    let mut diffs = Vec::new();
    let mut dropped_obs = false;
    for id in all_ids {
        if base_dups.contains(id) || head_dups.contains(id) {
            continue;
        }

        match (base_map.get(id), head_map.get(id)) {
            (Some(b), Some(h)) => {
                if let Some(diff) = diff_observation(b, h, bounds, redactor) {
                    if diffs.len() < bounds.max_observations {
                        if diff.truncated {
                            *truncated = true;
                        }

                        diffs.push(diff);
                    } else {
                        *truncated = true;
                        dropped_obs = true;
                    }
                }
            }
            (Some(_), None) => gaps.push(ComparisonGap {
                code: ComparisonGapCode::MissingHeadObservation,
                observation_id: Some(clean_text(redactor, id)),
                detail: format!(
                    "observation `{}` was recorded on diff_base but missing on head",
                    clean_text(redactor, id)
                ),
            }),
            (None, Some(_)) => gaps.push(ComparisonGap {
                code: ComparisonGapCode::MissingBaseObservation,
                observation_id: Some(clean_text(redactor, id)),
                detail: format!(
                    "observation `{}` was recorded on head but missing on diff_base",
                    clean_text(redactor, id)
                ),
            }),
            (None, None) => {}
        }
    }

    if dropped_obs {
        let note = format!(
            "observation diffs capped at {} entries",
            bounds.max_observations
        );
        if !truncation_notes.contains(&note) {
            truncation_notes.push(note);
        }
    }

    diffs
}

fn collect_report_truncation(
    report: Option<&RuntimeObservationReport>,
    side: &str,
    truncated: &mut bool,
    notes: &mut Vec<String>,
    redactor: &Redactor,
) {
    let Some(report) = report else {
        return;
    };
    if report.truncated {
        *truncated = true;
    }

    for note in &report.truncation_notes {
        notes.push(format!("{side}: {}", clean_text(redactor, note)));
    }
    for obs in &report.observations {
        if obs.truncated {
            *truncated = true;
        }

        for note in &obs.truncation_notes {
            notes.push(format!(
                "{side}[{}]: {}",
                clean_text(redactor, &obs.id),
                clean_text(redactor, note)
            ));
        }
    }
}

fn add_missing_side_gaps(has_base: bool, has_head: bool, gaps: &mut Vec<ComparisonGap>) {
    let has_base_gap = gaps.iter().any(|g| {
        matches!(
            g.code,
            ComparisonGapCode::MissingBase
                | ComparisonGapCode::BaseExecutionFailed
                | ComparisonGapCode::BaseParseFailed
        )
    });
    if !has_base && !has_base_gap {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::MissingBase,
            observation_id: None,
            detail: "diff_base observation report is missing".into(),
        });
    }

    let has_head_gap = gaps.iter().any(|g| {
        matches!(
            g.code,
            ComparisonGapCode::MissingHead
                | ComparisonGapCode::HeadExecutionFailed
                | ComparisonGapCode::HeadParseFailed
        )
    });
    if !has_head && !has_head_gap {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::MissingHead,
            observation_id: None,
            detail: "head observation report is missing".into(),
        });
    }
}

fn check_identities(
    base: &ObservationIdentity,
    head: &ObservationIdentity,
    redactor: &Redactor,
) -> Vec<ComparisonGap> {
    let mut gaps = Vec::new();
    if base.side != SourceSide::DiffBase || head.side != SourceSide::Head {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::InvalidSideBinding,
            observation_id: None,
            detail: format!(
                "expected base side DiffBase and head side Head, got {:?} and {:?}",
                base.side, head.side
            ),
        });
    }

    if base.scenario_id != head.scenario_id {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::ScenarioMismatch,
            observation_id: None,
            detail: format!(
                "scenario_id differs: diff_base `{}` vs head `{}`",
                clean_text(redactor, &base.scenario_id),
                clean_text(redactor, &head.scenario_id)
            ),
        });
    }

    if base.profile_name != head.profile_name {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::ProfileMismatch,
            observation_id: None,
            detail: format!(
                "profile_name differs: diff_base `{}` vs head `{}`",
                clean_text(redactor, &base.profile_name),
                clean_text(redactor, &head.profile_name)
            ),
        });
    }

    if base.runner_image_digest != head.runner_image_digest {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::RunnerImageMismatch,
            observation_id: None,
            detail: format!(
                "runner_image_digest differs: diff_base `{}` vs head `{}`",
                clean_text(redactor, &base.runner_image_digest),
                clean_text(redactor, &head.runner_image_digest)
            ),
        });
    }

    if base.input_digest != head.input_digest {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::InputDigestMismatch,
            observation_id: None,
            detail: format!(
                "input_digest differs: diff_base `{}` vs head `{}`",
                base.input_digest, head.input_digest
            ),
        });
    }

    if base.environment_digest != head.environment_digest {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::EnvironmentDigestMismatch,
            observation_id: None,
            detail: format!(
                "environment_digest differs: diff_base `{}` vs head `{}`",
                base.environment_digest, head.environment_digest
            ),
        });
    }

    if base.seed != head.seed {
        gaps.push(ComparisonGap {
            code: ComparisonGapCode::SeedMismatch,
            observation_id: None,
            detail: "seed differs between diff_base and head runs".into(),
        });
    }

    gaps
}

fn index_observations<'a>(
    observations: &'a [ScenarioObservation],
    side: &str,
    redactor: &Redactor,
    gaps: &mut Vec<ComparisonGap>,
) -> (
    BTreeMap<&'a str, &'a ScenarioObservation>,
    BTreeSet<&'a str>,
) {
    let mut map = BTreeMap::new();
    let mut dups = BTreeSet::new();
    for obs in observations {
        if map.insert(obs.id.as_str(), obs).is_some() && dups.insert(obs.id.as_str()) {
            let clean_id = clean_text(redactor, &obs.id);
            gaps.push(ComparisonGap {
                code: ComparisonGapCode::DuplicateObservationId,
                observation_id: Some(clean_id.clone()),
                detail: format!("duplicate observation id `{clean_id}` in {side} report"),
            });
        }
    }
    (map, dups)
}

fn diff_observation(
    base: &ScenarioObservation,
    head: &ScenarioObservation,
    bounds: &DiffBounds,
    redactor: &Redactor,
) -> Option<ObservationDiff> {
    let mut truncated = false;
    let mut truncation_notes = Vec::new();
    let exit_changed = base.exit_code != head.exit_code;

    let mut scalar_diffs = Vec::new();
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(base.scalars.keys().map(String::as_str));
    keys.extend(head.scalars.keys().map(String::as_str));

    let mut dropped_scalars = 0usize;
    for key in keys {
        let diff = match (base.scalars.get(key), head.scalars.get(key)) {
            (Some(b), Some(h)) if b == h => None,
            (Some(b), Some(h)) => Some(ScalarDiff::Changed {
                field: clean_text(redactor, key),
                base: bound_scalar(redactor, key, b, bounds.max_value_bytes, &mut truncated),
                head: bound_scalar(redactor, key, h, bounds.max_value_bytes, &mut truncated),
            }),
            (None, Some(h)) => Some(ScalarDiff::Added {
                field: clean_text(redactor, key),
                head: bound_scalar(redactor, key, h, bounds.max_value_bytes, &mut truncated),
            }),
            (Some(b), None) => Some(ScalarDiff::Removed {
                field: clean_text(redactor, key),
                base: bound_scalar(redactor, key, b, bounds.max_value_bytes, &mut truncated),
            }),
            (None, None) => None,
        };
        if let Some(d) = diff {
            if scalar_diffs.len() < bounds.max_scalar_diffs {
                scalar_diffs.push(d);
            } else {
                dropped_scalars += 1;
                truncated = true;
            }
        }
    }
    if dropped_scalars > 0 {
        truncation_notes.push(format!("{dropped_scalars} additional scalar diffs omitted"));
    }

    let event_diff = diff_events(&base.events, &head.events, bounds, redactor);
    if let Some(ed) = &event_diff
        && ed.truncated
    {
        truncated = true;
        truncation_notes.push(format!(
            "event preview capped at {} events per side",
            bounds.max_events_preview
        ));
    }

    if !exit_changed && scalar_diffs.is_empty() && event_diff.is_none() {
        return None;
    }

    Some(ObservationDiff {
        observation_id: clean_text(redactor, &base.id),
        exit_code_base: exit_changed.then_some(base.exit_code).flatten(),
        exit_code_head: exit_changed.then_some(head.exit_code).flatten(),
        scalar_diffs,
        event_diff,
        truncated,
        truncation_notes,
    })
}

fn bound_scalar(
    redactor: &Redactor,
    key: &str,
    value: &ScalarValue,
    max_bytes: usize,
    truncated: &mut bool,
) -> ScalarValue {
    match clean_scalar(redactor, key, value) {
        ScalarValue::Text(text) if text.len() > max_bytes => {
            *truncated = true;
            ScalarValue::Text(truncate_utf8(&text, max_bytes))
        }
        other => other,
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn diff_events(
    base: &[ObservedEvent],
    head: &[ObservedEvent],
    bounds: &DiffBounds,
    redactor: &Redactor,
) -> Option<EventSequenceDiff> {
    if base == head {
        return None;
    }

    let first_divergent_index = base
        .iter()
        .zip(head.iter())
        .position(|(b, h)| b != h)
        .unwrap_or_else(|| base.len().min(head.len()));

    let kind = if same_multiset(base, head) {
        EventDiffKind::OrderChanged
    } else {
        EventDiffKind::ContentChanged
    };

    let truncated =
        base.len() > bounds.max_events_preview || head.len() > bounds.max_events_preview;
    let preview = |events: &[ObservedEvent]| -> Vec<ObservedEvent> {
        events
            .iter()
            .take(bounds.max_events_preview)
            .map(|e| bound_event(e, bounds.max_value_bytes, redactor))
            .collect()
    };

    Some(EventSequenceDiff {
        kind,
        first_divergent_index,
        base_len: base.len(),
        head_len: head.len(),
        base_events: preview(base),
        head_events: preview(head),
        truncated,
    })
}

fn bound_event(event: &ObservedEvent, max_bytes: usize, redactor: &Redactor) -> ObservedEvent {
    let cleaned = clean_event(redactor, event);
    let mut dummy = false;
    ObservedEvent {
        name: if cleaned.name.len() > max_bytes {
            truncate_utf8(&cleaned.name, max_bytes)
        } else {
            cleaned.name
        },
        attributes: cleaned
            .attributes
            .into_iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    bound_scalar(redactor, &k, &v, max_bytes, &mut dummy),
                )
            })
            .collect(),
    }
}

fn same_multiset(base: &[ObservedEvent], head: &[ObservedEvent]) -> bool {
    if base.len() != head.len() {
        return false;
    }

    let mut base_sorted: Vec<&ObservedEvent> = base.iter().collect();
    let mut head_sorted: Vec<&ObservedEvent> = head.iter().collect();
    base_sorted.sort_unstable();
    head_sorted.sort_unstable();
    base_sorted == head_sorted
}
