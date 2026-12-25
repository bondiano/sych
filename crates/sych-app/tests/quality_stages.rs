//! End-to-end integration tests for `#361`: stage-isolated quality evaluation (discovery,
//! verification, deduplication), versioned stage inputs, per-defect stage attribution,
//! spend caps, threshold calibration and CI gate verdicts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use sych_core::config::parse_yaml;
use sych_core::decode;
use sych_core::eval_quality::{
    ComparisonVerdict, EvalComparisonDocument, EvalStage, EvalThresholds, LossStage,
};
use tempfile::TempDir;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sych_bin() -> &'static str {
    env!("CARGO_BIN_EXE_sych")
}

fn copy_pr_config(dir: &Path) -> PathBuf {
    let dst = dir.join("config-pr.yaml");
    fs::copy(root().join("eval/quality/stages/config-pr.yaml"), &dst).expect("copy config-pr.yaml");
    let migrated = Command::new(sych_bin())
        .current_dir(root())
        .args(["db", "migrate", "--config", dst.to_str().expect("cfg")])
        .output()
        .expect("migrate temp sqlite db");
    assert!(
        migrated.status.success(),
        "db migrate failed:\nstderr: {}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    dst
}

fn run_verification_measure(cfg: &Path, script: &Path, out: &Path, extra: &[&str]) {
    let mut cmd = Command::new(sych_bin());
    cmd.current_dir(root()).args([
        "eval",
        "measure",
        "--suite",
        "eval/quality/dev",
        "--config",
        cfg.to_str().expect("cfg"),
        "--stage",
        "verification",
        "--stage-input",
        "eval/quality/stages/verification-v1.json",
        "--provider-script",
        script.to_str().expect("script"),
        "--semantic",
        "off",
        "--output",
        out.to_str().expect("out"),
    ]);
    cmd.args(extra);
    let res = cmd.output().expect("run eval measure");
    assert!(
        res.status.success(),
        "eval measure failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
}

fn run_compare(base: &Path, cand: &Path, out: &Path, extra: &[&str]) -> Output {
    let mut cmd = Command::new(sych_bin());
    cmd.current_dir(root()).args([
        "eval",
        "compare",
        base.to_str().expect("base"),
        cand.to_str().expect("cand"),
        "--thresholds",
        "eval/quality/stages/thresholds-pr-v1.yaml",
        "--output",
        out.to_str().expect("out"),
    ]);
    cmd.args(extra);
    cmd.output().expect("run eval compare")
}

#[test]
fn go_caller_guard_and_rust_singleton_pairs_replay_production_verifier_with_zero_discovery_calls() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = copy_pr_config(dir.path());
    let out = dir.path().join("verification.json");
    let script = root().join("eval/quality/stages/scripted-pr-v1.json");
    run_verification_measure(&cfg, &script, &out, &["--revision", "test-sha-1"]);

    let report: Value =
        serde_json::from_str(&fs::read_to_string(&out).expect("report")).expect("json");
    assert_eq!(report["stage"], "verification");
    assert_eq!(report["summary"]["discovery_attempts"], 0);
    assert!(
        report["summary"]["verifier_attempts"].as_u64().unwrap_or(0) >= 4,
        "expected production verifier calls across all 4 paired cases: {}",
        report["summary"]
    );
    assert_eq!(report["summary"]["recall"], 1.0);
    assert_eq!(report["summary"]["clean_false_positive_rate"], 0.0);
    assert_eq!(report["summary"]["expected_findings"], 2);
    assert_eq!(report["summary"]["matched_expected"], 2);

    let runs = report["runs"].as_array().expect("runs array");
    assert_eq!(runs.len(), 4);
    for run in runs {
        let id = run["id"].as_str().expect("case id");
        let measured = &run["measured"];
        assert_eq!(
            measured["discovery_attempts"], 0,
            "zero discovery calls for {id}"
        );
        if id.ends_with("-safe") {
            assert_eq!(
                measured["correctness_findings"], 0,
                "safe case {id} should have zero false positives"
            );
        } else {
            assert_eq!(
                measured["matched_expected"], 1,
                "unsafe case {id} should confirm its defect"
            );
        }
    }
}

#[test]
fn dropping_a_known_candidate_pinpoints_defect_id_and_stage() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = copy_pr_config(dir.path());
    let baseline = dir.path().join("base.json");
    let regressed = dir.path().join("regressed.json");
    let dropped_script = dir.path().join("dropped-script.json");
    let comparison_out = dir.path().join("compare.json");
    let summary_md = dir.path().join("summary.md");
    let normal_script = root().join("eval/quality/stages/scripted-pr-v1.json");

    run_verification_measure(&cfg, &normal_script, &baseline, &[]);

    let mut script: Value =
        serde_json::from_str(&fs::read_to_string(&normal_script).expect("script")).expect("json");
    for rule in script["rules"].as_array_mut().expect("rules") {
        if rule["schema_name"] == "candidate_verdicts"
            && rule["all_prompt_contains"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|v| v == "policy.budget_ms == 0 || elapsed_ms < policy.budget_ms")
            })
        {
            rule["reply_json"]["verdicts"][0]["verdict"] = json!("REJECTED");
        }
    }
    fs::write(
        &dropped_script,
        serde_json::to_string_pretty(&script).expect("serialize"),
    )
    .expect("write dropped script");
    run_verification_measure(&cfg, &dropped_script, &regressed, &[]);

    let cmp_out = run_compare(
        &baseline,
        &regressed,
        &comparison_out,
        &["--markdown-summary", summary_md.to_str().expect("md")],
    );
    assert_eq!(
        cmp_out.status.code(),
        Some(1),
        "confirmed drop must exit 1; stderr: {}",
        String::from_utf8_lossy(&cmp_out.stderr)
    );

    let doc: EvalComparisonDocument =
        decode(&fs::read_to_string(&comparison_out).expect("cmp json")).expect("decode");
    assert_eq!(doc.stage, EvalStage::Verification);
    assert!(matches!(
        doc.verdict,
        ComparisonVerdict::RegressionConfirmed { .. }
    ));
    assert_eq!(doc.lost_defects.len(), 1);
    assert_eq!(doc.lost_defects[0].case_id, "rust-singleton-timeout-unsafe");
    assert_eq!(
        doc.lost_defects[0].defect_id,
        "rust-singleton-timeout-unsafe#d1"
    );
    assert_eq!(doc.lost_defects[0].stage, LossStage::VerifierRejected);

    let fluc_out = dir.path().join("fluctuation.json");
    let fluc_cmd = run_compare(
        &baseline,
        &regressed,
        &fluc_out,
        &["--repeat", baseline.to_str().expect("repeat")],
    );
    assert!(fluc_cmd.status.success());
    let fluc_doc: EvalComparisonDocument =
        decode(&fs::read_to_string(&fluc_out).expect("fluc json")).expect("decode");
    assert!(matches!(
        fluc_doc.verdict,
        ComparisonVerdict::IsolatedFluctuation { .. }
    ));

    let md = fs::read_to_string(&summary_md).expect("md");
    assert!(md.contains("REGRESSION_CONFIRMED"));
    assert!(md.contains("rust-singleton-timeout-unsafe#d1"));
    assert!(!md.contains("os.ReadFile"));
}

#[test]
fn deduplication_stage_merges_duplicates_and_preserves_distinct_overlapping_defects() {
    let dir = TempDir::new().expect("tempdir");
    let out = dir.path().join("dedup.json");

    let cmd = Command::new(sych_bin())
        .current_dir(root())
        .args([
            "eval",
            "measure",
            "--suite",
            "eval/quality/dev",
            "--stage",
            "deduplication",
            "--stage-input",
            "eval/quality/stages/deduplication-v1.json",
            "--output",
            out.to_str().expect("out"),
        ])
        .output()
        .expect("dedup measure");
    assert!(
        cmd.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cmd.stderr)
    );

    let report: Value =
        serde_json::from_str(&fs::read_to_string(&out).expect("dedup report")).expect("json");
    assert_eq!(report["stage"], "deduplication");
    assert_eq!(report["totals"]["model_attempts"], 0);
    assert_eq!(report["summary"]["duplicate_collapsed"], 1);
    assert_eq!(report["summary"]["distinct_defects_preserved"], 3);
    assert_eq!(report["summary"]["recall"], 1.0);
    assert_eq!(report["summary"]["errors"], 0);
}

#[test]
fn provider_outage_never_counts_as_pass() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = copy_pr_config(dir.path());
    let baseline = dir.path().join("base.json");
    let outage = dir.path().join("outage.json");
    let normal_script = root().join("eval/quality/stages/scripted-pr-v1.json");
    run_verification_measure(&cfg, &normal_script, &baseline, &[]);

    let outage_script = dir.path().join("outage-script.json");
    fs::write(
        &outage_script,
        json!({
            "schema_version": 1,
            "model_name": "scripted/outage",
            "rules": [
                {
                    "schema_name": "candidate_verdicts",
                    "error": {
                        "kind": "TRANSIENT",
                        "message": "simulated upstream 503 outage",
                        "dispatched": true
                    }
                }
            ]
        })
        .to_string(),
    )
    .expect("outage script");
    run_verification_measure(&cfg, &outage_script, &outage, &[]);

    let outage_cmp = dir.path().join("outage-cmp.json");
    let outage_res = run_compare(&baseline, &outage, &outage_cmp, &[]);
    assert_eq!(outage_res.status.code(), Some(3));
    let outage_doc: EvalComparisonDocument =
        decode(&fs::read_to_string(&outage_cmp).expect("cmp")).expect("decode");
    assert!(matches!(
        outage_doc.verdict,
        ComparisonVerdict::ProviderOutage { .. }
    ));
}

#[test]
fn spend_cap_stops_additional_cases_and_never_counts_as_pass() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = copy_pr_config(dir.path());
    let baseline = dir.path().join("base.json");
    let capped = dir.path().join("capped.json");
    let normal_script = root().join("eval/quality/stages/scripted-pr-v1.json");
    run_verification_measure(&cfg, &normal_script, &baseline, &[]);

    let mut costly: Value =
        serde_json::from_str(&fs::read_to_string(&normal_script).expect("normal")).expect("json");
    for rule in costly["rules"].as_array_mut().expect("rules") {
        rule["reported_cost_micro_usd"] = json!(500);
    }
    let costly_script = dir.path().join("costly-script.json");
    fs::write(&costly_script, costly.to_string()).expect("costly");
    run_verification_measure(
        &cfg,
        &costly_script,
        &capped,
        &["--spend-cap-micro-usd", "100"],
    );

    let capped_report: Value =
        serde_json::from_str(&fs::read_to_string(&capped).expect("capped")).expect("json");
    assert!(
        !capped_report["skipped"]
            .as_array()
            .expect("skipped")
            .is_empty(),
        "spend cap must skip remaining cases"
    );

    let cap_cmp = dir.path().join("cap-cmp.json");
    let cap_res = run_compare(&baseline, &capped, &cap_cmp, &[]);
    assert_ne!(cap_res.status.code(), Some(0), "capped run must never pass");
}

#[test]
fn calibrate_emits_versioned_thresholds() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = copy_pr_config(dir.path());
    let run1 = dir.path().join("r1.json");
    let run2 = dir.path().join("r2.json");
    let thresholds_out = dir.path().join("calibrated.yaml");
    let script = root().join("eval/quality/stages/scripted-pr-v1.json");

    for target in [&run1, &run2] {
        run_verification_measure(&cfg, &script, target, &["--revision", "rev-cal"]);
    }

    let cal = Command::new(sych_bin())
        .current_dir(root())
        .args([
            "eval",
            "calibrate",
            run1.to_str().expect("r1"),
            run2.to_str().expect("r2"),
            "--margin",
            "0.05",
            "--output",
            thresholds_out.to_str().expect("cal"),
        ])
        .output()
        .expect("calibrate");
    assert!(
        cal.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cal.stderr)
    );
    let parsed: EvalThresholds = parse_yaml(
        "calibrated.yaml",
        &fs::read_to_string(&thresholds_out).expect("yaml"),
    )
    .expect("valid EvalThresholds YAML");
    assert_eq!(parsed.calibrated_from_revision.as_deref(), Some("rev-cal"));
    assert!(parsed.stages.contains_key(&EvalStage::Verification));
}

#[test]
fn changed_stages_script_skips_unchanged_stages() {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("docs")).expect("docs");
    fs::create_dir_all(repo.join("crates/sych-app/src/analysis")).expect("analysis");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(repo.join("docs/README.md"), "v1\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);

    fs::write(repo.join("docs/README.md"), "v2\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "docs"]);
    let script = root().join("scripts/eval-changed-stages");
    let docs_only = Command::new("bash")
        .current_dir(&repo)
        .args([script.to_str().expect("script"), "HEAD~1", "HEAD"])
        .output()
        .expect("changed stages");
    assert!(docs_only.status.success());
    assert_eq!(String::from_utf8_lossy(&docs_only.stdout).trim(), "");

    fs::write(
        repo.join("crates/sych-app/src/analysis/verify.rs"),
        "// v\n",
    )
    .expect("write");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "verify"]);
    let verify_only = Command::new("bash")
        .current_dir(&repo)
        .args([script.to_str().expect("script"), "HEAD~1", "HEAD"])
        .output()
        .expect("changed stages");
    assert!(verify_only.status.success());
    assert_eq!(
        String::from_utf8_lossy(&verify_only.stdout).trim(),
        "verification"
    );
}
