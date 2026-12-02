//! Server actions from the CLI: a configured identity is required, cancelling
//! before commit exits 130 and keeps CANCELLED, a committed run is never rewritten, and a
//! prune keeps history as long as the config's retention says, and the server prunes by itself.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use sych_core::Timestamp;
use sych_storage::Database;
use tokio::task;

mod fake_github;
mod fake_model;
mod world;

use world::database::inspect;
use world::{World, advance, commit, commit_result, git, now, world, world_with};

fn config(dir: &Path) -> PathBuf {
    let path = dir.join("cli.yaml");
    fs::write(
        &path,
        "schema_version: 1\nmode: personal\nstorage:\n  database_url_env: CLI_DB\n  artifact_store:\n    \
         kind: local\n    path: artifacts\nhttp:\n  api_clients:\n    - name: writer\n      token_env: WRITER_TOKEN\n      \
         role: writer\n      repositories: [\"*\"]\n    - name: reader\n      token_env: READER_TOKEN\n      role: reader\n      \
         repositories: [\"*\"]\n",
    )
    .expect("config");
    path
}

fn sych(w: &World, args: &[&str]) -> (i32, String) {
    let database = match &w.dir.config().database {
        Database::Sqlite(path) => path.as_os_str(),
        Database::Postgres(url) => OsStr::new(url),
    };
    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .args(args)
        .env("CLI_DB", database)
        .output()
        .expect("sych");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn cancel_exits_130_before_commit_and_keeps_a_committed_result() {
    let w = world(None).await;
    commit_result(&w, 0).await;
    let dir = w.dir.path();
    let cfg = config(dir);
    let cfg = cfg.to_str().expect("utf8");
    let committed = w.run_ids().await[0].clone();
    let (code, out) = sych(
        &w,
        &[
            "cancel", "--config", cfg, "--run", &committed, "--as", "writer",
        ],
    );
    assert_eq!(
        (code, out.trim()),
        (0, format!("run {committed} is COMPLETED").as_str())
    );

    w.comment("d-9", "dev", "/sych rerun").await;
    fake_github::lock(&w.fake)
        .permissions
        .insert("dev".into(), "write".into());
    w.schedule(1).await;
    let active = w.run_ids().await.last().expect("run").clone();
    let (code, _) = sych(
        &w,
        &[
            "cancel", "--config", cfg, "--run", &active, "--as", "reader",
        ],
    );
    assert_eq!(code, 4, "a reader may not cancel");
    let (code, _) = sych(
        &w,
        &[
            "cancel", "--config", cfg, "--run", &active, "--as", "nobody",
        ],
    );
    assert_eq!(code, 4);
    let (code, out) = sych(
        &w,
        &[
            "cancel", "--config", cfg, "--run", &active, "--as", "writer",
        ],
    );
    assert_eq!(
        (code, out.trim()),
        (130, format!("run {active} is CANCELLED").as_str())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_prune_follows_the_configured_event_log_retention() {
    let w = world(None).await;
    commit_result(&w, 0).await;
    let dir = w.dir.path();
    let default = config(dir);
    let short = dir.join("short.yaml");
    let text = fs::read_to_string(&default).expect("config");
    fs::write(
        &short,
        text.replacen(
            "storage:\n",
            "storage:\n  retention:\n    change_events_days: 1\n",
            1,
        ),
    )
    .expect("short config");
    // The CLI prunes at the wall clock, so the event is two days before it.
    let at = Timestamp::now().as_second() - 2 * 86_400;
    sqlx::query(
        "INSERT INTO change_events (change_id, run_id, kind, detail, at)
         SELECT id, NULL, 'TEST', 'two days old', $1 FROM changes",
    )
    .bind(at)
    .execute(&inspect(w.dir.config()).await)
    .await
    .expect("event");

    let plan = |cfg: &Path| {
        let cfg = cfg.to_str().expect("utf8");
        sych(&w, &["cache", "prune", "--dry-run", "--config", cfg])
    };
    let (code, out) = plan(&short);
    assert_eq!(code, 0);
    assert!(
        out.contains(
            "Records change_events 1 (logged before storage.retention.change_events_days)"
        ),
        "{out}"
    );
    let (code, out) = plan(&default);
    assert_eq!(code, 0);
    assert!(!out.contains("change_events"), "90 days keep it: {out}");
}

#[tokio::test(flavor = "current_thread")]
async fn the_server_prunes_history_past_the_default_retention() {
    let w = world(None).await;
    commit_result(&w, 0).await;
    let db = inspect(w.dir.config()).await;
    for (days, detail) in [(91, "past retention"), (89, "kept")] {
        sqlx::query(
            "INSERT INTO change_events (change_id, run_id, kind, detail, at)
             SELECT id, NULL, 'TEST', $1, $2 FROM changes",
        )
        .bind(detail)
        .bind(now().as_second() - days * 86_400)
        .execute(&db)
        .await
        .expect("event");
    }

    w.engine.prune_once().await.expect("prune");

    let left: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM change_events WHERE kind = 'TEST'")
            .fetch_all(&db)
            .await
            .expect("events");
    assert_eq!(left, ["kept"]);
}

#[test]
fn review_change_refuses_local_comparison_and_input_flags_with_exit_2() {
    let cases: &[&[&str]] = &[
        &["main"],
        &["--repo", "."],
        &["--base", "main"],
        &["--head", "HEAD"],
        &["--diff-base", "main"],
        &["--staged"],
        &["--worktree"],
        &["--intent-file", "intent.md"],
        &["--policy-ref", "main"],
        &["--ci-facts", "junit.xml"],
        &["--ci-manifest", "ci.json"],
        &["--fake-responses", "fake.json"],
        &["--schema-lint", "on"],
        &["--db-dsn", "sqlite::memory:"],
        &["--db-model-manifest", "models.json"],
    ];
    for extra in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_sych"))
            .args([
                "review",
                "--change",
                "github:gh:o/r:7",
                "--config",
                "sych.yaml",
            ])
            .args(*extra)
            .output()
            .expect("sych");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "flags {extra:?}: {stderr}");
        assert!(
            stderr.contains("cannot be used with"),
            "flags {extra:?}: {stderr}"
        );
    }
}

fn first_head_ref(request: &Value) -> (String, u32) {
    let user = request["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    user.lines()
        .filter_map(|l| l.strip_prefix("<<<DATA "))
        .find_map(|l| {
            let mut words = l.split(' ').skip(1);
            let (id, side, place) = (words.next()?, words.next()?, words.next()?);
            let start = place.rsplit_once(':')?.1.split('-').next()?.parse().ok()?;
            (id.starts_with("ref-") && side == "HEAD").then(|| (id.to_owned(), start))
        })
        .expect("HEAD span in prompt")
}

fn proposing_candidate(request: &Value, schema: &str) -> Value {
    if matches!(schema, "discovery" | "review") {
        let (id, line) = first_head_ref(request);
        let mut out = json!({
            "candidates": [{
                "category": "DEFECT",
                "claim": "missing guard on empty input",
                "conditions": ["empty input"],
                "causal_chain": ["returns unchecked"],
                "consequence": "wrong output",
                "anchors": [{"ref_id": id, "start_line": line, "end_line": line}],
                "evidence_ids": [],
                "obligation_ids": [],
                "proposed_severity": "MEDIUM",
                "disproof_question": "is empty input guarded?"
            }],
            "context_requests": [],
            "unresolved_questions": []
        });
        if schema == "review" {
            out["assessments"] = json!([]);
        }

        return out;
    }

    fake_model::answer(schema)
}

fn change_cli_config(w: &World, endpoint: &str) -> (PathBuf, PathBuf) {
    let dir = w.dir.path();
    let pem = dir.join("app.pem");
    let keygen = Command::new("ssh-keygen")
        .args(["-q", "-t", "rsa", "-b", "2048", "-m", "PEM", "-N", "", "-f"])
        .arg(&pem)
        .status()
        .expect("ssh-keygen");
    assert!(keygen.success());

    let api_base = fake_github::lock(&w.fake).base.clone();
    let git_base = format!("file://{}", dir.join("git").display());
    let artifacts = dir.join("artifacts");
    let cfg = dir.join("change-cli.yaml");
    fs::write(
        &cfg,
        format!(
            "schema_version: 1\nmode: personal\n\
             storage:\n  database_url_env: CLI_DB\n  artifact_store:\n    kind: local\n    path: \"{}\"\n\
             scm:\n  github:\n    - id: gh\n      app_id: 1\n      private_key_file_env: CLI_APP_KEY\n      \
             webhook_secret_env: CLI_HOOK\n      repositories: [o/r]\n      bot_login: \"sych[bot]\"\n      \
             api_base_url: \"{api_base}\"\n      git_base_url: \"{git_base}\"\n      publish: false\n\
             models:\n  providers:\n    openrouter:\n      adapter: openrouter\n      endpoint: \"{endpoint}\"\n      \
             api_key_env: CARGO_PKG_NAME\n      allowed_modes: [personal_service]\n  profiles:\n    cheap_api:\n      \
             provider: openrouter\n      model: deepseek/deepseek-v4.1-flash\n      billing_kind: api_usage\n      \
             enforcement: api_hard\n      upstreams: [deepseek]\n      reasoning_effort: low\n  roles:\n    \
             reviewer: cheap_api\n  price_catalog_file: prices.json\n",
            artifacts.display()
        ),
    )
    .expect("cli config");
    (cfg, pem)
}

fn find_schema<'a>(requests: &'a [Value], schemas: &[&str]) -> &'a Value {
    requests
        .iter()
        .find(|r| {
            r["response_format"]["json_schema"]["name"]
                .as_str()
                .is_some_and(|s| schemas.contains(&s))
        })
        .expect("matching request")
}

#[tokio::test(flavor = "current_thread")]
async fn review_change_passes_redacted_pr_description_to_discovery_only() {
    const CANARY: &str = "ghp_0123456789abcdefABCDEF";

    let model = fake_model::start_with(proposing_candidate);
    let w = world_with(None, Some(&model.endpoint)).await;
    let (cfg, pem) = change_cli_config(&w, &model.endpoint);

    git(&w.origin, &["checkout", "-q", "-B", "pr", &w.base]);
    fs::write(w.origin.join("src/b.rs"), "pub fn b() -> usize { 1 }\n").expect("write");
    git(&w.origin, &["add", "."]);
    git(&w.origin, &["commit", "-q", "-m", "commit-only-marker"]);
    let head = git(&w.origin, &["rev-parse", "HEAD"]);
    git(&w.origin, &["checkout", "-q", "main"]);

    {
        let mut s = fake_github::lock(&w.fake);
        let mut p = fake_github::pull_json(7, &head, &w.base);
        p["title"] = json!("Guard order items");
        p["body"] = json!(format!("Rejects empty items; token {CANARY}"));
        s.pulls.insert(7, p);
    }

    let database = match &w.dir.config().database {
        Database::Sqlite(path) => path.as_os_str().to_os_string(),
        Database::Postgres(url) => OsStr::new(url).to_os_string(),
    };
    let cfg_arg = cfg.to_str().expect("utf8").to_owned();
    let out = task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_sych"))
            .args([
                "review",
                "--change",
                "github:gh:o/r:7",
                "--config",
                &cfg_arg,
                "--models",
                "cheap_api",
                "--semantic",
                "off",
                "--format",
                "json",
            ])
            .env("CLI_DB", database)
            .env("CLI_APP_KEY", pem)
            .env("CLI_HOOK", "hook-secret")
            .output()
            .expect("sych review --change")
    })
    .await
    .expect("join");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("result json");
    assert!(parsed["run_id"].is_string(), "{parsed}");

    let requests = model.requests();
    let discovery_user = find_schema(&requests, &["discovery", "review"])["messages"][1]["content"]
        .as_str()
        .expect("user");
    assert!(
        discovery_user.contains("Guard order items\n\nRejects empty items; token [REDACTED]"),
        "{discovery_user}"
    );
    assert!(
        discovery_user.contains("the author's description of the change (low trust)>>>"),
        "{discovery_user}"
    );
    assert!(!discovery_user.contains(CANARY), "{discovery_user}");
    assert!(
        !discovery_user.contains("commit-only-marker"),
        "PR description replaces commit messages: {discovery_user}"
    );

    let verifier_text = find_schema(&requests, &["candidate_verdicts"])["messages"].to_string();
    assert!(
        !verifier_text.contains("Guard order items")
            && !verifier_text.contains("Rejects empty items"),
        "verifier must never see PR description: {verifier_text}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn server_worker_falls_back_to_commit_messages_when_pr_body_is_empty() {
    let model = fake_model::start_with(proposing_candidate);
    let w = world_with(None, Some(&model.endpoint)).await;
    git(&w.origin, &["checkout", "-q", "-B", "pr", &w.base]);
    let head = commit(&w.origin, "src/c.rs", "pub fn c() -> usize { 2 }\n");
    git(&w.origin, &["checkout", "-q", "main"]);
    {
        let mut s = fake_github::lock(&w.fake);
        let mut p = fake_github::pull_json(7, &head, &w.base);
        p["title"] = json!("Chore");
        p["body"] = Value::Null;
        s.pulls.insert(7, p);
    }

    w.pr_event("d-fallback", "opened", &head).await;
    w.schedule(6).await;
    assert!(w.engine.work_once().await.expect("work"));

    let requests = model.requests();
    let fallback_user = find_schema(&requests, &["discovery", "review"])["messages"][1]["content"]
        .as_str()
        .expect("user");
    assert!(
        fallback_user.contains("src/c.rs") && !fallback_user.contains("Chore"),
        "bodyless PR falls back to commit messages: {fallback_user}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn review_change_rejects_source_backed_outputs_and_invalid_models_with_exit_2() {
    let w = world(None).await;
    let (cfg, pem) = change_cli_config(&w, "http://127.0.0.1:9/api/v1");
    let cfg_arg = cfg.to_str().expect("utf8");

    let bad_outputs: &[&[&str]] = &[
        &["--out-dir", "bundle"],
        &["--open"],
        &["--fixes-patch", "fixes.patch"],
        &["--format", "markdown"],
        &["--format", "html"],
        &["--format", "report-view"],
        &["--models", "no-such-profile"],
    ];
    for extra in bad_outputs {
        let out = Command::new(env!("CARGO_BIN_EXE_sych"))
            .args(["review", "--change", "github:gh:o/r:7", "--config", cfg_arg])
            .args(*extra)
            .env("CLI_APP_KEY", &pem)
            .env("CLI_HOOK", "hook-secret")
            .output()
            .expect("sych");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "flags {extra:?}: {stderr}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn server_worker_retries_transient_pr_read_before_freezing_and_recovers_description() {
    let model = fake_model::start_with(proposing_candidate);
    let w = world_with(None, Some(&model.endpoint)).await;
    let head = w.branch("src/d.rs");
    {
        let mut s = fake_github::lock(&w.fake);
        let mut p = fake_github::pull_json(7, &head, &w.base);
        p["title"] = json!("Retryable title");
        p["body"] = json!("Recovered after 502.");
        s.pulls.insert(7, p);
    }

    w.pr_event("d-retry-desc", "opened", &head).await;
    w.schedule(6).await;

    fake_github::lock(&w.fake).fail_next.insert(
        "GET /repos/o/r/pulls/7".into(),
        (502, json!({"message": "Bad Gateway"})),
    );
    assert!(w.engine.work_once().await.expect("first attempt releases"));
    assert_eq!(w.states().await, ["RUNNING"]);

    advance(5);
    assert!(w.engine.work_once().await.expect("retry completes"));
    assert_eq!(w.states().await, ["COMPLETED"]);

    let requests = model.requests();
    let user = find_schema(&requests, &["discovery", "review"])["messages"][1]["content"]
        .as_str()
        .expect("user");
    assert!(
        user.contains("Retryable title\n\nRecovered after 502."),
        "{user}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn server_worker_marks_run_failed_when_claimed_review_errors_before_session() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use sych_adapters::github::Github;
    use sych_app::args::ModelSelection;
    use sych_app::server::{Conn, Engine};

    let w = world(None).await;
    let head = w.branch("src/e.rs");
    w.open_pull(&head, &w.base, false);
    w.pr_event("d-bad-model", "opened", &head).await;
    w.schedule(6).await;

    let url = fake_github::lock(&w.fake).base.clone();
    let conn = &w.engine.conns["gh"];
    let conns = BTreeMap::from([(
        "gh".into(),
        Conn {
            gh: Github::new(&url, world::app_key()).expect("gh"),
            binding: conn.binding.clone(),
            config: conn.config.clone(),
        },
    )]);
    let mut bad_review = w.engine.review.clone();
    bad_review.models = ModelSelection::Profile("nonexistent".into());
    let bad_engine = Engine {
        app: Arc::clone(&w.app),
        conns,
        store: w.engine.store.clone(),
        review: bad_review,
        owner: "w-bad".into(),
        lease_seconds: 60,
        after_evidence_seconds: w.engine.after_evidence_seconds,
        heartbeat: w.engine.heartbeat,
        public_base_url: None,
        retention: w.engine.retention,
        digest: None,
        now,
    };
    assert!(bad_engine.work_once().await.expect("work_once"));
    assert_eq!(w.states().await, ["FAILED"]);
}
