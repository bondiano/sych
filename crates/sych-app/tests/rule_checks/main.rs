//! End-to-end deterministic `check:` matchers in `sych review`:
//! - `syntax: blank_line_after_if`, `effect` (`require_transaction`, `forbid_detached`,
//!   `require_companion`), `forbid_symbol`, and `forbid_edge` under `--models fake`;
//! - three-valued honesty (`UNKNOWN`, never silent `SUPPORTED` on partial/missing SCIP,
//!   unresolved transaction scopes, `ImplementationChanged`, or syntax parse errors);
//! - waivers, `review.block_on`, `--exit-policy strict`, and finding lineage (`Matched`/`Resolved`);
//! - zero model calls for `check:` rules on a live loopback `OpenRouter` route, while prompt rules
//!   record per-rule model spend in `usage_summary.by_rule`.

mod prompt_scope;
mod spend;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_core::lineage::{Decision, Prior, decide};
use sych_core::{
    Coverage, FindingCategory, ObligationStatus, Recommendation, ReviewResult, RunFacts, Severity,
    SourceSide, Support, decode,
};
use tempfile::TempDir;

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const STYLE_CONFIG: &str =
    "schema_version: 1\nreview:\n  profiles: [project_rules]\n  block_on: [\"STYLE-*\"]\n";
const STYLE_RULES: &str = r#"
schema_version: 1
rules:
  - id: STYLE-INV
    version: 1
    title: Blank line after if invariant
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: rust
    statement: Every if statement followed by another statement has a blank line after its closing brace.
    applies_to: { paths: ["src/**"] }
    check: { kind: syntax, rule: blank_line_after_if }
  - id: STYLE-PREF
    version: 1
    title: Blank line after if preference
    kind: preference
    required: false
    severity_on_violation: low
    owner: rust
    statement: Keep a blank line after if blocks in crates/.
    applies_to: { paths: ["crates/**"] }
    check: { kind: syntax, rule: blank_line_after_if }
"#;
const BAD_RS: &str =
    "pub fn compute(x: i32) -> i32 {\n    if x < 0 {\n        return 0;\n    }\n    x + 1\n}\n";
const CLEAN_RS: &str =
    "pub fn compute(x: i32) -> i32 {\n    if x < 0 {\n        return 0;\n    }\n\n    x + 1\n}\n";
const EFFECTS_YAML: &str = r#"
schema_version: 1
effects:
  - id: order-insert
    match: { language: go, symbol: "example.com/orders.Store.InsertOrder" }
    effect_kind: db_write
    implementation_refs: ["store/impl.go"]
  - id: order-audit
    match: { language: go, symbol: "example.com/orders.Store.AppendEvent" }
    effect_kind: event
    implementation_refs: ["store/impl.go"]
"#;
const EFFECT_RULES: &str = r#"
schema_version: 1
rules:
  - id: EFFECT-TX
    version: 1
    title: DB writes require a transaction
    kind: invariant
    required: true
    severity_on_violation: high
    owner: storage
    statement: Every SQL ExecContext call runs on a *sql.Tx transaction.
    applies_to: { paths: ["db/**"] }
    check:
      kind: effect
      rule: { kind: require_transaction, effects: ["ExecContext"], kinds: [db_write] }
  - id: EFFECT-DETACHED
    version: 1
    title: Filesystem writes are not spawned detached
    kind: invariant
    required: true
    severity_on_violation: high
    owner: runtime
    statement: Filesystem writes are awaited rather than spawned detached.
    applies_to: { paths: ["worker/**"] }
    check:
      kind: effect
      rule: { kind: forbid_detached, kinds: [filesystem] }
  - id: EFFECT-COMPANION
    version: 1
    title: Order inserts emit an audit event in the same function
    kind: invariant
    required: true
    severity_on_violation: high
    owner: orders
    statement: InsertOrder must be paired with AppendEvent in the same function.
    applies_to: { paths: ["orders/**", "store/**"] }
    check:
      kind: effect
      rule:
        kind: require_companion
        trigger_effects: ["example.com/orders.Store.InsertOrder"]
        required_effects: ["example.com/orders.Store.AppendEvent"]
"#;

pub(crate) fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub(crate) fn sych(cwd: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sych"));
    cmd.current_dir(cwd)
        .env("XDG_CONFIG_HOME", cwd.join("user-config"))
        .env("XDG_DATA_HOME", cwd.join("user-data"));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.args(args).output().expect("run sych")
}

pub(crate) fn init_store() -> TempDir {
    let store = TempDir::new().expect("store");
    fs::create_dir(store.path().join(".sych-data")).expect("mkdir .sych-data");
    let out = sych(store.path(), &[], &["db", "migrate"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    store
}

pub(crate) fn run_fake_review(store: &Path, repo: &Path, extra: &[&str]) -> (i32, ReviewResult) {
    let mut args = vec![
        "review",
        "--repo",
        repo.to_str().expect("utf8"),
        "--base",
        "target",
        "--head",
        "HEAD",
        "--models",
        "fake",
        "--semantic",
        "off",
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    let out = sych(store, &[], &args);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    assert!(
        !stdout.trim().is_empty(),
        "sych exited {code}, stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_str(&stdout).expect("report json");
    let result: ReviewResult =
        decode(&report["review_result"].to_string()).expect("decode ReviewResult");
    (code, result)
}

pub(crate) fn make_repo(
    config_yaml: &str,
    rules_yaml: &str,
    effects_yaml: Option<&str>,
    base_files: &[(&str, &str)],
    head_files: &[(&str, &str)],
) -> TempDir {
    let dir = TempDir::new().expect("repo");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::create_dir_all(d.join(".sych")).expect("mkdir .sych");
    fs::write(d.join(".sych/config.yaml"), config_yaml).expect("config");
    fs::write(d.join(".sych/rules.yaml"), rules_yaml).expect("rules");
    if let Some(ef) = effects_yaml {
        fs::write(d.join(".sych/effects.yaml"), ef).expect("effects");
    }

    for (p, content) in base_files {
        let full = d.join(p);
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, content).expect("write base");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["branch", "target"]);

    for (p, content) in head_files {
        let full = d.join(p);
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, content).expect("write head");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    dir
}

#[test]
fn syntax_blank_line_after_if_evaluates_pinned_blobs_block_on_and_lineage() {
    let store = init_store();
    let repo = make_repo(
        STYLE_CONFIG,
        STYLE_RULES,
        None,
        &[
            ("src/lib.rs", "pub fn compute() {}\n"),
            ("crates/helper.rs", "pub fn h() {}\n"),
        ],
        &[("src/lib.rs", BAD_RS), ("crates/helper.rs", BAD_RS)],
    );

    // Dirty the working tree with clean code to prove `check: syntax` reads pinned Git blobs.
    fs::write(repo.path().join("src/lib.rs"), CLEAN_RS).expect("dirty working tree");
    fs::write(repo.path().join("crates/helper.rs"), CLEAN_RS).expect("dirty working tree");

    let (code, r1) = run_fake_review(store.path(), repo.path(), &["--exit-policy", "strict"]);
    assert_eq!(code, 10);
    assert_eq!(r1.obligations[0].status, ObligationStatus::Violated);
    let inv_finding = r1
        .findings
        .iter()
        .find(|f| f.rule_id.as_deref() == Some("STYLE-INV"))
        .expect("STYLE-INV finding");
    assert_eq!(inv_finding.anchors[0].path.as_str(), "src/lib.rs");
    assert_eq!(inv_finding.anchors[0].start_line, 4);
    assert_eq!(inv_finding.anchors[0].side, SourceSide::Head);
    assert_eq!(r1.blocked_by, vec![inv_finding.id]);

    let pref_finding = r1
        .findings
        .iter()
        .find(|f| f.rule_id.as_deref() == Some("STYLE-PREF"))
        .expect("STYLE-PREF finding");
    assert_eq!(pref_finding.category, FindingCategory::Nit);
    assert_eq!(pref_finding.severity, Severity::Low);
    assert_eq!(pref_finding.support, Support::Preference);
    assert!(!r1.blocked_by.contains(&pref_finding.id));

    git(repo.path(), &["checkout", "-q", "--", "."]);
    fs::write(
        repo.path().join("src/lib.rs"),
        format!("// shift\n{BAD_RS}"),
    )
    .expect("shift");
    fs::write(repo.path().join("crates/helper.rs"), CLEAN_RS).expect("fix pref");
    git(repo.path(), &["add", "-A"]);
    git(repo.path(), &["commit", "-q", "-m", "shift"]);

    let snap2 = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snap2");
    let (_, r2) = run_fake_review(store.path(), repo.path(), &[]);
    let prior = vec![Prior {
        fingerprint: inv_finding.fingerprint.to_string(),
        category: inv_finding.category,
        rule_id: inv_finding.rule_id.clone(),
        path: Some("src/lib.rs".into()),
    }];
    assert_eq!(
        decide(&prior, &r2, &snap2.manifest, &RunFacts::default()),
        vec![(inv_finding.fingerprint.to_string(), Decision::Matched)]
    );

    fs::write(repo.path().join("src/lib.rs"), CLEAN_RS).expect("write clean");
    git(repo.path(), &["add", "-A"]);
    git(repo.path(), &["commit", "-q", "-m", "fix"]);
    let snap3 = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snap3");
    let (clean_code, r3) = run_fake_review(store.path(), repo.path(), &["--exit-policy", "strict"]);
    assert_eq!(clean_code, 0);
    assert_eq!(r3.obligations[0].status, ObligationStatus::Supported);
    assert_eq!(r3.coverage, Coverage::CompleteForScope);
    assert!(matches!(
        decide(&prior, &r3, &snap3.manifest, &RunFacts::default()).as_slice(),
        [(_, Decision::Resolved { .. })]
    ));
}

#[test]
fn syntax_blank_line_after_if_applies_waivers_and_parse_errors() {
    let store = init_store();
    let broken_repo = make_repo(
        STYLE_CONFIG,
        STYLE_RULES,
        None,
        &[("src/lib.rs", "pub fn compute() {}\n")],
        &[("src/lib.rs", "pub fn broken( {\n")],
    );
    let (broken_code, r_broken) = run_fake_review(
        store.path(),
        broken_repo.path(),
        &["--exit-policy", "strict"],
    );
    assert_eq!(broken_code, 11);
    assert!(matches!(
        &r_broken.obligations[0].status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "SYNTAX_PARSE_FAILED"
    ));

    let waived_rules = r#"
schema_version: 1
rules:
  - id: STYLE-INV
    version: 1
    title: Blank line after if invariant
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: rust
    statement: Blank line after if.
    applies_to: { paths: ["src/**"] }
    exceptions:
      - { paths: ["src/**"], reason: legacy port, owner: rust-leads, author: dev, until: cleanup }
    check: { kind: syntax, rule: blank_line_after_if }
  - id: STYLE-PREF
    version: 1
    title: Blank line after if preference
    kind: preference
    required: false
    severity_on_violation: low
    owner: rust
    statement: Blank line after if.
    applies_to: { paths: ["crates/**"] }
    exceptions:
      - { paths: ["crates/**"], reason: gradual migration, owner: rust-leads, author: dev, until: cleanup }
    check: { kind: syntax, rule: blank_line_after_if }
"#;
    let waived_repo = make_repo(
        STYLE_CONFIG,
        waived_rules,
        None,
        &[
            ("src/lib.rs", "pub fn compute() {}\n"),
            ("crates/helper.rs", "pub fn h() {}\n"),
        ],
        &[("src/lib.rs", BAD_RS), ("crates/helper.rs", BAD_RS)],
    );
    let (waived_code, r_waived) = run_fake_review(
        store.path(),
        waived_repo.path(),
        &["--exit-policy", "strict"],
    );
    assert_eq!(waived_code, 0);
    assert_eq!(
        r_waived.recommendation,
        Recommendation::NoBlockingFindingsInScope
    );
    assert_eq!(r_waived.blocked_by, Vec::new());
    assert_eq!(r_waived.obligations[0].waivers.len(), 1);
    let waived_pref = r_waived
        .findings
        .iter()
        .find(|f| f.rule_id.as_deref() == Some("STYLE-PREF"))
        .expect("waived pref finding kept");
    assert!(
        waived_pref
            .limitations
            .iter()
            .any(|l| l.contains("STYLE-PREF: waived by rust-leads (gradual migration)"))
    );
}

#[test]
fn effect_checks_catch_violations_and_prove_clean_scopes() {
    let store = init_store();
    let cfg = "schema_version: 1\nreview:\n  profiles: [project_rules]\n";
    let repo_bad = make_repo(
        cfg,
        EFFECT_RULES,
        Some(EFFECTS_YAML),
        &[
            ("db/repo.go", "package db\n"),
            ("worker/job.go", "package worker\n"),
            ("orders/service.go", "package orders\n"),
            ("store/impl.go", "package store\n"),
        ],
        &[
            (
                "db/repo.go",
                "package db\n\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\n\nfunc Save(ctx context.Context, conn *sql.DB) error {\n\t_, err := conn.ExecContext(ctx, \"INSERT INTO t VALUES (1)\")\n\treturn err\n}\n",
            ),
            (
                "worker/job.go",
                "package worker\n\nimport \"os\"\n\nfunc Flush(data []byte) {\n\tgo func() {\n\t\t_ = os.WriteFile(\"/tmp/out\", data, 0600)\n\t}()\n}\n",
            ),
            (
                "orders/service.go",
                "package orders\n\ntype Store struct{}\n\nfunc CreateOrder(s *Store) error {\n\treturn s.InsertOrder()\n}\n",
            ),
        ],
    );
    let (_, r_bad) = run_fake_review(store.path(), repo_bad.path(), &[]);
    for id in ["EFFECT-TX", "EFFECT-DETACHED", "EFFECT-COMPANION"] {
        let ob = r_bad
            .obligations
            .iter()
            .find(|o| o.rule_id == id)
            .expect(id);
        assert_eq!(ob.status, ObligationStatus::Violated, "{id}: {ob:?}");
        let f = r_bad
            .findings
            .iter()
            .find(|f| f.rule_id.as_deref() == Some(id))
            .expect(id);
        assert_eq!(f.anchors[0].side, SourceSide::Head, "{id}");
    }

    let repo_ok = make_repo(
        cfg,
        EFFECT_RULES,
        Some(EFFECTS_YAML),
        &[
            (
                "db/repo.go",
                "package db\n\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\n\nfunc Save(ctx context.Context, tx *sql.Tx) error {\n\t_, err := tx.ExecContext(ctx, \"INSERT INTO t VALUES (0)\")\n\treturn err\n}\n",
            ),
            ("worker/job.go", "package worker\n"),
            (
                "orders/service.go",
                "package orders\n\ntype Store struct{}\n\nfunc CreateOrder(s *Store) error {\n\ts.AppendEvent()\n\treturn nil\n}\n",
            ),
            ("store/impl.go", "package store\n"),
        ],
        &[
            (
                "db/repo.go",
                "package db\n\nimport (\n\t\"context\"\n\t\"database/sql\"\n)\n\nfunc Save(ctx context.Context, tx *sql.Tx) error {\n\t_, err := tx.ExecContext(ctx, \"INSERT INTO t VALUES (1)\")\n\treturn err\n}\n",
            ),
            (
                "worker/job.go",
                "package worker\n\nimport \"os\"\n\nfunc Flush(data []byte) error {\n\treturn os.WriteFile(\"/tmp/out\", data, 0600)\n}\n",
            ),
            (
                "orders/service.go",
                "package orders\n\ntype Store struct{}\n\nfunc CreateOrder(s *Store) error {\n\tif err := s.InsertOrder(); err != nil {\n\t\treturn err\n\t}\n\ts.AppendEvent()\n\treturn nil\n}\n",
            ),
        ],
    );
    let (_, r_ok) = run_fake_review(store.path(), repo_ok.path(), &[]);
    for id in ["EFFECT-TX", "EFFECT-DETACHED", "EFFECT-COMPANION"] {
        let ob = r_ok.obligations.iter().find(|o| o.rule_id == id).expect(id);
        assert_eq!(ob.status, ObligationStatus::Supported, "{id}: {ob:?}");
    }
}

#[test]
fn effect_checks_report_honest_unknown_on_unresolved_receiver_and_changed_registry() {
    let store = init_store();
    let cfg = "schema_version: 1\nreview:\n  profiles: [project_rules]\n";
    let repo_unknown = make_repo(
        cfg,
        EFFECT_RULES,
        Some(EFFECTS_YAML),
        &[
            ("db/repo.go", "package db\n"),
            (
                "orders/service.go",
                "package orders\n\ntype Store struct{}\n\nfunc CreateOrder(s *Store) error {\n\ts.AppendEvent()\n\treturn nil\n}\n",
            ),
            ("store/impl.go", "package store\n\nfunc impl() {}\n"),
        ],
        &[
            (
                "db/repo.go",
                "package db\n\nimport \"context\"\n\nfunc Save(ctx context.Context) error {\n\t_, err := globalConn.ExecContext(ctx, \"INSERT INTO t VALUES (1)\")\n\treturn err\n}\n",
            ),
            (
                "orders/service.go",
                "package orders\n\ntype Store struct{}\n\nfunc CreateOrder(s *Store) error {\n\tif err := s.InsertOrder(); err != nil {\n\t\treturn err\n\t}\n\ts.AppendEvent()\n\treturn nil\n}\n",
            ),
            (
                "store/impl.go",
                "package store\n\nfunc impl() { /* changed wrapper */ }\n",
            ),
        ],
    );
    let (_, r_unknown) = run_fake_review(store.path(), repo_unknown.path(), &[]);
    let tx_ob = r_unknown
        .obligations
        .iter()
        .find(|o| o.rule_id == "EFFECT-TX")
        .expect("EFFECT-TX");
    assert!(matches!(
        &tx_ob.status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "EFFECT_UNRESOLVED"
    ));
    let comp_ob = r_unknown
        .obligations
        .iter()
        .find(|o| o.rule_id == "EFFECT-COMPANION")
        .expect("EFFECT-COMPANION");
    assert!(matches!(
        &comp_ob.status,
        ObligationStatus::Unknown { reason_code, .. } if reason_code == "REGISTRY_RECHECK"
    ));
}
