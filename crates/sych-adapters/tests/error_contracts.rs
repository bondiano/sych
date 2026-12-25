//! Error-handling contract collector and broker integration tests: swallowed error with green CI,
//! intentional documented contract change, unavailable LSP fallback, bounded limits and
//! target-tip policy isolation.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::{error_contract, syntax};
use sych_core::broker::{BrokerInput, Limits, Priority, SeedMode, build_packets};
use sych_core::config::{PolicyFiles, RepositoryPolicy, ServerConfig};
use sych_core::effects::EffectLedger;
use sych_core::error_contract::{CallerSource, ErrorContractFacts, ErrorContractSettings};
use sych_core::{
    BackendStatus, CiFacts, CiFormat, CiManifest, CiTest, Completeness, EdgeSet, EvidenceKind,
    Language, LintFacts, PolicySnapshotId, Producer, QueryStatus, RunFacts, RunId, SchemaVersion,
    SemanticFacts, Sha256Digest, SourceSide, SymbolFacts, SyntaxFacts, SyntaxKind, TestStatus,
    Timestamp, plan,
};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn snapshot_of(base: &[(&str, &str)], head: &[(&str, &str)]) -> (TempDir, LocalSnapshot) {
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    for (path, body) in base {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&full, body).expect("write base");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["branch", "target"]);
    for (path, body) in head {
        let full = d.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }

        fs::write(&full, body).expect("write head");
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "head"]);
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: d,
        base: "target",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1_000_000,
    })
    .expect("capture");
    (dir, snap)
}

fn green_junit(snap: &LocalSnapshot) -> CiFacts {
    let mut ci = CiFacts::new(
        snap.snapshot.id.clone(),
        CiFormat::Junit,
        "junit.xml".into(),
    );
    ci.manifest = Some(CiManifest {
        schema_version: SchemaVersion,
        job: "ci:tests".into(),
        tested_oid: snap.snapshot.head.hex().to_owned(),
        toolchain: "python 3.13".into(),
        target: "linux-x86_64".into(),
        features: Vec::new(),
        command: None,
        config_sha256: None,
        environment: None,
        job_url: None,
        target_tip_oid: None,
    });
    ci.tests = vec![CiTest {
        name: "test_happy_path".into(),
        suite: "unit".into(),
        file: Some("tests/test_parse.py".into()),
        status: TestStatus::Passed,
        message: None,
    }];
    ci
}

fn clean_lint(snap: &LocalSnapshot, linter: &str, file: &str) -> LintFacts {
    LintFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        side: SourceSide::Head,
        producer: Producer {
            name: linter.into(),
            version: "0.17.2".into(),
            config_hash: None,
        },
        status: BackendStatus::Ready,
        files: vec![file.into()],
        config: Vec::new(),
        diagnostics: Vec::new(),
        introduced: Vec::new(),
        limitations: Vec::new(),
    }
}

#[test]
fn python_swallowed_error_with_green_ci_and_unavailable_lsp_keeps_channels_separate() {
    let base_py = r#"import logging

def parse_amount(raw: str) -> int:
    """Parse a positive integer amount.

    Raises:
        ValueError: If raw is not a valid integer.
    """
    return int(raw.strip())
"#;
    let head_py = r#"import logging

def parse_amount(raw: str) -> int:
    """Parse a positive integer amount.

    Raises:
        ValueError: If raw is not a valid integer.
    """
    try:
        return int(raw.strip())
    except ValueError as err:
        logging.warning("invalid amount: %s", err)
        return None
"#;
    let caller_py = r"from app.parse import parse_amount

def charge(raw: str) -> int:
    amount = parse_amount(raw)
    return amount * 100
";
    let test_py = r#"from app.parse import parse_amount

def test_happy_path():
    assert parse_amount("42") == 42
"#;
    let (_dir, snap) = snapshot_of(
        &[
            ("app/parse.py", base_py),
            ("app/billing.py", caller_py),
            ("tests/test_parse.py", test_py),
        ],
        &[("app/parse.py", head_py)],
    );
    let syn = syntax::collect(&snap, &[]);
    let lint = vec![clean_lint(&snap, "ruff", "app/parse.py")];
    let ci = vec![green_junit(&snap)];
    let ec = error_contract::collect(
        &snap,
        &ErrorContractSettings::default(),
        &syn,
        &[],
        &lint,
        &ci,
    )
    .expect("error contract facts collected");

    assert_separate_channels(&snap, &ec);

    // 2. Enclosing function, base docs and callers recovered even without LSP.
    assert_eq!(ec.cases.len(), 1);
    let case = &ec.cases[0];
    assert_eq!(case.symbol, "parse_amount");
    assert!(!case.docs_changed);
    assert!(case.base_function.is_some() && case.head_function.is_some());
    let base_docs = case.base_docs.as_ref().expect("base docs");
    assert!(base_docs.mentions_errors);
    assert_eq!(
        (base_docs.code_ref.start_line, base_docs.code_ref.end_line),
        (4, 8)
    );
    assert_eq!(case.caller_source, CallerSource::TextSearchFallback);
    assert!(
        case.callers
            .iter()
            .any(|c| c.path.as_str() == "app/billing.py"),
        "caller found via text search fallback: {:?}",
        case.callers
    );
    assert!(
        case.caller_tests
            .iter()
            .any(|c| c.path.as_str() == "tests/test_parse.py"),
        "test ref found: {:?}",
        case.caller_tests
    );
    assert!(
        case.limitations
            .iter()
            .any(|l| l.starts_with("LSP_UNAVAILABLE")),
        "{:?}",
        case.limitations
    );
    assert!(
        case.suggested_error_test.contains("parse_amount")
            && case.suggested_error_test.contains("pytest.raises"),
        "{}",
        case.suggested_error_test
    );

    assert_python_broker_packet(&snap, syn, lint, ci, ec);
}

fn assert_separate_channels(snap: &LocalSnapshot, ec: &ErrorContractFacts) {
    assert_eq!(ec.lint_status.len(), 1);
    assert_eq!(ec.lint_status[0].linter, "ruff");
    assert_eq!(ec.lint_status[0].changed_line_diagnostics, 0);
    assert!(ec.lint_status[0].summary.contains("does not verify"));

    assert_eq!(ec.ci_status.len(), 1);
    assert!(ec.ci_status[0].head_bound);
    assert_eq!(ec.ci_status[0].tests_passed, 1);
    assert_eq!(ec.ci_status[0].tests_failed, 0);
    assert!(ec.ci_status[0].summary.contains("green CI"));

    let evidence = ec
        .to_evidence(&snap.snapshot, Timestamp::now())
        .expect("ev");
    assert_eq!(evidence.kind, EvidenceKind::Contract);
    assert_eq!(evidence.producer.name, "sych-error-contract");
}

fn assert_python_broker_packet(
    snap: &LocalSnapshot,
    syn: Vec<SyntaxFacts>,
    lint: Vec<LintFacts>,
    ci: Vec<CiFacts>,
    ec: ErrorContractFacts,
) {
    // 3. Planner activates ERROR-CONTRACT and ContextBroker packs base docs + callers.
    let policy = RepositoryPolicy::parse(&PolicyFiles::default(), &ServerConfig::engine_default())
        .expect("policy");
    let run_facts = RunFacts {
        syntax: syn,
        lint,
        ci,
        error_contracts: Some(ec),
        ..RunFacts::default()
    };
    let planned = plan(&snap.snapshot.id, &snap.manifest, &policy, &run_facts);
    let ob = planned
        .obligations
        .iter()
        .find(|o| o.obligation.rule_id == "ERROR-CONTRACT")
        .expect("ERROR-CONTRACT planned");
    assert!(ob.about_error_contract);

    let packets = build_packets(
        &BrokerInput {
            run_id: RunId::new_v7(),
            snapshot_id: &snap.snapshot.id,
            policy_snapshot_id: &PolicySnapshotId(Sha256Digest::from_bytes([0; 32])),
            access_scope: "test",
            plan: &planned,
            manifest: &snap.manifest,
            facts: &[],
            syntax: &run_facts.syntax,
            ci: &run_facts.ci,
            head_compiled: false,
            ledger: &EffectLedger::default(),
            lint: &run_facts.lint,
            architecture: &[],
            db_schema: &[],
            error_contracts: run_facts.error_contracts.as_ref(),
            deploy_context: None,
            invariants: None,
            limits: Limits::from_settings(&policy.config.context),
            seed_mode: SeedMode::DiffHunks,
        },
        snap,
    );
    let ob_packet = packets
        .iter()
        .find(|p| p.request.obligation_id == Some(ob.obligation.id))
        .expect("ERROR-CONTRACT packet");
    assert!(
        ob_packet.fragments.iter().any(|f| {
            f.priority == Priority::Required
                && f.code_ref.side == SourceSide::DiffBase
                && f.reason_selected
                    .iter()
                    .any(|r| r.contains("error-contract base docs"))
        }),
        "base docs required in packet: {:?}",
        ob_packet.fragments
    );
    assert!(
        ob_packet
            .fragments
            .iter()
            .any(|f| f.code_ref.path.as_str() == "app/billing.py"),
        "fallback caller packed: {:?}",
        ob_packet.fragments
    );
}

#[test]
fn rust_signature_change_from_result_to_value_with_fallback_and_updated_docs_is_captured() {
    let base_rs = r"/// Loads timeout seconds from configuration.
///
/// # Errors
/// Returns `ConfigError` when the value cannot be parsed.
pub fn parse_timeout(raw: &str) -> Result<u64, ConfigError> {
    let secs: u64 = raw.trim().parse().map_err(ConfigError::Invalid)?;
    Ok(secs)
}
";
    let head_rs = r"/// Loads timeout seconds from configuration, falling back to `30` on invalid input.
pub fn parse_timeout(raw: &str) -> u64 {
    raw.trim().parse().unwrap_or(30)
}
";
    let caller_rs = r"use crate::cfg::parse_timeout;

pub fn timeout_for(raw: &str) -> u64 {
    parse_timeout(raw)
}
";
    let (_dir, snap) = snapshot_of(
        &[("src/cfg.rs", base_rs), ("src/main.rs", caller_rs)],
        &[("src/cfg.rs", head_rs)],
    );
    let syn = syntax::collect(&snap, &[]);

    // Provide ready LSP facts with a caller to test the LSP path too.
    let def_ref = snap
        .code_ref(SourceSide::Head, &"src/cfg.rs".parse().expect("p"), 2, 4)
        .expect("def");
    let caller_ref = snap
        .code_ref(SourceSide::Head, &"src/main.rs".parse().expect("p"), 3, 5)
        .expect("caller");
    let semantic = vec![SemanticFacts {
        schema_version: SchemaVersion,
        source_snapshot_id: snap.snapshot.id.clone(),
        side: SourceSide::Head,
        language: Language::Rust,
        status: BackendStatus::Ready,
        producer: Some(Producer {
            name: "rust-analyzer".into(),
            version: "2026".into(),
            config_hash: None,
        }),
        position_encoding: Some("utf-16".into()),
        query_scope: vec!["src/cfg.rs".into()],
        build_configuration: BTreeMap::new(),
        symbols: vec![SymbolFacts {
            name: "parse_timeout".into(),
            kind: "function".into(),
            container: Vec::new(),
            definition: def_ref,
            path_class: sych_core::PathClass::Production,
            callers: EdgeSet {
                status: QueryStatus::Answered,
                completeness: Completeness::Partial,
                refs: vec![caller_ref.clone()],
                external: Vec::new(),
                unresolved: Vec::new(),
            },
            calling_constructs: vec![caller_ref],
            callees: EdgeSet::not_applicable(),
            type_definitions: EdgeSet::not_applicable(),
            implementations: EdgeSet::not_applicable(),
            references: EdgeSet::not_applicable(),
            readers: EdgeSet::not_applicable(),
            writers: EdgeSet::not_applicable(),
        }],
        diagnostics: Vec::new(),
        limitations: Vec::new(),
    }];

    let ec = error_contract::collect(
        &snap,
        &ErrorContractSettings::default(),
        &syn,
        &semantic,
        &[],
        &[],
    )
    .expect("Rust Result->value fallback collected");

    assert_eq!(ec.cases.len(), 1);
    let case = &ec.cases[0];
    assert_eq!(case.symbol, "parse_timeout");
    assert!(
        case.docs_changed,
        "updated docs mark intentional change candidate"
    );
    assert!(
        case.base_propagation_removed
            .iter()
            .any(|n| n.contains("no longer returns Result")),
        "{:?}",
        case.base_propagation_removed
    );
    assert!(
        case.triggers
            .iter()
            .any(|t| t.kind == SyntaxKind::ErrorFallback),
        "{:?}",
        case.triggers
    );
    assert_eq!(case.caller_source, CallerSource::Lsp);
    assert_eq!(case.callers.len(), 1);
    assert_eq!(case.callers[0].path.as_str(), "src/main.rs");
}

#[test]
fn typescript_catch_fallback_extracts_jsdoc_and_respects_bounds_and_disable_switch() {
    let base_ts = r"/**
 * Loads an order by id.
 * @throws {NotFoundError} When the order does not exist.
 */
export async function loadOrder(id: string): Promise<Order> {
  return await fetchOrder(id);
}

export async function secondFn(id: string): Promise<Order> {
  return await fetchOrder(id);
}
";
    let head_ts = r"/**
 * Loads an order by id.
 * @throws {NotFoundError} When the order does not exist.
 */
export async function loadOrder(id: string): Promise<Order | null> {
  try {
    return await fetchOrder(id);
  } catch (err) {
    console.warn(err);
    return null;
  }
}

export async function secondFn(id: string): Promise<Order | null> {
  try {
    return await fetchOrder(id);
  } catch {
    return null;
  }
}
";
    let (_dir, snap) = snapshot_of(&[("src/orders.ts", base_ts)], &[("src/orders.ts", head_ts)]);
    let syn = syntax::collect(&snap, &[]);

    // Disabled config collects nothing.
    let disabled = ErrorContractSettings {
        enabled: false,
        ..ErrorContractSettings::default()
    };
    assert!(error_contract::collect(&snap, &disabled, &syn, &[], &[], &[]).is_none());

    // Bounded max_functions = 1 keeps first and counts truncation explicitly.
    let tight = ErrorContractSettings {
        max_functions: 1,
        ..ErrorContractSettings::default()
    };
    let ec = error_contract::collect(&snap, &tight, &syn, &[], &[], &[]).expect("collected");
    assert_eq!(ec.cases.len(), 1);
    assert_eq!(ec.truncated_functions, 1);
    assert_eq!(ec.cases[0].symbol, "loadOrder");
    let docs = ec.cases[0].base_docs.as_ref().expect("JSDoc extracted");
    assert!(docs.mentions_errors);
    assert_eq!((docs.code_ref.start_line, docs.code_ref.end_line), (1, 4));
    assert!(
        ec.limitations.iter().any(|l| l.contains("max_functions")),
        "{:?}",
        ec.limitations
    );
}

#[test]
fn new_files_and_test_files_do_not_trigger_error_contract_review() {
    let (_dir, snap) = snapshot_of(
        &[("tests/test_ok.py", "def test_x():\n    assert True\n")],
        &[
            (
                "app/brand_new.py",
                "def fresh():\n    try:\n        work()\n    except Exception:\n        return None\n",
            ),
            (
                "tests/test_ok.py",
                "def test_x():\n    try:\n        work()\n    except ValueError:\n        pass\n",
            ),
        ],
    );
    let syn = syntax::collect(&snap, &[]);
    assert!(
        error_contract::collect(
            &snap,
            &ErrorContractSettings::default(),
            &syn,
            &[],
            &[],
            &[]
        )
        .is_none(),
        "brand-new files and test files have no production base contract to regress"
    );
}
