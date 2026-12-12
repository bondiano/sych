//! End-to-end regressions for review depth routing (#291):
//! branch matching, change-class escalation, target-tip isolation, GitHub PR & GitLab MR
//! routing, verification unavailable fallback (disabled, refused, fork, runtime Docker failure),
//! budget exhaustion (pre-flight downgrade, exhausted tenant pool + #219 checkpoint reuse,
//! mid-run ledger stop), `#217` `--estimate` reuse, and visibility across
//! JSON/Markdown/HTML/SARIF outputs.

use std::fs;

use serde_json::Value;
use tempfile::TempDir;

#[path = "../fake_model/mod.rs"]
mod fake_model;
mod scm;
mod support;

use support::{
    NOOP_EXEC_YAML, ROUTING_POLICY, commit, git, init_routed_repo, init_two_file_budget_repo,
    review_fake, review_roles, run_sych, skipped_names, write_config,
};

#[test]
fn branch_matching_and_change_class_escalation() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_routed_repo(dir.path(), ROUTING_POLICY);
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");

    // 1. Low-risk feature targeting `develop` -> `fast_static`.
    git(&repo, &["checkout", "-qb", "feat/clean", "develop"]);
    commit(
        &repo,
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        "feat",
    );
    let fast = review_fake(dir.path(), &repo, &cfg, "develop");
    let r = &fast["review_result"]["routing"];
    assert_eq!(r["selected_mode"], "fast_static");
    assert_eq!(r["target_branch"], "develop");
    assert_eq!(r["head_branch"], "feat/clean");
    assert_eq!(r["matched_branch_rule"], "develop");
    assert!(r.get("escalated").is_none());
    let skips = skipped_names(r);
    assert!(skips.contains(&"risk_audit".to_owned()), "{skips:?}");
    assert!(
        skips.contains(&"discovery_expansion".to_owned()),
        "{skips:?}"
    );
    assert!(skips.contains(&"deep_roles".to_owned()), "{skips:?}");

    // 2. Migration escalates `develop` -> `deep_verification` (falls back to `standard`).
    git(&repo, &["checkout", "-qb", "feat/mig", "develop"]);
    commit(
        &repo,
        &[("migrations/001_init.sql", "CREATE TABLE t (id INT);\n")],
        "add migration",
    );
    let mig = review_fake(dir.path(), &repo, &cfg, "develop");
    let r = &mig["review_result"]["routing"];
    assert_eq!(r["requested_mode"], "deep_verification");
    assert_eq!(r["selected_mode"], "standard");
    assert_eq!(r["escalated"], true);
    assert_eq!(r["verification_fallback"], true);
    assert!(
        r["matched_change_classes"]
            .as_array()
            .expect("classes")
            .iter()
            .any(|c| c == "migration")
    );
    assert_eq!(mig["review_result"]["coverage"], "PARTIAL");

    // 3. Swallowed exception in production Python triggers `error_handling` escalation.
    git(&repo, &["checkout", "-qb", "feat/swallow", "develop"]);
    commit(
        &repo,
        &[(
            "src/parse.py",
            "def load(x):\n    try:\n        return int(x)\n    except ValueError:\n        return 0\n",
        )],
        "fallback return",
    );
    let err = review_fake(dir.path(), &repo, &cfg, "develop");
    assert_eq!(
        err["review_result"]["routing"]["requested_mode"],
        "deep_verification"
    );
    assert_eq!(err["review_result"]["routing"]["escalated"], true);
    assert!(
        err["review_result"]["routing"]["matched_change_classes"]
            .as_array()
            .expect("classes")
            .iter()
            .any(|c| c == "error_handling")
    );

    // 4. Custom path glob `payments/**` escalates to `standard`.
    git(&repo, &["checkout", "-qb", "feat/pay", "develop"]);
    commit(
        &repo,
        &[("payments/charge.rs", "pub fn charge() {}\n")],
        "payments",
    );
    let pay = review_fake(dir.path(), &repo, &cfg, "develop");
    assert_eq!(pay["review_result"]["routing"]["selected_mode"], "standard");
    assert_eq!(pay["review_result"]["routing"]["escalated"], true);
}

#[test]
fn target_tip_isolation_prevents_head_from_downgrading_depth() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_routed_repo(dir.path(), ROUTING_POLICY);
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");

    git(&repo, &["checkout", "-qb", "feat/weaken", "main"]);
    commit(
        &repo,
        &[(
            ".sych/config.yaml",
            "schema_version: 1\nreview_depth:\n  default_mode: fast_static\n",
        )],
        "attempt downgrade",
    );
    let weakened = review_fake(dir.path(), &repo, &cfg, "main");
    assert_eq!(
        weakened["review_result"]["routing"]["requested_mode"], "deep_verification",
        "target-tip policy must remain in force; head cannot downgrade itself"
    );
    assert_eq!(
        weakened["review_result"]["routing"]["matched_branch_rule"],
        "main"
    );
    assert_ne!(
        weakened["policy_review"]["diff"]["files"]
            .as_array()
            .expect("policy diff")
            .len(),
        0
    );
}

#[test]
fn verification_unavailable_fallback_policies_and_refused_profiles() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_routed_repo(
        dir.path(),
        r#"schema_version: 1
review_depth:
  default_mode: deep_verification
  verification_profiles: ["missing-profile"]
  on_verification_unavailable: fallback_fast_static
"#,
    );
    git(&repo, &["checkout", "-qb", "feat/change", "main"]);
    commit(
        &repo,
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        "edit",
    );

    let exec_yaml = r"execution:
  enabled: true
  allowed_profiles: [go-test]
  profiles:
    go-test:
      image: alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc
      executable: /bin/true
      args: []
      timeout_seconds: 30
";
    let cfg = write_config(
        dir.path(),
        &model.endpoint,
        3_000_000,
        10_000_000,
        exec_yaml,
    );
    let report = review_fake(dir.path(), &repo, &cfg, "main");
    let r = &report["review_result"]["routing"];
    assert_eq!(r["requested_mode"], "deep_verification");
    assert_eq!(r["selected_mode"], "fast_static");
    assert_eq!(r["verification_fallback"], true);
    let skips = skipped_names(r);
    assert!(
        skips.contains(&"execution:missing-profile".to_owned()),
        "{skips:?}"
    );
    assert!(skips.contains(&"risk_audit".to_owned()), "{skips:?}");
    assert_eq!(report["review_result"]["coverage"], "PARTIAL");
    assert!(
        report["review_result"]["unresolved_questions"]
            .as_array()
            .expect("questions")
            .iter()
            .any(|q| q
                .as_str()
                .is_some_and(|s| s.contains("VERIFICATION_UNAVAILABLE")))
    );
}

#[test]
fn budget_exhaustion_downgrades_deep_and_reuses_checkpoints_when_tenant_exhausted() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_two_file_budget_repo(
        dir.path(),
        r#"schema_version: 1
review_depth:
  default_mode: fast_static
  branches:
    - match: ["main"]
      mode: deep_verification
  min_verification_budget_micro_usd: 50000
  on_budget_exhausted: downgrade
"#,
    );
    let cfg = write_config(
        dir.path(),
        &model.endpoint,
        3_000_000,
        150_000_000,
        NOOP_EXEC_YAML,
    );

    // 1. Pre-flight downgrade below `min_verification_budget_micro_usd` -> `fast_static`.
    let downgraded = review_roles(
        dir.path(),
        &repo,
        &cfg,
        "main",
        &["--max-cost-micro-usd", "10000"],
    );
    let r = &downgraded["review_result"]["routing"];
    assert_eq!(r["requested_mode"], "deep_verification");
    assert_eq!(r["selected_mode"], "fast_static");
    assert_eq!(r["budget_exhausted"], true);
    assert_eq!(
        downgraded["review_result"]["execution_outcome"],
        "LIMIT_REACHED"
    );
    assert_eq!(downgraded["review_result"]["coverage"], "PARTIAL");
    let skips = skipped_names(r);
    assert!(
        skips.contains(&"execution_profiles".to_owned()),
        "{skips:?}"
    );
    assert!(skips.contains(&"deep_roles".to_owned()), "{skips:?}");
    let calls_after_first = model.calls().len();
    assert!(calls_after_first > 0, "cheap_api ran after downgrade");

    // 2. Exhaust `tenant_daily` to exact prior spend: #219 checkpoints still answer at 0 cost.
    let spent = downgraded["review_result"]["usage_summary"]["cost"]["known"]
        .as_u64()
        .expect("known spend");
    assert!(spent > 0, "expected metered spend > 0");
    let exhausted_cfg = write_config(
        dir.path(),
        &model.endpoint,
        spent,
        150_000_000,
        NOOP_EXEC_YAML,
    );
    let reused = review_roles(dir.path(), &repo, &exhausted_cfg, "main", &[]);
    assert_eq!(model.calls().len(), calls_after_first);
    assert_eq!(
        reused["review_result"]["usage_summary"]["reused_calls"],
        calls_after_first as u64
    );
    assert_eq!(reused["review_result"]["routing"]["budget_exhausted"], true);

    // 3. New secret under exhausted tenant pool: 0 new model calls, SEC-SECRET still fires.
    // Split so this test source holds no literal token for scanners, Sych included.
    let synthetic_secret = format!(
        "pub const KEY: &str = \"{}\";\n",
        concat!("AKIA", "IOSFODNN7EXAMPLE")
    );
    commit(
        &repo,
        &[("src/secret.rs", &synthetic_secret)],
        "leak secret",
    );
    let secret_run = review_roles(dir.path(), &repo, &exhausted_cfg, "main", &[]);
    assert_eq!(model.calls().len(), calls_after_first);
    assert!(
        secret_run["review_result"]["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|f| f["rule_id"] == "SEC-SECRET")
    );
    assert_eq!(
        secret_run["review_result"]["execution_outcome"],
        "LIMIT_REACHED"
    );
}

#[test]
fn mid_run_attempt_cap_records_budget_skipped_model_pass() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_two_file_budget_repo(dir.path(), ROUTING_POLICY);
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");

    let mid = review_roles(
        dir.path(),
        &repo,
        &cfg,
        "main",
        &["--depth", "fast_static", "--fresh", "--max-attempts", "1"],
    );
    assert_eq!(mid["review_result"]["execution_outcome"], "LIMIT_REACHED");
    assert_eq!(mid["review_result"]["coverage"], "PARTIAL");
    assert_eq!(mid["review_result"]["routing"]["budget_exhausted"], true);
    assert!(
        skipped_names(&mid["review_result"]["routing"])
            .iter()
            .any(|c| c.starts_with("model:")),
        "{:?}",
        mid["review_result"]["routing"]["skipped_checks"]
    );
}

#[test]
fn estimate_reuses_217_and_stays_read_only() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_two_file_budget_repo(dir.path(), ROUTING_POLICY);
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");

    let fast_est = review_roles(dir.path(), &repo, &cfg, "develop", &["--estimate"]);
    let deep_est = review_roles(dir.path(), &repo, &cfg, "main", &["--estimate"]);
    assert_eq!(model.calls(), Vec::<String>::new());
    assert!(!dir.path().join("user-data").exists());
    assert_eq!(fast_est["routing"]["selected_mode"], "fast_static");
    assert_eq!(fast_est["max_attempts"], 4);
    assert_eq!(fast_est["max_cost"], 100_000);
    assert_eq!(deep_est["routing"]["requested_mode"], "deep_verification");
    assert_eq!(deep_est["max_attempts"], 12);
    assert!(
        fast_est["max_cost"].as_u64().expect("fast") < deep_est["max_cost"].as_u64().expect("deep")
    );

    let text_out = run_sych(
        dir.path(),
        &repo,
        &cfg,
        &[
            "review",
            "--base",
            "develop",
            "--models",
            "roles",
            "--semantic",
            "off",
            "--estimate",
        ],
    );
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("Mode: fast_static"), "{text}");
    assert!(text.contains("Skipped checks:"), "{text}");
}

#[test]
fn re_review_and_depth_escalation_reuse_219_checkpoints() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_two_file_budget_repo(dir.path(), ROUTING_POLICY);
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");

    let fast_est = review_roles(dir.path(), &repo, &cfg, "develop", &["--estimate"]);
    let run1 = review_roles(dir.path(), &repo, &cfg, "develop", &[]);
    let u1 = &run1["review_result"]["usage_summary"];
    assert!(
        u1["model_attempts"].as_u64().expect("a")
            <= fast_est["max_attempts"].as_u64().expect("cap")
    );
    assert!(
        u1["cost"]["known"].as_u64().expect("c") <= fast_est["max_cost"].as_u64().expect("cap")
    );

    // Change byte length on each write so Git's index stat cache never treats a same-second
    // worktree edit as unmodified after a second boundary (racy-git).
    fs::write(repo.join("src/a.rs"), "pub fn a() -> u32 { 101 }\n").expect("edit a 1");
    let _wt1 = review_roles(dir.path(), &repo, &cfg, "develop", &["--worktree"]);
    fs::write(repo.join("src/a.rs"), "pub fn a() -> u32 { 1002 }\n").expect("edit a 2");
    let run2 = review_roles(dir.path(), &repo, &cfg, "develop", &["--worktree"]);
    assert_eq!(run2["review_result"]["usage_summary"]["model_attempts"], 1);
    assert_eq!(run2["review_result"]["usage_summary"]["reused_calls"], 1);

    // Escalating to `standard` on the same snapshot reuses identical reviewer batch checkpoints.
    let run3 = review_roles(
        dir.path(),
        &repo,
        &cfg,
        "develop",
        &["--worktree", "--depth", "standard"],
    );
    assert_eq!(
        run3["review_result"]["routing"]["selected_mode"],
        "standard"
    );
    assert_eq!(run3["review_result"]["usage_summary"]["model_attempts"], 0);
    assert_eq!(run3["review_result"]["usage_summary"]["reused_calls"], 2);
}

#[test]
fn renders_mode_reason_and_skipped_checks_in_markdown_html_and_sarif() {
    let model = fake_model::start();
    let dir = TempDir::new().expect("tempdir");
    let repo = init_routed_repo(dir.path(), ROUTING_POLICY);
    git(&repo, &["checkout", "-qb", "feat/x", "main"]);
    commit(
        &repo,
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        "edit",
    );
    let cfg = write_config(dir.path(), &model.endpoint, 3_000_000, 10_000_000, "");
    let base_args = |fmt: &str| {
        run_sych(
            dir.path(),
            &repo,
            &cfg,
            &[
                "review",
                "--base",
                "main",
                "--models",
                "fake",
                "--semantic",
                "off",
                "--format",
                fmt,
            ],
        )
    };

    let md = base_args("markdown");
    assert!(md.status.success());
    let md_text = String::from_utf8_lossy(&md.stdout);
    assert!(md_text.contains("## Review depth"), "{md_text}");
    assert!(md_text.contains("selected mode: `standard`"), "{md_text}");
    assert!(
        md_text.contains("requested mode: `deep_verification`"),
        "{md_text}"
    );
    assert!(md_text.contains("`execution_profiles`"), "{md_text}");

    let sarif_out = base_args("sarif");
    assert!(sarif_out.status.success());
    let sarif: Value = serde_json::from_slice(&sarif_out.stdout).expect("sarif json");
    assert_eq!(
        sarif["runs"][0]["properties"]["routing"]["selected_mode"],
        "standard"
    );
    let notes: Vec<&str> = sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .expect("notifications")
        .iter()
        .filter_map(|n| n["message"]["text"].as_str())
        .collect();
    assert!(
        notes.iter().any(|n| n.contains("review depth standard")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("skipped check `execution_profiles`")),
        "{notes:?}"
    );

    let html = base_args("html");
    assert!(html.status.success());
    let html_text = String::from_utf8_lossy(&html.stdout);
    assert!(html_text.contains("deep_verification"), "{html_text}");
    assert!(html_text.contains("execution_profiles"), "{html_text}");
}
