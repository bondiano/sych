//! Parser and normalizer for versioned structured runtime observations (`runtime_observation`
//! and opted-in `sych_manifest` `observations`). Untrusted fixture output is validated, bounded,
//! scrubbed with [`Redactor`] + [`neutralize_prose`], and marked truncated whenever any limit
//! trims data.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use sych_core::runtime_obs::{
    ObservationIdentity, ObservedArtifact, ObservedEvent, RuntimeArtifactKind,
    RuntimeArtifactStatus, RuntimeObservationReport, ScalarValue, ScenarioObservation,
};
use sych_core::{
    CiFacts, Redactor, SchemaVersion, Sha256Digest, SourceSide, SourceSnapshot, canonical_sha256,
    neutralize_prose, sha256,
};

use super::malformed;
use crate::ci::CiError;

pub(crate) const MAX_OBSERVATIONS: usize = 64;
pub(crate) const MAX_SCALARS_PER_OBSERVATION: usize = 128;
pub(crate) const MAX_EVENTS_PER_OBSERVATION: usize = 256;
pub(crate) const MAX_ATTRIBUTES_PER_EVENT: usize = 32;
pub(crate) const MAX_SCALAR_TEXT_BYTES: usize = 512;
pub(crate) const MAX_ARTIFACTS_PER_REPORT: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    schema_version: u32,
    #[serde(default)]
    scenario_id: Option<String>,
    #[serde(default)]
    input_digest: Option<String>,
    #[serde(default)]
    environment_digest: Option<String>,
    #[serde(default)]
    seed: Option<String>,
    #[serde(default)]
    observations: Vec<WireObservation>,
    #[serde(default)]
    artifacts: Vec<WireArtifact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireArtifact {
    observation_id: String,
    name: String,
    kind: RuntimeArtifactKind,
    content_type: String,
    status: RuntimeArtifactStatus,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    storage_role: Option<String>,
    #[serde(default)]
    redacted: bool,
    #[serde(default)]
    omitted_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireObservation {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) exit_code: Option<i32>,
    #[serde(default)]
    pub(crate) scalars: BTreeMap<String, Value>,
    #[serde(default)]
    pub(crate) events: Vec<WireEvent>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum WireEvent {
    Name(String),
    Detailed(WireDetailedEvent),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireDetailedEvent {
    name: String,
    #[serde(default)]
    attributes: BTreeMap<String, Value>,
}

pub(crate) struct NormalizedObservations {
    pub(crate) observations: Vec<ScenarioObservation>,
    pub(crate) artifacts: Vec<ObservedArtifact>,
    pub(crate) truncated: bool,
    pub(crate) truncation_notes: Vec<String>,
}

pub(crate) struct WireMeta {
    pub(crate) scenario_id: Option<String>,
    pub(crate) input_digest: Option<String>,
    pub(crate) environment_digest: Option<String>,
    pub(crate) seed: Option<String>,
}

/// Parses a standalone `runtime_observation` JSON document (`schema_version: 1`) into `facts`.
pub(crate) fn parse(
    text: &str,
    snapshot: &SourceSnapshot,
    facts: &mut CiFacts,
    redactor: &Redactor,
) -> Result<(), CiError> {
    let raw: WireReport = serde_json::from_str(text).map_err(|e| malformed(facts, &e))?;
    if raw.schema_version != 1 {
        return Err(malformed(
            facts,
            &format!("schema_version {}", raw.schema_version),
        ));
    }

    let meta = WireMeta {
        scenario_id: raw.scenario_id,
        input_digest: raw.input_digest,
        environment_digest: raw.environment_digest,
        seed: raw.seed,
    };
    let mut normalized = normalize_wire_observations(raw.observations, redactor)
        .map_err(|detail| malformed(facts, &detail))?;
    normalize_wire_artifacts(raw.artifacts, redactor, &mut normalized)
        .map_err(|detail| malformed(facts, &detail))?;
    attach_report(snapshot, facts, &meta, normalized, redactor);
    Ok(())
}

/// Builds and attaches a [`RuntimeObservationReport`] to `facts` using `snapshot` and `facts.manifest`.
pub(crate) fn attach_report(
    snapshot: &SourceSnapshot,
    facts: &mut CiFacts,
    meta: &WireMeta,
    normalized: NormalizedObservations,
    redactor: &Redactor,
) {
    let side = facts.side.unwrap_or(SourceSide::Head);
    let fallback_oid = match side {
        SourceSide::DiffBase => snapshot.diff_base.clone(),
        SourceSide::Head => snapshot.head.clone(),
        SourceSide::TargetTip => snapshot.target_tip.clone(),
    };
    let commit_oid = facts
        .manifest
        .as_ref()
        .and_then(|m| m.tested(&fallback_oid))
        .unwrap_or(fallback_oid);
    let scenario_id = meta
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || facts.report.clone(),
            |s| neutralize_prose(&redactor.redact(s)),
        );
    let profile_name = facts
        .manifest
        .as_ref()
        .map_or_else(|| facts.report.clone(), |m| m.job.clone());
    let runner_image_digest = facts
        .manifest
        .as_ref()
        .map_or_else(|| "unknown".into(), |m| m.toolchain.clone());
    let input_digest = parse_or_hash_digest(meta.input_digest.as_deref(), &scenario_id);
    let env_fallback = facts
        .manifest
        .as_ref()
        .and_then(|m| m.environment.as_deref())
        .unwrap_or("local");
    let environment_digest = parse_or_hash_digest(meta.environment_digest.as_deref(), env_fallback);
    let seed = meta
        .seed
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| neutralize_prose(&redactor.redact_field("seed", s)));

    if normalized.truncated {
        for note in &normalized.truncation_notes {
            facts
                .limitations
                .push(format!("OBSERVATION_TRUNCATED: {note}"));
        }
    }

    facts.runtime_observations = Some(Box::new(RuntimeObservationReport {
        schema_version: SchemaVersion,
        identity: ObservationIdentity {
            commit_oid,
            side,
            scenario_id,
            input_digest,
            profile_name,
            runner_image_digest,
            environment_digest,
            seed,
        },
        observations: normalized.observations,
        artifacts: normalized.artifacts,
        truncated: normalized.truncated,
        truncation_notes: normalized.truncation_notes,
    }));
}

fn parse_or_hash_digest(raw: Option<&str>, fallback: &str) -> Sha256Digest {
    if let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(digest) = text.parse() {
            return digest;
        }

        if let Ok(digest) = format!("sha256:{text}").parse() {
            return digest;
        }

        return sha256(text.as_bytes());
    }

    canonical_sha256(&fallback).unwrap_or_else(|_| sha256(fallback.as_bytes()))
}

pub(crate) fn normalize_wire_observations(
    raw: Vec<WireObservation>,
    redactor: &Redactor,
) -> Result<NormalizedObservations, String> {
    let mut truncated = false;
    let mut truncation_notes = Vec::new();
    let total = raw.len();
    if total > MAX_OBSERVATIONS {
        truncated = true;
        truncation_notes.push(format!(
            "{} observations over the {MAX_OBSERVATIONS} limit were dropped",
            total - MAX_OBSERVATIONS
        ));
    }

    let mut observations = Vec::with_capacity(total.min(MAX_OBSERVATIONS));
    for item in raw.into_iter().take(MAX_OBSERVATIONS) {
        let obs = normalize_one(item, redactor)?;
        if obs.truncated {
            truncated = true;
        }

        observations.push(obs);
    }

    Ok(NormalizedObservations {
        observations,
        artifacts: Vec::new(),
        truncated,
        truncation_notes,
    })
}

fn normalize_wire_artifacts(
    raw: Vec<WireArtifact>,
    redactor: &Redactor,
    out: &mut NormalizedObservations,
) -> Result<(), String> {
    let total = raw.len();
    if total > MAX_ARTIFACTS_PER_REPORT {
        out.truncated = true;
        out.truncation_notes.push(format!(
            "{} artifacts over the {MAX_ARTIFACTS_PER_REPORT} limit were dropped",
            total - MAX_ARTIFACTS_PER_REPORT
        ));
    }

    for item in raw.into_iter().take(MAX_ARTIFACTS_PER_REPORT) {
        let observation_id = neutralize_prose(&redactor.redact(item.observation_id.trim()));
        let name = neutralize_prose(&redactor.redact(item.name.trim()));
        if observation_id.is_empty() || name.is_empty() {
            return Err("artifact observation_id and name must not be empty".into());
        }

        let sha256 = match item
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_sha) => {
                let parsed = raw_sha
                    .parse::<Sha256Digest>()
                    .or_else(|_| format!("sha256:{raw_sha}").parse::<Sha256Digest>())
                    .map_err(|e| format!("artifact `{name}` invalid sha256: {e}"))?;
                Some(parsed)
            }
            None => None,
        };
        let storage_role = item
            .storage_role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| neutralize_prose(&redactor.redact(r)));
        let omitted_reason = item
            .omitted_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|r| truncate_text(&neutralize_prose(&redactor.redact(r))).0);
        out.artifacts.push(ObservedArtifact {
            observation_id,
            name,
            kind: item.kind,
            content_type: neutralize_prose(&redactor.redact(item.content_type.trim())),
            status: item.status,
            sha256,
            size_bytes: item.size_bytes,
            storage_role,
            redacted: item.redacted,
            omitted_reason,
        });
    }
    Ok(())
}

fn normalize_one(raw: WireObservation, redactor: &Redactor) -> Result<ScenarioObservation, String> {
    let id = neutralize_prose(&redactor.redact(raw.id.trim()));
    if id.is_empty() {
        return Err("observation id must not be empty".into());
    }

    let mut truncated = false;
    let mut truncation_notes = Vec::new();

    let total_scalars = raw.scalars.len();
    if total_scalars > MAX_SCALARS_PER_OBSERVATION {
        truncated = true;
        truncation_notes.push(format!(
            "{} scalar fields over the {MAX_SCALARS_PER_OBSERVATION} limit were dropped",
            total_scalars - MAX_SCALARS_PER_OBSERVATION
        ));
    }

    let mut scalars = BTreeMap::new();
    for (key, value) in raw.scalars.into_iter().take(MAX_SCALARS_PER_OBSERVATION) {
        let clean_key = neutralize_prose(&redactor.redact(key.trim()));
        if clean_key.is_empty() {
            return Err(format!("observation `{id}` has an empty scalar key"));
        }

        let (scalar, was_cut) = parse_scalar(&clean_key, value, redactor)?;
        if was_cut {
            truncated = true;
            truncation_notes.push(format!(
                "scalar `{clean_key}` truncated to {MAX_SCALAR_TEXT_BYTES} bytes"
            ));
        }

        scalars.insert(clean_key, scalar);
    }

    let total_events = raw.events.len();
    if total_events > MAX_EVENTS_PER_OBSERVATION {
        truncated = true;
        truncation_notes.push(format!(
            "{} events over the {MAX_EVENTS_PER_OBSERVATION} limit were dropped",
            total_events - MAX_EVENTS_PER_OBSERVATION
        ));
    }

    let mut events = Vec::with_capacity(total_events.min(MAX_EVENTS_PER_OBSERVATION));
    for raw_event in raw.events.into_iter().take(MAX_EVENTS_PER_OBSERVATION) {
        let (event, event_notes) = normalize_event(&id, raw_event, redactor)?;
        if !event_notes.is_empty() {
            truncated = true;
            truncation_notes.extend(event_notes);
        }

        events.push(event);
    }

    Ok(ScenarioObservation {
        id,
        scalars,
        events,
        exit_code: raw.exit_code,
        truncated,
        truncation_notes,
    })
}

fn normalize_event(
    obs_id: &str,
    raw: WireEvent,
    redactor: &Redactor,
) -> Result<(ObservedEvent, Vec<String>), String> {
    let (raw_name, raw_attrs) = match raw {
        WireEvent::Name(name) => (name, BTreeMap::new()),
        WireEvent::Detailed(WireDetailedEvent { name, attributes }) => (name, attributes),
    };
    let mut notes = Vec::new();
    let (name, name_cut) = truncate_text(&neutralize_prose(&redactor.redact(raw_name.trim())));
    if name.is_empty() {
        return Err(format!(
            "observation `{obs_id}` has an event with empty name"
        ));
    }

    if name_cut {
        notes.push(format!(
            "event name truncated to {MAX_SCALAR_TEXT_BYTES} bytes"
        ));
    }

    let total_attrs = raw_attrs.len();
    if total_attrs > MAX_ATTRIBUTES_PER_EVENT {
        notes.push(format!(
            "event `{name}` dropped {} attributes over the {MAX_ATTRIBUTES_PER_EVENT} limit",
            total_attrs - MAX_ATTRIBUTES_PER_EVENT
        ));
    }

    let mut attributes = BTreeMap::new();
    for (k, v) in raw_attrs.into_iter().take(MAX_ATTRIBUTES_PER_EVENT) {
        let clean_k = neutralize_prose(&redactor.redact(k.trim()));
        if clean_k.is_empty() {
            return Err(format!(
                "observation `{obs_id}` event `{name}` has an empty attribute key"
            ));
        }

        let (scalar, cut) = parse_scalar(&clean_k, v, redactor)?;
        if cut {
            notes.push(format!(
                "event `{name}` attribute `{clean_k}` truncated to {MAX_SCALAR_TEXT_BYTES} bytes"
            ));
        }

        attributes.insert(clean_k, scalar);
    }

    Ok((ObservedEvent { name, attributes }, notes))
}

fn parse_scalar(
    key: &str,
    value: Value,
    redactor: &Redactor,
) -> Result<(ScalarValue, bool), String> {
    match value {
        Value::Null => Ok((ScalarValue::Null, false)),
        Value::Bool(b) => Ok((ScalarValue::Bool(b), false)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok((ScalarValue::Integer(i), false))
            } else {
                let text = n.to_string();
                let parsed: f64 = text
                    .parse()
                    .map_err(|_| format!("scalar `{key}` has invalid number `{text}`"))?;
                if !parsed.is_finite() {
                    return Err(format!("scalar `{key}` must be a finite number"));
                }

                Ok((ScalarValue::Decimal(text), false))
            }
        }
        Value::String(s) => {
            let scrubbed = neutralize_prose(&redactor.redact_field(key, &s));
            let (bounded, cut) = truncate_text(&scrubbed);
            Ok((ScalarValue::Text(bounded), cut))
        }
        Value::Array(_) | Value::Object(_) => Err(format!(
            "scalar `{key}` must be null, bool, number, or string"
        )),
    }
}

fn truncate_text(text: &str) -> (String, bool) {
    if text.len() <= MAX_SCALAR_TEXT_BYTES {
        return (text.to_owned(), false);
    }

    let mut end = MAX_SCALAR_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &text[..end]), true)
}
