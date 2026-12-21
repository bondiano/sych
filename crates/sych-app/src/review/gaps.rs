//! Task gap collection, model-packet filtering, and deterministic static findings attached to
//! a review run alongside model findings.

use sych_core::architecture;
use sych_core::broker::{EvidencePacket, context_gaps, unshown_changes};
use sych_core::db_schema;
use sych_core::scan::scan;
use sych_core::{DiffManifest, Finding, ReviewUnitId, Timestamp, lint_findings};

use crate::analysis::DiscoveryScope;

use super::outcome::ModelAnalysis;
use super::session::Session;

impl Session<'_> {
    pub(super) fn collect_task_gaps(
        &self,
        packets: &[EvidencePacket],
        analysis: Option<&ModelAnalysis>,
    ) -> Vec<String> {
        let mut task_gaps = analysis.map_or_else(Vec::new, |a| a.outcome.gaps.clone());
        task_gaps.extend(self.packet_context_gaps(packets));
        // Only a run whose models searched packets can have missed a changed line in a searched unit.
        if analysis.is_some() {
            let model_manifest = self.model_searched_manifest();
            if !model_manifest.files.is_empty() {
                task_gaps.extend(unshown_changes(&model_manifest, self.plan, packets));
            }
        }

        task_gaps.extend(self.ci_gaps.iter().cloned());
        task_gaps.extend(self.routing_gaps.iter().cloned());
        task_gaps.extend(architecture::gaps(&self.facts.architecture, self.project()));
        task_gaps.extend(db_schema::gaps(&self.facts.db_schema));
        task_gaps
    }

    pub(super) fn unit_uses_model_packets(&self, unit_id: ReviewUnitId) -> bool {
        match self.discovery_scope {
            DiscoveryScope::AllUnits => true,
            DiscoveryScope::PromptRulesOnly => {
                self.plan
                    .obligations
                    .iter()
                    .any(|o| o.check.is_none() && o.obligation.review_unit_ids.contains(&unit_id))
                    || self
                        .plan
                        .preferences
                        .iter()
                        .any(|p| p.check.is_none() && p.review_unit_ids.contains(&unit_id))
            }
        }
    }

    pub(super) fn packet_uses_model(&self, packet: &EvidencePacket) -> bool {
        packet.request.obligation_id.is_some()
            || packet
                .request
                .review_unit_ids
                .iter()
                .any(|&u| self.unit_uses_model_packets(u))
    }

    fn packet_context_gaps(&self, packets: &[EvidencePacket]) -> Vec<String> {
        let model_packets: Vec<EvidencePacket> = packets
            .iter()
            .filter(|p| self.packet_uses_model(p))
            .cloned()
            .collect();
        let mut gaps = context_gaps(&model_packets);
        for lint_gap in packets
            .iter()
            .filter(|p| p.request.obligation_id.is_none())
            .flat_map(|p| &p.gaps)
            .filter(|g| g.starts_with("LINT_UNAVAILABLE:"))
        {
            if !gaps.contains(lint_gap) {
                gaps.push(lint_gap.clone());
            }
        }
        gaps
    }

    fn model_searched_manifest(&self) -> DiffManifest {
        if self.discovery_scope == DiscoveryScope::AllUnits && !self.project() {
            return self.snap.manifest.clone();
        }

        let files = self
            .snap
            .manifest
            .files
            .iter()
            .filter(|f| {
                let path = f.new.as_ref().or(f.old.as_ref()).map(|s| &s.path);
                path.is_some_and(|p| {
                    self.plan
                        .scope
                        .units
                        .iter()
                        .any(|u| u.paths.contains(p) && self.unit_uses_model_packets(u.id))
                })
            })
            .cloned()
            .collect();
        DiffManifest {
            files,
            ..self.snap.manifest.clone()
        }
    }

    pub(super) fn project(&self) -> bool {
        self.snap.snapshot.is_project()
    }

    /// The model's `findings` and the deterministic ones, which stand beside them without a
    /// model: the security scan's and architecture review's. Computed, never written by a model.
    pub(super) fn with_static(&self, findings: &[Finding], now: Timestamp) -> Vec<Finding> {
        let mut out: Vec<_> = findings.to_vec();
        out.extend(self.deterministic.findings.iter().cloned());
        if self.security {
            out.extend(scan(
                &self.snap.manifest,
                self.snap,
                self.fixture_paths,
                self.language,
            ));
        }

        let changed = |path: &str| {
            self.snap
                .manifest
                .files
                .iter()
                .any(|f| f.new.as_ref().is_some_and(|s| s.path.as_str() == path))
        };
        out.extend(architecture::findings(
            &self.facts.architecture,
            self.rules,
            &changed,
            self.project(),
            self.language,
            now,
        ));
        // Without models, nothing else reads the linters in a project review.
        if self.project() {
            out.extend(lint_findings(
                &self.facts.lint,
                &self.snap.manifest,
                self.fixture_paths,
                self.language,
            ));
        }

        out.extend(db_schema::findings(
            &self.facts.db_schema,
            self.rules,
            self.waivers,
            &self.schema_config,
            self.language,
            now,
        ));
        out
    }
}
