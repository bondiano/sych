//! Model providers, profiles, roles and fallback chains of the server config. Secrets are
//! referenced by environment variable name only.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::EnvName;
use crate::MicroUsd;

/// The only `OpenCode` Go inference base; without `/go` requests bill the Console balance.
pub const OPENCODE_GO_ENDPOINT: &str = "https://opencode.ai/inference/go/openai/v1";

/// Plan usage through Sign in with `ChatGPT` goes to the public Responses API, never to
/// `ChatGPT`'s own backend.
pub const SIWC_ENDPOINT: &str = "https://api.openai.com/v1";

/// The GLM Coding Plan endpoint; the general `/api/paas/v4` bills the Standard API instead.
pub const ZAI_CODING_ENDPOINT: &str = "https://api.z.ai/api/coding/paas/v4";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adapter {
    Openrouter,
    OpenaiCompatible,
    ChatgptSubscription,
    GlmCodingPlan,
    OpencodeGo,
}

impl Adapter {
    /// The only billing and enforcement a profile of this adapter may declare.
    pub const fn billing(self) -> (BillingKind, Enforcement) {
        match self {
            Self::Openrouter | Self::OpenaiCompatible => {
                (BillingKind::ApiUsage, Enforcement::ApiHard)
            }
            Self::ChatgptSubscription | Self::GlmCodingPlan | Self::OpencodeGo => (
                BillingKind::SubscriptionQuota,
                Enforcement::SubscriptionObservable,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    SiwcText,
    SupportedPiCli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    PersonalLocal,
    PersonalService,
    Corporate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub adapter: Adapter,
    /// Base URL; together with the other providers it forms the egress allowlist.
    pub endpoint: Option<String>,
    pub transport: Option<Transport>,
    pub api_key_env: Option<EnvName>,
    pub connection_ref_env: Option<EnvName>,
    pub executable_env: Option<EnvName>,
    pub allowed_modes: Vec<RunMode>,
    /// Required before a subscription profile of this provider can be used.
    pub fixed_fee: Option<FixedFee>,
    /// The owner confirmed that overage (`OpenCode` or Z.ai Extra Usage, auto top-up) is off
    /// in the account; Sych never turns it on.
    #[serde(default)]
    pub overage_disabled: bool,
}

impl Provider {
    /// The endpoint is plain `http://` to this machine: a local server, which may take no key.
    pub fn is_loopback_http(&self) -> bool {
        self.endpoint
            .as_deref()
            .is_some_and(super::endpoint::is_loopback_http)
    }
}

/// Subscription fee per calendar month (UTC) and the share charged to the model pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedFee {
    pub amount_micro_usd: MicroUsd,
    pub allocated_micro_usd: MicroUsd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BillingKind {
    ApiUsage,
    SubscriptionQuota,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    ApiHard,
    SubscriptionObservable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub provider: String,
    pub model: Option<String>,
    pub model_env: Option<EnvName>,
    pub billing_kind: BillingKind,
    pub enforcement: Enforcement,
    /// `OpenRouter` upstream provider slugs, tried in this order with no hidden fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstreams: Vec<String>,
    /// Bounds reasoning, which counts against the per-request output cap; omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Review units one discovery call of this profile shows at most: some models reason past
    /// the output cap over many units. Unset: as many as the shown tokens allow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_units_per_call: Option<u32>,
    /// Shown tokens one discovery call of this profile carries at most, under
    /// `context.max_tokens_per_request`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_shown_tokens_per_call: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Max,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Reviewer,
    Verifier,
    RiskAuditor,
    Explainer,
    Followup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackTrigger {
    QuotaExhausted,
    RateLimited,
    Transient,
    Timeout,
    UnsupportedCapability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertPolicy {
    CooldownExpiry,
}

/// Fallback chains name profiles; keys name profiles, roles or providers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Chains {
    pub profiles: BTreeMap<String, Vec<String>>,
    pub roles: BTreeMap<Role, Vec<String>>,
    pub providers: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    pub on: Vec<FallbackTrigger>,
    #[serde(default)]
    pub chains: Chains,
    pub cooldown_seconds: u32,
    pub revert_policy: RevertPolicy,
    #[serde(default)]
    pub wait_for_usage_reset: bool,
}

/// Hard upper bound on expanded reviewer slots in a single panel.
pub const MAX_PANEL_SLOTS: usize = 8;

/// How a multi-reviewer panel aggregates raw candidates before verification.
///
/// Pure unverified voting stays benchmark-only in `sych eval`; production confirmation always
/// passes through the `Verifier`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregationMode {
    /// Forward every raw candidate from the panel to the blind verifier.
    #[default]
    Evidence,
    /// Pre-filter candidate clusters requiring at least `min_votes` distinct reviewer slots
    /// before invoking the verifier on surviving raw candidates.
    VoteThenEvidence,
}

/// One profile entry in `models.aggregation.reviewers` (or `project_reviewers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerSpec {
    pub profile: String,
    #[serde(default = "default_repeat")]
    pub repeat: u32,
}

const fn default_repeat() -> u32 {
    1
}

/// Optional multi-reviewer panel and aggregation configuration under `models.aggregation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Aggregation {
    pub mode: AggregationMode,
    /// Distinct reviewer votes required before verification when `mode: vote_then_evidence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_votes: Option<u32>,
    /// Reviewer slots for change-review defect discovery; empty uses single `models.roles.reviewer`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<ReviewerSpec>,
    /// Optional override of reviewer slots for `sych review --project`.
    /// `None` inherits `reviewers`; `Some([])` pins single-reviewer project discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_reviewers: Option<Vec<ReviewerSpec>>,
    /// Override of `discovery_expansion` rounds when a panel has >1 slot (`0` by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expansion_rounds: Option<u32>,
}

impl Aggregation {
    /// Expands `specs` into an ordered list of profile names (one per reviewer slot).
    pub fn expand_slots(specs: &[ReviewerSpec]) -> Vec<String> {
        let mut slots = Vec::new();
        for spec in specs {
            for _ in 0..spec.repeat {
                slots.push(spec.profile.clone());
            }
        }
        slots
    }

    /// Expanded reviewer slots for change-review defect discovery.
    pub fn change_slots(&self) -> Vec<String> {
        Self::expand_slots(&self.reviewers)
    }

    /// Expanded reviewer slots for `sych review --project`.
    pub fn project_slots(&self) -> Vec<String> {
        match &self.project_reviewers {
            Some(specs) => Self::expand_slots(specs),
            None => self.change_slots(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Models {
    pub providers: BTreeMap<String, Provider>,
    pub profiles: BTreeMap<String, Profile>,
    pub roles: BTreeMap<Role, String>,
    /// Role assignments of a `deep` manual run; a role without one keeps `roles`.
    pub deep_roles: BTreeMap<Role, String>,
    pub fallback: Option<Fallback>,
    /// Optional multi-reviewer panel and aggregation settings; omitted when unset so config
    /// hashes stay unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregation: Option<Aggregation>,
    /// Host path, relative to the config file; prices are keyed by model slug.
    pub price_catalog_file: Option<String>,
}
