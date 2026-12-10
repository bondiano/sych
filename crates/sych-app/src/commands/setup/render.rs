//! The text `sych setup` writes: the user config and its price catalog.

use std::collections::BTreeMap;

use sych_core::SchemaVersion;
use sych_core::config::{
    Budgets, EnvName, OPENCODE_GO_ENDPOINT, ReasoningEffort, SIWC_ENDPOINT, ZAI_CODING_ENDPOINT,
};
use sych_core::model::{PriceCard, PriceCatalog};

use crate::args::SetupProvider;

/// The provider's fixed facts; its provider and profile in the config are both named `name`.
pub(super) struct Kind {
    pub(super) name: &'static str,
    pub(super) adapter: &'static str,
    /// Pinned endpoint; `None` for a local server, whose endpoint is asked.
    pub(super) endpoint: Option<&'static str>,
    pub(super) key_env: Option<&'static str>,
    pub(super) model: Option<&'static str>,
    /// A plan with a monthly fee rather than a bill per call.
    pub(super) subscription: bool,
}

pub(super) const fn kind(provider: SetupProvider) -> Kind {
    let (name, adapter, endpoint, key_env, model) = match provider {
        SetupProvider::Openrouter => (
            "openrouter",
            "openrouter",
            Some("https://openrouter.ai/api/v1"),
            Some("SYCH_OPENROUTER_API_KEY"),
            Some("deepseek/deepseek-v4.1-flash"),
        ),
        SetupProvider::OpencodeGo => (
            "opencode_go",
            "opencode_go",
            Some(OPENCODE_GO_ENDPOINT),
            Some("SYCH_OPENCODE_GO_KEY"),
            Some("deepseek-v4.1-flash"),
        ),
        SetupProvider::Chatgpt => (
            "chatgpt",
            "chatgpt_subscription",
            Some(SIWC_ENDPOINT),
            Some("SYCH_CHATGPT_CONNECTION"),
            None,
        ),
        SetupProvider::Glm => (
            "glm",
            "glm_coding_plan",
            Some(ZAI_CODING_ENDPOINT),
            Some("SYCH_GLM_CODING_PLAN_KEY"),
            None,
        ),
        SetupProvider::Local => ("local", "openai_compatible", None, None, None),
    };
    Kind {
        name,
        adapter,
        endpoint,
        key_env,
        model,
        subscription: matches!(
            provider,
            SetupProvider::OpencodeGo | SetupProvider::Chatgpt | SetupProvider::Glm
        ),
    }
}

/// Everything the written config says.
pub(super) struct Answers {
    pub(super) provider: SetupProvider,
    pub(super) kind: Kind,
    pub(super) endpoint: String,
    pub(super) model: String,
    pub(super) key_env: Option<EnvName>,
    pub(super) upstreams: Vec<String>,
    pub(super) reasoning_effort: Option<ReasoningEffort>,
    /// Metered routes only: the model's card and the revision it comes from.
    pub(super) price: Option<(PriceCard, String)>,
    pub(super) monthly_fee: Option<u64>,
}

const HEADER: &str = "\
# Written by `sych setup`: one model profile for every role and for a bare `sych review`.
# Secrets stay in the environment variables named here; this file holds only their names.
schema_version: 1
mode: personal
";

const BUDGETS: &str = "
budgets:
  analysis:
    max_cost_micro_usd: 600000
    max_attempts: 12
    max_input_tokens: 512000
    max_output_tokens: 24000
    # Above the default of 2 000: reasoning models spend ~1 000 tokens of every
    # request on reasoning, and a 2 000 cap truncated discovery and verify answers.
    max_output_tokens_per_request: 4000
    max_parallel_calls: 2
    active_deadline_seconds: 300
";

/// A YAML scalar of free text: a JSON string is a valid double-quoted YAML scalar.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// The user config: one provider and one profile of the same name, on every role.
pub(super) fn render(a: &Answers) -> String {
    let Kind { name, adapter, .. } = a.kind;
    let mut provider = vec![
        format!("adapter: {adapter}"),
        format!("endpoint: {}", quoted(&a.endpoint)),
    ];
    match a.provider {
        SetupProvider::Chatgpt => provider.push("transport: siwc_text".into()),
        SetupProvider::Glm => provider.extend([
            "transport: supported_pi_cli".into(),
            "executable_env: SYCH_PI_BINARY".into(),
        ]),
        _ => {}
    }
    if let Some(env) = &a.key_env {
        let field = if a.provider == SetupProvider::Chatgpt {
            "connection_ref_env"
        } else {
            "api_key_env"
        };
        provider.push(format!("{field}: {}", env.as_str()));
    }

    provider.push("allowed_modes: [personal_local]".into());
    if let Some(fee) = a.monthly_fee {
        // The whole fee is charged to the model pool, but never more than the month's cap.
        let pool = Budgets::default().tenant_monthly.max_cost_micro_usd;
        let allocated = pool.map_or(fee, |cap| fee.min(cap.0));
        provider.push(format!(
            "fixed_fee: {{ amount_micro_usd: {fee}, allocated_micro_usd: {allocated} }}"
        ));
    }

    if matches!(a.provider, SetupProvider::OpencodeGo | SetupProvider::Glm) {
        provider.extend([
            "# Confirmed: extra usage is off for the plan in the provider console.".into(),
            "overage_disabled: true".into(),
        ]);
    }

    let (billing, enforcement) = if a.kind.subscription {
        ("subscription_quota", "subscription_observable")
    } else {
        ("api_usage", "api_hard")
    };
    let mut profile = vec![
        format!("provider: {name}"),
        format!("model: {}", quoted(&a.model)),
        format!("billing_kind: {billing}"),
        format!("enforcement: {enforcement}"),
    ];
    if !a.upstreams.is_empty() {
        let upstreams: Vec<String> = a.upstreams.iter().map(|u| quoted(u)).collect();
        profile.push(format!("upstreams: [{}]", upstreams.join(", ")));
    }

    if let Some(effort) = a.reasoning_effort {
        profile.push(format!("reasoning_effort: {}", effort.as_str()));
    }

    let roles = [
        "reviewer",
        "verifier",
        "risk_auditor",
        "explainer",
        "followup",
    ]
    .map(|role| format!("{role}: {name}"));
    let catalog = if a.price.is_some() {
        "  price_catalog_file: prices.json\n"
    } else {
        ""
    };
    let block = |lines: &[String], indent: &str| -> String {
        lines.iter().map(|l| [indent, l, "\n"].concat()).collect()
    };
    format!(
        "{HEADER}default_models: {name}\n\nmodels:\n  providers:\n    {name}:\n{}  profiles:\n    \
         {name}:\n{}  roles:\n{}{catalog}{BUDGETS}",
        block(&provider, "      "),
        block(&profile, "      "),
        block(&roles, "    "),
    )
}

pub(super) fn catalog(
    model: &str,
    (card, revision): &(PriceCard, String),
) -> anyhow::Result<String> {
    let catalog = PriceCatalog {
        schema_version: SchemaVersion,
        revision: revision.clone(),
        prices: BTreeMap::from([(model.to_owned(), *card)]),
    };
    Ok(serde_json::to_string_pretty(&catalog)? + "\n")
}
