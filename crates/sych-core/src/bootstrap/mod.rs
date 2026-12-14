//! `sych config bootstrap`: a first `.sych/` policy from what a repository already holds at HEAD.
//! The static pass ([`detect`]) needs no model: review profiles from the paths the engine's
//! generic rules activate on, test data directories, the schema linter where SQL migrations are,
//! and a `deploy.yaml` stub as the migration rules' input. The model pass ([`prompt`]) reads the
//! agent and contributor docs; [`propose`] keeps what no built-in check or existing linter rule
//! already covers, and checks every file with the policy's own validators.

mod builtin;
mod prompt;
mod propose;
mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

pub use builtin::{Toggle, toggle};
pub use prompt::{BOOTSTRAP, BootstrapAnswer, DocItem, DocRule, MAX_ENTRIES, prompt};
pub use propose::{Bootstrap, propose};

use crate::config::{ReviewProfile, ReviewSettings};
use crate::generic::{Trigger, pack};
use crate::{glob_match, is_migration_path};

/// Bytes of one document sent to the model; a longer one is cut at a line break.
pub const MAX_DOC_BYTES: usize = 16 * 1024;
/// Bytes of all documents sent; the rest are left out in [`doc_rank`] order.
pub const MAX_DOCS_BYTES: usize = 48 * 1024;

/// Directory names of test data whose code is not the product.
const FIXTURE_DIRS: &[&str] = &["fixtures", "__fixtures__", "testdata", "golden", "goldens"];
const SQL_MIGRATIONS: &[&str] = &["**/migrations/**", "**/migrate/**"];

/// A linter rule the repository already enforces, from its linter configuration at HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintRule {
    /// The configuration file, e.g. `Cargo.toml`.
    pub source: String,
    /// As the linter names it: `clippy::unwrap_used`, `unsafe_code`, `no-console`, `errcheck`.
    pub name: String,
    /// `deny`, `warn`, `error`, `enabled`, or the configured value.
    pub level: String,
}

/// An agent or contributor document as read at HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    pub path: String,
    /// Whole lines, at most [`MAX_DOC_BYTES`].
    pub text: String,
    /// Whether lines past `text` were left out.
    pub truncated: bool,
}

impl Doc {
    /// `bytes` as a document of whole lines; `None` when it is not UTF-8.
    pub fn new(path: &str, bytes: &[u8]) -> Option<Self> {
        let text = str::from_utf8(bytes).ok()?;
        let truncated = text.len() > MAX_DOC_BYTES;
        let text = if truncated {
            let mut end = MAX_DOC_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].rfind('\n').map_or("", |cut| &text[..=cut])
        } else {
            text
        };
        Some(Self {
            path: path.to_owned(),
            text: text.to_owned(),
            truncated,
        })
    }

    /// Lines sent, numbered from 1.
    pub fn lines(&self) -> u32 {
        u32::try_from(self.text.lines().count()).unwrap_or(u32::MAX)
    }

    /// Document lines prefixed with 1-based line numbers for the prompt data block.
    pub fn numbered(&self) -> String {
        let mut out = String::with_capacity(self.text.len() + self.text.len() / 8);
        for (i, line) in self.text.lines().enumerate() {
            let _ = writeln!(out, "{}| {line}", i + 1);
        }
        out
    }
}

/// The order a document is read in, `None` for a path that is not one: agent instructions
/// first, then contributor docs, then decision records.
pub fn doc_rank(path: &str) -> Option<u8> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let markdown = (Path::new(path).extension())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("mdc"));
    match path {
        "AGENTS.md" => Some(0),
        "CLAUDE.md" => Some(1),
        ".github/copilot-instructions.md" => Some(2),
        _ if path.starts_with(".cursor/rules/") && markdown => Some(3),
        "CONTRIBUTING.md" | ".github/CONTRIBUTING.md" | "docs/CONTRIBUTING.md" => Some(4),
        _ if name == "AGENTS.md" || name == "CLAUDE.md" => Some(5),
        _ if path.starts_with("docs/adr/") && markdown => Some(6),
        _ => None,
    }
}

/// The documents that fit [`MAX_DOCS_BYTES`] in the order given, and the paths of the rest.
pub fn fit(docs: Vec<Doc>) -> (Vec<Doc>, Vec<String>) {
    let mut total = 0;
    let (mut sent, mut left) = (Vec::new(), Vec::new());
    for doc in docs {
        if total + doc.text.len() <= MAX_DOCS_BYTES {
            total += doc.text.len();
            sent.push(doc);
        } else {
            left.push(doc.path);
        }
    }
    (sent, left)
}

/// What the static pass found at HEAD, each fact with a path that shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    /// In [`ReviewSettings`] order; a profile whose generic rules wait on paths has one.
    pub profiles: Vec<(ReviewProfile, Option<String>)>,
    /// `**/<dir>/**` of each test data directory, with a file in it.
    pub fixture_paths: Vec<(String, String)>,
    /// A SQL file under a migrations directory: the schema linter has a schema to read.
    pub sql_migration: Option<String>,
    /// A path the migration rules activate on: `deploy.yaml` is their input.
    pub migration: Option<String>,
    /// Files of each language an effect can name.
    pub languages: BTreeMap<&'static str, usize>,
    /// Top-level directories, for scoping rules.
    pub directories: BTreeSet<String>,
}

fn language(path: &str) -> Option<&'static str> {
    match path.rsplit_once('.')?.1 {
        "rs" => Some("rust"),
        "go" => Some("go"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" => Some("python"),
        _ => None,
    }
}

/// The static facts of the files at HEAD.
pub fn detect(paths: &[&str]) -> Detected {
    let fixture = |p: &str| p.split('/').any(|d| FIXTURE_DIRS.contains(&d));
    // The evidence of a fact: a path outside test data when there is one.
    let first_where = |found: &dyn Fn(&str) -> bool| {
        (paths.iter().filter(|p| !fixture(p)))
            .chain(paths.iter().filter(|p| fixture(p)))
            .find(|p| found(p))
            .map(|p| (*p).to_owned())
    };
    let first = |globs: &[&str]| first_where(&|p| globs.iter().any(|g| glob_match(g, p)));
    let generic = pack();
    let profiles = (ReviewSettings::default().profiles.into_iter())
        .filter_map(|profile| {
            let triggers: Vec<Option<&[&str]>> = (generic.iter())
                .filter(|g| g.profile == profile)
                .map(|g| match g.trigger {
                    Trigger::Paths(globs) => Some(globs),
                    _ => None,
                })
                .collect();
            // On unless every generic rule of the profile waits on paths no file has.
            if triggers.iter().any(Option::is_none) || triggers.is_empty() {
                return Some((profile, None));
            }

            let found = triggers.into_iter().flatten().find_map(first)?;
            Some((profile, Some(found)))
        })
        .collect();

    let mut detected = Detected {
        profiles,
        migration: first_where(&is_migration_path),
        sql_migration: first_where(&|p| {
            p.to_ascii_lowercase().ends_with(".sql")
                && SQL_MIGRATIONS.iter().any(|g| glob_match(g, p))
        }),
        ..Detected::default()
    };
    let mut fixtures = BTreeMap::new();
    for path in paths {
        if let Some(lang) = language(path) {
            *detected.languages.entry(lang).or_default() += 1;
        }

        let mut dirs: Vec<&str> = path.split('/').collect();
        dirs.pop();
        if let Some(top) = dirs.first() {
            detected.directories.insert((*top).to_owned());
        }

        for dir in dirs.into_iter().filter(|d| FIXTURE_DIRS.contains(d)) {
            fixtures
                .entry(format!("**/{dir}/**"))
                .or_insert_with(|| (*path).to_owned());
        }
    }
    detected.fixture_paths = fixtures.into_iter().collect();
    detected
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
