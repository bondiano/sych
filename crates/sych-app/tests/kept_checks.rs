//! End-to-end replay tests for kept regression checks (`#362`):
//! - Three-revision lifecycle (reproduced -> fixed -> reintroduced with zero discovery candidates)
//! - Stale baseline, flaky head, and per-review budget exhaustion classification
//! - Unrelated diffs, retired checks, fork/disabled/revoked-profile refusal, and shell safety

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::iter::repeat_n;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sych_adapters::execution::{IsolatedRunner, SideRunOutput, SideRunRequest};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::review::Request;
use sych_app::{render, report_view, review, storage};
use sych_core::config::{Execution, ExecutionProfile, ProfileArg};
use sych_core::invariants::{FocusedTestSpec, InvariantDomain};
use sych_core::kept_checks::{
    KeptCheck, KeptCheckInconclusiveReason, KeptCheckReplayStatus, KeptCheckSkipReason,
    KeptCheckState, KeptScenario, canonical_dedup_key,
};
use sych_core::publication::{SummaryContext, render_summary};
use sych_core::runtime_decision::{ComparisonPolicy, RuntimeExpectation};
use sych_core::{
    CiFormat, FindingId, KeptCheckId, Recommendation, Redactor, ResultId, ReviewDepthMode, RunId,
    SchemaVersion, Severity, SourceSide, Support, Timestamp, sha256,
};
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

const TEST_IMAGE: &str =
    "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

fn commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn store_in(dir: &Path) -> StoreConfig {
    let store = StoreConfig {
        database: Database::Sqlite(dir.join("sych.db")),
        artifacts: dir.join("artifacts"),
    };
    storage::block_on(Storage::migrate(&store))
        .expect("runtime")
        .expect("migrate");
    store
}

fn payment_expectations() -> Vec<RuntimeExpectation> {
    vec![RuntimeExpectation::EventCountEquals {
        observation_id: "payment".into(),
        event_name: "charge_created".into(),
        expected_count: 1,
    }]
}

fn payment_execution(enabled: bool, allowed: bool, max_kept: Option<u32>) -> Execution {
    let allowed_profiles = if allowed {
        vec!["idempotency-obs".into()]
    } else {
        Vec::new()
    };
    Execution {
        enabled,
        allowed_profiles,
        profiles: BTreeMap::from([(
            "idempotency-obs".into(),
            ExecutionProfile {
                image: TEST_IMAGE.into(),
                executable: "/bin/sh".into(),
                args: vec![ProfileArg::Literal("scripts/observe.sh".into())],
                timeout_seconds: 60,
                report: Some(CiFormat::RuntimeObservation),
                memory_mb: 512,
                cpu_millis: 1000,
                pids: 64,
                compare_base: true,
                structured_observations: true,
                seed: Some("default-seed".into()),
                stability: Some(ComparisonPolicy::default()),
                expectations: payment_expectations(),
                typed_checks: None,
                environment_recipe: None,
                platform: None,
            },
        )]),
        max_kept_checks_per_review: max_kept,
        max_kept_check_seconds: Some(180),
        remote_dispatch: None,
    }
}

fn charge_obs_json(charge_events: usize) -> String {
    let list = repeat_n("\"charge_created\"", charge_events)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"schema_version":1,"scenario_id":"dup_webhook","observations":[{{"id":"payment","exit_code":0,"scalars":{{"charges":{charge_events}}},"events":[{list}]}}]}}"#
    )
}

fn sample_check(name: &str, action: &str, state: KeptCheckState) -> KeptCheck {
    let scenario = KeptScenario {
        schema_version: SchemaVersion,
        focused_test: FocusedTestSpec {
            name: name.into(),
            domain: InvariantDomain::Idempotency,
            invariant_statement: "duplicate payment webhook creates at most one charge".into(),
            setup: "seed pending order 1001".into(),
            action: action.into(),
            expected_events: vec!["charge_created".into()],
            target_tests: vec!["test_duplicate_payment_webhook".into()],
        },
        expectations: payment_expectations(),
        policy: ComparisonPolicy::default(),
        seed: Some("kept-seed-42".into()),
    };
    let scope_paths = vec!["src/payments/webhook.rs".into()];
    KeptCheck {
        schema_version: SchemaVersion,
        check_id: KeptCheckId::new_v7(),
        repository_id: 1,
        access_scope: "github.com/acme/payments".into(),
        dedup_key: canonical_dedup_key("idempotency-obs", &scenario, &scope_paths),
        state,
        title: "Duplicate payment webhook creates two charges".into(),
        profile_name: "idempotency-obs".into(),
        profile_image_digest: TEST_IMAGE.into(),
        scenario,
        scope_paths,
        source_change_id: Some(7),
        source_change_number: Some(42),
        source_head_oid: "sha1:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        source_base_oid: "sha1:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
        source_run_id: RunId::new_v7(),
        source_result_id: ResultId::new_v7(),
        source_finding_id: FindingId::new_v7(),
        source_fingerprint: sha256(b"fp-dup-webhook"),
        created_by: "lead".into(),
        created_at: Timestamp::from_second(1_800_000_000).expect("ts"),
        retired_by: None,
        retired_reason: None,
        retired_at: None,
    }
}

struct CapturedCall {
    argv: Vec<String>,
    seed: Option<String>,
    spec_name: Option<String>,
}

struct ScriptedObsRunner {
    base: Mutex<VecDeque<usize>>,
    head: Mutex<VecDeque<usize>>,
    calls: AtomicUsize,
    captured: Mutex<Vec<CapturedCall>>,
}

impl ScriptedObsRunner {
    fn new(base: &[usize], head: &[usize]) -> Arc<Self> {
        Arc::new(Self {
            base: Mutex::new(base.iter().copied().collect()),
            head: Mutex::new(head.iter().copied().collect()),
            calls: AtomicUsize::new(0),
            captured: Mutex::new(Vec::new()),
        })
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl IsolatedRunner for ScriptedObsRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let seed = req
            .env
            .iter()
            .find(|(k, _)| k == "SYCH_OBSERVATION_SEED")
            .map(|(_, v)| v.clone());
        self.captured.lock().expect("lock").push(CapturedCall {
            argv: req.argv.to_vec(),
            seed,
            spec_name: req.spec.map(|s| s.name.clone()),
        });
        let count = match req.side {
            SourceSide::DiffBase => self.base.lock().expect("lock").pop_front().unwrap_or(1),
            SourceSide::Head => self.head.lock().expect("lock").pop_front().unwrap_or(1),
            SourceSide::TargetTip => unreachable!(),
        };
        Ok(SideRunOutput {
            stdout: charge_obs_json(count),
            exit: None,
            left_out: 0,
            artifacts: Vec::new(),
        })
    }
}

fn summary_text(rep: &render::Report) -> String {
    let ctx = SummaryContext {
        marker: "<!-- sych -->",
        repo: Some("acme/payments"),
        head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        base_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        result_url: None,
        duration_seconds: Some(2),
        earlier: &[],
    };
    render_summary(&rep.review_result, &[], &ctx)
}

fn run_replay(
    repo: &Path,
    base: &str,
    head: &str,
    fork: bool,
    exec: Execution,
    kept_checks: Vec<KeptCheck>,
    runner: Arc<dyn IsolatedRunner>,
) -> render::Report {
    let store_dir = TempDir::new().expect("store");
    let mut req = Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: base.into(),
            head: head.into(),
            diff_base: None,
            fork,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.depth = Some(ReviewDepthMode::Standard);
    req.execution = Some(exec);
    req.isolated_runner = Some(runner);
    req.kept_checks = kept_checks;
    review::run_with_candidates(&req, Some(store_in(store_dir.path())))
        .expect("review completes")
        .report
}

/// AC 2: Three-revision fixture (reproduced bug -> fix passes -> later PR reintroduces bug)
/// caught independently of model discovery (`ModelSelection::Fake` returns 0 candidates).
#[test]
fn three_revision_lifecycle_reproduces_fixes_and_reintroduces_without_discovery() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn handle_webhook(id: &str) -> usize { let _ = id; 1 }\n",
        "base: idempotent webhook",
    );
    let rev1_bug = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn handle_webhook(id: &str) -> usize { let _ = id; 2 }\n",
        "rev1: duplicate charge regression",
    );
    let rev2_fix = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn handle_webhook(id: &str) -> usize { if id.is_empty() { 0 } else { 1 } }\n",
        "rev2: restore idempotency guard",
    );
    let rev3_reintroduced = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn handle_webhook(id: &str) -> usize { if id.is_empty() { 0 } else { 2 } }\n",
        "rev3: later PR reintroduces duplicate charge",
    );
    let check = sample_check(
        "duplicate_webhook_idempotency",
        "deliver twice",
        KeptCheckState::Active,
    );

    let first = run_replay(
        repo.path(),
        &base,
        &rev1_bug,
        false,
        payment_execution(true, true, None),
        vec![check.clone()],
        ScriptedObsRunner::new(&[1, 1], &[2, 2]),
    );
    assert_eq!(
        first.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::ReintroducedRegression
    );

    // Rev 2 (fix): replayed check passes with zero reintroduced findings.
    let fixed = run_replay(
        repo.path(),
        &base,
        &rev2_fix,
        false,
        payment_execution(true, true, None),
        vec![check.clone()],
        ScriptedObsRunner::new(&[1, 1], &[1]),
    );
    assert_eq!(
        fixed.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::Passed
    );
    assert_eq!(fixed.review_result.findings, Vec::new());

    // Rev 3 (later PR): ModelSelection::Fake emits 0 discovery candidates, yet replay catches it.
    let third = run_replay(
        repo.path(),
        &rev2_fix,
        &rev3_reintroduced,
        false,
        payment_execution(true, true, None),
        vec![check.clone()],
        ScriptedObsRunner::new(&[1, 1], &[2, 2]),
    );
    let r3 = &third.review_result;
    assert_eq!(
        r3.kept_check_results[0].status,
        KeptCheckReplayStatus::ReintroducedRegression
    );
    assert_eq!(r3.recommendation, Recommendation::AttentionRequired);
    assert_eq!(r3.findings.len(), 1);
    let finding = &r3.findings[0];
    assert_eq!(finding.severity, Severity::High);
    assert_eq!(finding.support, Support::ExecutedCounterexample);
    let origin = finding.kept_check.as_ref().expect("kept_check provenance");
    assert_eq!(origin.check_id, check.check_id);
    assert_eq!(origin.source_change_number, Some(42));
    assert_eq!(origin.source_finding_id, check.source_finding_id);
    assert!(finding.title.contains("PR #42"), "{}", finding.title);

    let (view, _) = report_view::build(&third, repo.path(), Redactor::builtin());
    assert_eq!(view.kept_check_results.len(), 1);
    let md = render::markdown(&third, &view);
    assert!(md.contains("## Kept regression checks"), "{md}");
    assert!(md.contains("REINTRODUCED_REGRESSION"), "{md}");
    assert!(md.contains("PR #42"), "{md}");

    let gh = summary_text(&third);
    assert!(gh.contains("#### Kept regression checks"), "{gh}");
    assert!(gh.contains("PR #42"), "{gh}");
}

/// AC 3: Stale baseline, flaky head, and budget exhaustion are classified explicitly and never
/// misreported as a pass or a reintroduced regression.
#[test]
fn stale_baseline_flaky_head_and_budget_exhaustion_are_classified_honestly() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn f() -> usize { 1 }\n",
        "b",
    );
    let head = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn f() -> usize { 2 }\n",
        "h",
    );
    let check1 = sample_check("dup_1", "deliver twice", KeptCheckState::Active);

    let stale = run_replay(
        repo.path(),
        &base,
        &head,
        false,
        payment_execution(true, true, None),
        vec![check1.clone()],
        ScriptedObsRunner::new(&[2, 2], &[2, 2]),
    );
    assert_eq!(
        stale.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::StaleBaseline
    );
    assert_eq!(stale.review_result.findings, Vec::new());

    let flaky = run_replay(
        repo.path(),
        &base,
        &head,
        false,
        payment_execution(true, true, None),
        vec![check1.clone()],
        ScriptedObsRunner::new(&[1, 1], &[2, 1, 2]),
    );
    assert_eq!(
        flaky.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::Inconclusive {
            reason: KeptCheckInconclusiveReason::FlakyHead,
        }
    );
    assert_eq!(flaky.review_result.findings, Vec::new());
    assert!(
        flaky
            .review_result
            .unresolved_questions
            .iter()
            .any(|g| g.contains("KEPT_CHECK_INCONCLUSIVE")),
        "{:?}",
        flaky.review_result.unresolved_questions
    );

    let check2 = sample_check("dup_2", "deliver thrice", KeptCheckState::Active);
    let budget_runner = ScriptedObsRunner::new(&[1, 1, 1, 1], &[1, 1]);
    let budgeted = run_replay(
        repo.path(),
        &base,
        &head,
        false,
        payment_execution(true, true, Some(1)),
        vec![check1, check2],
        Arc::clone(&budget_runner) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(
        budget_runner.count(),
        3,
        "only 1st check (2 base + 1 head) runs"
    );
    assert_eq!(
        budgeted.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::Passed
    );
    assert_eq!(
        budgeted.review_result.kept_check_results[1].status,
        KeptCheckReplayStatus::Skipped {
            reason: KeptCheckSkipReason::BudgetExhausted,
        }
    );
}

/// AC 4: Unrelated diffs and retired checks execute nothing; forks, disabled execution, and
/// revoked profiles execute nothing and record explicit skips; shell metacharacters never enter argv.
#[test]
fn unrelated_diff_retired_check_execution_controls_and_shell_injection_safety() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    let base = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn f() -> usize { 1 }\n",
        "b",
    );
    let docs = commit(repo.path(), "README.md", "# Docs\n", "docs");
    let code = commit(
        repo.path(),
        "src/payments/webhook.rs",
        "pub fn f() -> usize { 1 + 0 }\n",
        "c",
    );
    let active = sample_check("dup_check", "deliver twice", KeptCheckState::Active);
    let retired = sample_check("retired_check", "deliver twice", KeptCheckState::Retired);

    let r0 = ScriptedObsRunner::new(&[1], &[1]);
    let unrelated = run_replay(
        repo.path(),
        &base,
        &docs,
        false,
        payment_execution(true, true, None),
        vec![active.clone()],
        Arc::clone(&r0) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(r0.count(), 0);
    assert_eq!(unrelated.review_result.kept_check_results, Vec::new());
    assert!(!summary_text(&unrelated).contains("Kept regression checks"));

    let r_ret = ScriptedObsRunner::new(&[1], &[1]);
    let rep_ret = run_replay(
        repo.path(),
        &docs,
        &code,
        false,
        payment_execution(true, true, None),
        vec![retired],
        Arc::clone(&r_ret) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(r_ret.count(), 0);
    assert_eq!(rep_ret.review_result.kept_check_results, Vec::new());

    let refuse_cases = [
        (true, true, true, KeptCheckSkipReason::ForkRefused),
        (false, false, true, KeptCheckSkipReason::ExecutionDisabled),
        (false, true, false, KeptCheckSkipReason::ProfileRevoked),
    ];
    for (fork, enabled, allowed, expected) in refuse_cases {
        let runner = ScriptedObsRunner::new(&[1], &[1]);
        let rep = run_replay(
            repo.path(),
            &docs,
            &code,
            fork,
            payment_execution(enabled, allowed, None),
            vec![active.clone()],
            Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
        );
        assert_eq!(runner.count(), 0);
        assert_eq!(
            rep.review_result.kept_check_results[0].status,
            KeptCheckReplayStatus::Skipped { reason: expected }
        );
    }

    let evil_name = "$(touch /tmp/pwned); rm -rf /";
    let evil = sample_check(evil_name, "; id && cat /etc/passwd", KeptCheckState::Active);
    let r_evil = ScriptedObsRunner::new(&[1, 1], &[1]);
    let rep_evil = run_replay(
        repo.path(),
        &docs,
        &code,
        false,
        payment_execution(true, true, None),
        vec![evil],
        Arc::clone(&r_evil) as Arc<dyn IsolatedRunner>,
    );
    assert_eq!(
        rep_evil.review_result.kept_check_results[0].status,
        KeptCheckReplayStatus::Passed
    );
    let calls = r_evil.captured.lock().expect("lock");
    assert_eq!(calls.len(), 3);
    for call in calls.iter() {
        assert_eq!(call.argv, vec!["/bin/sh", "scripts/observe.sh"]);
        assert_eq!(call.seed.as_deref(), Some("kept-seed-42"));
        assert_eq!(call.spec_name.as_deref(), Some(evil_name));
    }
}
