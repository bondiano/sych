//! Cross-run `#219` + `#288` CI evidence reuse for a [`Session`].

use std::iter;

use sych_adapters::ci::normalize::snapshot_ci_config_hashes;
use sych_core::{CiReuseInput, reuse_parent_ci};
use sych_storage::{RunHandle, Storage};

use super::checkpoints;
use super::ci_remote;
use super::session::Session;

impl Session<'_> {
    /// Reuses matched CI evidence from the resolved parent run (`#219` + `#288`) ONLY when tested
    /// revision, environment, and command/config identity match; unmatched prior CI evidence is
    /// never reused and becomes an explicit `UNKNOWN` (`CI_*`) gap.
    pub(super) async fn apply_parent_ci_reuse(&mut self, storage: &Storage, run: &RunHandle) {
        let Some(parent_id) = self.parent.run() else {
            return;
        };
        if self.snap.snapshot.is_project() {
            return;
        }

        let Some(parent_facts) = checkpoints::parent_facts(storage, run, Some(parent_id)).await
        else {
            return;
        };
        if parent_facts.ci.is_empty() && parent_facts.ci_checks.is_empty() {
            return;
        }

        let mut extra_paths: Vec<String> = self
            .expected_checks
            .iter()
            .flat_map(|c| {
                c.workflow
                    .iter()
                    .cloned()
                    .chain(c.config_files.iter().cloned())
            })
            .collect();
        for f in &parent_facts.ci {
            if let Some(origin) = &f.origin {
                extra_paths.push(origin.workflow.clone());
            }
        }
        for c in &parent_facts.ci_checks {
            if let Some(wf) = &c.command_config.workflow {
                extra_paths.push(wf.clone());
            }
        }
        let config_hashes = snapshot_ci_config_hashes(self.snap, &extra_paths);
        let expectations =
            ci_remote::applicable_expectations(self.snap, self.expected_checks, &config_hashes);
        let gap_reports: Vec<String> = self
            .ci_gaps
            .iter()
            .filter_map(|gap| {
                let (_, rest) = gap.split_once(" for report `")?;
                let (name, _) = rest.split_once("`:")?;
                Some(name.to_owned())
            })
            .collect();
        let supplied_reports: Vec<String> = self
            .facts
            .ci
            .iter()
            .flat_map(|f| {
                iter::once(f.report.clone()).chain(f.origin.as_ref().map(|o| o.report_path.clone()))
            })
            .chain(gap_reports.iter().cloned())
            .collect();
        let supplied_checks: Vec<String> = self
            .facts
            .ci_checks
            .iter()
            .map(|c| c.name.clone())
            .chain(gap_reports)
            .collect();

        let reused = reuse_parent_ci(&CiReuseInput {
            parent_run: parent_id,
            prior_facts: &parent_facts.ci,
            prior_checks: &parent_facts.ci_checks,
            snapshot: &self.snap.snapshot,
            current_config_hashes: &config_hashes,
            expectations: &expectations,
            already_supplied_reports: &supplied_reports,
            already_supplied_checks: &supplied_checks,
        });
        for fact in reused.reused_facts {
            if let Ok(ev) = fact.to_evidence(&self.snap.snapshot, self.now) {
                self.external.push(ev);
            }

            self.facts.ci.push(fact);
        }
        for check in reused
            .reused_checks
            .into_iter()
            .chain(reused.rejected_checks)
        {
            if let Ok(ev) = check.to_evidence(&self.snap.snapshot, self.now) {
                self.external.push(ev);
            }

            self.facts.ci_checks.push(check);
        }
        for gap in reused.unmatched_gaps {
            let text = gap.to_string();
            if !self.ci_gaps.contains(&text) {
                self.ci_gaps.push(text);
            }
        }
    }
}
