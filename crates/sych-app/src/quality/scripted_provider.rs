//! Deterministic, file-backed `ModelProvider` used by offline stage-level quality evaluation
//! (`sych eval measure --provider-script ...`). Drives the real production `Engine::run` and
//! `Engine::replay` paths with zero external network calls or provider credentials.

use std::collections::BTreeMap;
use std::fs;
use std::future::{Future, ready};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sych_core::config::{AggregationMode, BillingKind, Enforcement, Role, ServerConfig};
use sych_core::model::{
    Capabilities, ErrorKind, Finish, ModelProvider, ModelReply, ModelRequest, ObservedUsage,
    PriceCard, ProviderError, Route, RoutePlan, Speaker,
};
use sych_core::{MicroUsd, SchemaVersion, canonical_sha256};

use crate::backend::{Backend, ResolveError, Resolved, Routing};
use crate::errors::Failure;

/// Versioned script file defining deterministic provider responses or errors for stage evals.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderScript {
    pub schema_version: SchemaVersion,
    #[serde(default)]
    pub model_name: Option<String>,
    pub rules: Vec<ScriptRule>,
}

/// One matching rule evaluated in order against incoming [`ModelRequest`]s.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptRule {
    pub schema_name: String,
    #[serde(default)]
    pub all_prompt_contains: Vec<String>,
    #[serde(default)]
    pub any_prompt_contains: Vec<String>,
    #[serde(default)]
    pub none_prompt_contains: Vec<String>,
    #[serde(default)]
    pub call_index: Option<usize>,
    #[serde(default)]
    pub reply_json: Option<Value>,
    #[serde(default)]
    pub error: Option<ScriptedError>,
    #[serde(default = "default_input_tokens")]
    pub input_tokens: u64,
    #[serde(default = "default_output_tokens")]
    pub output_tokens: u64,
    #[serde(default)]
    pub reported_cost_micro_usd: Option<u64>,
}

const fn default_input_tokens() -> u64 {
    120
}

const fn default_output_tokens() -> u64 {
    60
}

/// Deterministic provider failure injected by a script rule (e.g. outage / timeout tests).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedError {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(default = "default_dispatched")]
    pub dispatched: bool,
    #[serde(default)]
    pub retry_after_seconds: Option<u32>,
}

const fn default_dispatched() -> bool {
    true
}

/// In-process deterministic provider backed by a [`ProviderScript`].
pub struct ScriptedProvider {
    script: ProviderScript,
    calls_by_schema: Mutex<BTreeMap<String, usize>>,
}

impl ScriptedProvider {
    /// Parses a versioned provider script JSON file from disk.
    pub fn from_file(path: &Path) -> Result<Self, Failure> {
        let raw = fs::read_to_string(path)
            .map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
        let script: ProviderScript = sych_core::decode(&raw).map_err(|e| {
            Failure::invalid(format!("{}: invalid provider script: {e}", path.display()))
        })?;
        for (i, rule) in script.rules.iter().enumerate() {
            if rule.reply_json.is_none() && rule.error.is_none() {
                return Err(Failure::invalid(format!(
                    "{}: rules[{i}] must set either reply_json or error",
                    path.display()
                )));
            }

            if rule.reply_json.is_some() && rule.error.is_some() {
                return Err(Failure::invalid(format!(
                    "{}: rules[{i}] cannot set both reply_json and error",
                    path.display()
                )));
            }
        }
        Ok(Self::new(script))
    }

    /// Constructs a provider directly from an in-memory script.
    #[must_use]
    pub fn new(script: ProviderScript) -> Self {
        Self {
            script,
            calls_by_schema: Mutex::new(BTreeMap::new()),
        }
    }

    /// Declared model name reported in route metadata.
    #[must_use]
    pub fn model_name(&self) -> &str {
        self.script
            .model_name
            .as_deref()
            .unwrap_or("scripted/eval-v1")
    }

    /// Resets per-schema call counters between isolated eval cases.
    pub fn reset_case(&self) {
        self.calls_by_schema
            .lock()
            .expect("scripted provider lock poisoned")
            .clear();
    }
}

#[derive(Debug, Clone)]
struct PromptSpanRef {
    id: String,
    side: String,
    path: String,
    start_line: u32,
}

fn parse_prompt_spans(user_text: &str) -> Vec<PromptSpanRef> {
    user_text
        .lines()
        .filter_map(|line| line.strip_prefix("<<<DATA "))
        .filter_map(|rest| {
            let mut words = rest.split(' ').skip(1);
            let id = words.next()?;
            let side = words.next()?;
            let place = words.next()?;
            if !id.starts_with("ref-") {
                return None;
            }

            let (path, lines) = place.rsplit_once(':')?;
            let start_line = lines.split('-').next()?.parse::<u32>().ok()?;
            Some(PromptSpanRef {
                id: id.to_owned(),
                side: side.to_owned(),
                path: path.to_owned(),
                start_line,
            })
        })
        .collect()
}

fn resolve_placeholder(raw: &str, spans: &[PromptSpanRef]) -> String {
    if raw == "{{FIRST_HEAD_REF}}" {
        return spans
            .iter()
            .find(|s| s.side == "HEAD")
            .map_or_else(|| "ref-1".to_owned(), |s| s.id.clone());
    }

    if let Some(rest) = raw
        .strip_prefix("{{REF_FOR:")
        .and_then(|s| s.strip_suffix("}}"))
    {
        let (side, path) = rest.split_once(':').unwrap_or(("HEAD", rest));
        if let Some(found) = spans.iter().find(|s| s.side == side && s.path == path) {
            return found.id.clone();
        }
    }

    raw.to_owned()
}

fn substitute_refs(value: &Value, spans: &[PromptSpanRef]) -> Value {
    match value {
        Value::String(text) => {
            if text == "{{FIRST_HEAD_LINE}}" {
                let line = spans
                    .iter()
                    .find(|s| s.side == "HEAD")
                    .map_or(1, |s| s.start_line);
                return Value::from(line);
            }

            Value::String(resolve_placeholder(text, spans))
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| substitute_refs(v, spans)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), substitute_refs(v, spans)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn fallback_reply(schema_name: &str) -> Value {
    match schema_name {
        "candidate_verdicts" => serde_json::json!({
            "verdicts": [],
            "context_requests": []
        }),
        "review" => serde_json::json!({
            "assessments": [],
            "candidates": [],
            "context_requests": [],
            "unresolved_questions": []
        }),
        _ => serde_json::json!({
            "candidates": [],
            "context_requests": [],
            "unresolved_questions": []
        }),
    }
}

impl ScriptedProvider {
    fn match_rule(
        &self,
        schema_name: &str,
        call_index: usize,
        prompt_text: &str,
    ) -> Option<&ScriptRule> {
        self.script.rules.iter().find(|rule| {
            if rule.schema_name != schema_name {
                return false;
            }

            if let Some(expected_idx) = rule.call_index
                && expected_idx != call_index
            {
                return false;
            }

            if !rule
                .all_prompt_contains
                .iter()
                .all(|needle| prompt_text.contains(needle))
            {
                return false;
            }

            if !rule.any_prompt_contains.is_empty()
                && !rule
                    .any_prompt_contains
                    .iter()
                    .any(|needle| prompt_text.contains(needle))
            {
                return false;
            }

            !rule
                .none_prompt_contains
                .iter()
                .any(|needle| prompt_text.contains(needle))
        })
    }

    fn reply_for_request(&self, request: &ModelRequest) -> Result<ModelReply, ProviderError> {
        let call_index = {
            let mut counts = self
                .calls_by_schema
                .lock()
                .expect("scripted provider lock poisoned");
            let entry = counts.entry(request.schema_name.clone()).or_insert(0);
            let idx = *entry;
            *entry += 1;
            idx
        };
        let prompt_text = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let user_text = request
            .messages
            .iter()
            .find(|m| m.speaker == Speaker::User)
            .map_or("", |m| m.content.as_str());
        let spans = parse_prompt_spans(user_text);

        let Some(rule) = self.match_rule(&request.schema_name, call_index, &prompt_text) else {
            return Ok(ModelReply {
                text: fallback_reply(&request.schema_name).to_string(),
                finish: Finish::Complete,
                resolved_model: Some(self.model_name().to_owned()),
                upstream_provider: Some("scripted".into()),
                generation_id: Some(format!("scripted-fallback-{call_index}")),
                usage: ObservedUsage {
                    input_tokens: Some(default_input_tokens()),
                    output_tokens: Some(default_output_tokens()),
                    reasoning_tokens: None,
                },
                reported_cost: Some(MicroUsd(0)),
                billing_source: None,
                allowance: None,
                list_cost: None,
            });
        };

        if let Some(err) = &rule.error {
            return Err(ProviderError {
                kind: err.kind,
                dispatched: err.dispatched,
                message: err.message.clone(),
                retry_after_seconds: err.retry_after_seconds,
            });
        }

        let reply_value = rule.reply_json.as_ref().map_or_else(
            || fallback_reply(&request.schema_name),
            |v| substitute_refs(v, &spans),
        );
        Ok(ModelReply {
            text: reply_value.to_string(),
            finish: Finish::Complete,
            resolved_model: Some(self.model_name().to_owned()),
            upstream_provider: Some("scripted".into()),
            generation_id: Some(format!("scripted-{}-{call_index}", request.schema_name)),
            usage: ObservedUsage {
                input_tokens: Some(rule.input_tokens),
                output_tokens: Some(rule.output_tokens),
                reasoning_tokens: None,
            },
            reported_cost: Some(MicroUsd(rule.reported_cost_micro_usd.unwrap_or(0))),
            billing_source: None,
            allowance: None,
            list_cost: None,
        })
    }
}

impl ModelProvider for ScriptedProvider {
    fn complete(
        &self,
        request: &ModelRequest,
    ) -> impl Future<Output = Result<ModelReply, ProviderError>> {
        ready(self.reply_for_request(request))
    }
}

/// Offline deterministic [`Routing`] backed by a [`ScriptedProvider`] for stage-level evals.
/// Uses the server's redaction and budgets without requiring external network egress or keys.
pub fn scripted_routing(
    server: &ServerConfig,
    provider: Arc<ScriptedProvider>,
    roles: &[Role],
) -> Result<Routing, ResolveError> {
    let profile_name = "scripted".to_owned();
    let chains: BTreeMap<Role, Vec<String>> = roles
        .iter()
        .copied()
        .map(|role| (role, vec![profile_name.clone()]))
        .collect();
    let revision = canonical_sha256(&chains)
        .map_err(|e| ResolveError::Invalid(e.to_string()))?
        .to_string();
    let plan = RoutePlan {
        chains,
        reviewer_panel: Vec::new(),
        revision: revision.clone(),
    };
    let resolved = Resolved {
        route: Route {
            profile: profile_name.clone(),
            provider: "scripted".into(),
            adapter: "scripted".into(),
            model: provider.model_name().to_owned(),
            billing: BillingKind::ApiUsage,
            enforcement: Enforcement::ApiHard,
            capabilities: Capabilities {
                structured_output: true,
                context_tokens: Some(128_000),
                output_cap_enforced: true,
                usage_reported: true,
                cost_reported: true,
                hidden_calls: false,
                reasoning_off: true,
            },
        },
        upstreams: Vec::new(),
        reasoning_effort: None,
        max_units_per_call: None,
        max_shown_tokens_per_call: None,
        price: Some(PriceCard {
            input_per_mtok: 0,
            output_per_mtok: 0,
        }),
        price_revision: Some("scripted-v1".into()),
        fixed_fee: None,
        provider: Backend::Scripted(provider),
    };
    let mut profiles = BTreeMap::new();
    profiles.insert(profile_name, Ok(resolved));
    Ok(Routing {
        plan,
        profiles,
        on: Vec::new(),
        cooldown_seconds: 0,
        redactor: server.redaction.redactor().map_err(ResolveError::Invalid)?,
        models_revision: revision,
        aggregation_mode: AggregationMode::Evidence,
        min_votes: None,
        panel_expansion_rounds: 0,
        recheck: Box::new(|_| Ok(())),
    })
}
