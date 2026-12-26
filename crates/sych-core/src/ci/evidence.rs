//! Binding, trust classification, and external `Evidence` projection for [`CiFacts`].

use super::{CiBindingKind, CiFacts, CiFormat, CiManifest, CiOrigin, CiProvider, STALE, UNBOUND};
use crate::{
    BindingKind, Completeness, Evidence, EvidenceBinding, EvidenceId, EvidenceKind, GitObjectId,
    Producer, SchemaVersion, SourceSide, SourceSnapshot, Timestamp, TrustClass, Validity,
    canonical_sha256, derived_uuid,
};

impl CiFacts {
    pub fn evidence_id(&self) -> EvidenceId {
        let hash = canonical_sha256(self)
            .map(|d| d.hex().to_owned())
            .unwrap_or_default();
        EvidenceId(derived_uuid(&[
            "ci",
            &self.source_snapshot_id.0.to_string(),
            &hash,
        ]))
    }

    /// Validated link to the original job from `origin` or `manifest`, if available.
    #[must_use]
    pub fn job_url(&self) -> Option<String> {
        self.origin
            .as_ref()
            .and_then(CiOrigin::safe_job_url)
            .or_else(|| self.manifest.as_ref().and_then(CiManifest::safe_job_url))
    }

    /// Bound to the reviewed head only when the manifest says the head was tested, or an
    /// authenticated origin proved a source-head checkout or a merge-result checkout whose
    /// target parent matches the reviewed target tip. Observations recorded for `DiffBase` can
    /// never satisfy a head-bound check.
    pub fn bound_to(&self, snapshot: &SourceSnapshot) -> bool {
        if self.side == Some(SourceSide::DiffBase) {
            return false;
        }

        if let Some(origin) = &self.origin {
            let head_ok = origin.binding != CiBindingKind::Unverified
                && snapshot.head.hex() == origin.source_head_sha;
            let target_ok = match origin.binding {
                CiBindingKind::MergeResult => {
                    origin.target_tip_sha.as_deref() == Some(snapshot.target_tip.hex())
                }
                CiBindingKind::SourceHead => true,
                CiBindingKind::Unverified => false,
            };
            return head_ok && target_ok;
        }

        self.manifest.as_ref().is_some_and(|m| {
            let head_ok = m
                .tested(&snapshot.head)
                .is_some_and(|oid| oid == snapshot.head);
            let target_ok = m.target_tip_oid.as_deref().is_none_or(|_| {
                m.target_tip(&snapshot.target_tip) == Some(snapshot.target_tip.clone())
            });
            head_ok && target_ok
        })
    }

    /// Whether any mismatch or non-evidence limitation disqualifies this report from being valid
    /// evidence for the reviewed snapshot.
    #[must_use]
    pub fn has_mismatch_limitation(&self) -> bool {
        self.limitations.iter().any(|l| {
            l.starts_with("CI_ENV_MISMATCH")
                || l.starts_with("CI_CONFIG_MISMATCH")
                || l.starts_with("CI_STALE_MERGE_RESULT")
                || l.starts_with("CI_INFRA_FAILURE")
                || l.starts_with("CI_ALLOW_FAILURE_UNVERIFIED")
        })
    }

    /// Import marks a report that tested another commit, whose commit is unknown, or whose
    /// environment/command/config did not match expectations with a limitation; the planner has
    /// only these facts, not the snapshot.
    pub fn head_bound(&self) -> bool {
        self.side != Some(SourceSide::DiffBase)
            && !self.has_mismatch_limitation()
            && !self
                .limitations
                .iter()
                .any(|l| l.starts_with(STALE) || l.starts_with(UNBOUND))
    }

    /// The build of the reviewed head itself succeeded, per a report bound to that head.
    pub fn compiled(&self, snapshot: &SourceSnapshot) -> bool {
        self.build_success == Some(true)
            && self.bound_to(snapshot)
            && !self.has_mismatch_limitation()
    }

    /// Who stands behind the report: Sych's own check, an authenticated CI job or the author.
    fn trust(&self, limitations: &mut Vec<String>) -> TrustClass {
        if let Some(runner) = &self.runner {
            if self.side == Some(SourceSide::DiffBase) {
                limitations.push(format!(
                    "DIFF_BASE_OBSERVATION {runner}: run by Sych in an isolated container on \
                     diff_base; cannot satisfy a head-bound check"
                ));
            } else {
                limitations.push(format!(
                    "TARGETED_CHECK {runner}: run by Sych in an isolated container on the pinned head"
                ));
            }

            TrustClass::DerivedLocal
        } else if let Some(origin) = &self.origin {
            // Provenance, not oracle independence.
            limitations.push(format!(
                "AUTHENTICATED_CI {}: origin is established, the test oracle is not independent",
                origin.workflow
            ));
            if let Some(reused) = origin.reused_from {
                limitations.push(format!(
                    "CI_REUSED_FROM {reused}: matched revision, environment and config identity"
                ));
            }

            if let Some(url) = origin.safe_job_url() {
                limitations.push(format!("job_url: {url}"));
            }

            TrustClass::AuthenticatedCi
        } else {
            limitations.push("imported locally: origin is not authenticated".into());
            if let Some(url) = self.manifest.as_ref().and_then(CiManifest::safe_job_url) {
                limitations.push(format!("job_url: {url}"));
            }

            TrustClass::AuthorClaim
        }
    }

    const fn evidence_kind(&self) -> EvidenceKind {
        match self.format {
            CiFormat::CargoJson
            | CiFormat::Sarif
            | CiFormat::GitlabCodeQuality
            | CiFormat::GoVetJson
            | CiFormat::DbModelManifest => EvidenceKind::Static,
            CiFormat::Junit
            | CiFormat::SychManifest
            | CiFormat::Lcov
            | CiFormat::Cobertura
            | CiFormat::GoTestJson
            | CiFormat::GoCover
            | CiFormat::RuntimeObservation => EvidenceKind::Test,
            CiFormat::TerraformPlan | CiFormat::KubernetesRendered | CiFormat::DbSchemaSnapshot => {
                EvidenceKind::Infrastructure
            }
        }
    }

    const fn producer_name(&self) -> &'static str {
        match self.format {
            CiFormat::CargoJson => "cargo",
            CiFormat::Junit => "junit",
            CiFormat::Sarif => "sarif",
            CiFormat::GitlabCodeQuality => "gitlab_code_quality",
            CiFormat::Lcov => "lcov",
            CiFormat::Cobertura => "cobertura",
            CiFormat::SychManifest => "sych_manifest",
            CiFormat::GoTestJson => "go_test_json",
            CiFormat::GoCover => "go_cover",
            CiFormat::GoVetJson => "go_vet_json",
            CiFormat::TerraformPlan => "terraform_plan",
            CiFormat::KubernetesRendered => "kubernetes_rendered",
            CiFormat::DbSchemaSnapshot => "db_schema_snapshot",
            CiFormat::DbModelManifest => "db_model_manifest",
            CiFormat::RuntimeObservation => "runtime_observation",
        }
    }

    /// External input evidence: `Ci` binding, author claim until a trusted CI transport
    /// authenticates the job.
    pub fn to_evidence(
        &self,
        snapshot: &SourceSnapshot,
        observed_at: Timestamp,
    ) -> Result<Evidence, serde_json::Error> {
        let mut limitations = self.limitations.clone();
        let trust_class = self.trust(&mut limitations);
        if !self.coverage.is_empty() {
            limitations.push("coverage shows execution, not correct assertions".into());
        }

        let validity = if self.bound_to(snapshot) && !self.has_mismatch_limitation() {
            Validity::Valid
        } else {
            Validity::Stale
        };
        let config_hash = self
            .origin
            .as_ref()
            .and_then(|o| o.config_sha256.clone())
            .or_else(|| {
                self.manifest
                    .as_ref()
                    .and_then(CiManifest::parsed_config_sha256)
            });
        Ok(Evidence {
            schema_version: SchemaVersion,
            id: self.evidence_id(),
            kind: self.evidence_kind(),
            source_snapshot_id: self.source_snapshot_id.clone(),
            producer: Producer {
                name: self.producer_name().into(),
                version: self
                    .manifest
                    .as_ref()
                    .map_or_else(|| "unknown".into(), |m| m.toolchain.clone()),
                config_hash,
            },
            binding: EvidenceBinding {
                kind: if self.runner.is_some() {
                    BindingKind::Environment
                } else {
                    BindingKind::Ci
                },
                head_oid: Some(snapshot.head.clone()),
                target_tip_oid: Some(snapshot.target_tip.clone()),
                tested_oid: match &self.origin {
                    Some(o) => o
                        .tested_sha
                        .as_deref()
                        .and_then(|t| GitObjectId::new(snapshot.head.algorithm(), t).ok()),
                    None => self
                        .manifest
                        .as_ref()
                        .and_then(|m| m.tested(&snapshot.head)),
                },
                environment_id: match &self.origin {
                    Some(o) => Some(match o.effective_provider() {
                        CiProvider::Github => format!(
                            "{}:{}/actions/runs/{}/attempts/{}/jobs/{}",
                            o.provider_instance, o.repository, o.run_id, o.run_attempt, o.job_id
                        ),
                        CiProvider::Gitlab => format!(
                            "{}:{}/-/pipelines/{}/jobs/{}",
                            o.provider_instance, o.repository, o.run_id, o.job_id
                        ),
                        CiProvider::Local => format!("local:{}/{}", o.repository, o.job_name),
                    }),
                    None => self.manifest.as_ref().map(|m| m.job.clone()),
                },
            },
            validity,
            completeness: Completeness::Partial,
            trust_class,
            artifact_sha256: canonical_sha256(self)?,
            code_refs: self
                .diagnostics
                .iter()
                .filter_map(|d| d.code_ref.clone())
                .collect(),
            limitations,
            observed_at,
        })
    }
}
