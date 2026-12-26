//! Evidence citation, executed-counterexample gating, and local `ev-N` lookup on [`Context`].

use std::fmt::Write;

use super::Context;
use crate::model::DataBlock;
use crate::runtime_decision::{RuntimeDecision, RuntimeVerdict};
use crate::{
    BindingKind, CiFacts, Evidence, EvidenceId, EvidenceKind, SourceSide, TestStatus, TrustClass,
    Validity,
};

impl Context {
    /// Registers isolated head-bound test execution evidence in `# Evidence ids` and as a DATA
    /// block. Marks the evidence ID as an admissible `ExecutedCounterexample` ONLY when it is a
    /// valid head-bound `Test` record from `DerivedLocal` + `BindingKind::Environment` that
    /// observed at least one failing/errored test or `BASE_DIFFERS` regression. Diff-base
    /// observations and raw observation diffs alone never unlock `ExecutedCounterexample`.
    pub fn add_executed_test_evidence(&mut self, evidence: &Evidence, facts: &CiFacts) -> bool {
        let runner = facts.runner.as_deref().unwrap_or(facts.report.as_str());
        let head_bound = facts.side != Some(SourceSide::DiffBase)
            && facts.head_bound()
            && evidence.binding.tested_oid.is_some()
            && evidence.binding.tested_oid == evidence.binding.head_oid;
        let is_isolated_valid = head_bound
            && evidence.kind == EvidenceKind::Test
            && evidence.trust_class == TrustClass::DerivedLocal
            && evidence.binding.kind == BindingKind::Environment
            && evidence.validity == Validity::Valid;
        let has_failure = facts
            .tests
            .iter()
            .any(|t| matches!(t.status, TestStatus::Failed | TestStatus::Errored))
            || facts
                .limitations
                .iter()
                .any(|l| l.starts_with("BASE_DIFFERS:"));
        let admissible = is_isolated_valid && has_failure;
        let summary = if admissible {
            format!(
                "isolated executed test counterexample ({runner}; head-bound failing assertion/BASE_DIFFERS)"
            )
        } else {
            format!("isolated executed test run ({runner}; no failing counterexample recorded)")
        };
        self.cite_contract(evidence.id, &summary);
        if admissible {
            self.executed_counterexamples.insert(evidence.id);
        }

        let mut content = String::new();
        let _ = writeln!(content, "runner: {runner}");
        for test in &facts.tests {
            let msg = test
                .message
                .as_deref()
                .map_or_else(String::new, |m| format!(" — {m}"));
            let _ = writeln!(
                content,
                "- {}/{}: {:?}{msg}",
                test.suite, test.name, test.status
            );
        }
        for limitation in &facts.limitations {
            let _ = writeln!(content, "- limitation: {limitation}");
        }
        self.blocks.push(DataBlock {
            label: format!("isolated executed test outcomes ({runner})"),
            content,
        });
        admissible
    }

    /// Registers a multi-round [`RuntimeDecision`] in `# Evidence ids` and as a DATA block.
    /// Admits head-bound evidence into `executed_counterexamples` STRICTLY when
    /// `decision.verdict == RuntimeVerdict::ConfirmedRegression`; pre-existing failures, flaky
    /// runs, stable changes without assertions, and inconclusive runs never unlock
    /// `Support::ExecutedCounterexample`.
    pub fn add_runtime_decision_evidence(
        &mut self,
        decision: &RuntimeDecision,
        evidence: &[Evidence],
    ) -> bool {
        let confirmed = decision.verdict == RuntimeVerdict::ConfirmedRegression;
        let mut admitted = false;
        for id in &decision.evidence_ids {
            let Some(ev) = evidence.iter().find(|e| e.id == *id) else {
                continue;
            };
            let head_bound_valid = ev.kind == EvidenceKind::Test
                && ev.trust_class == TrustClass::DerivedLocal
                && ev.binding.kind == BindingKind::Environment
                && ev.validity == Validity::Valid
                && ev.binding.tested_oid.is_some()
                && ev.binding.tested_oid == ev.binding.head_oid;
            if confirmed && head_bound_valid {
                self.cite_contract(
                    ev.id,
                    "confirmed multi-round runtime regression (stable passing base vs failing head)",
                );
                self.executed_counterexamples.insert(ev.id);
                admitted = true;
            } else {
                self.cite_contract(
                    ev.id,
                    &format!(
                        "runtime observation round ({:?}; not a confirmed regression counterexample)",
                        decision.verdict
                    ),
                );
            }
        }

        let mut content = String::new();
        let _ = writeln!(
            content,
            "verdict: {:?} (base rounds: {}, head rounds: {}, elapsed: {} ms)",
            decision.verdict,
            decision.base_attempts,
            decision.head_attempts,
            decision.total_elapsed_ms
        );
        let _ = writeln!(content, "stopping_reason: {}", decision.stopping_reason);
        for violation in &decision.violated_expectations {
            let _ = writeln!(
                content,
                "- violated [{}]: {} (actual: {})",
                violation.observation_id, violation.description, violation.actual
            );
        }
        self.blocks.push(DataBlock {
            label: "multi-round runtime stability decision".into(),
            content,
        });
        admitted
    }

    /// Whether `ids` cite at least one admissible isolated failing test counterexample.
    #[must_use]
    pub fn cites_executed_counterexample(&self, ids: &[EvidenceId]) -> bool {
        ids.iter()
            .any(|id| self.executed_counterexamples.contains(id))
    }

    /// Whether this context carries any admissible isolated failing test counterexample.
    #[must_use]
    pub fn has_any_executed_counterexample(&self) -> bool {
        !self.executed_counterexamples.is_empty()
    }

    /// Registers or upgrades the description of contract evidence in `# Evidence ids` so it stays
    /// distinct from generic static or CI evidence entries.
    pub(crate) fn cite_contract(&mut self, id: EvidenceId, what: &str) {
        if let Some((_, existing)) = self.evidence.iter_mut().find(|(e, _)| *e == id) {
            what.clone_into(existing);
        } else {
            self.evidence.push((id, what.to_owned()));
        }
    }

    /// The evidence index for the task text; ids and descriptions are harness-made.
    pub fn evidence_index(&self) -> String {
        let mut out = String::new();
        for (i, (_, what)) in self.evidence.iter().enumerate() {
            let _ = writeln!(out, "- ev-{}: {what}", i + 1);
        }
        out
    }

    pub fn evidence_id(&self, local: &str) -> Option<EvidenceId> {
        let n: usize = local.strip_prefix("ev-")?.parse().ok()?;
        self.evidence.get(n.checked_sub(1)?).map(|(id, _)| *id)
    }

    /// Local evidence ids, each mapped or rejected by name.
    pub fn evidence_ids(&self, locals: &[String], problems: &mut Vec<String>) -> Vec<EvidenceId> {
        let mut out = Vec::new();
        for local in locals {
            match self.evidence_id(local) {
                Some(id) if !out.contains(&id) => out.push(id),
                Some(_) => {}
                None => problems.push(format!("unknown evidence id `{local}`")),
            }
        }
        out
    }
}
