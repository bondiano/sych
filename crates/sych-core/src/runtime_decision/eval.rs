//! Identity compatibility checks, audited volatile-field masking, and explicit expectation
//! evaluation for [`super::decide_runtime_rounds`].

use std::collections::BTreeSet;

use crate::runtime_obs::{ObservationIdentity, RuntimeObservationReport};
use crate::{EvidenceId, SourceSide};

use super::decide::RoundSummary;
use super::{
    ComparisonPolicy, ExpectationViolation, MaskedFieldAudit, RoundOutcome, RoundRecord,
    RuntimeExpectation,
};

pub(super) struct ObservedRound {
    pub(super) masked_report: RuntimeObservationReport,
    pub(super) evidence_id: Option<EvidenceId>,
}

pub(super) fn collect_and_mask(
    rounds: &[RoundRecord],
    expectations: &[RuntimeExpectation],
    policy: &ComparisonPolicy,
    summary: &mut RoundSummary,
) -> Result<(Vec<ObservedRound>, Vec<ObservedRound>), String> {
    let mut base_obs = Vec::new();
    let mut head_obs = Vec::new();
    let mut anchor_id: Option<&ObservationIdentity> = None;
    let mut audit_set: BTreeSet<MaskedFieldAudit> = BTreeSet::new();
    let mut fields_set: BTreeSet<String> = BTreeSet::new();

    for r in rounds {
        let RoundOutcome::Observed {
            report,
            evidence_id,
        } = &r.outcome
        else {
            continue;
        };
        if report.identity.side != r.side {
            return Err(format!(
                "round {} declared side {:?} but report identity bound {:?}",
                r.round, r.side, report.identity.side
            ));
        }

        if let Some(anchor) = anchor_id {
            verify_compatible_identity(anchor, &report.identity)?;
        } else {
            anchor_id = Some(&report.identity);
        }

        let masked = apply_audited_mask(
            report,
            expectations,
            policy,
            &mut audit_set,
            &mut fields_set,
        );
        let item = ObservedRound {
            masked_report: masked,
            evidence_id: *evidence_id,
        };
        match r.side {
            SourceSide::DiffBase => {
                if let Some(existing) = &summary.base_identity {
                    if existing.commit_oid != report.identity.commit_oid {
                        return Err(format!(
                            "diff_base commit_oid changed across rounds: {} vs {}",
                            existing.commit_oid, report.identity.commit_oid
                        ));
                    }
                } else {
                    summary.base_identity = Some(report.identity.clone());
                }

                base_obs.push(item);
            }
            SourceSide::Head => {
                if let Some(existing) = &summary.head_identity {
                    if existing.commit_oid != report.identity.commit_oid {
                        return Err(format!(
                            "head commit_oid changed across rounds: {} vs {}",
                            existing.commit_oid, report.identity.commit_oid
                        ));
                    }
                } else {
                    summary.head_identity = Some(report.identity.clone());
                }

                head_obs.push(item);
            }
            SourceSide::TargetTip => {
                return Err("target_tip side is not valid for runtime base/head comparison".into());
            }
        }
    }

    summary.masked_fields = audit_set.into_iter().collect();
    summary.compared_fields = fields_set.into_iter().collect();
    Ok((base_obs, head_obs))
}

fn verify_compatible_identity(
    anchor: &ObservationIdentity,
    other: &ObservationIdentity,
) -> Result<(), String> {
    if anchor.scenario_id != other.scenario_id {
        return Err(format!(
            "scenario_id mismatch across rounds: `{}` vs `{}`",
            anchor.scenario_id, other.scenario_id
        ));
    }

    if anchor.profile_name != other.profile_name {
        return Err(format!(
            "profile_name mismatch across rounds: `{}` vs `{}`",
            anchor.profile_name, other.profile_name
        ));
    }

    if anchor.runner_image_digest != other.runner_image_digest {
        return Err(format!(
            "runner_image_digest mismatch across rounds: `{}` vs `{}`",
            anchor.runner_image_digest, other.runner_image_digest
        ));
    }

    if anchor.input_digest != other.input_digest {
        return Err(format!(
            "input_digest mismatch across rounds: {} vs {}",
            anchor.input_digest, other.input_digest
        ));
    }

    if anchor.environment_digest != other.environment_digest {
        return Err(format!(
            "environment_digest mismatch across rounds: {} vs {}",
            anchor.environment_digest, other.environment_digest
        ));
    }

    if anchor.seed != other.seed {
        return Err("seed mismatch across rounds".into());
    }

    Ok(())
}

fn apply_audited_mask(
    report: &RuntimeObservationReport,
    expectations: &[RuntimeExpectation],
    policy: &ComparisonPolicy,
    audits: &mut BTreeSet<MaskedFieldAudit>,
    compared_fields: &mut BTreeSet<String>,
) -> RuntimeObservationReport {
    let mut cloned = report.clone();
    for obs in &mut cloned.observations {
        let mut to_remove = Vec::new();
        for key in obs.scalars.keys() {
            if is_eligible_volatile(&policy.eligible_volatile_fields, &obs.id, key) {
                if is_decisive_field(expectations, &obs.id, key) {
                    audits.insert(MaskedFieldAudit {
                        observation_id: obs.id.clone(),
                        field: key.clone(),
                        masked: false,
                        reason:
                            "MASK_REFUSED_DECISIVE_FIELD: field decides an explicit expectation"
                                .into(),
                    });
                    compared_fields.insert(format!("{}.scalars.{key}", obs.id));
                } else {
                    audits.insert(MaskedFieldAudit {
                        observation_id: obs.id.clone(),
                        field: key.clone(),
                        masked: true,
                        reason: "masked under policy.eligible_volatile_fields".into(),
                    });
                    to_remove.push(key.clone());
                }
            } else {
                compared_fields.insert(format!("{}.scalars.{key}", obs.id));
            }
        }
        for key in to_remove {
            obs.scalars.remove(&key);
        }
        if !obs.events.is_empty() {
            compared_fields.insert(format!("{}.events", obs.id));
        }

        if obs.exit_code.is_some() {
            compared_fields.insert(format!("{}.exit_code", obs.id));
        }
    }
    cloned
}

fn is_eligible_volatile(eligible: &[String], obs_id: &str, field: &str) -> bool {
    let qualified = format!("{obs_id}.{field}");
    eligible.iter().any(|e| e == field || e == &qualified)
}

fn is_decisive_field(expectations: &[RuntimeExpectation], obs_id: &str, field: &str) -> bool {
    expectations.iter().any(|exp| {
        matches!(
            exp,
            RuntimeExpectation::ScalarEquals {
                observation_id,
                field: f,
                ..
            } if observation_id == obs_id && f == field
        )
    })
}

pub(super) fn check_expectations(
    report: &RuntimeObservationReport,
    expectations: &[RuntimeExpectation],
) -> Vec<ExpectationViolation> {
    let mut out = Vec::new();
    for exp in expectations {
        match exp {
            RuntimeExpectation::ScalarEquals {
                observation_id,
                field,
                expected,
            } => {
                let actual = report
                    .observations
                    .iter()
                    .find(|o| o.id == *observation_id)
                    .and_then(|o| o.scalars.get(field));
                if actual != Some(expected) {
                    out.push(ExpectationViolation {
                        observation_id: observation_id.clone(),
                        description: format!("scalar `{field}` must equal {expected}"),
                        actual: actual.map_or_else(|| "missing".into(), ToString::to_string),
                    });
                }
            }
            RuntimeExpectation::EventsEqual {
                observation_id,
                expected,
            } => {
                let actual = report
                    .observations
                    .iter()
                    .find(|o| o.id == *observation_id)
                    .map(|o| &o.events);
                if actual != Some(expected) {
                    out.push(ExpectationViolation {
                        observation_id: observation_id.clone(),
                        description: format!(
                            "events must equal {} expected item(s)",
                            expected.len()
                        ),
                        actual: actual.map_or_else(
                            || "missing observation".into(),
                            |evs| {
                                evs.iter()
                                    .map(|e| e.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" -> ")
                            },
                        ),
                    });
                }
            }
            RuntimeExpectation::EventCountEquals {
                observation_id,
                event_name,
                expected_count,
            } => {
                let actual = report
                    .observations
                    .iter()
                    .find(|o| o.id == *observation_id)
                    .map(|o| {
                        u32::try_from(o.events.iter().filter(|e| e.name == *event_name).count())
                            .unwrap_or(u32::MAX)
                    });
                if actual != Some(*expected_count) {
                    out.push(ExpectationViolation {
                        observation_id: observation_id.clone(),
                        description: format!(
                            "event `{event_name}` count must equal {expected_count}"
                        ),
                        actual: actual.map_or_else(|| "missing".into(), |c| c.to_string()),
                    });
                }
            }
            RuntimeExpectation::ExitCodeEquals {
                observation_id,
                expected,
            } => {
                let actual = report
                    .observations
                    .iter()
                    .find(|o| o.id == *observation_id)
                    .and_then(|o| o.exit_code);
                if actual != Some(*expected) {
                    out.push(ExpectationViolation {
                        observation_id: observation_id.clone(),
                        description: format!("exit_code must equal {expected}"),
                        actual: actual.map_or_else(|| "missing".into(), |c| c.to_string()),
                    });
                }
            }
        }
    }
    out
}
