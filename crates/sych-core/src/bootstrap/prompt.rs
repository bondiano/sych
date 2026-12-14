//! The one `config bootstrap` call: the docs as numbered DATA beside the linter rules already
//! enforced; back come statements, each mapped to a built-in check, a linter rule, a rule or an
//! effect, citing its lines.

use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::builtin::catalog;
use super::{Detected, Doc, LintRule};
use crate::analysis::history::clean_field;
use crate::config::{RuleKind, RuleSeverity};
use crate::learn::LearnedEffect;
use crate::model::{DataBlock, Prompt};

pub const BOOTSTRAP: &str = "config-bootstrap@1";
/// Rules and effects one bootstrap writes at most.
pub const MAX_ENTRIES: usize = 15;
/// Top-level directories listed for scoping.
const MAX_DIRECTORIES: usize = 60;

/// What the model found in the docs; an empty list is a normal answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BootstrapAnswer {
    pub items: Vec<DocItem>,
}

/// One statement of a document and where it belongs: exactly one of `builtin`, `linter_rule`,
/// `rule` or `effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocItem {
    /// The document, as labelled in the data.
    pub path: String,
    /// The first and last line stating it, as numbered in the data.
    pub start_line: u32,
    pub end_line: u32,
    /// What the lines require, in one sentence.
    pub summary: String,
    /// The built-in check that already covers it.
    #[serde(default)]
    pub builtin: Option<String>,
    /// The listed linter rule that already enforces it, as listed.
    #[serde(default)]
    pub linter_rule: Option<String>,
    #[serde(default)]
    pub rule: Option<DocRule>,
    #[serde(default)]
    pub effect: Option<LearnedEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocRule {
    /// UPPER-CASE letters, digits and `-`; never a built-in id.
    pub id: String,
    pub title: String,
    pub kind: RuleKind,
    /// What the code must do, as a reviewer checks it.
    pub statement: String,
    /// Why, as the docs say.
    #[serde(default)]
    pub rationale: Option<String>,
    /// Path globs it applies to; empty for the whole repository.
    #[serde(default)]
    pub paths: Vec<String>,
    /// An invariant's checkable criteria: what a reviewer verifies on a change.
    #[serde(default)]
    pub criteria: Vec<String>,
    /// An invariant's severity of a violation; a preference's is at most `low`.
    #[serde(default)]
    pub severity_on_violation: Option<RuleSeverity>,
}

fn facts(detected: &Detected) -> String {
    let languages: Vec<String> = (detected.languages.iter())
        .map(|(lang, n)| format!("{lang} ({n})"))
        .collect();
    let dirs: Vec<String> = (detected.directories.iter())
        .take(MAX_DIRECTORIES)
        .map(|d| clean_field(d))
        .collect();
    let dirs_text = if dirs.is_empty() {
        "none".to_owned()
    } else if detected.directories.len() > MAX_DIRECTORIES {
        format!(
            "{} (+{} more)",
            dirs.join(", "),
            detected.directories.len() - MAX_DIRECTORIES
        )
    } else {
        dirs.join(", ")
    };
    format!(
        "Languages an effect can name (files): {}\nTop-level directories: {dirs_text}\n",
        if languages.is_empty() {
            "none".to_owned()
        } else {
            languages.join(", ")
        },
    )
}

/// The call for `docs` (non-empty) of a repository with `detected` facts whose linters already
/// enforce `inventory`.
pub fn prompt(docs: &[Doc], inventory: &[LintRule], detected: &Detected) -> Prompt {
    let mut linters = String::new();
    for r in inventory {
        let _ = writeln!(
            linters,
            "- {} ({}, {})",
            clean_field(&r.name),
            clean_field(&r.level),
            clean_field(&r.source)
        );
    }
    if linters.is_empty() {
        linters.push_str("(no linter rules found)\n");
    }

    let mut data = vec![
        DataBlock {
            label: "repository facts".into(),
            content: facts(detected),
        },
        DataBlock {
            label: "linter rules the repository already enforces".into(),
            content: linters,
        },
    ];
    data.extend(docs.iter().map(|d| DataBlock {
        label: format!(
            "{}: lines 1-{}{}",
            clean_field(&d.path),
            d.lines(),
            if d.truncated {
                ", later lines left out"
            } else {
                ""
            }
        ),
        content: d.numbered(),
    }));

    let mut task = String::from(
        "Turn the checkable statements of the repository documents below into review policy.\n\n\
         Built-in checks (id: what it reports):\n",
    );
    for (id, line, _) in catalog() {
        let _ = writeln!(task, "- {id}: {line}");
    }
    Prompt {
        template: BOOTSTRAP.into(),
        role: "You write the first review policy of one repository for Sych, a code review tool. \
               Sych reviews each change against `.sych/rules.yaml` (rules: an `invariant` the \
               code must keep, or a `preference` of convention), `.sych/effects.yaml` (calls \
               with a side effect) and its built-in checks."
            .into(),
        output_contract: "Reply with only a JSON object {\"items\": [...]}. Each item cites the \
                          `path`, `start_line` and `end_line` of the document lines that state \
                          it, a one-sentence `summary`, and exactly one of `builtin`, \
                          `linter_rule`, `rule` or `effect`. An empty list is a normal answer."
            .into(),
        rules: vec![
            format!(
                "At most {MAX_ENTRIES} rules and effects in all: only the highest-signal \
                 statements a reviewer can check on a change. Leave out general advice, tool \
                 usage and workflow steps (how to build, test, commit or open a pull request)."
            ),
            "`builtin` when a built-in check already reports what the statement forbids (its id \
             from the list); `linter_rule` when a listed linter rule already enforces it (its \
             name as listed). Never restate either as a rule."
                .into(),
            "A rule is an `invariant` when breaking it is a defect: give `criteria` a reviewer \
             checks on the code and `severity_on_violation`. Otherwise it is a `preference` of \
             convention, with no severity or at most `low`."
                .into(),
            "Scope a rule's `paths` to the directories its statement is about (globs such as \
             `crates/core/**`), empty for the whole repository. Rule ids are UPPER-CASE \
             letters, digits and `-`, unique, never a built-in id."
                .into(),
            "An `effect` registers a call the docs name as having a side effect (a database \
             write, an event, a network call…): `language` is rust, go, typescript, javascript \
             or python, `symbol` the called path."
                .into(),
        ],
        task,
        data,
    }
}
