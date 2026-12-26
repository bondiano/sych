//! Isolated executor for typed HTTP, read-only SQL, and functional checks (`#369`).
//!
//! Validates every check against the trusted [`TypedChecksProfile`] before execution, enforces
//! loopback-only HTTP targets with bounded response reading, enforces double-layered read-only
//! SQL (`sqlparser` AST proof + `read_only(true)` database connection + typed bind parameters),
//! redacts all extracted scalars/events, and turns every missing trace/field/timeout into an
//! explicit [`TypedCheckGap`] rather than silently substituting an empty value or success.

mod http;
mod sql;
mod sql_guard;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Number, Value};
use sych_core::runtime_obs::{
    ObservationIdentity, ObservedEvent, RuntimeObservationReport, ScalarValue, ScenarioObservation,
};
use sych_core::typed_checks::{
    FunctionalCheckPolicy, FunctionalCheckSpec, TypedCheckGap, TypedCheckGapCode, TypedCheckPlan,
    TypedCheckSpec, TypedChecksProfile,
};
use sych_core::{Redactor, SchemaVersion, neutralize_prose};

pub use http::execute_http_check;
pub use sql::execute_read_only_sql;
pub use sql_guard::{prepare_read_only_sql, validate_read_only_sql};

pub(super) const MAX_TEXT_BYTES: usize = 512;
pub(super) const MAX_SCALARS_PER_CHECK: usize = 128;

/// Raw structured output returned by a fixture's functional action handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionalActionOutput {
    pub exit_code: i32,
    pub scalars: BTreeMap<String, ScalarValue>,
    /// `None` explicitly signals a missing event trace (emits [`TypedCheckGapCode::MissingEventTrace`]).
    pub events: Option<Vec<ObservedEvent>>,
}

/// Fixture-side handler for approved functional check actions.
pub trait FunctionalActionHandler: Send + Sync {
    /// Executes one validated [`FunctionalCheckSpec`].
    ///
    /// # Errors
    /// Returns an explicit [`TypedCheckGap`] on action failure, timeout, or missing output.
    fn execute(&self, spec: &FunctionalCheckSpec) -> Result<FunctionalActionOutput, TypedCheckGap>;
}

/// Runtime handles available to execute a [`TypedCheckPlan`] inside one isolated round.
#[derive(Default)]
pub struct TypedCheckRuntime<'a> {
    pub http_base_url: Option<&'a str>,
    pub sql_db_path: Option<&'a Path>,
    pub functional_handler: Option<&'a dyn FunctionalActionHandler>,
}

/// Output of executing a [`TypedCheckPlan`]: collected observations plus explicit gaps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedPlanExecution {
    pub observations: Vec<ScenarioObservation>,
    pub gaps: Vec<TypedCheckGap>,
}

impl TypedPlanExecution {
    /// Wraps collected observations into a versioned [`RuntimeObservationReport`].
    #[must_use]
    pub fn into_report(self, identity: ObservationIdentity) -> RuntimeObservationReport {
        RuntimeObservationReport {
            schema_version: SchemaVersion,
            identity,
            observations: self.observations,
            truncated: false,
            truncation_notes: Vec::new(),
        }
    }

    /// Serializes collected observations into the `runtime_observation` wire JSON accepted by
    /// `ci::runtime_obs::parse` (`schema_version: 1`, flat scalar values and detailed events).
    ///
    /// # Errors
    /// Returns a JSON serialization error if encoding fails.
    pub fn to_wire_json(
        &self,
        scenario_id: &str,
        seed: Option<&str>,
    ) -> Result<String, serde_json::Error> {
        let mut root = Map::new();
        root.insert("schema_version".into(), Value::Number(1.into()));
        root.insert("scenario_id".into(), Value::String(scenario_id.to_owned()));
        if let Some(seed) = seed {
            root.insert("seed".into(), Value::String(seed.to_owned()));
        }

        let obs: Vec<Value> = self
            .observations
            .iter()
            .map(|o| {
                let mut m = Map::new();
                m.insert("id".into(), Value::String(o.id.clone()));
                if let Some(code) = o.exit_code {
                    m.insert("exit_code".into(), Value::Number(code.into()));
                }

                let scalars: Map<String, Value> = o
                    .scalars
                    .iter()
                    .map(|(k, v)| (k.clone(), scalar_to_wire_json(v)))
                    .collect();
                m.insert("scalars".into(), Value::Object(scalars));
                let events: Vec<Value> = o
                    .events
                    .iter()
                    .map(|ev| {
                        let attrs: Map<String, Value> = ev
                            .attributes
                            .iter()
                            .map(|(k, v)| (k.clone(), scalar_to_wire_json(v)))
                            .collect();
                        let mut em = Map::new();
                        em.insert("name".into(), Value::String(ev.name.clone()));
                        em.insert("attributes".into(), Value::Object(attrs));
                        Value::Object(em)
                    })
                    .collect();
                m.insert("events".into(), Value::Array(events));
                Value::Object(m)
            })
            .collect();
        root.insert("observations".into(), Value::Array(obs));
        serde_json::to_string(&Value::Object(root))
    }
}

/// Validates every approved SQL query in `profile` via `sqlparser` and every check in `plan`
/// against `profile` before any runner launches.
///
/// # Errors
/// Returns refusal messages whenever any SQL query or check spec violates the closed policy.
pub fn validate_profile_and_plan(
    profile: &TypedChecksProfile,
    plan: &TypedCheckPlan,
) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    if let Some(sql) = &profile.sql {
        for (id, query) in &sql.queries {
            if let Err(why) = prepare_read_only_sql(&query.sql, &query.params) {
                errors.push(format!("sql.queries.{id}: {why}"));
            }
        }
    }

    if let Err(plan_errs) = profile.validate_plan(plan) {
        errors.extend(plan_errs);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Executes every check in `plan` sequentially against `runtime` after validating against `profile`.
pub async fn execute_typed_plan(
    profile: &TypedChecksProfile,
    plan: &TypedCheckPlan,
    runtime: &TypedCheckRuntime<'_>,
    redactor: &Redactor,
) -> TypedPlanExecution {
    if let Err(errors) = validate_profile_and_plan(profile, plan) {
        let gaps = errors
            .into_iter()
            .map(|detail| TypedCheckGap {
                check_id: "plan".into(),
                code: TypedCheckGapCode::Refused,
                detail,
            })
            .collect();
        return TypedPlanExecution {
            observations: Vec::new(),
            gaps,
        };
    }

    let mut observations = Vec::with_capacity(plan.checks.len());
    let mut gaps = Vec::new();
    for check in &plan.checks {
        let res = match check {
            TypedCheckSpec::Http(spec) => {
                let policy = profile.http.as_ref().expect("validated");
                let base_url = runtime.http_base_url.or(policy.base_url.as_deref());
                execute_http_check(base_url, spec, policy, redactor).await
            }
            TypedCheckSpec::ReadOnlySql(spec) => {
                let policy = profile.sql.as_ref().expect("validated");
                execute_read_only_sql(runtime.sql_db_path, spec, policy, redactor).await
            }
            TypedCheckSpec::Functional(spec) => {
                let policy = profile.functional.as_ref().expect("validated");
                execute_functional_check(runtime.functional_handler, spec, policy, redactor)
            }
        };
        match res {
            Ok(obs) => observations.push(obs),
            Err(gap) => gaps.push(gap),
        }
    }

    TypedPlanExecution { observations, gaps }
}

/// Executes one validated functional fixture action and verifies its event trace is present.
///
/// # Errors
/// Returns an explicit [`TypedCheckGap`] when no handler is available, the action fails, or the
/// event trace is missing.
pub fn execute_functional_check(
    handler: Option<&dyn FunctionalActionHandler>,
    spec: &FunctionalCheckSpec,
    policy: &FunctionalCheckPolicy,
    redactor: &Redactor,
) -> Result<ScenarioObservation, TypedCheckGap> {
    if !policy.actions.contains_key(&spec.action_id) {
        return Err(TypedCheckGap {
            check_id: spec.id.clone(),
            code: TypedCheckGapCode::Refused,
            detail: format!("action_id `{}` is not approved", spec.action_id),
        });
    }

    let handler = handler.ok_or_else(|| TypedCheckGap {
        check_id: spec.id.clone(),
        code: TypedCheckGapCode::UnreachableFixture,
        detail: format!(
            "no functional action handler available for `{}`",
            spec.action_id
        ),
    })?;
    let out = handler.execute(spec)?;
    let raw_events = out.events.ok_or_else(|| TypedCheckGap {
        check_id: spec.id.clone(),
        code: TypedCheckGapCode::MissingEventTrace,
        detail: format!("action `{}` produced no event trace", spec.action_id),
    })?;

    let scalars = out
        .scalars
        .into_iter()
        .take(MAX_SCALARS_PER_CHECK)
        .map(|(k, v)| (k.clone(), redact_scalar(redactor, &k, v)))
        .collect();
    let events = raw_events
        .into_iter()
        .map(|ev| ObservedEvent {
            name: clean_text(redactor, "event", &ev.name),
            attributes: ev
                .attributes
                .into_iter()
                .map(|(k, v)| (k.clone(), redact_scalar(redactor, &k, v)))
                .collect(),
        })
        .collect();
    Ok(ScenarioObservation {
        id: spec.id.clone(),
        scalars,
        events,
        exit_code: Some(out.exit_code),
        truncated: false,
        truncation_notes: Vec::new(),
    })
}

fn scalar_to_wire_json(val: &ScalarValue) -> Value {
    match val {
        ScalarValue::Null => Value::Null,
        ScalarValue::Bool(b) => Value::Bool(*b),
        ScalarValue::Integer(i) => Value::Number((*i).into()),
        ScalarValue::Decimal(d) => d
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map_or_else(|| Value::String(d.clone()), Value::Number),
        ScalarValue::Text(s) => Value::String(s.clone()),
    }
}

fn redact_scalar(redactor: &Redactor, key: &str, val: ScalarValue) -> ScalarValue {
    match val {
        ScalarValue::Text(s) => ScalarValue::Text(clean_text(redactor, key, &s)),
        other => other,
    }
}

pub(super) fn clean_text(redactor: &Redactor, key: &str, raw: &str) -> String {
    let cleaned = neutralize_prose(&redactor.redact_field(key, raw));
    if cleaned.len() <= MAX_TEXT_BYTES {
        return cleaned;
    }

    let mut cut = MAX_TEXT_BYTES;
    while cut > 0 && !cleaned.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &cleaned[..cut])
}
