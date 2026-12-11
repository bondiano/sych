//! Separate lint-channel and CI-channel summaries attached to `ErrorContractFacts` so clean lint
//! or green CI is never conflated with base-revision contract evidence.

use sych_core::error_contract::{CiChannelStatus, LintChannelStatus};
use sych_core::{BackendStatus, CiFacts, FileChange, LintFacts, RepoPath, SourceSide, TestStatus};

pub(super) fn summarize_lint(
    lint: &[LintFacts],
    triggered_files: &[(&FileChange, RepoPath)],
) -> Vec<LintChannelStatus> {
    let mut out = Vec::new();
    for doc in lint {
        let relevant: Vec<&(&FileChange, RepoPath)> = triggered_files
            .iter()
            .filter(|(_, p)| doc.files.iter().any(|f| f == p.as_str()))
            .collect();
        if relevant.is_empty() {
            continue;
        }

        let mut changed_count: u32 = 0;
        let mut total_count: u32 = 0;
        for (file, path) in &relevant {
            let ranges = file.changed_lines(SourceSide::Head);
            for d in &doc.diagnostics {
                let matches_file = d
                    .code_ref
                    .as_ref()
                    .map_or(d.path.as_str() == path.as_str(), |r| &r.path == path);
                if !matches_file {
                    continue;
                }

                total_count = total_count.saturating_add(1);
                let diag_line = d.code_ref.as_ref().map_or(d.line, |r| r.start_line);
                if ranges.iter().any(|&(s, e)| (s..=e).contains(&diag_line)) {
                    changed_count = changed_count.saturating_add(1);
                }
            }
        }
        let summary = match doc.status {
            BackendStatus::Ready if changed_count == 0 => {
                "clean on changed lines (lint clean does not verify error-propagation contracts)"
                    .into()
            }
            BackendStatus::Ready => format!(
                "{changed_count} diagnostic(s) on changed lines (separate from contract assessment)"
            ),
            BackendStatus::Unsupported | BackendStatus::Failed => format!(
                "{:?}: {}",
                doc.status,
                doc.limitations.last().map_or("unavailable", String::as_str)
            ),
        };
        out.push(LintChannelStatus {
            linter: doc.producer.name.clone(),
            status: doc.status,
            changed_line_diagnostics: changed_count,
            total_diagnostics: total_count,
            summary,
        });
    }
    out
}

pub(super) fn summarize_ci(ci: &[CiFacts]) -> Vec<CiChannelStatus> {
    ci.iter()
        .map(|report| {
            let mut passed: u32 = 0;
            let mut failed: u32 = 0;
            let mut errored: u32 = 0;
            let mut skipped: u32 = 0;
            for test in &report.tests {
                match test.status {
                    TestStatus::Passed => passed = passed.saturating_add(1),
                    TestStatus::Failed => failed = failed.saturating_add(1),
                    TestStatus::Errored => errored = errored.saturating_add(1),
                    TestStatus::Skipped => skipped = skipped.saturating_add(1),
                }
            }
            let diagnostics = u32::try_from(report.diagnostics.len()).unwrap_or(u32::MAX);
            let head_bound = report.head_bound();
            let summary = if !head_bound {
                "not bound to reviewed HEAD (stale/unbound CI is not contract evidence)".into()
            } else if failed > 0 || errored > 0 {
                format!("{failed} failed, {errored} errored, {passed} passed, {skipped} skipped")
            } else if passed > 0 || report.build_success == Some(true) {
                format!(
                    "green CI ({passed} passed, {skipped} skipped): proves executed paths passed, \
                     not that error-path contracts are tested"
                )
            } else {
                format!(
                    "{diagnostics} diagnostic(s), no test results recorded (separate from contract evidence)"
                )
            };
            CiChannelStatus {
                report: report.report.clone(),
                format: report.format,
                head_bound,
                build_success: report.build_success,
                tests_passed: passed,
                tests_failed: failed,
                tests_errored: errored,
                tests_skipped: skipped,
                diagnostics,
                summary,
            }
        })
        .collect()
}
