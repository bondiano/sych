//! Integration tests for monorepo package-to-service mapping, bounded deployment/permission/
//! observability context retrieval, unrelated-service exclusion, secret hygiene, revision
//! identification, explicit missing context, and #246 pinned analyzer reuse.

mod fixtures;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use fixtures::{
    CONFIGMAP_CANARY, ENV_CUSTOM_CANARY, ENV_NAMED_SECRET_CANARY, SECRET_DOC_CANARY,
    SECRET_FILE_CANARY, SHARED_NETPOL_YAML, TFVARS_CANARY, TOKEN_NETPOL_AND_ROLE_YAML,
    install_stand_in_analyzers, make_repo, monorepo_base,
};
use sych_adapters::deploy_context;
use sych_adapters::lint;
use sych_adapters::semantic::Options;
use sych_adapters::tools::{PinnedTool, ToolError};
use sych_core::config::Tooling;
use sych_core::deploy_context::{DeployContextSettings, MappingSource, ServiceMapping};
use sych_core::kubernetes::{EvidenceStage, RenderedManifests};
use sych_core::{BackendStatus, CiFacts, CiFormat, SnapshotReader, Timestamp};

#[test]
fn renamed_metric_surfaces_unchanged_alert_and_isolates_unrelated_services_and_secrets() {
    let base_owned = monorepo_base();
    let base: Vec<(&str, &str)> = base_owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let head = [(
        "services/orders/src/metrics.rs",
        "pub fn record_processed() {\n    metrics::counter!(\"orders_completed_total\");\n}\n",
    )];
    let (_dir, snap) = make_repo(&base, &head);
    let facts = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &[],
        &[],
        &[],
        None,
    )
    .expect("deploy context collected");

    assert_eq!(facts.head_oid, snap.snapshot.head);
    assert_eq!(facts.diff_base_oid, snap.snapshot.diff_base);
    assert_eq!(facts.target_tip_oid, snap.snapshot.target_tip);
    let ev = facts
        .to_evidence(&snap.snapshot, Timestamp::now())
        .expect("evidence");
    assert_eq!(ev.binding.head_oid, Some(snap.snapshot.head.clone()));
    assert_eq!(
        ev.binding.target_tip_oid,
        Some(snap.snapshot.target_tip.clone())
    );

    let service_names: Vec<&str> = facts.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(service_names, ["orders"]);

    assert_eq!(facts.metric_changes.len(), 1);
    assert_eq!(facts.metric_changes[0].old_name, "orders_processed_total");
    assert_eq!(
        facts.metric_changes[0].new_name.as_deref(),
        Some("orders_completed_total")
    );
    assert_eq!(facts.alert_references.len(), 1);
    let alert = &facts.alert_references[0];
    assert_eq!(alert.alert_name.as_deref(), Some("OrdersProcessingStalled"));
    assert!(!alert.updated_in_change);
    assert_eq!(alert.revision_oid, snap.snapshot.head);
    let alert_span = snap
        .read_span(&alert.code_ref)
        .expect("readable alert span");
    assert!(
        alert_span.text.contains("orders_processed_total"),
        "{}",
        alert_span.text
    );
    assert!(
        !alert_span.text.contains("BillingChargeFailures")
            && !alert_span.text.contains("billing_charge_errors_total"),
        "shared alert file must not leak unrelated service rules: {}",
        alert_span.text
    );

    let svc = &facts.services[0];
    assert!(
        svc.permission_summaries
            .iter()
            .any(|p| p.kind == "Role" && p.name == "orders-reader"),
        "{:?}",
        svc.permission_summaries
    );
    assert!(
        svc.observability
            .iter()
            .any(|o| o.path.as_str() == "monitoring/servicemonitor.yaml"),
        "{:?}",
        svc.observability
    );

    let json = serde_json::to_string(&facts).expect("serialize facts");
    assert!(
        !json.contains("billing"),
        "unrelated service leaked: {json}"
    );
    for canary in [
        SECRET_DOC_CANARY,
        SECRET_FILE_CANARY,
        ENV_NAMED_SECRET_CANARY,
        ENV_CUSTOM_CANARY,
        TFVARS_CANARY,
        CONFIGMAP_CANARY,
    ] {
        assert!(!json.contains(canary), "secret leaked in facts: {canary}");
        for art in svc.all_artifacts() {
            if let Some(r) = &art.code_ref {
                let text = snap.read_span(r).expect("span readable").text;
                assert!(
                    !text.contains(canary),
                    "secret canary `{canary}` leaked in attached span {}: {text}",
                    art.path
                );
            }
        }
    }
    assert!(
        svc.manifests.iter().any(|m| !m.omitted_secrets.is_empty()),
        "omitted secrets must be recorded explicitly"
    );
}

#[test]
fn workspace_dependency_propagation_and_fanout_truncation_are_bounded_and_explicit() {
    let base = [
        (
            "crates/shared-money/Cargo.toml",
            "[package]\nname = \"shared-money\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        (
            "crates/shared-money/src/lib.rs",
            "pub fn cents() -> i64 { 1 }\n",
        ),
        (
            "services/alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nshared-money = { path = \"../../crates/shared-money\" }\n",
        ),
        ("services/alpha/src/main.rs", "fn main() {}\n"),
        (
            "services/beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nshared-money = { path = \"../../crates/shared-money\" }\n",
        ),
        ("services/beta/src/main.rs", "fn main() {}\n"),
        (
            "services/gamma/Cargo.toml",
            "[package]\nname = \"gamma\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nshared-money = { path = \"../../crates/shared-money\" }\n",
        ),
        ("services/gamma/src/main.rs", "fn main() {}\n"),
        (
            "deploy/alpha/deployment.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: alpha\nspec:\n  template:\n    spec:\n      containers:\n        - name: alpha\n          image: ghcr.io/acme/alpha:1\n",
        ),
        (
            "deploy/beta/deployment.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: beta\nspec:\n  template:\n    spec:\n      containers:\n        - name: beta\n          image: ghcr.io/acme/beta:1\n",
        ),
        (
            "deploy/gamma/deployment.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: gamma\nspec:\n  template:\n    spec:\n      containers:\n        - name: gamma\n          image: ghcr.io/acme/gamma:1\n",
        ),
    ];
    let head = [(
        "crates/shared-money/src/lib.rs",
        "pub fn cents() -> i64 { 2 }\n",
    )];
    let (_dir, snap) = make_repo(&base, &head);
    let settings = DeployContextSettings {
        max_services: 2,
        ..DeployContextSettings::default()
    };
    let facts =
        deploy_context::collect(&snap, &settings, &[], &[], &[], &[], None).expect("collected");
    let names: Vec<&str> = facts.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert!(
        facts
            .services
            .iter()
            .all(|s| s.mapping_source == MappingSource::WorkspaceDependency)
    );
    assert!(
        facts
            .limitations
            .iter()
            .any(|l| l.starts_with("SERVICE_FANOUT_TRUNCATED:") && l.contains("gamma")),
        "{:?}",
        facts.limitations
    );
}

#[test]
fn explicit_policy_mapping_and_missing_context_for_helm_templates_are_explicit() {
    let base = [
        (
            "packages/checkout-engine/src/index.ts",
            "export const v = 1;\n",
        ),
        (
            "charts/cart/templates/deployment.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {{ .Values.name }}\n",
        ),
        // Token-matching secret outside explicit `manifests` allowlist must NOT attach.
        (
            "deploy/cart-svc/secret.yaml",
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: unrelated-cart-secret\nstringData:\n  k: \"never\"\n",
        ),
    ];
    let head = [(
        "packages/checkout-engine/src/index.ts",
        "export const v = 2;\n",
    )];
    let (_dir, snap) = make_repo(&base, &head);
    let settings = DeployContextSettings {
        services: vec![ServiceMapping {
            name: "cart-svc".into(),
            packages: vec!["packages/checkout-engine/**".into()],
            manifests: vec!["charts/cart/**".into()],
            permissions: Vec::new(),
            observability: Vec::new(),
        }],
        ..DeployContextSettings::default()
    };
    let facts =
        deploy_context::collect(&snap, &settings, &[], &[], &[], &[], None).expect("collected");
    assert_eq!(facts.services.len(), 1);
    let svc = &facts.services[0];
    assert_eq!(svc.name, "cart-svc");
    assert_eq!(svc.mapping_source, MappingSource::ExplicitPolicy);
    assert!(
        svc.manifests
            .iter()
            .all(|m| m.path.as_str() != "deploy/cart-svc/secret.yaml"),
        "explicit manifests allowlist must exclude token-matching secrets outside globs: {:?}",
        svc.manifests
    );
    assert!(
        svc.missing_context
            .iter()
            .any(|m| m.starts_with("UNRENDERED_MANIFEST_TEMPLATES:")),
        "{:?}",
        svc.missing_context
    );
    assert!(
        svc.missing_context
            .iter()
            .any(|m| m.starts_with("MISSING_PERMISSION_DECLARATIONS:")),
        "{:?}",
        svc.missing_context
    );
    assert!(
        svc.missing_context
            .iter()
            .any(|m| m.starts_with("MISSING_OBSERVABILITY_CONTRACTS:")),
        "{:?}",
        svc.missing_context
    );
}

#[test]
fn reuses_pinned_246_analyzers_without_duplicating_already_linted_files() {
    let base_owned = monorepo_base();
    let base: Vec<(&str, &str)> = base_owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let head = [
        (
            "services/orders/src/metrics.rs",
            "pub fn record_processed() {\n    metrics::counter!(\"orders_completed_total\");\n}\n",
        ),
        (
            "services/orders/Dockerfile",
            "FROM rust:1.94-slim\nWORKDIR /app\nCOPY services/orders .\nEXPOSE 8081\nCMD [\"/app/orders\"]\n",
        ),
    ];
    let (_dir, snap) = make_repo(&base, &head);
    let (tools_dir, schema_list, count_file) = install_stand_in_analyzers();

    let resolve = |tool: &'static PinnedTool, _target: &str| {
        if tool.name == "kubernetes-schemas" {
            Ok(schema_list.clone())
        } else {
            Ok(tools_dir.path().join(&tool.name))
        }
    };
    let tooling = Tooling::default();
    let options = Options {
        resolve: &resolve,
        cache: None,
        tooling: &tooling,
        state_dir: tools_dir.path(),
    };

    let existing_lint = lint::collect(&snap, &options);
    assert!(
        existing_lint.iter().any(|l| l.producer.name == "hadolint"),
        "changed Dockerfile should already be linted"
    );

    let facts = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &existing_lint,
        &[],
        &[],
        Some(&options),
    )
    .expect("collected");

    let hadolint_runs = fs::read_to_string(&count_file)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(hadolint_runs, 1, "changed Dockerfile must not be re-linted");
    let hado = facts
        .analyzers
        .iter()
        .find(|a| a.tool == "hadolint")
        .expect("hadolint reused");
    assert!(hado.evidence_id.is_some());

    let kc = facts
        .analyzers
        .iter()
        .find(|a| a.tool == "kubeconform")
        .expect("kubeconform ran");
    assert_eq!(kc.status, BackendStatus::Ready);
    assert_eq!(kc.validated_resources, 1);
    assert!(
        kc.limitations
            .iter()
            .any(|l| l.contains("ServiceMonitor") && l.contains("not validated")),
        "{:?}",
        kc.limitations
    );

    let sc = facts
        .analyzers
        .iter()
        .find(|a| a.tool == "shellcheck")
        .expect("shellcheck ran");
    assert_eq!(sc.status, BackendStatus::Ready);
}

#[test]
fn network_policy_filters_foreign_namespace_and_dash_env_hides_literal_secret() {
    let canary = "dash-env-secret-canary-12345";
    let deploy_yaml = format!(
        "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
  namespace: prod
  labels:
    app: orders
spec:
  template:
    metadata:
      labels:
        app: orders
    spec:
      containers:
        - env:
            - name: API_TOKEN
              value: \"{canary}\"
          name: orders
          image: user:secretpass@registry.internal/acme/orders:1.0
"
    );
    let base = [
        (
            "services/orders/Cargo.toml",
            "[package]\nname = \"orders\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        ("services/orders/src/lib.rs", "pub fn run() -> u32 { 1 }\n"),
        ("deploy/orders/deployment.yaml", deploy_yaml.as_str()),
        ("deploy/orders/netpol.yaml", TOKEN_NETPOL_AND_ROLE_YAML),
        ("deploy/shared/netpol.yaml", SHARED_NETPOL_YAML),
    ];
    let head = [("services/orders/src/lib.rs", "pub fn run() -> u32 { 2 }\n")];
    let (_dir, snap) = make_repo(&base, &head);
    let facts = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &[],
        &[],
        &[],
        None,
    )
    .expect("collected");
    let svc = &facts.services[0];
    let mut netpol_names: Vec<&str> = svc
        .permission_summaries
        .iter()
        .filter(|p| p.kind == "NetworkPolicy")
        .map(|p| p.name.as_str())
        .collect();
    netpol_names.sort_unstable();
    assert_eq!(netpol_names, ["orders-egress-netpol", "prod-orders-netpol"]);
    assert!(
        svc.permission_summaries
            .iter()
            .all(|p| p.name != "orders-staging-role"),
        "foreign-namespace Role must not attach: {:?}",
        svc.permission_summaries
    );
    assert_eq!(
        svc.deployment_summaries[0].images,
        ["registry.internal/acme/orders:1.0"]
    );
    let json = serde_json::to_string(&facts).expect("json");
    assert!(!json.contains("secretpass"), "{json}");
    assert!(!json.contains(canary), "{json}");
    for art in svc.all_artifacts() {
        if let Some(r) = &art.code_ref {
            let text = snap.read_span(r).expect("span").text;
            assert!(!text.contains(canary), "secret leaked in span: {text}");
        }
    }
}

#[test]
fn attached_analyzers_preserve_error_contract_on_unsupported_tool_and_unparsable_output() {
    let base_owned = monorepo_base();
    let base: Vec<(&str, &str)> = base_owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let head = [(
        "services/orders/src/metrics.rs",
        "pub fn record_processed() {\n    metrics::counter!(\"orders_completed_total\");\n}\n",
    )];
    let (_dir, snap) = make_repo(&base, &head);

    let tools_dir = tempfile::tempdir().expect("tools");
    let bad_bin = tools_dir.path().join("hadolint");
    fs::write(&bad_bin, "#!/bin/sh\necho 'not-json'\nexit 0\n").expect("write");
    fs::set_permissions(&bad_bin, fs::Permissions::from_mode(0o755)).expect("chmod");

    let resolve = |tool: &'static PinnedTool, _target: &str| {
        if tool.name == "hadolint" {
            Ok(bad_bin.clone())
        } else {
            Err(ToolError::Unsupported(format!(
                "{} not available on test-target",
                tool.name
            )))
        }
    };
    let tooling = Tooling::default();
    let options = Options {
        resolve: &resolve,
        cache: None,
        tooling: &tooling,
        state_dir: tools_dir.path(),
    };
    let facts = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &[],
        &[],
        &[],
        Some(&options),
    )
    .expect("collected");

    let hado = facts
        .analyzers
        .iter()
        .find(|a| a.tool == "hadolint")
        .expect("hadolint present");
    assert_eq!(hado.status, BackendStatus::Failed);
    assert!(
        hado.limitations
            .iter()
            .any(|l| l.contains("output not readable")),
        "{:?}",
        hado.limitations
    );

    let sc = facts
        .analyzers
        .iter()
        .find(|a| a.tool == "shellcheck")
        .expect("shellcheck present");
    assert_eq!(sc.status, BackendStatus::Unsupported);
    assert!(
        sc.limitations.iter().any(|l| l.contains("shellcheck")),
        "{:?}",
        sc.limitations
    );
}

#[test]
fn imported_ci_infra_is_retained_when_no_service_maps() {
    let base = [("README.md", "docs\n")];
    let head = [("README.md", "updated docs\n")];
    let (_dir, snap) = make_repo(&base, &head);
    let mut report = CiFacts::new(
        snap.snapshot.id.clone(),
        CiFormat::KubernetesRendered,
        "k8s-render".into(),
    );
    report.kubernetes = Some(RenderedManifests {
        stage: EvidenceStage::Rendered,
        objects: Vec::new(),
        unsupported_kinds: (1..=12).map(|i| format!("CustomKind{i}")).collect(),
    });
    let facts = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &[],
        &[report],
        &[],
        None,
    )
    .expect("imported CI infra kept even when no service maps");
    assert_eq!(facts.imported_infra.len(), 1);
    let summary = &facts.imported_infra[0];
    assert!(summary.contains("k8s-render"), "{summary}");
    assert!(summary.contains("0 object(s)"), "{summary}");
    assert!(summary.contains("(+2 more)"), "{summary}");
    assert!(!summary.contains("CustomKind11"), "{summary}");
}
