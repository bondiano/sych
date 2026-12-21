//! Reuse already-collected #246 `LintFacts` and run pinned offline infrastructure analyzers
//! (`kubeconform`, `hadolint`, `shellcheck`) over unchanged attached deployment files without
//! duplicating work or emitting unrelated changed-file PR diagnostics.

use std::fs;

use sych_core::deploy_context::AnalyzerSummary;
use sych_core::{BackendStatus, LintFacts, RepoPath, SourceSide};

use super::linters::{LINTERS, Linter};
use super::{MAX_WORKSPACE_BLOB_BYTES, lint_facts, run_linter};
use crate::git::{LocalSnapshot, SnapshotError};
use crate::semantic::Options;

const INFRA_TOOLS: [&str; 3] = ["kubeconform", "hadolint", "shellcheck"];
const WORKFLOW_TOOLS: [&str; 2] = ["arbitre", "zizmor"];

/// Reuses already-collected #246 `LintFacts` for changed deployment/workflow files and runs
/// pinned `kubeconform`, `hadolint` and `shellcheck` over attached unchanged service files
/// without duplicating work or emitting unrelated pre-existing PR lint findings.
pub(crate) fn analyze_attached_infra(
    snapshot: &LocalSnapshot,
    options: Option<&Options<'_>>,
    attached_paths: &[RepoPath],
    existing: &[LintFacts],
) -> Vec<AnalyzerSummary> {
    let (mut summaries, pending) = collect_pending_infra(snapshot, attached_paths, existing);
    if pending.is_empty() {
        return summaries;
    }

    let Some(options) = options else {
        summaries.extend(unsupported_infra_summaries(pending));
        return summaries;
    };

    summaries.extend(run_pending_infra(snapshot, options, pending));
    summaries
}

fn collect_pending_infra<'a>(
    snapshot: &LocalSnapshot,
    attached_paths: &'a [RepoPath],
    existing: &[LintFacts],
) -> (Vec<AnalyzerSummary>, Vec<(&'static Linter, Vec<&'a str>)>) {
    let mut summaries = Vec::new();
    let mut pending: Vec<(&'static Linter, Vec<&'a str>)> = Vec::new();

    for tool in INFRA_TOOLS.into_iter().chain(WORKFLOW_TOOLS) {
        let Some(linter) = LINTERS.iter().find(|l| l.tool == tool) else {
            continue;
        };
        let existing_doc = existing.iter().find(|f| f.producer.name == tool);
        let matched: Vec<&str> = attached_paths
            .iter()
            .map(RepoPath::as_str)
            .filter(|p| (linter.selects)(snapshot, p))
            .collect();

        if let Some(doc) = existing_doc
            && (WORKFLOW_TOOLS.contains(&tool)
                || matched
                    .iter()
                    .any(|p| doc.files.iter().any(|f| f.as_str() == *p)))
        {
            summaries.push(AnalyzerSummary {
                tool: tool.to_owned(),
                status: doc.status,
                files: doc.files.clone(),
                validated_resources: 0,
                diagnostics_count: u32::try_from(doc.diagnostics.len()).unwrap_or(u32::MAX),
                limitations: doc.limitations.clone(),
                evidence_id: Some(doc.evidence_id()),
            });
        }

        if INFRA_TOOLS.contains(&tool) {
            let extra: Vec<&str> = matched
                .into_iter()
                .filter(|p| {
                    existing_doc.is_none_or(|doc| !doc.files.iter().any(|f| f.as_str() == *p))
                })
                .collect();
            if !extra.is_empty() {
                pending.push((linter, extra));
            }
        }
    }

    (summaries, pending)
}

fn unsupported_infra_summaries(pending: Vec<(&'static Linter, Vec<&str>)>) -> Vec<AnalyzerSummary> {
    pending
        .into_iter()
        .map(|(linter, files)| AnalyzerSummary {
            tool: linter.tool.to_owned(),
            status: BackendStatus::Unsupported,
            files: files.into_iter().map(str::to_owned).collect(),
            validated_resources: 0,
            diagnostics_count: 0,
            limitations: vec![format!(
                "{} not run on attached deployment files (--semantic off or analyzers disabled)",
                linter.tool
            )],
            evidence_id: None,
        })
        .collect()
}

fn run_pending_infra(
    snapshot: &LocalSnapshot,
    options: &Options<'_>,
    pending: Vec<(&'static Linter, Vec<&str>)>,
) -> Vec<AnalyzerSummary> {
    let (workspace, scratch) = match (tempfile::tempdir(), tempfile::tempdir()) {
        (Ok(w), Ok(s)) => (w, s),
        (Err(e), _) | (_, Err(e)) => {
            return pending
                .into_iter()
                .map(|(linter, files)| AnalyzerSummary {
                    tool: linter.tool.to_owned(),
                    status: BackendStatus::Failed,
                    files: files.into_iter().map(str::to_owned).collect(),
                    validated_resources: 0,
                    diagnostics_count: 0,
                    limitations: vec![format!("temporary directory: {e}")],
                    evidence_id: None,
                })
                .collect();
        }
    };
    let materialized = fs::canonicalize(workspace.path())
        .map_err(|err| SnapshotError::Git(format!("workspace directory: {err}")))
        .and_then(|root| {
            snapshot
                .materialize(SourceSide::Head, &root, MAX_WORKSPACE_BLOB_BYTES)
                .map(|m| (root, m))
        });

    let mut summaries = Vec::new();
    for (linter, files) in pending {
        let mut facts = lint_facts(snapshot, linter, &files);
        let validated = match &materialized {
            Ok((root, m)) => {
                let present: Vec<&str> = files
                    .iter()
                    .copied()
                    .filter(|f| root.join(f).is_file())
                    .collect();
                if present.len() < files.len() {
                    facts.limitations.push(format!(
                        "{} attached files not materialized (secret, too large or not text)",
                        files.len() - present.len()
                    ));
                }

                if m.over_budget > 0 {
                    facts.limitations.push(format!(
                        "workspace budget spent: {} files not materialized",
                        m.over_budget
                    ));
                }

                run_linter(
                    snapshot,
                    linter,
                    &present,
                    root,
                    scratch.path(),
                    options.resolve,
                    &mut facts,
                )
            }
            Err(err) => {
                facts.status = BackendStatus::Failed;
                facts.limitations.push(format!("workspace: {err}"));
                0
            }
        };
        let mut limitations = facts.limitations;
        for d in facts.diagnostics.iter().take(5) {
            limitations.push(format!(
                "{}:{} {}: {}",
                d.path,
                d.line,
                d.code.as_deref().unwrap_or("-"),
                d.message
            ));
        }
        summaries.push(AnalyzerSummary {
            tool: linter.tool.to_owned(),
            status: facts.status,
            files: facts.files,
            validated_resources: validated,
            diagnostics_count: u32::try_from(facts.diagnostics.len()).unwrap_or(u32::MAX),
            limitations,
            evidence_id: None,
        });
    }
    summaries
}
