//! Edge-case integration tests for namespace filtering, analyzer error contracts, imported CI
//! infrastructure retention, and multi-secret YAML omission accounting.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use sych_adapters::deploy_context;
use sych_adapters::semantic::Options;
use sych_adapters::tools::{PinnedTool, ToolError};
use sych_core::config::Tooling;
use sych_core::deploy_context::DeployContextSettings;
use sych_core::kubernetes::{EvidenceStage, RenderedManifests};
use sych_core::{BackendStatus, CiFacts, CiFormat, SnapshotReader};

use crate::fixtures::{
    COLOCATED_RBAC_BINDINGS_YAML, MULTI_SECRET_YAML, SHARED_NETPOL_YAML,
    TOKEN_NETPOL_AND_ROLE_YAML, make_repo, monorepo_base,
};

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
        (
            "services/orders/k8s/rbac.yaml",
            COLOCATED_RBAC_BINDINGS_YAML,
        ),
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
            .all(|p| p.name != "orders-staging-role" && p.name != "orders-staging-binding"),
        "foreign-namespace Role/RoleBinding must not attach: {:?}",
        svc.permission_summaries
    );
    let prod_binding = svc
        .permission_summaries
        .iter()
        .find(|p| p.name == "orders-prod-binding")
        .expect("matching-namespace RoleBinding attached");
    assert_eq!(
        prod_binding.subject.as_deref(),
        Some("ServiceAccount/prod/orders-sa")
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

#[test]
fn multiple_secret_documents_in_one_file_each_emit_omitted_notice_or_overflow() {
    let base = [
        (
            "services/orders/Cargo.toml",
            "[package]\nname = \"orders\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        ("services/orders/src/lib.rs", "pub fn run() -> u32 { 1 }\n"),
        (
            "deploy/orders/deployment.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: orders\n  namespace: prod\n",
        ),
        ("deploy/orders/bundle.yaml", MULTI_SECRET_YAML),
    ];
    let head = [("services/orders/src/lib.rs", "pub fn run() -> u32 { 2 }\n")];
    let (_dir, snap) = make_repo(&base, &head);

    let full = deploy_context::collect(
        &snap,
        &DeployContextSettings::default(),
        &[],
        &[],
        &[],
        &[],
        None,
    )
    .expect("collected");
    let notices: Vec<&str> = full.services[0]
        .manifests
        .iter()
        .flat_map(|m| m.omitted_secrets.iter().map(String::as_str))
        .collect();
    assert!(
        notices.iter().any(|n| n.contains("orders-api-key")),
        "{notices:?}"
    );
    assert!(
        notices.iter().any(|n| n.contains("orders-tls-cert")),
        "{notices:?}"
    );
    let json = serde_json::to_string(&full).expect("json");
    assert!(!json.contains("multi-secret-canary-one"));
    assert!(!json.contains("multi-secret-canary-two"));

    let capped_settings = DeployContextSettings {
        max_spans_per_category: 2,
        ..DeployContextSettings::default()
    };
    let capped =
        deploy_context::collect(&snap, &capped_settings, &[], &[], &[], &[], None).expect("capped");
    assert!(
        capped.services[0]
            .missing_context
            .iter()
            .any(|m| m.contains("TRUNCATED: 1 additional omitted-secret notice(s)")),
        "{:?}",
        capped.services[0].missing_context
    );
}
