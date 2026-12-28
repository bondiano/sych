//! From the model's candidates to `.sych/` text: each candidate is appended to its file and the
//! whole policy is parsed again with the policy's own validators. A candidate that fails, cites
//! another cluster's findings or cannot be appended cleanly is reported and left out.

use serde::Serialize;

use super::{Candidate, Cluster, LearnAnswer, LearnedEffect, LearnedRule};
use crate::RepoPath;
use crate::config::{
    AppliesTo, Effect, EffectKind, EffectMatch, Guarantees, PolicyFiles, RepositoryPolicy, Rule,
    RuleKind, ServerConfig,
};

/// A policy file with entries appended: `after` starts with `before`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    pub path: RepoPath,
    pub before: String,
    pub after: String,
}

impl Appended {
    /// The appended lines as a unified diff.
    pub fn diff(&self) -> String {
        let old = self.before.lines().count();
        let added: Vec<&str> = self.after[self.before.len()..]
            .trim_start_matches('\n')
            .lines()
            .collect();
        let from = if self.before.is_empty() {
            "/dev/null".to_owned()
        } else {
            format!("a/{}", self.path)
        };
        let mut out = format!(
            "--- {from}\n+++ b/{}\n@@ -{old},0 +{},{} @@\n",
            self.path,
            old + 1,
            added.len()
        );
        for line in added {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

/// The validated outcome of one answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proposal {
    /// The files that gained entries, rules file first.
    pub files: Vec<Appended>,
    pub accepted: Vec<String>,
    pub rejected: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct Scope<'a> {
    pub(super) paths: &'a [String],
}

/// A learned rule as written: never required, no severity, no check.
#[derive(Serialize)]
pub(super) struct RuleEntry<'a> {
    pub(super) id: &'a str,
    pub(super) version: u32,
    pub(super) title: &'a str,
    pub(super) kind: RuleKind,
    pub(super) required: bool,
    pub(super) owner: &'a str,
    pub(super) applies_to: Scope<'a>,
    pub(super) statement: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) rationale: Option<&'a str>,
}

#[derive(Serialize)]
struct EffectEntry<'a> {
    id: &'a str,
    #[serde(rename = "match")]
    matcher: &'a EffectMatch,
    effect_kind: EffectKind,
}

pub(super) fn rule(r: &LearnedRule, glob: &str, owner: &str) -> Rule {
    let rationale = r.rationale.trim();
    let paths = if r.paths.is_empty() {
        vec![glob.to_owned()]
    } else {
        r.paths.clone()
    };
    Rule {
        id: r.id.trim().to_owned(),
        version: 1,
        title: r.title.trim().to_owned(),
        kind: r.kind,
        required: false,
        severity_on_violation: None,
        owner: owner.to_owned(),
        applies_to: AppliesTo {
            paths,
            change_kinds: Vec::new(),
        },
        statement: r.statement.trim().to_owned(),
        rationale: (!rationale.is_empty()).then(|| rationale.to_owned()),
        contract_refs: Vec::new(),
        acceptance: None,
        check: None,
        exceptions: Vec::new(),
    }
}

fn effect(e: &LearnedEffect) -> Effect {
    Effect {
        id: e.id.trim().to_owned(),
        matcher: EffectMatch {
            language: e.language.trim().to_owned(),
            symbol: e.symbol.trim().to_owned(),
        },
        effect_kind: e.effect_kind,
        guarantees: Guarantees::default(),
        implementation_refs: Vec::new(),
        contract_refs: Vec::new(),
    }
}

pub(crate) fn yaml<T: Serialize>(value: &T) -> String {
    serde_saphyr::to_string(&[value]).unwrap_or_default()
}

enum Learned {
    Rule(Rule),
    Effect(Effect),
}

/// The entry a candidate proposes and its YAML as one sequence item; `None` unless it is
/// exactly one rule or one effect.
fn draft(c: &Candidate, glob: &str, owner: &str) -> Option<(Learned, String)> {
    match (&c.rule, &c.effect) {
        (Some(r), None) => {
            let r = rule(r, glob, owner);
            let entry = yaml(&RuleEntry {
                id: &r.id,
                version: r.version,
                title: &r.title,
                kind: r.kind,
                required: r.required,
                owner: &r.owner,
                applies_to: Scope {
                    paths: &r.applies_to.paths,
                },
                statement: &r.statement,
                rationale: r.rationale.as_deref(),
            });
            Some((Learned::Rule(r), entry))
        }
        (None, Some(e)) => {
            let e = effect(e);
            let entry = yaml(&EffectEntry {
                id: &e.id,
                matcher: &e.matcher,
                effect_kind: e.effect_kind,
            });
            Some((Learned::Effect(e), entry))
        }
        _ => None,
    }
}

pub(super) fn text(files: &PolicyFiles, path: &RepoPath) -> String {
    (files.files.get(path))
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default()
}

/// `text` with `entry` (a one-item YAML sequence) and `comment` appended to its top-level `key:`
/// list, indented like the items already there; `None` when `key` holds an inline value.
pub(crate) fn append(text: &str, key: &str, comment: &str, entry: &str) -> Option<String> {
    let mut out = if text.is_empty() {
        "schema_version: 1\n".to_owned()
    } else {
        text.to_owned()
    };
    if !out.ends_with('\n') {
        out.push('\n');
    }

    let header = format!("{key}:");
    if out
        .lines()
        .any(|l| l.starts_with(&header) && l.trim_end() != header)
    {
        return None;
    }

    let mut after = out.lines().skip_while(|l| l.trim_end() != header);
    let indent = if after.next().is_some() {
        after
            .find(|l| l.trim_start().starts_with("- "))
            .map_or("  ", |l| &l[..l.len() - l.trim_start().len()])
            .to_owned()
    } else {
        out.push_str(&header);
        out.push('\n');
        "  ".to_owned()
    };
    for line in comment.lines().chain(entry.lines()) {
        if !line.is_empty() {
            out.push_str(&indent);
            out.push_str(line);
        }

        out.push('\n');
    }
    Some(out)
}

/// Checks `answer` against the current policy (`files` as read, `current` as parsed) one
/// candidate at a time, each on top of those accepted before it. The owner of a learned rule is
/// the first current rule's, else `maintainers`.
pub fn propose(
    files: &PolicyFiles,
    server: &ServerConfig,
    current: &RepositoryPolicy,
    clusters: &[Cluster],
    answer: &LearnAnswer,
) -> Proposal {
    let owner = current.rules.first().map_or("maintainers", |r| &r.owner);
    let policy = &current.config.policy;
    let mut trial = files.clone();
    let (mut rules, mut effects) = (current.rules.clone(), current.effects.clone());
    let mut out = Proposal::default();
    for candidate in &answer.candidates {
        let Some(cluster) = clusters.iter().find(|c| c.id == candidate.cluster) else {
            out.rejected.push(format!(
                "cluster `{}`: not a cluster that was sent",
                candidate.cluster
            ));
            continue;
        };
        let mut ids: Vec<i64> = (candidate.finding_ids.iter().copied())
            .filter(|id| cluster.findings.iter().any(|f| f.id == *id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let list = ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let Some((learned, entry)) = draft(candidate, &cluster.glob, owner) else {
            out.rejected.push(format!(
                "cluster {}: a candidate is one rule or one effect",
                cluster.id
            ));
            continue;
        };
        let (mut next_rules, mut next_effects) = (rules.clone(), effects.clone());
        let (path, key, what) = match learned {
            Learned::Rule(r) => {
                let what = format!("rule {}", r.id);
                next_rules.push(r);
                (&policy.rules_file, "rules", what)
            }
            Learned::Effect(e) => {
                let what = format!("effect {}", e.id);
                next_effects.push(e);
                (&policy.effects_file, "effects", what)
            }
        };
        if ids.len() < 2 {
            out.rejected.push(format!(
                "{what} (cluster {}): cites fewer than two of its findings",
                cluster.id
            ));
            continue;
        }

        let comment = format!(
            "# derived from findings {list} (sych config learn, cluster {})",
            cluster.id
        );
        let Some(after) = append(&text(&trial, path), key, &comment, &entry) else {
            out.rejected.push(format!(
                "{what}: `{key}:` in {path} is not a block list to append to; add it by hand"
            ));
            continue;
        };
        let mut next = trial.clone();
        next.files.insert(path.clone(), after.into_bytes());
        match RepositoryPolicy::parse(&next, server) {
            Ok(p) if p.rules == next_rules && p.effects == next_effects => {
                trial = next;
                (rules, effects) = (next_rules, next_effects);
                out.accepted.push(format!(
                    "{what} from cluster {} (findings {list})",
                    cluster.id
                ));
            }
            Ok(_) => out.rejected.push(format!(
                "{what}: {path} does not end with its `{key}:` list; add it by hand"
            )),
            Err(errors) => {
                let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                out.rejected.push(format!("{what}: {}", errors.join("; ")));
            }
        }
    }
    for path in [&policy.rules_file, &policy.effects_file] {
        let (before, after) = (text(files, path), text(&trial, path));
        if before != after {
            out.files.push(Appended {
                path: path.clone(),
                before,
                after,
            });
        }
    }
    out
}

#[cfg(test)]
#[path = "propose_tests.rs"]
mod tests;
