//! Conflict, overlap, partial-fetch, permission/rate-limit, budget, source-selection, and
//! symlink-refusal integration tests for `sych config learn --source human-reviews`.

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::json;
use sqlx::AnyPool;
use sqlx::any::install_default_drivers;

use super::fake_model;
use super::server::{
    GithubFixture, comment_json, pr_json, run_sych, setup_workspace, spawn_github, text,
};

#[test]
fn reports_conflicts_overlaps_partial_history_and_fails_on_permission_or_rate_limit() {
    let gh_state = Arc::new(Mutex::new(GithubFixture {
        pulls: vec![pr_json(40, "dev", 1), pr_json(41, "dev", 2)],
        comments: BTreeMap::from([
            (
                40,
                vec![comment_json(
                    501,
                    40,
                    "alice",
                    "User",
                    "src/db/a.rs",
                    "Always retry transient connection errors in database repository methods.",
                )],
            ),
            (
                41,
                vec![comment_json(
                    502,
                    41,
                    "bob",
                    "User",
                    "src/db/b.rs",
                    "Never retry transient connection errors in database repository methods.",
                )],
            ),
        ]),
        ..GithubFixture::default()
    }));
    let gh = spawn_github(&gh_state);
    let dir = setup_workspace(None, None);
    fs::create_dir_all(dir.path().join("repo/.sych")).expect("dir");
    fs::write(
        dir.path().join("repo/.sych/rules.yaml"),
        "schema_version: 1\nrules:\n- id: DB-CONN-RETRY\n  version: 1\n  title: Database repository connection retry policy\n  kind: preference\n  required: false\n  owner: backend\n  applies_to:\n    paths: [src/db/**]\n  statement: Database repository methods rely on the connection pool for transient errors.\n",
    )
    .expect("rules");

    let out = run_sych(
        dir.path(),
        false,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--min-occurrences",
            "2",
            "--models",
            "fake",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("conflict in cluster c1"), "{err}");
    assert!(
        err.contains("overlaps existing rule DB-CONN-RETRY"),
        "{err}"
    );

    // Partial fetch (PR cap of 100 reached while more PRs exist) must warn explicitly.
    {
        let mut s = gh_state.lock().expect("lock");
        s.pulls = (1..=105).map(|n| pr_json(n, "dev", 1)).collect();
        s.comments.clear();
    }
    let partial = run_sych(
        dir.path(),
        false,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--min-occurrences",
            "2",
            "--models",
            "fake",
        ],
    );
    assert!(partial.status.success(), "{}", text(&partial.stderr));
    let partial_err = text(&partial.stderr);
    assert!(
        partial_err.contains("warning: partially fetched history:")
            && partial_err.contains("100-PR cap")
            && partial_err.contains("history was partially fetched"),
        "{partial_err}"
    );

    // Missing permission (403) must fail with exit 4 (EXIT_PERMISSION), never empty history.
    {
        let mut s = gh_state.lock().expect("lock");
        s.forced_status = Some((
            StatusCode::FORBIDDEN,
            vec![],
            json!({ "message": "Resource not accessible by integration" }),
        ));
    }
    let perm = run_sych(
        dir.path(),
        false,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--models",
            "fake",
        ],
    );
    assert_eq!(perm.status.code(), Some(4), "{}", text(&perm.stderr));
    assert!(
        text(&perm.stderr).contains("pull_requests: read"),
        "{}",
        text(&perm.stderr)
    );

    // Rate limit (403 with x-ratelimit-remaining: 0) must fail with exit 3, never empty history.
    {
        let mut s = gh_state.lock().expect("lock");
        s.forced_status = Some((
            StatusCode::FORBIDDEN,
            vec![("x-ratelimit-remaining", "0"), ("retry-after", "30")],
            json!({ "message": "API rate limit exceeded" }),
        ));
    }
    let rl = run_sych(
        dir.path(),
        false,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--models",
            "fake",
        ],
    );
    assert_eq!(rl.status.code(), Some(3), "{}", text(&rl.stderr));
    assert!(
        text(&rl.stderr).contains("rate limit"),
        "{}",
        text(&rl.stderr)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn enforces_config_learn_budget_and_records_purpose() {
    let gh_state = Arc::new(Mutex::new(GithubFixture {
        pulls: vec![pr_json(50, "dev", 1), pr_json(51, "dev", 2)],
        comments: BTreeMap::from([
            (
                50,
                vec![comment_json(
                    601,
                    50,
                    "alice",
                    "User",
                    "src/http/a.rs",
                    "Always attach a timeout on outbound HTTP requests.",
                )],
            ),
            (
                51,
                vec![comment_json(
                    602,
                    51,
                    "bob",
                    "User",
                    "src/http/b.rs",
                    "Outbound HTTP requests need a timeout configured.",
                )],
            ),
        ]),
        files: BTreeMap::from([
            (50, vec![json!({ "filename": "src/http/a.rs" })]),
            (51, vec![json!({ "filename": "src/http/b.rs" })]),
        ]),
        ..GithubFixture::default()
    }));
    let gh = spawn_github(&gh_state);
    let model = fake_model::start_with(|_, schema| {
        if schema == "config_learn_human" {
            json!({ "candidates": [] })
        } else {
            fake_model::answer(schema)
        }
    });

    // Tight `budgets.config_learn` prevents calling the model when the prompt exceeds it.
    let dir_tight = setup_workspace(
        Some(&model.endpoint),
        Some("budgets:\n  config_learn:\n    max_input_tokens: 1\n    max_attempts: 1\n"),
    );
    let blocked = run_sych(
        dir_tight.path(),
        true,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--min-occurrences",
            "2",
        ],
    );
    assert_eq!(blocked.status.code(), Some(3), "{}", text(&blocked.stderr));
    assert!(
        text(&blocked.stderr).contains("BudgetExhausted")
            || text(&blocked.stderr).contains("no usable answer"),
        "{}",
        text(&blocked.stderr)
    );
    assert_eq!(model.calls(), Vec::<String>::new());

    // Normal budget runs the call and books `CONFIG_LEARN` in the local SQLite ledger.
    let dir_ok = setup_workspace(Some(&model.endpoint), None);
    let ok = run_sych(
        dir_ok.path(),
        true,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--min-occurrences",
            "2",
        ],
    );
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert_eq!(model.calls(), ["config_learn_human"]);

    install_default_drivers();
    let db_path = dir_ok.path().join(".sych-data/sych.db");
    let pool = AnyPool::connect(&format!("sqlite://{}", db_path.display()))
        .await
        .expect("pool");
    let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM model_attempts")
        .fetch_all(&pool)
        .await
        .expect("attempts");
    assert_eq!(purposes, ["CONFIG_LEARN"]);
}

#[test]
fn source_selection_requires_repository_for_human_reviews() {
    let dir = setup_workspace(None, None);
    let out = run_sych(
        dir.path(),
        false,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--models",
            "fake",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("--source human-reviews requires --repository"),
        "{}",
        text(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn write_refuses_symlinked_rules_file_before_model_call() {
    use std::os::unix::fs::symlink;

    let gh_state = Arc::new(Mutex::new(GithubFixture {
        pulls: vec![pr_json(70, "dev", 1), pr_json(71, "dev", 2)],
        comments: BTreeMap::from([
            (
                70,
                vec![comment_json(
                    701,
                    70,
                    "alice",
                    "User",
                    "src/http/a.rs",
                    "Always configure an explicit timeout on HTTP client requests.",
                )],
            ),
            (
                71,
                vec![comment_json(
                    702,
                    71,
                    "bob",
                    "User",
                    "src/http/b.rs",
                    "Every HTTP client request needs an explicit timeout.",
                )],
            ),
        ]),
        ..GithubFixture::default()
    }));
    let gh = spawn_github(&gh_state);
    let model = fake_model::start();
    let dir = setup_workspace(Some(&model.endpoint), None);
    let outside = dir.path().join("outside.yaml");
    fs::write(&outside, "schema_version: 1\nrules: []\n").expect("outside");
    fs::create_dir_all(dir.path().join("repo/.sych")).expect("sych");
    symlink(&outside, dir.path().join("repo/.sych/rules.yaml")).expect("symlink");

    let out = run_sych(
        dir.path(),
        true,
        &[
            "config",
            "learn",
            "--source",
            "human-reviews",
            "--repository",
            &gh.repo_url,
            "--min-occurrences",
            "2",
            "--write",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("symlink"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(model.calls(), Vec::<String>::new());
}
