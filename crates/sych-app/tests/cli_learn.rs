//! `sych config learn` over a store with settled findings: below `--min-occurrences` no model is
//! asked; a recurring multi-change cluster gets one call whose answer becomes `.sych/` entries
//! that `sych config validate` accepts, with the rationales sent as redacted DATA.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use sqlx::AnyPool;
use sqlx::any::install_default_drivers;
use sych_storage::{Database, Storage, StoreConfig};
use tempfile::TempDir;

mod fake_model;

const CANARY: &str = "ghp_0123456789abcdefABCDEF";

/// A config whose model route is the fake model at `endpoint`, its store next to it, and an
/// empty repository working tree.
fn setup(endpoint: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    fs::create_dir_all(dir.path().join("repo")).expect("repo");
    fs::write(
        dir.path().join("prices.json"),
        r#"{"schema_version":1,"revision":"test","prices":{"deepseek/deepseek-v4.1-flash":{"input_per_mtok":300000,"output_per_mtok":1200000}}}"#,
    )
    .expect("prices");
    // `CARGO_PKG_NAME` is set for every test process; the fake model ignores the key.
    fs::write(
        dir.path().join("sych.yaml"),
        format!(
            "schema_version: 1
mode: personal
models:
  providers:
    openrouter:
      adapter: openrouter
      endpoint: \"{endpoint}\"
      api_key_env: CARGO_PKG_NAME
      allowed_modes: [personal_local]
  profiles:
    cheap_api:
      provider: openrouter
      model: deepseek/deepseek-v4.1-flash
      billing_kind: api_usage
      enforcement: api_hard
      upstreams: [deepseek]
  roles:
    reviewer: cheap_api
  price_catalog_file: prices.json
"
        ),
    )
    .expect("config");
    dir
}

fn store(dir: &Path) -> StoreConfig {
    let data = dir.join(".sych-data");
    StoreConfig {
        database: Database::Sqlite(data.join("sych.db")),
        artifacts: data.join("artifacts"),
    }
}

async fn pool(dir: &Path) -> AnyPool {
    install_default_drivers();
    let path = dir.join(".sych-data/sych.db");
    AnyPool::connect(&format!("sqlite://{}", path.display()))
        .await
        .expect("pool")
}

/// A settled finding: `(id, change, path, title, state, rationale)`.
type Settled<'a> = (i64, i64, &'a str, &'a str, &'a str, Option<&'a str>);

/// Settled findings of repository `o/r`, each change merged.
async fn seed(dir: &Path, findings: &[Settled<'_>]) {
    Storage::migrate(&store(dir)).await.expect("migrate");
    let pool = pool(dir).await;
    let now = sych_core::Timestamp::now().as_second();
    let run = |q: &'static str| sqlx::query(q);
    run(
        "INSERT INTO repositories (id, tenant_id, connection_id, provider_instance, external_id,
             full_name) VALUES (1, 'local', 'gh', 'github.com', '42', 'o/r')",
    )
    .execute(&pool)
    .await
    .expect("repository");
    for &(id, change, path, title, state, rationale) in findings {
        run(
            "INSERT INTO changes (id, tenant_id, access_scope, change_key, desired_generation,
                 repository_id, external_number, scm_state)
             VALUES ($1, 'local', 'gh/o/r', $2, 1, 1, $1, 'MERGED') ON CONFLICT DO NOTHING",
        )
        .bind(change)
        .bind(format!("pr-{change}"))
        .execute(&pool)
        .await
        .expect("change");
        run(
            "INSERT INTO findings (id, change_id, fingerprint, finding_id, category, path, state,
                 first_run_id, last_run_id, updated_at, title)
             VALUES ($1, $2, $3, $3, 'DEFECT', $4, $5, 'r', 'r', $6, $7)",
        )
        .bind(id)
        .bind(change)
        .bind(format!("f-{id}"))
        .bind(path)
        .bind(state)
        .bind(now)
        .bind(title)
        .execute(&pool)
        .await
        .expect("finding");
        if let Some(rationale) = rationale {
            run("INSERT INTO feedback (tenant_id, change_id, finding_id, actor, judgement, scope,
                     rationale, at) VALUES ('local', $1, $2, 'dev', 'FALSE_POSITIVE', 'finding', $3, $4)")
            .bind(change)
            .bind(id)
            .bind(rationale)
            .bind(now)
            .execute(&pool)
            .await
            .expect("feedback");
        }
    }
}

fn sych(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("user-config"))
        .env("XDG_DATA_HOME", dir.join("user-data"))
        .args(args)
        .args(["--config", "sych.yaml", "--repo", "repo"])
        .output()
        .expect("sych")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test(flavor = "current_thread")]
async fn below_min_occurrences_no_model_is_asked() {
    let model = fake_model::start();
    let dir = setup(&model.endpoint);
    let d = dir.path();
    seed(
        d,
        &[
            (
                1,
                1,
                "src/db/a.rs",
                "Connection error is not retried",
                "RESOLVED",
                None,
            ),
            (
                2,
                2,
                "src/db/b.rs",
                "Connection errors are never retried",
                "RESOLVED",
                None,
            ),
        ],
    )
    .await;
    let out = sych(d, &["config", "learn"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("No recurring pattern in o/r"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(text(&out.stdout), "");
    assert_eq!(model.calls(), Vec::<String>::new());
    assert!(!d.join("repo/.sych").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_recurring_cluster_becomes_rules_config_validate_accepts() {
    let answer = json!({"candidates": [{
        "cluster": "c1",
        "finding_ids": [1, 2, 3, 99],
        "rule": {
            "id": "POOL-RETRY",
            "title": "Connection retries belong to the pool",
            "kind": "preference",
            "statement": "Database calls do not retry connection errors themselves.",
            "rationale": "The pool retries them.",
            "paths": []
        },
        "effect": null
    }]});
    let model = fake_model::start_with(move |_, schema| {
        if schema == "config_learn" {
            answer.clone()
        } else {
            fake_model::answer(schema)
        }
    });
    let dir = setup(&model.endpoint);
    let d = dir.path();
    let rationale = format!("the pool retries it; token {CANARY}");
    seed(
        d,
        &[
            (
                1,
                1,
                "src/db/a.rs",
                "Connection error is not retried",
                "DISMISSED",
                Some(&rationale),
            ),
            (
                2,
                2,
                "src/db/b.rs",
                "Connection errors are never retried",
                "DISMISSED",
                Some("the pool retries"),
            ),
            (
                3,
                3,
                "src/db/c.rs",
                "Retried connection error",
                "RESOLVED",
                None,
            ),
            (4, 3, "src/api/x.rs", "Unused import", "RESOLVED", None),
        ],
    )
    .await;

    let fake = sych(d, &["config", "learn", "--models", "fake"]);
    assert!(fake.status.success(), "{}", text(&fake.stderr));
    assert!(
        text(&fake.stderr).contains("c1 Defect under src/db/**"),
        "{}",
        text(&fake.stderr)
    );
    assert_eq!(
        model.calls(),
        Vec::<String>::new(),
        "fake prints the clusters only"
    );

    let out = sych(d, &["config", "learn", "--write"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(model.calls(), ["config_learn"]);
    let sent = model.requests()[0].to_string();
    assert!(sent.contains("the pool retries it"), "{sent}");
    assert!(!sent.contains(CANARY), "{sent}");

    let diff = text(&out.stdout);
    assert!(
        diff.starts_with("--- /dev/null\n+++ b/.sych/rules.yaml\n@@ -0,0 +1,"),
        "{diff}"
    );
    assert!(
        diff.contains("+  # derived from findings 1, 2, 3 (sych config learn, cluster c1)\n+  - id: POOL-RETRY\n"),
        "{diff}"
    );
    let written = fs::read_to_string(d.join("repo/.sych/rules.yaml")).expect("rules.yaml");
    assert!(written.contains("    - src/db/**\n"), "{written}");

    let validated = sych(d, &["config", "validate"]);
    assert!(validated.status.success(), "{}", text(&validated.stderr));
    let effective: Value = serde_json::from_slice(&validated.stdout).expect("json");
    let rules = &effective["repository"]["rules"];
    assert_eq!(rules[0]["id"], "POOL-RETRY", "{rules}");
    assert_eq!(rules[0]["required"], false);

    let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM model_attempts")
        .fetch_all(&pool(d).await)
        .await
        .expect("attempts");
    assert_eq!(purposes, ["CONFIG_LEARN"]);
}
