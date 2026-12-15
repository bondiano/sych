//! Deterministic risk + breadth file selection for `--project` model reviews.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{CarriedFile, FileChurn, ProjectReviewMeta, SelectedFile, SelectionSignals};
use crate::rule_checks::ScipProject;
use crate::{
    BLOB_TOO_LARGE, ContentKind, DiffManifest, FileChange, GitObjectId, PathClass, PathGap,
    RepoPath, RunId, classify, glob_match, source_language,
};

/// SCIP graph signals aggregated per indexed file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScipFileSignal {
    /// Number of distinct other files referencing items defined in this file.
    pub fan_in: u32,
    /// Whether any test file or test block references an item defined in this file.
    pub tested: bool,
}

/// Free static findings aggregated per repository file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StaticFileSignal {
    /// Total free static findings anchored on this file.
    pub total: u32,
    /// Findings that are defects, rule violations, or `MEDIUM` severity and above.
    pub severe: u32,
}

/// Inputs to deterministic project file selection.
pub struct SelectionInput<'a> {
    pub manifest: &'a DiffManifest,
    pub churn: &'a BTreeMap<String, FileChurn>,
    pub static_findings: &'a BTreeMap<String, StaticFileSignal>,
    pub scip: &'a BTreeMap<String, ScipFileSignal>,
    pub fixture_paths: &'a [String],
    /// Files already reviewed at the given HEAD blob OID in an earlier `--continue` run.
    pub previous_reviewed: &'a BTreeMap<RepoPath, (GitObjectId, RunId)>,
    pub continued_from: Option<RunId>,
    pub window_days: u32,
    pub max_units: usize,
}

/// Output of deterministic project file selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOutcome {
    pub selected_paths: BTreeSet<RepoPath>,
    pub meta: ProjectReviewMeta,
    pub excluded: Vec<PathGap>,
    pub unreviewed: Vec<PathGap>,
}

const VENDORED_DIRS: &[&str] = &[
    "vendor",
    "third_party",
    "node_modules",
    "bower_components",
    "Pods",
    ".yarn",
    "dist",
    "build",
    "target",
    ".next",
];

const GENERATED_FILES: &[&str] = &[
    "Cargo.lock",
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "go.sum",
    "poetry.lock",
    "uv.lock",
    "Gemfile.lock",
    "composer.lock",
    "flake.lock",
    "mix.lock",
];

const GENERATED_SUFFIXES: &[&str] = &[
    ".gen.rs",
    ".gen.ts",
    ".gen.d.ts",
    ".gen.html",
    ".gen.go",
    ".generated.ts",
    ".generated.js",
    ".pb.go",
    "_pb2.py",
    ".min.js",
    ".min.css",
    ".umd.js",
    ".cjs.js",
    ".esm.js",
    ".bundle.js",
];

const WORKSPACE_ROOTS: &[&str] = &[
    "crates", "packages", "apps", "services", "lib", "libs", "modules", "cmd", "internal", "pkg",
    "src",
];

const NON_PRODUCT_TOP_DIRS: &[&str] = &[
    "docs",
    "doc",
    "site",
    "deploy",
    "images",
    "scripts",
    "examples",
    "eval",
    "fixtures",
    "bench",
    "benchmarks",
    "migrations",
    "priv",
    "test",
    "tests",
];

/// Returns `"VENDORED"` or `"GENERATED"` when `path` is third-party or generated output that
/// must never be selected for model review.
pub fn is_vendored_or_generated_path(path: &str) -> Option<&'static str> {
    let mut parts = path.split('/').peekable();
    while let Some(seg) = parts.next() {
        if parts.peek().is_some() && VENDORED_DIRS.contains(&seg) {
            return Some("VENDORED");
        }
    }

    let name = path.rsplit('/').next().unwrap_or(path);
    if GENERATED_FILES.contains(&name) || GENERATED_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return Some("GENERATED");
    }

    None
}

/// Top-level module, crate, package, or directory bucket of `path` for breadth coverage.
pub fn bucket_of(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').collect();
    if segs.len() <= 1 {
        return ".".to_owned();
    }

    if segs.len() >= 3 && WORKSPACE_ROOTS.contains(&segs[0]) {
        return format!("{}/{}", segs[0], segs[1]);
    }

    segs[0].to_owned()
}

/// Aggregates SCIP fan-in and test-reference signals per file across all indexed projects.
pub fn scip_signals(projects: &[ScipProject]) -> BTreeMap<String, ScipFileSignal> {
    let mut out: BTreeMap<String, ScipFileSignal> = BTreeMap::new();
    for project in projects {
        let Some(model) = &project.model else {
            continue;
        };
        let mut referrers: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        let mut tested_files: BTreeSet<usize> = BTreeSet::new();
        for reference in &model.references {
            let Some(target_file) = model
                .items
                .get(reference.item.index())
                .and_then(|item| item.file)
            else {
                continue;
            };
            if reference.file != target_file {
                referrers
                    .entry(target_file.index())
                    .or_default()
                    .insert(reference.file.index());
            }

            let from_test = reference.test
                || model
                    .files
                    .get(reference.file.index())
                    .is_some_and(|f| f.test);
            if from_test {
                tested_files.insert(target_file.index());
            }
        }
        for (idx, file) in model.files.iter().enumerate() {
            let fan_in = referrers
                .get(&idx)
                .map_or(0, |set| u32::try_from(set.len()).unwrap_or(u32::MAX));
            let tested = file.test || tested_files.contains(&idx);
            let entry = out.entry(file.path.clone()).or_default();
            entry.fan_in = entry.fan_in.saturating_add(fan_in);
            entry.tested |= tested;
        }
    }
    out
}

fn is_code_file(path: &str) -> bool {
    if source_language(path).is_some() {
        return true;
    }

    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "vue"
            | "svelte"
            | "java"
            | "kt"
            | "kts"
            | "scala"
            | "rb"
            | "php"
            | "cs"
            | "swift"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "ex"
            | "exs"
            | "gleam"
            | "zig"
            | "lua"
    )
}

fn is_infra_or_config(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.starts_with(".github/workflows/")
        || matches!(name, "Dockerfile" | "Makefile" | "Justfile" | "justfile")
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| matches!(ext, "sql" | "tf" | "hcl" | "sh" | "bash"))
}

fn is_non_product_path(path: &str) -> bool {
    let mut parts = path.split('/').peekable();
    let mut idx = 0usize;
    while let Some(seg) = parts.next() {
        if parts.peek().is_none() {
            break;
        }

        if seg.starts_with('.') {
            return true;
        }

        if idx == 0 && NON_PRODUCT_TOP_DIRS.contains(&seg) {
            return true;
        }

        if matches!(seg, "migrations" | "fixtures" | "__fixtures__" | "stories")
            || seg.contains("test-support")
            || seg.contains("test_support")
            || seg.contains("testutils")
        {
            return true;
        }

        idx += 1;
    }
    false
}

fn excluded_reason(file: &FileChange, fixture_paths: &[String]) -> Option<&'static str> {
    let side = file.new.as_ref()?;
    match side.content {
        ContentKind::Binary => return Some("BINARY"),
        ContentKind::LfsPointer => return Some("LFS_POINTER"),
        ContentKind::Symlink => return Some("SYMLINK"),
        ContentKind::Submodule => return Some("SUBMODULE"),
        _ => {}
    }
    if file.generated || file.generated_claim {
        return Some("GENERATED");
    }

    if let Some(reason) = is_vendored_or_generated_path(side.path.as_str()) {
        return Some(reason);
    }

    if fixture_paths
        .iter()
        .any(|g| glob_match(g, side.path.as_str()))
    {
        return Some("FIXTURE_PATH");
    }

    None
}

fn unreadable_reason(file: &FileChange) -> Option<String> {
    if let Some(code) = file
        .limitations
        .iter()
        .find(|l| l.as_str() == "SECRET_PATH" || l.as_str() == "PATH_NOT_UTF8")
    {
        return Some(code.clone());
    }

    match file.new.as_ref()?.content {
        ContentKind::NotRead => Some(
            file.limitations
                .iter()
                .find(|l| l.starts_with(BLOB_TOO_LARGE))
                .cloned()
                .unwrap_or_else(|| "NOT_READ".into()),
        ),
        ContentKind::NonUtf8Text => Some("CONTENT_NOT_UTF8".into()),
        _ => None,
    }
}

fn size_points(lines: u32) -> u32 {
    match lines {
        0..=19 => 0,
        20..=79 => 10,
        80..=249 => 25,
        250..=599 => 40,
        _ => 50,
    }
}

struct CandidateFile {
    path: RepoPath,
    blob_oid: GitObjectId,
    bucket: String,
    is_code: bool,
    score: u32,
    signals: SelectionSignals,
    rank: u32,
}

fn is_test_path(path: &str) -> bool {
    if classify(path, false) == PathClass::Test {
        return true;
    }

    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "tests.rs" | "test.rs")
        || (name.starts_with("tests_")
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs")))
}

fn score_file(
    path: &str,
    lines: u32,
    churn: FileChurn,
    static_sig: StaticFileSignal,
    scip: Option<ScipFileSignal>,
) -> (u32, bool, SelectionSignals) {
    let code = is_code_file(path);
    let infra = is_infra_or_config(path);
    let is_test = is_test_path(path);
    let non_product = is_non_product_path(path);
    let product_code = code && !is_test && !non_product;
    let base = if product_code {
        100
    } else if infra {
        50
    } else if code && !is_test {
        45
    } else if code {
        15
    } else {
        5
    };
    let raw_churn = churn.commits.min(25) * 4;
    let raw_fix = churn.fix_commits.min(15) * 10;
    let (churn_pts, fix_pts) = if code || infra {
        (raw_churn, raw_fix)
    } else {
        (raw_churn / 4, raw_fix / 4)
    };
    let low_only = static_sig.total.saturating_sub(static_sig.severe);
    let static_pts = static_sig.severe.min(5) * 25 + low_only.min(6) * 4;
    let fan_in = scip.map_or(0, |s| s.fan_in);
    let non_trivial = lines >= 40;
    let fan_in_pts = if non_trivial { fan_in.min(15) * 4 } else { 0 };
    let tested = scip.map(|s| s.tested);
    let untested_pts = if product_code && non_trivial && tested == Some(false) {
        30
    } else {
        0
    };
    let size_pts = if product_code {
        size_points(lines)
    } else {
        size_points(lines) / 3
    };
    let score = base + churn_pts + fix_pts + static_pts + fan_in_pts + untested_pts + size_pts;
    let signals = SelectionSignals {
        commits: churn.commits,
        fix_commits: churn.fix_commits,
        lines,
        static_findings: static_sig.total,
        fan_in,
        tested,
    };
    (score, product_code, signals)
}

fn format_reason(c: &CandidateFile, breadth_pick: bool) -> String {
    let mut parts = Vec::new();
    if c.signals.commits > 0 {
        if c.signals.fix_commits > 0 {
            parts.push(format!(
                "{} commits ({} fix)",
                c.signals.commits, c.signals.fix_commits
            ));
        } else {
            parts.push(format!("{} commits", c.signals.commits));
        }
    }

    if c.signals.static_findings > 0 {
        parts.push(format!("{} static findings", c.signals.static_findings));
    }

    if c.signals.fan_in > 0 {
        parts.push(format!("fan-in {}", c.signals.fan_in));
    }

    if c.signals.tested == Some(false) {
        parts.push("no test refs".to_owned());
    }

    parts.push(format!("{} lines", c.signals.lines));
    let prefix = if breadth_pick {
        format!("top risk in {} (score {})", c.bucket, c.score)
    } else {
        format!("high risk #{} (score {})", c.rank, c.score)
    };
    format!("{prefix}: {}", parts.join(", "))
}

fn choose_indices(
    candidates: &[CandidateFile],
    max_units: usize,
) -> (Vec<(usize, bool)>, BTreeSet<usize>) {
    let mut chosen_indices: Vec<(usize, bool)> = Vec::new();
    let mut chosen_set: BTreeSet<usize> = BTreeSet::new();
    if max_units == 0 || candidates.is_empty() {
        return (chosen_indices, chosen_set);
    }

    // Phase 1: breadth — highest-ranked file from each top-level code bucket first (or all
    // buckets when the scope contains no production code files).
    let any_code = candidates.iter().any(|c| c.is_code);
    let mut bucket_best: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, c) in candidates.iter().enumerate() {
        if any_code && !c.is_code {
            continue;
        }

        bucket_best.entry(c.bucket.as_str()).or_insert(idx);
    }
    let mut breadth_picks: Vec<usize> = bucket_best.into_values().collect();
    breadth_picks.sort_unstable();
    for idx in breadth_picks {
        if chosen_indices.len() >= max_units {
            break;
        }

        chosen_indices.push((idx, true));
        chosen_set.insert(idx);
    }

    // Phase 2: fill remaining unit slots by descending global risk rank.
    for idx in 0..candidates.len() {
        if chosen_indices.len() >= max_units {
            break;
        }

        if chosen_set.insert(idx) {
            chosen_indices.push((idx, false));
        }
    }
    (chosen_indices, chosen_set)
}

fn build_selected(
    candidates: &[CandidateFile],
    chosen: &[(usize, bool)],
) -> (Vec<SelectedFile>, BTreeSet<RepoPath>) {
    let mut selected = Vec::with_capacity(chosen.len());
    let mut selected_paths = BTreeSet::new();
    for &(idx, breadth_pick) in chosen {
        let c = &candidates[idx];
        selected_paths.insert(c.path.clone());
        selected.push(SelectedFile {
            path: c.path.clone(),
            blob_oid: c.blob_oid.clone(),
            rank: c.rank,
            bucket: c.bucket.clone(),
            score: c.score,
            breadth_pick,
            signals: c.signals,
            reason: format_reason(c, breadth_pick),
        });
    }
    (selected, selected_paths)
}

/// Deterministically ranks eligible project files and selects up to `input.max_units` using
/// breadth across top-level modules/crates followed by descending risk score.
pub fn select(input: &SelectionInput<'_>) -> SelectionOutcome {
    let mut excluded = Vec::new();
    let mut unreviewed = Vec::new();
    let mut carried_forward = Vec::new();
    let mut candidates = Vec::new();

    for file in &input.manifest.files {
        let Some(side) = file.new.as_ref() else {
            continue;
        };
        if let Some(reason) = excluded_reason(file, input.fixture_paths) {
            excluded.push(PathGap {
                path: side.path.clone(),
                reason: reason.to_owned(),
            });
            continue;
        }

        if let Some(reason) = unreadable_reason(file) {
            unreviewed.push(PathGap {
                path: side.path.clone(),
                reason,
            });
            continue;
        }

        if let Some((prev_oid, from_run_id)) = input.previous_reviewed.get(&side.path)
            && *prev_oid == side.oid
        {
            carried_forward.push(CarriedFile {
                path: side.path.clone(),
                blob_oid: side.oid.clone(),
                from_run_id: *from_run_id,
            });
            continue;
        }

        let lines = side.line_count.unwrap_or(0);
        if lines == 0 {
            continue;
        }

        let path_str = side.path.as_str();
        let churn = input.churn.get(path_str).copied().unwrap_or_default();
        let static_findings = input
            .static_findings
            .get(path_str)
            .copied()
            .unwrap_or_default();
        let scip = input.scip.get(path_str).copied();
        let (score, is_code, signals) = score_file(path_str, lines, churn, static_findings, scip);
        candidates.push(CandidateFile {
            path: side.path.clone(),
            blob_oid: side.oid.clone(),
            bucket: bucket_of(path_str),
            is_code,
            score,
            signals,
            rank: 0,
        });
    }

    candidates.sort_by(|a, b| (Reverse(a.score), &a.path).cmp(&(Reverse(b.score), &b.path)));
    for (idx, c) in candidates.iter_mut().enumerate() {
        c.rank = u32::try_from(idx + 1).unwrap_or(u32::MAX);
    }

    let (chosen_indices, chosen_set) = choose_indices(&candidates, input.max_units);
    let (selected, selected_paths) = build_selected(&candidates, &chosen_indices);

    for (idx, c) in candidates.iter().enumerate() {
        if !chosen_set.contains(&idx) {
            unreviewed.push(PathGap {
                path: c.path.clone(),
                reason: format!(
                    "PROJECT_UNSELECTED (rank #{}, score {}, bucket {})",
                    c.rank, c.score, c.bucket
                ),
            });
        }
    }

    let meta = ProjectReviewMeta {
        window_days: input.window_days,
        max_units: u32::try_from(input.max_units).unwrap_or(u32::MAX),
        continued_from: input.continued_from,
        selected,
        carried_forward,
        synthesis: None,
    };
    SelectionOutcome {
        selected_paths,
        meta,
        excluded,
        unreviewed,
    }
}
