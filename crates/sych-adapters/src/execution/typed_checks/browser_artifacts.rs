//! Bounded, safe reading, redaction, and omission of Playwright browser artifacts (`#371`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path};

use serde::Deserialize;
use serde_json::Value;
use sych_core::runtime_obs::{
    ObservedArtifact, RuntimeArtifactKind, RuntimeArtifactStatus, ScalarValue,
};
use sych_core::typed_checks::{BrowserCheckPolicy, BrowserCheckSpec, BrowserStep};
use sych_core::{Redactor, SourceSide, holds_secret, neutralize_prose, sha256};

use super::super::runner::CapturedArtifact;
use super::MAX_TEXT_BYTES;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Deserialize)]
pub(super) struct RunnerArtifact {
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) content_type: String,
    pub(super) status: String,
    #[serde(default)]
    pub(super) file_name: Option<String>,
    #[serde(default)]
    pub(super) redacted: bool,
    #[serde(default)]
    pub(super) omitted_reason: Option<String>,
}

pub(super) struct ArtifactContext<'a> {
    pub(super) spec: &'a BrowserCheckSpec,
    pub(super) policy: &'a BrowserCheckPolicy,
    pub(super) side: SourceSide,
    pub(super) round: Option<u32>,
    pub(super) artifacts_dir: &'a Path,
    pub(super) saw_sensitive: bool,
    pub(super) sensitive_values: &'a [String],
    pub(super) redactor: &'a Redactor,
}

/// Builds a deterministic, URL-safe storage role under `browser_artifact/` for one artifact.
#[must_use]
pub fn browser_artifact_role(
    side: SourceSide,
    round: Option<u32>,
    check_id: &str,
    name: &str,
) -> String {
    let side_tag = match side {
        SourceSide::DiffBase => "diff_base",
        SourceSide::Head => "head",
        SourceSide::TargetTip => "target_tip",
    };
    let round_tag = round.map_or_else(String::new, |r| format!("-r{r}"));
    let raw_id = format!("{side_tag}{round_tag}-{check_id}-{name}");
    let clean_id: String = raw_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    format!("browser_artifact/{clean_id}")
}

pub(super) fn process_artifact(
    raw: &RunnerArtifact,
    ctx: &ArtifactContext<'_>,
    scalars: &mut BTreeMap<String, ScalarValue>,
    artifacts_meta: &mut Vec<ObservedArtifact>,
    captured_artifacts: &mut Vec<CapturedArtifact>,
) {
    let kind = match raw.kind.as_str() {
        "screenshot" => RuntimeArtifactKind::Screenshot,
        "trace" => RuntimeArtifactKind::Trace,
        _ => RuntimeArtifactKind::ConsoleLog,
    };
    let clean_name = scrub_text(ctx.redactor, ctx.sensitive_values, "name", &raw.name);
    let clean_ct = scrub_text(
        ctx.redactor,
        ctx.sensitive_values,
        "content_type",
        &raw.content_type,
    );

    let final_bytes = match load_and_sanitize_artifact(raw, kind, ctx) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(reason) => {
            artifacts_meta.push(omitted_artifact(
                &ctx.spec.id,
                clean_name,
                kind,
                clean_ct,
                reason,
            ));
            return;
        }
    };

    let digest = sha256(&final_bytes);
    let role = browser_artifact_role(ctx.side, ctx.round, &ctx.spec.id, &clean_name);
    if kind == RuntimeArtifactKind::Screenshot {
        let stem = clean_name.strip_suffix(".png").unwrap_or(&clean_name);
        let scalar_key = if stem == "final" {
            "browser.screenshot_sha256".to_owned()
        } else {
            format!("browser.screenshot_sha256.{stem}")
        };
        scalars.insert(scalar_key, ScalarValue::Text(digest.to_string()));
    }

    let size_bytes = u64::try_from(final_bytes.len()).unwrap_or(u64::MAX);
    let redacted = raw.redacted || kind == RuntimeArtifactKind::ConsoleLog;
    artifacts_meta.push(ObservedArtifact {
        observation_id: ctx.spec.id.clone(),
        name: clean_name.clone(),
        kind,
        content_type: clean_ct.clone(),
        status: RuntimeArtifactStatus::Stored,
        sha256: Some(digest),
        size_bytes: Some(size_bytes),
        storage_role: Some(role.clone()),
        redacted,
        omitted_reason: None,
    });
    captured_artifacts.push(CapturedArtifact {
        side: ctx.side,
        round: ctx.round,
        observation_id: ctx.spec.id.clone(),
        name: clean_name,
        kind,
        content_type: clean_ct,
        bytes: final_bytes,
        redacted,
        storage_role: role,
    });
}

pub(super) fn collect_sensitive_values(steps: &[BrowserStep]) -> Vec<String> {
    let mut out = Vec::new();
    for step in steps {
        if let BrowserStep::Fill {
            selector,
            value,
            sensitive,
        } = step
        {
            let lower = selector.to_ascii_lowercase();
            let looks_sensitive = *sensitive
                || lower.contains("password")
                || lower.contains("passwd")
                || lower.contains("secret")
                || lower.contains("token")
                || lower.contains("api_key")
                || lower.contains("apikey")
                || lower.contains("credential");
            if looks_sensitive && value.len() >= 4 {
                out.push(value.clone());
            }
        }
    }
    out
}

pub(super) fn scrub_text(
    redactor: &Redactor,
    sensitive_values: &[String],
    key: &str,
    raw: &str,
) -> String {
    let mut text = raw.to_owned();
    for val in sensitive_values {
        if val.len() >= 4 {
            text = text.replace(val.as_str(), "[REDACTED]");
        }
    }
    let cleaned = neutralize_prose(&redactor.redact_field(key, &text));
    if cleaned.len() <= MAX_TEXT_BYTES {
        return cleaned;
    }

    let mut cut = MAX_TEXT_BYTES;
    while cut > 0 && !cleaned.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &cleaned[..cut])
}

pub(super) fn json_to_clean_scalar(
    val: &Value,
    key: &str,
    sensitive_values: &[String],
    redactor: &Redactor,
) -> ScalarValue {
    match val {
        Value::Null => ScalarValue::Null,
        Value::Bool(b) => ScalarValue::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| ScalarValue::Decimal(n.to_string()), ScalarValue::Integer),
        Value::String(s) => ScalarValue::Text(scrub_text(redactor, sensitive_values, key, s)),
        Value::Array(_) | Value::Object(_) => ScalarValue::Text(scrub_text(
            redactor,
            sensitive_values,
            key,
            &val.to_string(),
        )),
    }
}

fn omitted_artifact(
    obs_id: &str,
    name: String,
    kind: RuntimeArtifactKind,
    content_type: String,
    reason: String,
) -> ObservedArtifact {
    ObservedArtifact {
        observation_id: obs_id.to_owned(),
        name,
        kind,
        content_type,
        status: RuntimeArtifactStatus::Omitted,
        sha256: None,
        size_bytes: None,
        storage_role: None,
        redacted: false,
        omitted_reason: Some(reason),
    }
}

fn load_and_sanitize_artifact(
    raw: &RunnerArtifact,
    kind: RuntimeArtifactKind,
    ctx: &ArtifactContext<'_>,
) -> Result<Option<Vec<u8>>, String> {
    if raw.status != "STORED" {
        return Err(scrub_text(
            ctx.redactor,
            ctx.sensitive_values,
            "omitted_reason",
            raw.omitted_reason.as_deref().unwrap_or("OMITTED"),
        ));
    }

    let Some(file_name) = raw.file_name.as_deref() else {
        return Ok(None);
    };
    let raw_bytes =
        read_safe_artifact_file(ctx.artifacts_dir, file_name, ctx.policy.max_artifact_bytes)
            .map_err(|_| "OMITTED_UNSAFE_OR_OVERSIZED_ARTIFACT".to_owned())?;
    let final_bytes = sanitize_artifact_bytes(kind, raw_bytes, ctx)?;
    if final_bytes.len() > ctx.policy.max_artifact_bytes {
        return Err("ARTIFACT_SIZE_LIMIT_EXCEEDED".into());
    }

    Ok(Some(final_bytes))
}

fn sanitize_artifact_bytes(
    kind: RuntimeArtifactKind,
    raw_bytes: Vec<u8>,
    ctx: &ArtifactContext<'_>,
) -> Result<Vec<u8>, String> {
    match kind {
        RuntimeArtifactKind::Trace => {
            let text_probe = String::from_utf8_lossy(&raw_bytes);
            if ctx.saw_sensitive
                || contains_sensitive_literal(&text_probe, ctx.sensitive_values)
                || holds_secret(&text_probe)
            {
                return Err("OMITTED_UNREDACTABLE_TRACE: sensitive credentials detected".into());
            }

            Ok(raw_bytes)
        }
        RuntimeArtifactKind::ConsoleLog => {
            let text = String::from_utf8_lossy(&raw_bytes);
            Ok(scrub_multiline(ctx.redactor, ctx.sensitive_values, &text).into_bytes())
        }
        RuntimeArtifactKind::Screenshot => {
            if !raw_bytes.starts_with(PNG_MAGIC) {
                return Err("OMITTED_INVALID_PNG".into());
            }

            Ok(raw_bytes)
        }
    }
}

fn read_safe_artifact_file(
    artifacts_dir: &Path,
    file_name: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut comps = Path::new(file_name).components();
    let Some(Component::Normal(single)) = comps.next() else {
        return Err("invalid artifact file name".into());
    };
    if comps.next().is_some() {
        return Err("path traversal in artifact file name".into());
    }

    let path = artifacts_dir.join(single);
    let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("refused symlink or non-regular artifact".into());
    }

    if usize::try_from(meta.len()).unwrap_or(usize::MAX) > max_bytes {
        return Err("artifact exceeds max_artifact_bytes".into());
    }

    fs::read(&path).map_err(|e| e.to_string())
}

fn contains_sensitive_literal(text: &str, sensitive_values: &[String]) -> bool {
    sensitive_values
        .iter()
        .any(|v| v.len() >= 4 && text.contains(v.as_str()))
}

fn scrub_multiline(redactor: &Redactor, sensitive_values: &[String], raw: &str) -> String {
    raw.lines()
        .map(|line| {
            let mut text = line.to_owned();
            for val in sensitive_values {
                if val.len() >= 4 {
                    text = text.replace(val.as_str(), "[REDACTED]");
                }
            }
            neutralize_prose(&redactor.redact(&text))
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}
