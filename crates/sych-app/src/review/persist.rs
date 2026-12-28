//! Durable artifact writes and project-review synthesis/history attachment for a [`Session`].

use serde::Serialize;

use sych_core::suggest::RuleVersions;
use sych_core::{
    ExternalInputManifest, ProjectScope, ReviewResult, SchemaVersion, Sha256Digest, Timestamp,
};
use sych_storage::{ArtifactKind, RunHandle, Storage, StorageError};

use super::outcome::ModelAnalysis;
use super::project;
use super::project_history::{self, ComparedProjectRun};
use super::session::{OutputBundle, Session};
use super::usage::usage;

impl Session<'_> {
    /// Runs bounded advisory synthesis (when models and findings exist) and attaches project
    /// review history before storing `result`.
    pub(super) async fn finish_project_result(
        &self,
        storage: &Storage,
        run: &RunHandle,
        scope: &ProjectScope,
        result: &mut ReviewResult,
        analysis: Option<&mut ModelAnalysis>,
        compared: Option<&ComparedProjectRun>,
    ) {
        if let (Some(model), Some(meta)) = (self.model, result.project_review.as_ref())
            && !result.findings.is_empty()
        {
            let syn = project::synthesize(
                storage,
                run,
                model,
                self.budgets,
                self.parent.run(),
                result,
                &self.facts,
                meta,
                analysis.as_ref().and_then(|a| a.deadline),
            )
            .await;
            if let Some(meta) = result.project_review.as_mut() {
                meta.synthesis = syn.synthesis;
            }

            if let Some(analysis) = analysis {
                let record = &mut analysis.outcome.record;
                record.passes.push(syn.pass);
                record.attempts.extend(syn.attempts);
                record.hops.extend(syn.hops);
                result.usage_summary = usage(record);
            }
        }

        result.project_history = Some(project_history::build_history(
            scope,
            result,
            self.fixture_paths,
            &self.facts,
            compared,
        ));
    }

    /// Snapshot, diff, policy and external inputs, the same for model and fake runs.
    pub(super) async fn store_inputs(
        &self,
        storage: &Storage,
        run: &RunHandle,
        external: &ExternalInputManifest,
    ) -> anyhow::Result<()> {
        let now = self.now;
        let snap = self.snap;
        put(
            storage,
            run,
            "source_snapshot",
            ArtifactKind::SourceSnapshot,
            &snap.snapshot,
            now,
        )
        .await?;
        put(
            storage,
            run,
            "diff_manifest",
            ArtifactKind::DiffManifest,
            &snap.manifest,
            now,
        )
        .await?;
        put(
            storage,
            run,
            "policy_snapshot",
            ArtifactKind::PolicySnapshot,
            self.policy,
            now,
        )
        .await?;
        let review = self.policy_review;
        put(
            storage,
            run,
            "policy_review",
            ArtifactKind::PolicySnapshot,
            review,
            now,
        )
        .await?;
        let versions = RuleVersions {
            schema_version: SchemaVersion,
            rules: (self.rules.iter())
                .map(|r| (r.id.clone(), r.version))
                .collect(),
        };
        let kind = ArtifactKind::PolicySnapshot;
        put(storage, run, "rule_versions", kind, &versions, now).await?;
        let kind = ArtifactKind::ExternalInputManifest;
        put(storage, run, "external_input_manifest", kind, external, now).await?;
        Ok(())
    }

    /// Persists run outputs (evidence, facts, analysis, packets, manifest, result) and marks
    /// the run `COMPLETED`.
    pub(super) async fn store_outputs(
        &self,
        storage: &Storage,
        run: &RunHandle,
        out: &OutputBundle<'_>,
    ) -> anyhow::Result<()> {
        let now = self.now;
        for ev in out.evidence {
            let role = format!("evidence/{}", ev.id);
            put(storage, run, &role, ArtifactKind::Evidence, ev, now).await?;
        }
        for art in out.browser_artifacts {
            storage
                .put_raw_artifact(
                    run,
                    &art.storage_role,
                    ArtifactKind::BrowserArtifact,
                    &art.bytes,
                    now,
                )
                .await?;
        }
        put(storage, run, "facts", ArtifactKind::Facts, out.facts, now).await?;
        if let Some(record) = out.record {
            put(
                storage,
                run,
                "analysis",
                ArtifactKind::Analysis,
                record,
                now,
            )
            .await?;
        }

        put(
            storage,
            run,
            "context_packets",
            ArtifactKind::ContextPackets,
            out.document,
            now,
        )
        .await?;
        put(
            storage,
            run,
            "evidence_manifest",
            ArtifactKind::EvidenceManifest,
            out.evidence_manifest,
            now,
        )
        .await?;
        let digest = put(
            storage,
            run,
            "review_result",
            ArtifactKind::ReviewResult,
            out.result,
            now,
        )
        .await?;
        storage
            .complete_run(run, out.result, &digest, Timestamp::now())
            .await?;
        Ok(())
    }
}

pub(super) async fn put<T: Serialize>(
    storage: &Storage,
    run: &RunHandle,
    role: &str,
    kind: ArtifactKind,
    value: &T,
    now: Timestamp,
) -> Result<Sha256Digest, StorageError> {
    storage.put_artifact(run, role, kind, value, now).await
}
