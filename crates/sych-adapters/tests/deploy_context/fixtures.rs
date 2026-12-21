//! Monorepo fixtures and stand-in #246 analyzer binaries for `deploy_context` integration tests.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use tempfile::TempDir;

pub(super) const SECRET_DOC_CANARY: &str = "k8s-secret-doc-canary-9911";
pub(super) const SECRET_FILE_CANARY: &str = "secret-yaml-file-canary-8822";
pub(super) const ENV_NAMED_SECRET_CANARY: &str = "env-db-password-canary-7733";
pub(super) const ENV_CUSTOM_CANARY: &str = "env-unusual-custom-canary-6644";
pub(super) const TFVARS_CANARY: &str = "tfvars-secret-canary-5555";
pub(super) const CONFIGMAP_CANARY: &str = "configmap-raw-value-canary-4466";

const ORDERS_RBAC_YAML: &str = "\
apiVersion: v1
kind: ServiceAccount
metadata:
  name: orders-sa
  namespace: prod
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: orders-reader
  namespace: prod
rules:
  - apiGroups: [\"\"]
    resources: [\"configmaps\"]
    verbs: [\"get\", \"list\"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: orders-binding
  namespace: prod
subjects:
  - kind: ServiceAccount
    name: orders-sa
    namespace: prod
roleRef:
  kind: Role
  name: orders-reader
  apiGroup: rbac.authorization.k8s.io
";

const BILLING_DEPLOY_YAML: &str = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: billing
  namespace: prod
  labels:
    app: billing
spec:
  template:
    metadata:
      labels:
        app: billing
    spec:
      serviceAccountName: billing-admin-sa
      containers:
        - name: billing
          image: ghcr.io/acme/billing:2.0.0
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: billing-superadmin
rules:
  - apiGroups: [\"*\"]
    resources: [\"secrets\"]
    verbs: [\"*\"]
";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (rel, body) in files {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(full, body).expect("write");
    }
}

pub(super) fn make_repo(base: &[(&str, &str)], head: &[(&str, &str)]) -> (TempDir, LocalSnapshot) {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    write_files(dir.path(), base);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);

    write_files(dir.path(), head);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "head"]);

    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    (dir, snap)
}

pub(super) fn monorepo_base() -> Vec<(&'static str, String)> {
    let mut files = vec![
        (
            "services/orders/Cargo.toml",
            "[package]\nname = \"orders\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".into(),
        ),
        (
            "services/orders/src/metrics.rs",
            "pub fn record_processed() {\n    metrics::counter!(\"orders_processed_total\");\n}\n"
                .into(),
        ),
        (
            "services/orders/Dockerfile",
            "FROM rust:1.94-slim\nWORKDIR /app\nCOPY services/orders .\nEXPOSE 8080\nCMD [\"/app/orders\"]\n"
                .into(),
        ),
        (
            "services/orders/entrypoint.sh",
            "#!/usr/bin/env bash\nset -euo pipefail\nexec /app/orders\n".into(),
        ),
        (
            "services/billing/Cargo.toml",
            "[package]\nname = \"billing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n".into(),
        ),
        (
            "services/billing/src/metrics.rs",
            "pub fn record_charge_err() {\n    metrics::counter!(\"billing_charge_errors_total\");\n}\n"
                .into(),
        ),
    ];
    files.extend(monorepo_deploy_files());
    files.extend(monorepo_obs_files());
    files
}

fn monorepo_deploy_files() -> Vec<(&'static str, String)> {
    vec![
        (
            "deploy/orders/deployment.yaml",
            format!(
                "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: orders
  namespace: prod
  labels:
    app: orders
spec:
  replicas: 2
  selector:
    matchLabels:
      app: orders
  template:
    metadata:
      labels:
        app: orders
    spec:
      serviceAccountName: orders-sa
      containers:
        - name: orders
          image: ghcr.io/acme/orders:1.0.0
          ports:
            - containerPort: 8080
          env:
            - name: DB_PASSWORD
              value: \"{ENV_NAMED_SECRET_CANARY}\"
            - name: CUSTOM_INTERNAL_CRED
              value: \"{ENV_CUSTOM_CANARY}\"
---
apiVersion: v1
kind: Secret
metadata:
  name: orders-inline-secret
  namespace: prod
stringData:
  token: \"{SECRET_DOC_CANARY}\"
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: orders-config
  namespace: prod
data:
  LOG_LEVEL: \"{CONFIGMAP_CANARY}\"
"
            ),
        ),
        (
            "deploy/orders/secret.yaml",
            format!(
                "apiVersion: v1\nkind: Secret\nmetadata:\n  name: orders-file-secret\nstringData:\n  key: \"{SECRET_FILE_CANARY}\"\n"
            ),
        ),
        (
            "deploy/orders/prod.tfvars",
            format!("db_password = \"{TFVARS_CANARY}\"\n"),
        ),
        ("deploy/orders/rbac.yaml", ORDERS_RBAC_YAML.into()),
        ("deploy/billing/deployment.yaml", BILLING_DEPLOY_YAML.into()),
    ]
}

fn monorepo_obs_files() -> Vec<(&'static str, String)> {
    vec![
        (
            "monitoring/alerts.yaml",
            "\
groups:
  - name: core-services
    rules:
      - alert: OrdersProcessingStalled
        expr: increase(orders_processed_total[15m]) == 0
        for: 10m
        labels:
          service: orders
        annotations:
          summary: \"No orders processed in 15m\"
      - alert: BillingChargeFailures
        expr: increase(billing_charge_errors_total[15m]) > 5
        for: 5m
        labels:
          service: billing
        annotations:
          summary: \"Billing charges failing\"
"
            .into(),
        ),
        (
            "monitoring/servicemonitor.yaml",
            "\
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: orders-metrics
  namespace: prod
spec:
  selector:
    matchLabels:
      app: orders
"
            .into(),
        ),
    ]
}

pub(super) const SHARED_NETPOL_YAML: &str = "\
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: foreign-staging-netpol
  namespace: staging
spec:
  podSelector:
    matchLabels:
      app: orders
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: prod-orders-netpol
  namespace: prod
spec:
  podSelector:
    matchLabels:
      app: orders
";

pub(super) const TOKEN_NETPOL_AND_ROLE_YAML: &str = "\
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: orders-egress-netpol
  namespace: prod
spec:
  podSelector: {}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: orders-staging-role
  namespace: staging
rules:
  - apiGroups: [\"\"]
    resources: [\"secrets\"]
    verbs: [\"get\"]
";

pub(super) const COLOCATED_RBAC_BINDINGS_YAML: &str = "\
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: orders-staging-binding
  namespace: staging
subjects:
  - kind: ServiceAccount
    name: other-sa
    namespace: staging
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: orders-staging-role
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: orders-prod-binding
  namespace: prod
subjects:
  - kind: ServiceAccount
    name: orders-sa
    namespace: prod
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: orders-prod-role
";

pub(super) const MULTI_SECRET_YAML: &str = "\
apiVersion: v1
kind: Secret
metadata:
  name: orders-api-key
  namespace: prod
stringData:
  token: \"multi-secret-canary-one\"
---
apiVersion: v1
kind: Secret
metadata:
  name: orders-tls-cert
  namespace: prod
stringData:
  tls.key: \"multi-secret-canary-two\"
";

pub(super) fn install_stand_in_analyzers() -> (TempDir, PathBuf, PathBuf) {
    let tools_dir = tempfile::tempdir().expect("tools");
    let schemas_dir = tools_dir.path().join("schemas");
    fs::create_dir_all(&schemas_dir).expect("schemas dir");
    let schema_list = schemas_dir.join("list.txt");
    fs::write(&schema_list, "pinned\n").expect("list");

    let count_file = tools_dir.path().join("hadolint-runs.txt");
    let stand_in = tools_dir.path().join("stand-in.sh");
    let script = format!(
        r#"#!/bin/sh
case "$0" in
  *hadolint*)
    echo ran >> "{}"
    printf '{{"version":"2.1.0","runs":[{{"results":[]}}]}}'
    ;;
  *shellcheck*)
    printf '{{"comments":[]}}'
    ;;
  *kubeconform*)
    printf '{{"resources":[{{"filename":"deploy/orders/deployment.yaml","kind":"Deployment","name":"orders","version":"apps/v1","status":"statusValid","msg":""}},{{"filename":"monitoring/servicemonitor.yaml","kind":"ServiceMonitor","name":"orders-metrics","version":"monitoring.coreos.com/v1","status":"statusError","msg":"could not find schema for ServiceMonitor"}}]}}'
    ;;
  *)
    printf '{{"version":"2.1.0","runs":[{{"results":[]}}]}}'
    ;;
esac
"#,
        count_file.display()
    );
    fs::write(&stand_in, script).expect("write script");
    fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).expect("chmod");
    for name in ["hadolint", "shellcheck", "kubeconform"] {
        fs::copy(&stand_in, tools_dir.path().join(name)).expect("copy bin");
    }
    (tools_dir, schema_list, count_file)
}
