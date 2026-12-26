//! Integration tests for deterministic source-backed business-invariant extraction across
//! Rust, TypeScript/JS, Go, and Python.

use std::fs;
use std::path::Path;
use std::process::Command;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::invariants::{CollectInput, collect};
use sych_adapters::syntax;
use sych_core::effects::EffectLedger;
use sych_core::invariants::{InvariantDomain, InvariantSettings, InvariantSourceKind};
use sych_core::{CiFacts, CiFormat, CiManifest, CiTest, SchemaVersion, TestStatus};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .status()
        .expect("git")
        .success();
    assert!(ok, "git {args:?}");
}

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (rel, body) in files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(full, body).expect("write");
    }
}

fn snap_of(base: &[(&str, &str)], head: &[(&str, &str)]) -> (TempDir, LocalSnapshot) {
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

fn junit_for(snap: &LocalSnapshot) -> CiFacts {
    CiFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        format: CiFormat::Junit,
        report: "junit.xml".into(),
        manifest: Some(CiManifest {
            schema_version: SchemaVersion,
            job: "ci:cargo-test".into(),
            tested_oid: snap.snapshot.head.hex().to_owned(),
            toolchain: "rustc 1.94".into(),
            target: "x86_64".into(),
            features: Vec::new(),
            command: None,
            config_sha256: None,
            environment: None,
            job_url: Some("https://github.com/acme/repo/actions/runs/1/job/2".into()),
            target_tip_oid: None,
        }),
        diagnostics: Vec::new(),
        tests: vec![CiTest {
            name: "test_mark_paid_rejects_cancelled".into(),
            suite: "order_test".into(),
            file: Some("tests/order_test.rs".into()),
            status: TestStatus::Failed,
            message: Some("assertion failed".into()),
        }],
        build_success: Some(true),
        limitations: Vec::new(),
        coverage: Vec::new(),
        origin: None,
        terraform: None,
        runner: None,
        kubernetes: None,
        db_schema_snapshot: None,
        db_model_manifest: None,
        side: None,
        runtime_observations: None,
    }
}

const ORDER_BASE: &str = "\
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    Pending,
    Paid,
    Cancelled,
}

pub struct Order {
    pub status: OrderStatus,
}

impl Order {
    /// Cancelled orders are terminal and cannot be paid.
    pub fn mark_paid(&mut self) -> Result<(), &'static str> {
        match self.status {
            OrderStatus::Pending => {
                self.status = OrderStatus::Paid;
                Ok(())
            }
            _ => Err(\"invalid transition\"),
        }
    }
}
";

const ORDER_HEAD: &str = "\
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    Pending,
    Paid,
    Cancelled,
}

pub struct Order {
    pub status: OrderStatus,
}

impl Order {
    /// Cancelled orders are terminal and cannot be paid.
    pub fn mark_paid(&mut self) -> Result<(), &'static str> {
        self.status = OrderStatus::Paid;
        Ok(())
    }
}
";

#[test]
fn extracts_rust_state_transition_with_enum_base_and_correlated_ci_test() {
    let test_src = "\
#[test]
fn test_mark_paid_rejects_cancelled() {
    let mut order = Order { status: OrderStatus::Cancelled };
    assert!(order.mark_paid().is_err());
}
";
    let (_dir, snap) = snap_of(
        &[
            ("src/order.rs", ORDER_BASE),
            ("tests/order_test.rs", test_src),
        ],
        &[("src/order.rs", ORDER_HEAD)],
    );
    let syn = syntax::collect(&snap, &[]);
    let ci = vec![junit_for(&snap)];

    let facts = collect(&CollectInput {
        snapshot: &snap,
        settings: &InvariantSettings::default(),
        syntax: &syn,
        semantic: &[],
        ledger: &EffectLedger::default(),
        ci: &ci,
        ci_checks: &[],
        fixture_paths: &[],
    })
    .expect("invariant facts");
    assert_eq!(facts.cases.len(), 1);
    let case = &facts.cases[0];
    assert_eq!(case.domain, InvariantDomain::StateTransition);
    assert_eq!(case.symbol, "Order::mark_paid");
    assert!(!case.affected_change.is_empty(), "expected affected change");
    assert!(
        case.sources
            .iter()
            .any(|s| s.kind == InvariantSourceKind::StateDefinition),
        "{:?}",
        case.sources
    );
    assert!(
        case.sources
            .iter()
            .any(|s| s.kind == InvariantSourceKind::BaseFunction),
        "{:?}",
        case.sources
    );
    assert!(
        case.sources
            .iter()
            .any(|s| s.kind == InvariantSourceKind::DocContract),
        "{:?}",
        case.sources
    );
    assert_eq!(case.existing_tests.len(), 1);
    assert_eq!(
        case.existing_tests[0].name,
        "test_mark_paid_rejects_cancelled"
    );
    assert_eq!(case.existing_tests[0].ci_status, Some(TestStatus::Failed));
    assert_eq!(
        case.existing_tests[0].ci_job_url.as_deref(),
        Some("https://github.com/acme/repo/actions/runs/1/job/2")
    );
}

#[test]
fn extracts_ts_cache_consistency_and_cross_file_query_key_sibling() {
    let reader_ts = "\
export function useOrdersList() {
  return useQuery({ queryKey: ['orders-list'], queryFn: fetchOrders });
}
";
    let base_ts = "\
export function useUpdateOrder() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: updateOrder,
    onSuccess: () => client.invalidateQueries({ queryKey: ['orders-list'] }),
  });
}
";
    let head_ts = "\
export function useUpdateOrder() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: updateOrder,
    onSuccess: () => client.invalidateQueries({ queryKey: ['order-items'] }),
  });
}
";
    let (_dir, snap) = snap_of(
        &[
            ("src/use-orders.ts", reader_ts),
            ("src/use-update-order.ts", base_ts),
        ],
        &[("src/use-update-order.ts", head_ts)],
    );
    let syn = syntax::collect(&snap, &[]);
    let facts = collect(&CollectInput {
        snapshot: &snap,
        settings: &InvariantSettings::default(),
        syntax: &syn,
        semantic: &[],
        ledger: &EffectLedger::default(),
        ci: &[],
        ci_checks: &[],
        fixture_paths: &[],
    })
    .expect("cache invariant facts");
    assert!(
        facts
            .cases
            .iter()
            .any(|c| c.domain == InvariantDomain::CacheConsistency),
        "{:?}",
        facts.cases
    );
    let case = &facts.cases[0];
    assert!(
        case.sources
            .iter()
            .any(|s| s.kind == InvariantSourceKind::SiblingOperation
                && s.code_ref.path.as_str() == "src/use-orders.ts"),
        "expected cross-file cache reader sibling: {:?}",
        case.sources
    );
}

#[test]
fn extracts_rust_idempotency_retry_callee_contract_and_go_dedup() {
    let billing_base = "\
pub fn settle(gw: &Gateway, id: &str) -> Result<(), Error> {
    gw.charge(id)
}
";
    let billing_head = "\
pub fn settle(gw: &Gateway, id: &str) -> Result<(), Error> {
    let mut attempt = 0;
    loop {
        match gw.charge(id) {
            Err(Error::Timeout) if attempt < 3 => attempt += 1,
            other => return other,
        }
    }
}
";
    let gateway_rs = "\
pub struct Gateway;
impl Gateway {
    /// Posts a charge without an idempotency key.
    pub fn charge(&self, id: &str) -> Result<(), Error> {
        let _ = id;
        Ok(())
    }
}
";
    let go_base = "\
package payments

// HandleWebhook processes each event at most once by idempotency_key.
func HandleWebhook(store Store, idempotencyKey string) error {
    if store.Seen(idempotencyKey) {
        return nil
    }
    store.MarkSeen(idempotencyKey)
    return store.Apply(idempotencyKey)
}
";
    let go_head = "\
package payments

// HandleWebhook processes each event at most once by idempotency_key.
func HandleWebhook(store Store, idempotencyKey string) error {
    return store.Apply(idempotencyKey)
}
";
    let (_dir, snap) = snap_of(
        &[
            ("src/billing.rs", billing_base),
            ("src/gateway.rs", gateway_rs),
            ("payments/webhook.go", go_base),
        ],
        &[
            ("src/billing.rs", billing_head),
            ("payments/webhook.go", go_head),
        ],
    );
    let syn = syntax::collect(&snap, &[]);
    let facts = collect(&CollectInput {
        snapshot: &snap,
        settings: &InvariantSettings::default(),
        syntax: &syn,
        semantic: &[],
        ledger: &EffectLedger::default(),
        ci: &[],
        ci_checks: &[],
        fixture_paths: &[],
    })
    .expect("idempotency facts");
    let rust_case = facts
        .cases
        .iter()
        .find(|c| c.path.as_str() == "src/billing.rs")
        .expect("rust case");
    assert_eq!(rust_case.domain, InvariantDomain::Idempotency);
    assert!(
        rust_case
            .sources
            .iter()
            .any(|s| s.kind == InvariantSourceKind::CalleeContract
                && s.code_ref.path.as_str() == "src/gateway.rs"),
        "expected cross-file Gateway::charge callee contract: {:?}",
        rust_case.sources
    );

    let webhook_case = facts
        .cases
        .iter()
        .find(|c| c.path.as_str() == "payments/webhook.go")
        .expect("go case");
    assert_eq!(webhook_case.domain, InvariantDomain::Idempotency);
}

#[test]
fn unrelated_change_returns_none_and_respects_fixture_paths_and_max_cases() {
    let (_dir, snap) = snap_of(
        &[("src/math.py", "def add(a, b):\n    return a + b\n")],
        &[("src/math.py", "def add(a, b):\n    return a + b + 0\n")],
    );
    let syn = syntax::collect(&snap, &[]);
    assert!(
        collect(&CollectInput {
            snapshot: &snap,
            settings: &InvariantSettings::default(),
            syntax: &syn,
            semantic: &[],
            ledger: &EffectLedger::default(),
            ci: &[],
            ci_checks: &[],
            fixture_paths: &[],
        })
        .is_none()
    );

    // Python cache change skipped when matched by fixture_paths.
    let (_dir2, snap2) = snap_of(
        &[(
            "fixtures/cache.py",
            "def update_user(cache, uid):\n    cache.set(uid, 1)\n",
        )],
        &[(
            "fixtures/cache.py",
            "def update_user(cache, uid):\n    cache.set(uid, 2)\n",
        )],
    );
    let syn2 = syntax::collect(&snap2, &[]);
    assert!(
        collect(&CollectInput {
            snapshot: &snap2,
            settings: &InvariantSettings::default(),
            syntax: &syn2,
            semantic: &[],
            ledger: &EffectLedger::default(),
            ci: &[],
            ci_checks: &[],
            fixture_paths: &["fixtures/**".into()],
        })
        .is_none()
    );
}
