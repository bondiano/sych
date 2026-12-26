//! Server config `sych.yaml`: the trusted upper limits for access, budgets,
//! models and runners. Repository policy can only tighten them.

use serde::{Deserialize, Serialize};

use super::{
    ConfigError, Execution, Http, Models, Problems, Redaction, Scm, Tooling, endpoint, parse_yaml,
};
use crate::db_schema::ServerSchemaLint;
use crate::{MicroUsd, SchemaVersion};

/// Name of an environment variable that holds a secret; the value is never stored here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EnvName(String);

impl EnvName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for EnvName {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if super::is_env_name(&name) {
            Ok(Self(name))
        } else {
            // The rejected text may be a pasted secret, so it is not echoed.
            Err("expected an UPPER_SNAKE_CASE environment variable name, not a value")
        }
    }
}

impl From<EnvName> for String {
    fn from(name: EnvName) -> Self {
        name.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Personal,
    Corporate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub schema_version: SchemaVersion,
    pub mode: Mode,
    #[serde(default)]
    pub storage: Storage,
    #[serde(default)]
    pub http: Http,
    #[serde(default)]
    pub workers: Workers,
    #[serde(default)]
    pub models: Models,
    /// Model selector for a CLI review without `--models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_models: Option<String>,
    /// A CLI review on a terminal whose money ceiling is over this asks before the first paid
    /// call; 100 000 (10 cents) when unset. Left out of the config hash while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_above_micro_usd: Option<MicroUsd>,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub execution: Execution,
    #[serde(default)]
    pub tooling: Tooling,
    #[serde(default)]
    pub publication: Publication,
    #[serde(default)]
    pub logging: Logging,
    #[serde(default)]
    pub redaction: Redaction,
    #[serde(default)]
    pub scm: Scm,
    #[serde(default, skip_serializing_if = "super::Notifications::is_empty")]
    pub notifications: super::Notifications,
    /// Left out of the effective config when unset, so the config hash stays as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<super::SlackCommands>,
    /// Optional trusted read-only DB connections for schema linting; omitted when empty.
    #[serde(default, skip_serializing_if = "ServerSchemaLint::is_default")]
    pub schema_lint: ServerSchemaLint,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    pub database_url_env: Option<EnvName>,
    pub artifact_store: Option<ArtifactStore>,
    #[serde(default)]
    pub retention: Retention,
}

/// How long history rows stay before the server's daily prune or `sych cache prune` deletes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Retention {
    /// Settled or released model attempts; unresolved charges stay whatever their age.
    pub model_attempts_days: u32,
    /// The change event log.
    pub change_events_days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            model_attempts_days: 90,
            change_events_days: 90,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStoreKind {
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactStore {
    pub kind: ArtifactStoreKind,
    /// Host path, relative to the config file.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Workers {
    pub concurrency: u32,
    pub lease_seconds: u32,
    pub heartbeat_seconds: u32,
}

impl Default for Workers {
    fn default() -> Self {
        Self {
            concurrency: 1,
            lease_seconds: 60,
            heartbeat_seconds: 15,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Budget {
    pub max_cost_micro_usd: Option<MicroUsd>,
    pub max_attempts: Option<u32>,
    pub max_input_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    /// Output cap of one request, reasoning included; 2 000 when unset.
    pub max_output_tokens_per_request: Option<u32>,
    pub max_parallel_calls: Option<u32>,
    pub active_deadline_seconds: Option<u32>,
}

impl Budget {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// Default `budgets.analysis.active_deadline_seconds`.
pub const ANALYSIS_DEADLINE_SECONDS: u32 = 300;

/// Defaults are the `economical` caps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Budgets {
    pub analysis: Budget,
    pub tour: Budget,
    pub followup_session: Budget,
    pub tenant_daily: Budget,
    /// The tenant's spend from Monday 00:00 UTC; no cap unless set. Left out of the config hash
    /// while unset, so older configs keep their policy snapshots.
    #[serde(default, skip_serializing_if = "Budget::is_unset")]
    pub tenant_weekly: Budget,
    pub tenant_monthly: Budget,
    /// Today's spend of the tenant's playground runs: a further cap inside the tenant day pool,
    /// no higher than it, and only its money counts. Playground runs need it set; left out of
    /// the config hash while unset.
    #[serde(default, skip_serializing_if = "Budget::is_unset")]
    pub playground_daily: Budget,
    /// One `sych config learn` call and its repair; [`CONFIG_LEARN_DEFAULT`] while unset, which
    /// is left out of the config hash.
    #[serde(default, skip_serializing_if = "Budget::is_unset")]
    pub config_learn: Budget,
    /// One `sych config bootstrap` call and its repair; [`CONFIG_BOOTSTRAP_DEFAULT`] while unset,
    /// which is left out of the config hash.
    #[serde(default, skip_serializing_if = "Budget::is_unset")]
    pub config_bootstrap: Budget,
    /// Whole-project review with models (`sych review --project`); [`PROJECT_DEFAULT`] while
    /// unset, which is left out of the config hash.
    #[serde(default, skip_serializing_if = "Budget::is_unset")]
    pub project: Budget,
}

/// `budgets.config_learn` while unset: two attempts of at most 4 000 output tokens each and
/// ten cents in all.
pub const CONFIG_LEARN_DEFAULT: Budget = Budget {
    max_cost_micro_usd: Some(MicroUsd(100_000)),
    max_attempts: Some(2),
    max_input_tokens: None,
    max_output_tokens: None,
    max_output_tokens_per_request: Some(4_000),
    max_parallel_calls: None,
    active_deadline_seconds: None,
};

/// `budgets.config_bootstrap` while unset: two attempts of at most 8 000 output tokens each,
/// 160 000 input tokens (the documents are sent whole, up to 48 KiB) and 30 cents in all.
pub const CONFIG_BOOTSTRAP_DEFAULT: Budget = Budget {
    max_cost_micro_usd: Some(MicroUsd(300_000)),
    max_attempts: Some(2),
    max_input_tokens: Some(160_000),
    max_output_tokens: None,
    max_output_tokens_per_request: Some(8_000),
    max_parallel_calls: None,
    active_deadline_seconds: None,
};

/// `budgets.project` while unset: calibrated across real repositories (`docs/ANALYSIS.md`) so
/// `sych review --project` covers every top-level module/crate and synthesizes advice without
/// manual tuning.
pub const PROJECT_DEFAULT: Budget = Budget {
    max_cost_micro_usd: Some(MicroUsd(1_500_000)),
    max_attempts: Some(48),
    max_input_tokens: Some(1_280_000),
    max_output_tokens: Some(360_000),
    max_output_tokens_per_request: Some(8_000),
    max_parallel_calls: Some(4),
    active_deadline_seconds: Some(1_200),
};

fn cost(micro_usd: u64) -> Budget {
    Budget {
        max_cost_micro_usd: Some(MicroUsd(micro_usd)),
        ..Budget::default()
    }
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            analysis: Budget {
                max_attempts: Some(12),
                max_input_tokens: Some(512_000),
                max_output_tokens: Some(24_000),
                max_parallel_calls: Some(2),
                active_deadline_seconds: Some(ANALYSIS_DEADLINE_SECONDS),
                ..cost(600_000)
            },
            tour: Budget {
                max_attempts: Some(2),
                ..cost(100_000)
            },
            followup_session: cost(150_000),
            tenant_daily: cost(3_000_000),
            tenant_weekly: Budget::default(),
            tenant_monthly: cost(60_000_000),
            playground_daily: Budget::default(),
            config_learn: Budget::default(),
            config_bootstrap: Budget::default(),
            project: Budget::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationMode {
    #[default]
    Advisory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Publication {
    pub mode: PublicationMode,
    pub max_new_inline_comments: u32,
    pub publish_check: bool,
}

impl Default for Publication {
    fn default() -> Self {
        Self {
            mode: PublicationMode::Advisory,
            max_new_inline_comments: 8,
            publish_check: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Logging {
    pub raw_prompts: bool,
    pub raw_responses: bool,
}

fn positive(p: &mut Problems<'_>, path: &str, value: Option<u64>) {
    p.check(value != Some(0), path, "must be greater than zero");
}

impl ServerConfig {
    /// Parses and validates `sych.yaml`; returns every problem found.
    pub fn parse(file: &str, text: &str) -> Result<Self, Vec<ConfigError>> {
        let config: Self = parse_yaml(file, text).map_err(|e| vec![e])?;
        let errors = config.validate(file);
        if errors.is_empty() {
            Ok(config)
        } else {
            Err(errors)
        }
    }

    /// Whether a request URL is inside a configured provider endpoint.
    pub fn egress_allowed(&self, url: &str) -> bool {
        self.models
            .providers
            .values()
            .filter_map(|p| p.endpoint.as_deref())
            .any(|endpoint| endpoint::inside(endpoint, url))
    }

    /// Every referenced environment variable with the key that names it; values stay unread.
    pub fn env_refs(&self) -> Vec<(String, &EnvName)> {
        let mut refs: Vec<(String, &EnvName)> = Vec::new();
        if let Some(env) = &self.storage.database_url_env {
            refs.push(("storage.database_url_env".into(), env));
        }

        for (name, p) in &self.models.providers {
            for (key, env) in [
                ("api_key_env", &p.api_key_env),
                ("connection_ref_env", &p.connection_ref_env),
                ("executable_env", &p.executable_env),
            ] {
                if let Some(env) = env {
                    refs.push((format!("models.providers.{name}.{key}"), env));
                }
            }
        }
        for (name, p) in &self.models.profiles {
            if let Some(env) = &p.model_env {
                refs.push((format!("models.profiles.{name}.model_env"), env));
            }
        }
        refs.extend(self.scm.env_refs());
        refs.extend(self.http.env_refs());
        refs.extend(self.notifications.env_refs());
        if let Some(s) = &self.slack {
            refs.push(("slack.signing_secret_env".into(), &s.signing_secret_env));
        }

        refs.extend(self.schema_lint.env_refs());

        refs
    }

    pub fn validate(&self, file: &str) -> Vec<ConfigError> {
        let mut p = Problems::new(file);
        let w = &self.workers;
        p.check(
            // shortcut: the engine runs one claim loop; raise the cap when it spawns `concurrency`
            // loops.
            w.concurrency == 1,
            "workers.concurrency",
            "must be 1: the worker runs a single claim loop",
        );
        p.check(
            w.heartbeat_seconds > 0 && w.heartbeat_seconds < w.lease_seconds,
            "workers.heartbeat_seconds",
            "must be greater than zero and shorter than lease_seconds",
        );
        let r = self.storage.retention;
        for (path, days) in [
            (
                "storage.retention.model_attempts_days",
                r.model_attempts_days,
            ),
            ("storage.retention.change_events_days", r.change_events_days),
        ] {
            positive(&mut p, path, Some(days.into()));
        }
        self.http.validate(self.mode, &mut p);
        self.validate_models(&mut p);
        self.validate_budgets(&mut p);
        self.scm.validate(&mut p);
        self.notifications.validate(&mut p);
        if let Some(s) = &self.slack {
            s.validate(&mut p);
        }

        self.schema_lint.validate(&mut p);

        p.check(
            self.scm.github.iter().all(|c| c.oauth.is_none())
                || self
                    .http
                    .public_base_url
                    .as_deref()
                    .is_some_and(|u| super::endpoint::callable(u).is_some()),
            "http.public_base_url",
            "GitHub sign-in needs the https address people open (http only to loopback)",
        );
        for (field, problem) in self.execution.problems() {
            p.check(false, field, &problem);
        }
        for (field, problem) in self.tooling.problems() {
            p.check(false, field, problem);
        }
        if let Err(e) = self.redaction.redactor() {
            let (field, problem) = e.split_once(": ").unwrap_or(("", &e));
            p.push(format!("redaction.{field}"), problem);
        }

        p.errors
    }

    fn validate_budgets(&self, p: &mut Problems<'_>) {
        let b = &self.budgets;
        for (name, budget) in [
            ("analysis", &b.analysis),
            ("tour", &b.tour),
            ("followup_session", &b.followup_session),
            ("tenant_daily", &b.tenant_daily),
            ("tenant_weekly", &b.tenant_weekly),
            ("tenant_monthly", &b.tenant_monthly),
            ("playground_daily", &b.playground_daily),
            ("config_learn", &b.config_learn),
            ("config_bootstrap", &b.config_bootstrap),
            ("project", &b.project),
        ] {
            let path = |field: &str| format!("budgets.{name}.{field}");
            positive(
                p,
                &path("max_cost_micro_usd"),
                budget.max_cost_micro_usd.map(|c| c.0),
            );
            for (field, value) in [
                ("max_attempts", budget.max_attempts),
                ("max_input_tokens", budget.max_input_tokens),
                ("max_output_tokens", budget.max_output_tokens),
                (
                    "max_output_tokens_per_request",
                    budget.max_output_tokens_per_request,
                ),
                ("max_parallel_calls", budget.max_parallel_calls),
                ("active_deadline_seconds", budget.active_deadline_seconds),
            ] {
                positive(p, &path(field), value.map(u64::from));
            }
        }
        for (name, budget) in [
            ("analysis", &b.analysis),
            ("tour", &b.tour),
            ("project", &b.project),
        ] {
            let fits = budget
                .max_output_tokens_per_request
                .zip(budget.max_output_tokens)
                .is_none_or(|(request, run)| request <= run);
            p.check(
                fits,
                format!("budgets.{name}.max_output_tokens_per_request"),
                "exceeds max_output_tokens of the run",
            );
        }

        let cap = |budget: &Budget| budget.max_cost_micro_usd;
        let within = |inner: Option<MicroUsd>, outer: Option<MicroUsd>| {
            inner.zip(outer).is_none_or(|(i, o)| i <= o)
        };
        for (name, budget) in [
            ("analysis", &b.analysis),
            ("tour", &b.tour),
            ("followup_session", &b.followup_session),
            ("config_learn", &b.config_learn),
            ("config_bootstrap", &b.config_bootstrap),
            ("project", &b.project),
        ] {
            p.check(
                within(cap(budget), cap(&b.tenant_daily)),
                format!("budgets.{name}.max_cost_micro_usd"),
                "exceeds budgets.tenant_daily.max_cost_micro_usd",
            );
        }
        for (inner, outer, name, problem) in [
            (
                &b.tenant_daily,
                &b.tenant_weekly,
                "tenant_daily",
                "exceeds budgets.tenant_weekly.max_cost_micro_usd",
            ),
            (
                &b.tenant_daily,
                &b.tenant_monthly,
                "tenant_daily",
                "exceeds budgets.tenant_monthly.max_cost_micro_usd",
            ),
            (
                &b.tenant_weekly,
                &b.tenant_monthly,
                "tenant_weekly",
                "exceeds budgets.tenant_monthly.max_cost_micro_usd",
            ),
            (
                &b.playground_daily,
                &b.tenant_daily,
                "playground_daily",
                "exceeds budgets.tenant_daily.max_cost_micro_usd",
            ),
        ] {
            p.check(
                within(cap(inner), cap(outer)),
                format!("budgets.{name}.max_cost_micro_usd"),
                problem,
            );
        }
    }
}
