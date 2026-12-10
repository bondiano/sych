//! Rule contract `rules.yaml`, effect registry `effects.yaml`
//! and the deployment model file.

use crate::deploy::DeploymentModel;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Problems;
use crate::{EvidenceKind, RepoPath, SchemaVersion, Severity, Timestamp};

pub const CONTRACTS_DIR: &str = ".sych/contracts/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Invariant,
    Preference,
}

/// YAML spelling of [`Severity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleSeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl From<RuleSeverity> for Severity {
    fn from(s: RuleSeverity) -> Self {
        match s {
            RuleSeverity::Info => Self::Info,
            RuleSeverity::Low => Self::Low,
            RuleSeverity::Medium => Self::Medium,
            RuleSeverity::High => Self::High,
            RuleSeverity::Critical => Self::Critical,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AppliesTo {
    pub paths: Vec<String>,
    pub change_kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    pub evidence_kinds: Vec<EvidenceKind>,
    #[serde(default)]
    pub criteria: Vec<String>,
}

/// A scoped waiver; it never rewrites the original `VIOLATED/UNKNOWN`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleException {
    pub paths: Vec<String>,
    pub reason: String,
    pub owner: String,
    pub author: String,
    pub expires_at: Option<Timestamp>,
    /// Completion condition when there is no fixed expiry.
    pub until: Option<String>,
}

/// Closed set of deterministic AST style checks evaluated over pinned Git blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyntaxCheck {
    BlankLineAfterIf,
}

/// Deterministic boundary checks evaluated over [`crate::effects::EffectLedger`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectCheck {
    RequireTransaction {
        #[serde(default)]
        effects: Vec<String>,
        #[serde(default)]
        kinds: Vec<EffectKind>,
    },
    ForbidDetached {
        #[serde(default)]
        effects: Vec<String>,
        #[serde(default)]
        kinds: Vec<EffectKind>,
    },
    RequireCompanion {
        trigger_effects: Vec<String>,
        required_effects: Vec<String>,
    },
}

/// Optional deterministic matcher evaluated before model passes at zero model cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleCheck {
    ForbidEdge {
        from: Vec<String>,
        to: Vec<String>,
    },
    ForbidSymbol {
        languages: Vec<String>,
        symbols: Vec<String>,
    },
    Effect {
        rule: EffectCheck,
    },
    Syntax {
        rule: SyntaxCheck,
    },
}

/// Whether `name` is a supported `forbid_symbol` language selector.
pub fn is_check_language(name: &str) -> bool {
    matches!(name, "rust" | "go" | "typescript" | "javascript" | "python")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub version: u32,
    pub title: String,
    pub kind: RuleKind,
    pub required: bool,
    pub severity_on_violation: Option<RuleSeverity>,
    /// Team or role from configuration, not an arbitrary person.
    pub owner: String,
    #[serde(default)]
    pub applies_to: AppliesTo,
    pub statement: String,
    pub rationale: Option<String>,
    #[serde(default)]
    pub contract_refs: Vec<RepoPath>,
    pub acceptance: Option<Acceptance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<RuleCheck>,
    #[serde(default)]
    pub exceptions: Vec<RuleException>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesFile {
    pub schema_version: SchemaVersion,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    DbWrite,
    Event,
    Network,
    Cache,
    Filesystem,
    Subscription,
    Ui,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectMatch {
    pub language: String,
    pub symbol: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Guarantees {
    pub durable_with_transaction: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub id: String,
    #[serde(rename = "match")]
    pub matcher: EffectMatch,
    pub effect_kind: EffectKind,
    #[serde(default)]
    pub guarantees: Guarantees,
    #[serde(default)]
    pub implementation_refs: Vec<RepoPath>,
    #[serde(default)]
    pub contract_refs: Vec<RepoPath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectsFile {
    pub schema_version: SchemaVersion,
    #[serde(default)]
    pub effects: Vec<Effect>,
}

/// `deploy.yaml`, versioned and hashed as normalized JSON.
pub type DeploymentFile = DeploymentModel;

fn is_rule_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_uppercase())
        && id
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn check_contract_refs(
    p: &mut Problems<'_>,
    path: &str,
    refs: &[RepoPath],
    contracts: &BTreeSet<&RepoPath>,
) {
    for (i, r) in refs.iter().enumerate() {
        p.check(
            contracts.contains(r),
            format!("{path}.contract_refs[{i}]"),
            &format!("`{r}` is not a file under {CONTRACTS_DIR} in the trusted policy"),
        );
    }
}

impl RulesFile {
    /// Duplicate IDs are a conflict between mandatory rules and are never resolved silently.
    pub(crate) fn validate(&self, p: &mut Problems<'_>, contracts: &BTreeSet<&RepoPath>) {
        let mut seen = BTreeMap::new();
        for (i, rule) in self.rules.iter().enumerate() {
            let path = format!("rules[{i}]");
            if let Some(first) = seen.insert(rule.id.as_str(), i) {
                p.push(
                    format!("{path}.id"),
                    &format!(
                        "rule `{}` conflicts with rules[{first}]: one ID, one definition",
                        rule.id
                    ),
                );
            }

            p.check(
                is_rule_id(&rule.id),
                format!("{path}.id"),
                "must be UPPER-CASE letters, digits, `-` or `_`",
            );
            p.check(
                rule.version > 0,
                format!("{path}.version"),
                "must be 1 or greater",
            );
            p.check(
                !rule.owner.trim().is_empty() && !rule.statement.trim().is_empty(),
                &path,
                "owner and statement are required",
            );
            if rule.required {
                p.check(
                    rule.kind == RuleKind::Invariant,
                    format!("{path}.required"),
                    "a preference cannot be required",
                );
                p.check(
                    rule.severity_on_violation.is_some(),
                    format!("{path}.severity_on_violation"),
                    "required rules declare the severity of a violation",
                );
            }

            if rule.kind == RuleKind::Preference {
                p.check(
                    rule.severity_on_violation
                        .is_none_or(|s| matches!(s, RuleSeverity::Info | RuleSeverity::Low)),
                    format!("{path}.severity_on_violation"),
                    "a preference is at most low",
                );
            }

            check_contract_refs(p, &path, &rule.contract_refs, contracts);
            if let Some(check) = &rule.check {
                validate_rule_check(p, &format!("{path}.check"), check);
                if let Some(acceptance) = &rule.acceptance
                    && !acceptance.evidence_kinds.is_empty()
                {
                    let has_local = acceptance.evidence_kinds.iter().any(|k| {
                        matches!(
                            k,
                            EvidenceKind::Source | EvidenceKind::Semantic | EvidenceKind::Static
                        )
                    });
                    p.check(
                        has_local,
                        format!("{path}.acceptance.evidence_kinds"),
                        "a deterministic check produces static, semantic or source evidence",
                    );
                }
            }

            for (j, ex) in rule.exceptions.iter().enumerate() {
                p.check(
                    ex.expires_at.is_some() || ex.until.is_some(),
                    format!("{path}.exceptions[{j}]"),
                    "needs expires_at or an until condition",
                );
                p.check(
                    !ex.paths.is_empty(),
                    format!("{path}.exceptions[{j}].paths"),
                    "an exception is scoped to at least one path",
                );
            }
        }
    }
}

impl EffectsFile {
    pub(crate) fn validate(&self, p: &mut Problems<'_>, contracts: &BTreeSet<&RepoPath>) {
        let mut seen = BTreeSet::new();
        for (i, effect) in self.effects.iter().enumerate() {
            let path = format!("effects[{i}]");
            p.check(
                seen.insert(effect.id.as_str()),
                format!("{path}.id"),
                &format!("duplicate effect `{}`", effect.id),
            );
            check_contract_refs(p, &path, &effect.contract_refs, contracts);
        }
    }
}

fn check_non_empty_patterns(p: &mut Problems<'_>, path: &str, items: &[String], empty_msg: &str) {
    p.check(!items.is_empty(), path, empty_msg);
    for (i, item) in items.iter().enumerate() {
        p.check(
            !item.trim().is_empty(),
            format!("{path}[{i}]"),
            "cannot be empty",
        );
    }
}

fn check_patterns_non_blank(p: &mut Problems<'_>, path: &str, items: &[String]) {
    for (i, item) in items.iter().enumerate() {
        p.check(
            !item.trim().is_empty(),
            format!("{path}[{i}]"),
            "cannot be empty",
        );
    }
}

fn validate_rule_check(p: &mut Problems<'_>, path: &str, check: &RuleCheck) {
    match check {
        RuleCheck::ForbidEdge { from, to } => {
            check_non_empty_patterns(
                p,
                &format!("{path}.from"),
                from,
                "at least one source module or path pattern is required",
            );
            check_non_empty_patterns(
                p,
                &format!("{path}.to"),
                to,
                "at least one target module or path pattern is required",
            );
        }
        RuleCheck::ForbidSymbol { languages, symbols } => {
            p.check(
                !languages.is_empty(),
                format!("{path}.languages"),
                "at least one language is required",
            );
            for (i, lang) in languages.iter().enumerate() {
                p.check(
                    is_check_language(lang),
                    format!("{path}.languages[{i}]"),
                    "must be one of rust, go, typescript, javascript or python",
                );
            }
            check_non_empty_patterns(
                p,
                &format!("{path}.symbols"),
                symbols,
                "at least one symbol pattern is required",
            );
        }
        RuleCheck::Effect { rule } => {
            let rule_path = format!("{path}.rule");
            match rule {
                EffectCheck::RequireTransaction { effects, kinds }
                | EffectCheck::ForbidDetached { effects, kinds } => {
                    p.check(
                        !effects.is_empty() || !kinds.is_empty(),
                        &rule_path,
                        "declare at least one effect pattern or effect kind",
                    );
                    check_patterns_non_blank(p, &format!("{rule_path}.effects"), effects);
                }
                EffectCheck::RequireCompanion {
                    trigger_effects,
                    required_effects,
                } => {
                    check_non_empty_patterns(
                        p,
                        &format!("{rule_path}.trigger_effects"),
                        trigger_effects,
                        "at least one trigger effect pattern is required",
                    );
                    check_non_empty_patterns(
                        p,
                        &format!("{rule_path}.required_effects"),
                        required_effects,
                        "at least one required companion effect pattern is required",
                    );
                }
            }
        }
        RuleCheck::Syntax {
            rule: SyntaxCheck::BlankLineAfterIf,
        } => {}
    }
}
