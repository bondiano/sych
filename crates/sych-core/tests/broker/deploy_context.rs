//! `ContextBroker` scenarios for deployment, permission and observability context:
//! unchanged alert references refute, service manifests/permissions support and yield to required
//! spans, and informational missing-context gaps stay visible without fabricating coverage loss.

use sych_core::deploy_context::{
    AlertReference, ArtifactRevision, AttachedArtifact, ContextCategory, DeployContextFacts,
    MappingSource, MetricChange, ServiceContext,
};

use super::*;

const METRICS_BASE: &str =
    "pub fn record_order() {\n    metrics::counter!(\"orders_processed_total\");\n}\n";
const METRICS_HEAD: &str =
    "pub fn record_order() {\n    metrics::counter!(\"orders_completed_total\");\n}\n";
const ALERTS: &str = "\
groups:
  - name: alerts
    rules:
      - alert: OrdersProcessingStalled
        expr: increase(orders_processed_total[15m]) == 0
        for: 10m
      - alert: BillingChargeErrors
        expr: increase(billing_charge_errors_total[15m]) > 5
";
const DEPLOY: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
spec:
  template:
    spec:
      serviceAccountName: orders-sa
";

struct ObsReader;

impl ObsReader {
    fn text(side: SourceSide, p: &str) -> Option<&'static str> {
        match (side, p) {
            (SourceSide::DiffBase, "services/orders/src/metrics.rs") => Some(METRICS_BASE),
            (SourceSide::Head, "services/orders/src/metrics.rs") => Some(METRICS_HEAD),
            (SourceSide::Head, "monitoring/alerts.yaml") => Some(ALERTS),
            (SourceSide::Head, "deploy/orders/deployment.yaml") => Some(DEPLOY),
            _ => None,
        }
    }
}

impl SnapshotReader for ObsReader {
    fn read_span(&self, reference: &CodeRef) -> Result<SourceSpan, ReadError> {
        let text = Self::text(reference.side, reference.path.as_str()).ok_or_else(|| {
            ReadError::NotInSnapshot {
                path: reference.path.to_string(),
                oid: reference.blob_oid.to_string(),
                side: reference.side,
            }
        })?;
        let slice = line_range(text, reference.start_line, reference.end_line).ok_or(
            ReadError::LineRange {
                start: reference.start_line,
                end: reference.end_line,
                line_count: 10,
            },
        )?;
        Ok(SourceSpan {
            reference: reference.clone(),
            text: slice.to_owned(),
        })
    }

    fn code_ref(
        &self,
        side: SourceSide,
        path: &RepoPath,
        start_line: u32,
        end_line: u32,
    ) -> Result<CodeRef, ReadError> {
        let text = Self::text(side, path.as_str()).ok_or_else(|| ReadError::NotInSnapshot {
            path: path.to_string(),
            oid: String::new(),
            side,
        })?;
        let slice = line_range(text, start_line, end_line).ok_or(ReadError::LineRange {
            start: start_line,
            end: end_line,
            line_count: 10,
        })?;
        Ok(CodeRef {
            snapshot_id: snapshot(),
            side,
            path: path.clone(),
            blob_oid: oid('b'),
            start_line,
            end_line,
            content_sha256: sha256(slice.as_bytes()),
        })
    }

    fn search(
        &self,
        _: SourceSide,
        _: &str,
        _: &[RepoPath],
        _: usize,
    ) -> Result<Vec<CodeRef>, ReadError> {
        Ok(Vec::new())
    }

    fn diff(&self, _: &SourceSnapshotId) -> Result<DiffManifest, ReadError> {
        Ok(obs_manifest())
    }
}

fn obs_manifest() -> DiffManifest {
    DiffManifest {
        schema_version: SchemaVersion,
        method: "fixture".into(),
        diff_base: oid('1'),
        head: oid('2'),
        files: vec![FileChange {
            status: ChangeStatus::Modified,
            old: Some(FileSide {
                path: path("services/orders/src/metrics.rs"),
                mode: "100644".into(),
                oid: oid('3'),
                content: ContentKind::Text,
                line_count: Some(3),
            }),
            new: Some(FileSide {
                path: path("services/orders/src/metrics.rs"),
                mode: "100644".into(),
                oid: oid('4'),
                content: ContentKind::Text,
                line_count: Some(3),
            }),
            similarity: None,
            generated: false,
            generated_claim: false,
            hunks: vec![Hunk {
                old_start: 2,
                old_lines: 1,
                new_start: 2,
                new_lines: 1,
            }],
            limitations: Vec::new(),
        }],
        omissions: Vec::new(),
    }
}

fn sample_facts(updated_in_change: bool) -> DeployContextFacts {
    let reader = ObsReader;
    let alert_ref = reader
        .code_ref(SourceSide::Head, &path("monitoring/alerts.yaml"), 4, 6)
        .expect("alert ref");
    let deploy_ref = reader
        .code_ref(
            SourceSide::Head,
            &path("deploy/orders/deployment.yaml"),
            1,
            8,
        )
        .expect("deploy ref");
    DeployContextFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snapshot(),
        head_oid: oid('2'),
        diff_base_oid: oid('1'),
        target_tip_oid: oid('0'),
        services: vec![ServiceContext {
            name: "orders".into(),
            mapping_source: MappingSource::DirectoryConvention,
            matched_changed_paths: vec![path("services/orders/src/metrics.rs")],
            manifests: vec![AttachedArtifact {
                category: ContextCategory::DeploymentManifest,
                path: path("deploy/orders/deployment.yaml"),
                revision: ArtifactRevision {
                    side: SourceSide::Head,
                    commit_oid: oid('2'),
                    blob_oid: Some(oid('b')),
                },
                code_ref: Some(deploy_ref),
                summary: "Deployment `orders`".into(),
                omitted_secrets: Vec::new(),
            }],
            permissions: Vec::new(),
            observability: Vec::new(),
            deployment_summaries: Vec::new(),
            permission_summaries: Vec::new(),
            missing_context: vec![
                "MISSING_PERMISSION_DECLARATIONS: no RBAC matched service `orders`".into(),
            ],
        }],
        metric_changes: vec![MetricChange {
            old_name: "orders_processed_total".into(),
            new_name: Some("orders_completed_total".into()),
            source_path: path("services/orders/src/metrics.rs"),
            base_ref: None,
            head_ref: None,
        }],
        alert_references: vec![AlertReference {
            metric_name: "orders_processed_total".into(),
            renamed_to: Some("orders_completed_total".into()),
            alert_name: Some("OrdersProcessingStalled".into()),
            source_path: path("services/orders/src/metrics.rs"),
            path: path("monitoring/alerts.yaml"),
            code_ref: alert_ref,
            revision_oid: oid('2'),
            updated_in_change,
            format: "prometheus alert".into(),
        }],
        analyzers: Vec::new(),
        imported_infra: Vec::new(),
        unmapped_packages: Vec::new(),
        limitations: vec!["REPOSITORY_SNAPSHOT_ONLY: live cluster not observed".into()],
    }
}

#[test]
fn unchanged_alert_refutes_while_manifest_supports_and_missing_context_stays_informational() {
    let manifest = obs_manifest();
    let policy = RepositoryPolicy::parse(&PolicyFiles::default(), &ServerConfig::engine_default())
        .expect("policy");
    let plan = plan(&snapshot(), &manifest, &policy, &RunFacts::default());
    let dc = sample_facts(false);
    let policy_id = PolicySnapshotId(sha256(b"policy"));
    let packets = build_packets(
        &BrokerInput {
            run_id: RunId(uuid::Uuid::from_u128(9)),
            snapshot_id: &snapshot(),
            policy_snapshot_id: &policy_id,
            access_scope: "local:fixture",
            plan: &plan,
            manifest: &manifest,
            facts: &[],
            syntax: &[],
            ci: &[],
            head_compiled: false,
            ledger: &EffectLedger::default(),
            lint: &[],
            architecture: &[],
            db_schema: &[],
            error_contracts: None,
            deploy_context: Some(&dc),
            invariants: None,
            limits: limits(),
            seed_mode: SeedMode::DiffHunks,
        },
        &ObsReader,
    );
    let p = &packets[0];
    let alert_frag = p
        .fragments
        .iter()
        .find(|f| f.code_ref.path == path("monitoring/alerts.yaml"))
        .expect("alert fragment included");
    assert_eq!(alert_frag.priority, Priority::Refuting);
    assert_eq!(
        (alert_frag.code_ref.start_line, alert_frag.code_ref.end_line),
        (4, 6)
    );
    assert!(
        alert_frag
            .reason_selected
            .iter()
            .any(|r| r.contains("OrdersProcessingStalled") && r.contains("orders_processed_total")),
        "{:?}",
        alert_frag.reason_selected
    );
    assert!(alert_frag.evidence_ids.contains(&dc.evidence_id()));

    let deploy_frag = p
        .fragments
        .iter()
        .find(|f| f.code_ref.path == path("deploy/orders/deployment.yaml"))
        .expect("deployment fragment included");
    assert_eq!(deploy_frag.priority, Priority::Supporting);

    assert!(
        p.gaps
            .iter()
            .any(|g| g.starts_with("MISSING_PERMISSION_DECLARATIONS:")),
        "{:?}",
        p.gaps
    );
    assert!(
        context_gaps(&packets).is_empty(),
        "informational missing-context gaps must not degrade run coverage: {:?}",
        context_gaps(&packets)
    );

    // When the alert WAS updated in the change, it drops to Supporting priority.
    let updated = sample_facts(true);
    let updated_packets = build_packets(
        &BrokerInput {
            run_id: RunId(uuid::Uuid::from_u128(10)),
            snapshot_id: &snapshot(),
            policy_snapshot_id: &policy_id,
            access_scope: "local:fixture",
            plan: &plan,
            manifest: &manifest,
            facts: &[],
            syntax: &[],
            ci: &[],
            head_compiled: false,
            ledger: &EffectLedger::default(),
            lint: &[],
            architecture: &[],
            db_schema: &[],
            error_contracts: None,
            deploy_context: Some(&updated),
            invariants: None,
            limits: limits(),
            seed_mode: SeedMode::DiffHunks,
        },
        &ObsReader,
    );
    let updated_frag = updated_packets[0]
        .fragments
        .iter()
        .find(|f| f.code_ref.path == path("monitoring/alerts.yaml"))
        .expect("updated alert fragment");
    assert_eq!(updated_frag.priority, Priority::Supporting);
}
