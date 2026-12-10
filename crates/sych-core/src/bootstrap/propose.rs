//! From the static facts and the model's items to `.sych/` text. An item must cite lines that
//! were sent; one a built-in check covers turns that check on, one a linter rule already
//! enforces is dropped, and a rule or effect is appended and the whole policy parsed again with
//! the policy's own validators. What fails is reported and left out.

use serde::Serialize;

use super::render::{self, Mapped};
use super::{BootstrapAnswer, Detected, Doc, DocItem, DocRule, LintRule, MAX_ENTRIES, toggle};
use crate::analysis::history::clean_field;
use crate::config::{
    Acceptance, ConfigError, EffectKind, EffectMatch, PolicyFiles, PolicySettings,
    REPO_CONFIG_FILE, RepositoryPolicy, RuleKind, RuleSeverity, ServerConfig, is_check_language,
};
use crate::learn::{LearnedEffect, append, yaml};
use crate::{EvidenceKind, RepoPath};

/// Characters of a summary kept in a comment.
const MAX_SUMMARY: usize = 200;

/// The generated `.sych/` files and what became of each item of the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bootstrap {
    /// `config.yaml`, then the rules, effects and deployment files that were generated.
    pub files: Vec<(RepoPath, String)>,
    pub accepted: Vec<String>,
    pub rejected: Vec<String>,
}

#[derive(Serialize)]
struct Scope<'a> {
    paths: &'a [String],
}

/// A rule as written: never required, so a maintainer decides what may block.
#[derive(Serialize)]
struct RuleEntry<'a> {
    id: &'a str,
    version: u32,
    title: &'a str,
    kind: RuleKind,
    required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    severity_on_violation: Option<RuleSeverity>,
    owner: &'a str,
    applies_to: Scope<'a>,
    statement: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    rationale: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceptance: Option<Acceptance>,
}

#[derive(Serialize)]
struct EffectEntry<'a> {
    id: &'a str,
    #[serde(rename = "match")]
    matcher: EffectMatch,
    effect_kind: EffectKind,
}

/// How a linter rule is compared: `clippy::unwrap_used` and `no-console` become `unwrap_used`
/// and `no_console`, whatever tool prefix names them.
fn lint_key(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase().replace('-', "_");
    ["clippy::", "rust::", "eslint:", "oxlint:", "golangci_lint:"]
        .iter()
        .find_map(|tool| lower.strip_prefix(tool))
        .unwrap_or(&lower)
        .to_owned()
}

/// The inventoried rule a rule's title or statement names: a word equal to a linter rule's name
/// with a `_` or `-` in it, so that ordinary words never match.
fn restates<'a>(rule: &DocRule, inventory: &'a [LintRule]) -> Option<&'a LintRule> {
    let text = format!("{} {}", rule.title, rule.statement);
    let words: Vec<String> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || "_-:/@".contains(c)))
        .map(|w| lint_key(w.trim_matches(':')))
        .filter(|w| !w.is_empty())
        .collect();
    inventory.iter().find(|l| {
        let key = lint_key(&l.name);
        key.contains('_') && words.contains(&key)
    })
}

/// `path:line` or `path:start-end` of an item, if those lines were sent.
fn source(item: &DocItem, docs: &[Doc]) -> Option<String> {
    let doc = docs.iter().find(|d| d.path == item.path)?;
    let (start, end) = (item.start_line, item.end_line);
    let path = clean_field(&doc.path);
    match (
        1 <= start && start <= end && end <= doc.lines(),
        start == end,
    ) {
        (false, _) => None,
        (true, true) => Some(format!("{path}:{start}")),
        (true, false) => Some(format!("{path}:{start}-{end}")),
    }
}

/// The rule as a one-item YAML sequence; `None` for an invariant without criteria or severity.
fn rule_entry(r: &DocRule) -> Option<String> {
    let mut paths: Vec<String> = (r.paths.iter())
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if paths.is_empty() {
        paths.push("**".to_owned());
    }

    let criteria: Vec<String> = (r.criteria.iter())
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    let invariant = r.kind == RuleKind::Invariant;
    if invariant && (criteria.is_empty() || r.severity_on_violation.is_none()) {
        return None;
    }

    Some(yaml(&RuleEntry {
        id: r.id.trim(),
        version: 1,
        title: r.title.trim(),
        kind: r.kind,
        required: false,
        severity_on_violation: r.severity_on_violation,
        owner: "maintainers",
        applies_to: Scope { paths: &paths },
        statement: r.statement.trim(),
        rationale: (r.rationale.as_deref().map(str::trim)).filter(|s| !s.is_empty()),
        acceptance: invariant.then(|| Acceptance {
            evidence_kinds: vec![EvidenceKind::Source],
            criteria,
        }),
    }))
}

fn effect_entry(e: &LearnedEffect) -> String {
    yaml(&EffectEntry {
        id: e.id.trim(),
        matcher: EffectMatch {
            language: e.language.trim().to_owned(),
            symbol: e.symbol.trim().to_owned(),
        },
        effect_kind: e.effect_kind,
    })
}

#[derive(Clone, Copy)]
enum Pending<'a> {
    Rule(&'a DocRule),
    Effect(&'a LearnedEffect),
}

/// Sorts `answer`'s items into built-in checks, linter duplicates and the rules and effects to
/// append, each with its source.
fn sort<'a>(
    answer: Option<&'a BootstrapAnswer>,
    docs: &[Doc],
    inventory: &[LintRule],
    out: &mut Bootstrap,
) -> (Vec<Mapped>, Vec<(String, Pending<'a>)>) {
    let (mut mapped, mut pending) = (Vec::new(), Vec::new());
    for item in answer.map_or(&[][..], |a| &a.items) {
        let Some(src) = source(item, docs) else {
            out.rejected.push(format!(
                "{}:{}-{}: not lines that were sent",
                clean_field(&item.path),
                item.start_line,
                item.end_line
            ));
            continue;
        };
        let summary: String = clean_field(&item.summary)
            .chars()
            .take(MAX_SUMMARY)
            .collect();
        match (&item.builtin, &item.linter_rule, &item.rule, &item.effect) {
            (Some(id), None, None, None) => match toggle(id.trim()) {
                Some(t) => {
                    out.accepted.push(format!("{} covers {src}", id.trim()));
                    mapped.push(Mapped {
                        id: id.trim().to_owned(),
                        toggle: t,
                        summary,
                        source: src,
                    });
                }
                None => out.rejected.push(format!(
                    "{src}: `{}` is not a built-in check",
                    clean_field(id)
                )),
            },
            (None, Some(name), None, None) => {
                let found = (inventory.iter()).find(|l| lint_key(&l.name) == lint_key(name));
                out.rejected.push(match found {
                    Some(l) => format!("{src}: already enforced by {} ({})", l.name, l.source),
                    None => format!(
                        "{src}: `{}` is not a linter rule the repository configures",
                        clean_field(name)
                    ),
                });
            }
            (None, None, Some(r), None) => pending.push((src, Pending::Rule(r))),
            (None, None, None, Some(e)) => pending.push((src, Pending::Effect(e))),
            _ => out.rejected.push(format!(
                "{src}: an item is one built-in check, linter rule, rule or effect"
            )),
        }
    }
    (mapped, pending)
}

fn joined(errors: &[ConfigError]) -> String {
    let all: Vec<String> = errors.iter().map(ToString::to_string).collect();
    all.join("; ")
}

/// The `.sych/` files of `detected` and of `answer` (none without a model), at `commit`, checked
/// on top of the policy files `base` already holds. `Err` is a generated config the validators
/// refuse there.
pub fn propose(
    commit: &str,
    detected: &Detected,
    docs: &[Doc],
    inventory: &[LintRule],
    answer: Option<&BootstrapAnswer>,
    base: &PolicyFiles,
    server: &ServerConfig,
) -> Result<Bootstrap, Vec<ConfigError>> {
    let mut out = Bootstrap::default();
    let (mapped, pending) = sort(answer, docs, inventory, &mut out);
    let policy = PolicySettings::default();
    let config_file: RepoPath = REPO_CONFIG_FILE.parse().expect("static path is valid");
    let mut trial = base.clone();
    let mut generated = vec![config_file.clone()];
    (trial.files).insert(
        config_file,
        render::config_yaml(commit, detected, &mapped).into_bytes(),
    );
    if let Some(migration) = &detected.migration {
        let text = render::deploy_yaml(commit, migration);
        (trial.files).insert(policy.deployment_file.clone(), text.into_bytes());
    }

    RepositoryPolicy::parse(&trial, server)?;

    let head = format!("{}schema_version: 1\n", render::header(commit));
    let (mut rules, mut effects) = (format!("{head}rules:\n"), format!("{head}effects:\n"));
    let mut written = 0;
    for (src, item) in pending {
        if written == MAX_ENTRIES {
            out.rejected.push(format!(
                "{src}: past the {MAX_ENTRIES} rules and effects one bootstrap writes"
            ));
            continue;
        }

        let (what, entry) = match item {
            Pending::Rule(r) => {
                let what = format!("rule {} ({src})", clean_field(r.id.trim()));
                let entry = rule_entry(r);
                let problem = if let Some(l) = restates(r, inventory) {
                    Some(format!("restates {} ({})", l.name, l.source))
                } else if toggle(r.id.trim()).is_some() {
                    Some("a built-in rule id".to_owned())
                } else if entry.is_none() {
                    Some("an invariant needs criteria and severity_on_violation".to_owned())
                } else {
                    None
                };
                if let Some(problem) = problem {
                    out.rejected.push(format!("{what}: {problem}"));
                    continue;
                }

                (what, entry.unwrap_or_default())
            }
            Pending::Effect(e) if !is_check_language(e.language.trim()) => {
                out.rejected.push(format!(
                    "effect {} ({src}): `{}` is not rust, go, typescript, javascript or python",
                    clean_field(&e.id),
                    clean_field(&e.language)
                ));
                continue;
            }
            Pending::Effect(e) => (
                format!("effect {} ({src})", clean_field(e.id.trim())),
                effect_entry(e),
            ),
        };
        let is_rule = matches!(item, Pending::Rule(_));
        let (path, key, text) = if is_rule {
            (&policy.rules_file, "rules", &mut rules)
        } else {
            (&policy.effects_file, "effects", &mut effects)
        };
        let comment = format!("# source: {src}");
        let Some(after) = append(text, key, &comment, &entry) else {
            out.rejected.push(format!("{what}: cannot be appended"));
            continue;
        };
        let mut next = trial.clone();
        next.files.insert(path.clone(), after.clone().into_bytes());
        match RepositoryPolicy::parse(&next, server) {
            Ok(_) => {
                trial = next;
                *text = after;
                written += 1;
                if !generated.contains(path) {
                    generated.push(path.clone());
                }

                out.accepted.push(what);
            }
            Err(e) => out.rejected.push(format!("{what}: {}", joined(&e))),
        }
    }
    if detected.migration.is_some() {
        generated.push(policy.deployment_file);
    }

    out.files = generated
        .into_iter()
        .filter_map(|path| {
            let text = String::from_utf8(trial.files.get(&path)?.clone()).ok()?;
            Some((path, text))
        })
        .collect();
    Ok(out)
}
