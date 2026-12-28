//! End-to-end integration tests for `#368`: multi-round runtime stability classification,
//! clean-seed workspace resets, cooperative cancellation, `ExecutedCounterexample` gating,
//! offline sequence replay, `#361` stage fixtures, and measured execution overhead.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use sych_adapters::execution::{
    IsolatedRunner, RepeatedScenarioInput, SideRunOutput, SideRunRequest,
    materialize_fresh_workspace, run_repeated_scenario,
};
use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_app::args::{Comparison, ModelSelection, Switch};
use sych_app::review::{self, Request};
use sych_app::{render, report_view, storage};
use sych_core::analysis::Context;
use sych_core::config::{CheckRequest, Execution, ExecutionProfile, ProfileArg};
use sych_core::runtime_decision::{
    ComparisonPolicy, InconclusiveReason, RuntimeExpectation, RuntimeVerdict, SavedRoundSequence,
    replay_runtime_decision,
};
use sych_core::runtime_obs::ScalarValue;
use sych_core::{CiFormat, Redactor, ReviewLanguage, SourceSide};
use sych_storage::{Database, Storage, StoreConfig};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn init_repo(dir: &Path) {
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(dir.join("order.txt"), "discount=10\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    fs::write(dir.join("order.txt"), "discount=0\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "head"]);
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

fn stability_execution(
    policy: ComparisonPolicy,
    expectations: Vec<RuntimeExpectation>,
) -> Execution {
    Execution {
        enabled: true,
        allowed_profiles: vec!["checkout-obs".into()],
        profiles: BTreeMap::from([(
            "checkout-obs".into(),
            ExecutionProfile {
                image: "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                    .into(),
                executable: "/bin/sh".into(),
                args: vec![ProfileArg::Literal("scripts/observe.sh".into())],
                timeout_seconds: 60,
                report: Some(CiFormat::RuntimeObservation),
                memory_mb: 512,
                cpu_millis: 1000,
                pids: 64,
                compare_base: true,
                structured_observations: true,
                seed: Some("clean-seed-v1".into()),
                stability: Some(policy),
                expectations,
                typed_checks: None,
                environment_recipe: None,
                platform: None,
            },
        )]),
        max_kept_checks_per_review: None,
        max_kept_check_seconds: None,
        remote_dispatch: None,
    }
}

fn obs_json(total: i64, round_ts: &str) -> String {
    format!(
        r#"{{"schema_version":1,"scenario_id":"checkout","observations":[{{"id":"order-1","exit_code":0,"scalars":{{"order_total":{total},"timestamp":"{round_ts}"}},"events":["price","create"]}}]}}"#
    )
}

type RoundTrace = (SourceSide, Option<String>, Option<String>);

struct SequenceRunner {
    base: Mutex<VecDeque<i64>>,
    head: Mutex<VecDeque<i64>>,
    calls: AtomicUsize,
    materialize: bool,
    cancel_after_first: Option<Arc<AtomicBool>>,
    seen_rounds: Mutex<Vec<RoundTrace>>,
}

impl SequenceRunner {
    fn new(base: &[i64], head: &[i64]) -> Arc<Self> {
        Arc::new(Self {
            base: Mutex::new(base.iter().copied().collect()),
            head: Mutex::new(head.iter().copied().collect()),
            calls: AtomicUsize::new(0),
            materialize: false,
            cancel_after_first: None,
            seen_rounds: Mutex::new(Vec::new()),
        })
    }
}

impl IsolatedRunner for SequenceRunner {
    fn run_side(&self, req: &SideRunRequest<'_>) -> Result<SideRunOutput, String> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let round_env = req
            .env
            .iter()
            .find(|(k, _)| k == "SYCH_OBSERVATION_ROUND")
            .map(|(_, v)| v.clone());
        let seed_env = req
            .env
            .iter()
            .find(|(k, _)| k == "SYCH_OBSERVATION_SEED")
            .map(|(_, v)| v.clone());
        self.seen_rounds
            .lock()
            .expect("lock")
            .push((req.side, round_env, seed_env));

        if self.materialize {
            let (_dir, _root, workspace, _left_out) =
                materialize_fresh_workspace(req.snapshot, req.side)?;
            let marker = workspace.join("round_state.marker");
            assert!(
                !marker.exists(),
                "round {n} observed leftover state from an earlier round"
            );
            fs::write(&marker, format!("dirty-round-{n}")).map_err(|e| e.to_string())?;
        }

        if let Some(flag) = &self.cancel_after_first {
            flag.store(true, Ordering::SeqCst);
        }

        let val = match req.side {
            SourceSide::DiffBase => self.base.lock().expect("lock").pop_front().unwrap_or(900),
            SourceSide::Head => self.head.lock().expect("lock").pop_front().unwrap_or(900),
            SourceSide::TargetTip => unreachable!(),
        };
        Ok(SideRunOutput {
            stdout: obs_json(val, &format!("2026-12-26T00:00:{n:02}Z")),
            exit: None,
            left_out: 0,
            artifacts: Vec::new(),
        })
    }
}

fn run_review_with(
    repo: &Path,
    store_dir: &Path,
    exec: Execution,
    runner: Arc<dyn IsolatedRunner>,
    cancel_flag: Option<Arc<AtomicBool>>,
) -> render::Report {
    let mut req = Request::new(
        Comparison {
            repo: repo.to_path_buf(),
            base: "HEAD~1".into(),
            head: "HEAD".into(),
            diff_base: None,
            fork: false,
        },
        Some(ModelSelection::Fake),
    );
    req.semantic = Switch::Off;
    req.execution = Some(exec);
    req.isolated_runner = Some(runner);
    req.cancel_flag = cancel_flag;
    review::run_with_candidates(&req, Some(store_in(store_dir)))
        .expect("review completes")
        .report
}

#[test]
fn table_driven_review_e2e_verdicts_and_counterexample_gating() {
    struct Case<'a> {
        name: &'a str,
        base: &'a [i64],
        head: &'a [i64],
        expectations: Vec<RuntimeExpectation>,
        verdict: RuntimeVerdict,
        admits_counterexample: bool,
        base_attempts: u32,
        head_attempts: u32,
    }

    let dir = tempfile::tempdir().expect("repo");
    init_repo(dir.path());
    let assert_900 = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];
    let policy = ComparisonPolicy {
        eligible_volatile_fields: vec!["timestamp".into()],
        ..ComparisonPolicy::default()
    };

    let cases = [
        Case {
            name: "confirmed regression",
            base: &[900, 900],
            head: &[1000, 1000],
            expectations: assert_900.clone(),
            verdict: RuntimeVerdict::ConfirmedRegression,
            admits_counterexample: true,
            base_attempts: 2,
            head_attempts: 2,
        },
        Case {
            name: "pre-existing failure",
            base: &[1000, 1000],
            head: &[1000],
            expectations: assert_900.clone(),
            verdict: RuntimeVerdict::PreExistingFailure,
            admits_counterexample: false,
            base_attempts: 2,
            head_attempts: 1,
        },
        Case {
            name: "stable change without expectation",
            base: &[900, 900],
            head: &[1000, 1000],
            expectations: Vec::new(),
            verdict: RuntimeVerdict::StableChangeNoRegression,
            admits_counterexample: false,
            base_attempts: 2,
            head_attempts: 2,
        },
        Case {
            name: "flaky head",
            base: &[900, 900],
            head: &[1000, 900, 1000, 900],
            expectations: assert_900.clone(),
            verdict: RuntimeVerdict::FlakyHead,
            admits_counterexample: false,
            base_attempts: 2,
            head_attempts: 4,
        },
        Case {
            name: "flaky base",
            base: &[900, 950, 900, 950],
            head: &[900],
            expectations: assert_900,
            verdict: RuntimeVerdict::FlakyBase,
            admits_counterexample: false,
            base_attempts: 4,
            head_attempts: 0,
        },
    ];

    for c in cases {
        let store_dir = tempfile::tempdir().expect("store");
        let exec = stability_execution(policy.clone(), c.expectations);
        let runner = SequenceRunner::new(c.base, c.head);
        let report = run_review_with(dir.path(), store_dir.path(), exec, runner, None);
        assert_eq!(report.runtime_decisions.len(), 1, "{}", c.name);
        let decision = &report.runtime_decisions[0];
        assert_eq!(decision.verdict, c.verdict, "{}", c.name);
        assert_eq!(decision.base_attempts, c.base_attempts, "{}", c.name);
        assert_eq!(decision.head_attempts, c.head_attempts, "{}", c.name);

        let mut ctx = Context::new(ReviewLanguage::En);
        let admitted = ctx.add_runtime_decision_evidence(decision, &report.evidence);
        assert_eq!(admitted, c.admits_counterexample, "{}", c.name);
        assert_eq!(
            ctx.has_any_executed_counterexample(),
            c.admits_counterexample,
            "{}",
            c.name
        );

        let (view, _) = report_view::build(&report, dir.path(), Redactor::builtin());
        assert_eq!(view.runtime_decisions.len(), 1);
        let md = render::markdown(&report, &view);
        assert!(md.contains("### Stability decisions"), "{md}");
    }
}

#[test]
fn stateful_fixture_resets_cleanly_between_rounds_with_zero_state_leak() {
    let dir = tempfile::tempdir().expect("repo");
    init_repo(dir.path());
    let store_dir = tempfile::tempdir().expect("store");
    let policy = ComparisonPolicy {
        eligible_volatile_fields: vec!["timestamp".into()],
        ..ComparisonPolicy::default()
    };
    let exec = stability_execution(
        policy,
        vec![RuntimeExpectation::ScalarEquals {
            observation_id: "order-1".into(),
            field: "order_total".into(),
            expected: ScalarValue::Integer(900),
        }],
    );
    let runner = Arc::new(SequenceRunner {
        base: Mutex::new(VecDeque::from([900, 900])),
        head: Mutex::new(VecDeque::from([1000, 1000])),
        calls: AtomicUsize::new(0),
        materialize: true,
        cancel_after_first: None,
        seen_rounds: Mutex::new(Vec::new()),
    });
    let report = run_review_with(
        dir.path(),
        store_dir.path(),
        exec,
        Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
        None,
    );
    assert_eq!(
        report.runtime_decisions[0].verdict,
        RuntimeVerdict::ConfirmedRegression
    );
    let seen = runner.seen_rounds.lock().expect("lock");
    assert_eq!(
        *seen,
        vec![
            (
                SourceSide::DiffBase,
                Some("1".into()),
                Some("clean-seed-v1".into())
            ),
            (
                SourceSide::DiffBase,
                Some("2".into()),
                Some("clean-seed-v1".into())
            ),
            (
                SourceSide::Head,
                Some("1".into()),
                Some("clean-seed-v1".into())
            ),
            (
                SourceSide::Head,
                Some("2".into()),
                Some("clean-seed-v1".into())
            ),
        ]
    );
}

#[test]
fn cooperative_cancellation_stops_repeated_rounds_immediately() {
    let dir = tempfile::tempdir().expect("repo");
    init_repo(dir.path());
    let store_dir = tempfile::tempdir().expect("store");
    let cancel = Arc::new(AtomicBool::new(false));
    let exec = stability_execution(ComparisonPolicy::default(), Vec::new());
    let runner = Arc::new(SequenceRunner {
        base: Mutex::new(VecDeque::from([900, 900])),
        head: Mutex::new(VecDeque::from([900])),
        calls: AtomicUsize::new(0),
        materialize: false,
        cancel_after_first: Some(Arc::clone(&cancel)),
        seen_rounds: Mutex::new(Vec::new()),
    });
    let report = run_review_with(
        dir.path(),
        store_dir.path(),
        exec,
        Arc::clone(&runner) as Arc<dyn IsolatedRunner>,
        Some(cancel),
    );
    assert_eq!(
        runner.calls.load(Ordering::SeqCst),
        1,
        "cancellation during round 1 must start zero further rounds"
    );
    assert_eq!(
        report.runtime_decisions[0].verdict,
        RuntimeVerdict::Inconclusive {
            reason: InconclusiveReason::Cancelled,
        }
    );
}

#[derive(Deserialize)]
struct StageFixtureSuite {
    schema_version: u32,
    cases: Vec<StageFixtureCase>,
}

#[derive(Deserialize)]
struct StageFixtureCase {
    id: String,
    expected_verdict: RuntimeVerdict,
    expected_masked: usize,
    expected_refused_masks: usize,
    expected_violations: usize,
    sequence: SavedRoundSequence,
}

#[test]
fn offline_replay_matches_live_decision_and_validates_stage_fixtures() {
    let dir = tempfile::tempdir().expect("repo");
    init_repo(dir.path());
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let policy = ComparisonPolicy {
        eligible_volatile_fields: vec!["timestamp".into()],
        ..ComparisonPolicy::default()
    };
    let expectations = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];
    let exec = stability_execution(policy.clone(), expectations.clone());
    let runner = SequenceRunner::new(&[900, 900], &[1000, 1000]);
    let live = run_repeated_scenario(&RepeatedScenarioInput {
        snapshot: &snap,
        execution: &exec,
        check: &CheckRequest {
            profile: "checkout-obs".into(),
            params: BTreeMap::new(),
        },
        spec: None,
        typed_checks: None,
        policy: &policy,
        expectations: &expectations,
        redactor: Redactor::builtin(),
        runner: runner.as_ref(),
        cancel: None,
    })
    .expect("repeated scenario");

    let serialized = serde_json::to_string_pretty(&live.sequence).expect("serialize");
    let restored: SavedRoundSequence = serde_json::from_str(&serialized).expect("deserialize");
    let replayed = replay_runtime_decision(&restored);
    assert_eq!(replayed, live.decision);

    let mut total_cases = 0usize;
    for rel in [
        "eval/quality/stages/runtime-stability-v1.json",
        "eval/quality/stages/runtime-stability-flaky-v1.json",
    ] {
        let fixture_path = repo_root().join(rel);
        let fixture_text = fs::read_to_string(&fixture_path).expect("read fixture suite");
        let suite: StageFixtureSuite = serde_json::from_str(&fixture_text).expect("parse fixture");
        assert_eq!(suite.schema_version, 1);
        total_cases += suite.cases.len();
        for case in suite.cases {
            let decision = replay_runtime_decision(&case.sequence);
            assert_eq!(decision.verdict, case.expected_verdict, "{}", case.id);
            let masked = decision.masked_fields.iter().filter(|m| m.masked).count();
            let refused = decision.masked_fields.iter().filter(|m| !m.masked).count();
            assert_eq!(masked, case.expected_masked, "{}", case.id);
            assert_eq!(refused, case.expected_refused_masks, "{}", case.id);
            assert_eq!(
                decision.violated_expectations.len(),
                case.expected_violations,
                "{}",
                case.id
            );
        }
    }
    assert!(total_cases >= 9);
}

#[test]
fn measure_stability_overhead() {
    let dir = tempfile::tempdir().expect("repo");
    init_repo(dir.path());
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: dir.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    let policy = ComparisonPolicy {
        eligible_volatile_fields: vec!["timestamp".into()],
        ..ComparisonPolicy::default()
    };
    let expectations = vec![RuntimeExpectation::ScalarEquals {
        observation_id: "order-1".into(),
        field: "order_total".into(),
        expected: ScalarValue::Integer(900),
    }];
    let exec = stability_execution(policy.clone(), expectations.clone());

    let run_case = |base: &[i64], head: &[i64]| {
        let runner = Arc::new(SequenceRunner {
            base: Mutex::new(base.iter().copied().collect()),
            head: Mutex::new(head.iter().copied().collect()),
            calls: AtomicUsize::new(0),
            materialize: true,
            cancel_after_first: None,
            seen_rounds: Mutex::new(Vec::new()),
        });
        let started = Instant::now();
        let out = run_repeated_scenario(&RepeatedScenarioInput {
            snapshot: &snap,
            execution: &exec,
            check: &CheckRequest {
                profile: "checkout-obs".into(),
                params: BTreeMap::new(),
            },
            spec: None,
            typed_checks: None,
            policy: &policy,
            expectations: &expectations,
            redactor: Redactor::builtin(),
            runner: runner.as_ref(),
            cancel: None,
        })
        .expect("run");
        (out.decision, started.elapsed())
    };

    let (stable_decision, stable_elapsed) = run_case(&[900, 900], &[900]);
    assert_eq!(stable_decision.verdict, RuntimeVerdict::StableEqual);
    assert_eq!(
        (stable_decision.base_attempts, stable_decision.head_attempts),
        (2, 1)
    );

    let (unstable_decision, unstable_elapsed) = run_case(&[900, 900], &[1000, 900, 1000, 900]);
    assert_eq!(unstable_decision.verdict, RuntimeVerdict::FlakyHead);
    assert_eq!(
        (
            unstable_decision.base_attempts,
            unstable_decision.head_attempts
        ),
        (2, 4)
    );
    eprintln!(
        "STABILITY_OVERHEAD stable_rounds=3 stable_ms={:.2} unstable_rounds=6 unstable_ms={:.2}",
        stable_elapsed.as_secs_f64() * 1000.0,
        unstable_elapsed.as_secs_f64() * 1000.0,
    );
}
