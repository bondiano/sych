//! Unit & local integration tests for typed HTTP, read-only SQL, and functional checks (`#369`).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use sych_core::runtime_obs::{ObservedEvent, ScalarValue};
use sych_core::typed_checks::{
    ApprovedFunctionalAction, ApprovedSqlQuery, FunctionalCheckPolicy, FunctionalCheckSpec,
    HttpCheckPolicy, HttpCheckSpec, HttpMethod, ReadOnlySqlCheckSpec, ReadOnlySqlPolicy,
    ScalarType, TypedCheckGap, TypedCheckGapCode, TypedCheckPlan, TypedCheckSpec,
    TypedChecksProfile,
};
use sych_core::{Redactor, SchemaVersion};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{
    BrowserRuntimeConfig, FunctionalActionHandler, FunctionalActionOutput, TypedCheckRuntime,
    execute_browser_check, execute_functional_check, execute_http_check, execute_read_only_sql,
    execute_typed_plan, prepare_read_only_sql, validate_read_only_sql,
};

#[test]
fn sql_guard_accepts_select_and_rejects_writes_and_multistatement() {
    assert!(validate_read_only_sql("SELECT COUNT(*) FROM orders WHERE key = ?1").is_ok());
    assert!(
        validate_read_only_sql(
            "WITH recent AS (SELECT id FROM orders) SELECT COUNT(*) FROM recent"
        )
        .is_ok()
    );
    for bad in [
        "INSERT INTO orders VALUES (1, 'k')",
        "UPDATE orders SET status = 'paid'",
        "DELETE FROM orders",
        "DROP TABLE orders",
        "PRAGMA journal_mode = WAL",
        "SELECT 1; DELETE FROM orders",
        "SELECT * FROM orders FOR UPDATE",
    ] {
        assert!(validate_read_only_sql(bad).is_err(), "must reject: {bad}");
    }
}

#[tokio::test]
async fn read_only_sqlite_connection_cannot_write_and_executes_approved_select() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("orders.sqlite");
    let write_opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let mut writer = SqliteConnection::connect_with(&write_opts)
        .await
        .expect("open writable");
    sqlx::query("CREATE TABLE orders (id INTEGER PRIMARY KEY, idem_key TEXT, secret_token TEXT)")
        .execute(&mut writer)
        .await
        .expect("create");
    sqlx::query("INSERT INTO orders (idem_key, secret_token) VALUES ('k1', 'top-secret-value')")
        .execute(&mut writer)
        .await
        .expect("seed");
    writer.close().await.expect("close");

    // Directly prove that a read-only connection to this fixture rejects mutations at the DB engine.
    let ro_opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .read_only(true)
        .create_if_missing(false);
    let mut ro_conn = SqliteConnection::connect_with(&ro_opts)
        .await
        .expect("open ro");
    let write_attempt =
        sqlx::query("INSERT INTO orders (idem_key, secret_token) VALUES ('k2', 'x')")
            .execute(&mut ro_conn)
            .await;
    assert!(
        write_attempt.is_err(),
        "observation connection must reject database writes"
    );
    ro_conn.close().await.expect("close ro");

    let policy = ReadOnlySqlPolicy {
        database_path: None,
        queries: BTreeMap::from([(
            "count_and_token".into(),
            ApprovedSqlQuery {
                sql: "SELECT COUNT(*) AS orders_count, MAX(secret_token) AS api_token FROM orders WHERE idem_key = ?1"
                    .into(),
                params: BTreeMap::from([("key".into(), ScalarType::Text)]),
                max_rows: Some(10),
            },
        )]),
        max_rows: 64,
        timeout_ms: 5000,
    };
    let spec = ReadOnlySqlCheckSpec {
        id: "db_check".into(),
        query_id: "count_and_token".into(),
        params: BTreeMap::from([("key".into(), ScalarValue::Text("k1".into()))]),
        max_rows: None,
    };
    let obs = execute_read_only_sql(Some(&db_path), &spec, &policy, Redactor::builtin())
        .await
        .expect("select ok");
    assert_eq!(
        obs.scalars.get("orders_count"),
        Some(&ScalarValue::Integer(1))
    );
    assert_eq!(
        obs.scalars.get("sql.row_count"),
        Some(&ScalarValue::Integer(1))
    );
    assert_ne!(
        obs.scalars.get("api_token"),
        Some(&ScalarValue::Text("top-secret-value".into())),
        "secret-named column values must be redacted"
    );
}

#[tokio::test]
async fn http_check_handles_loopback_extraction_missing_field_and_unreachable_gaps() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        for _ in 0..2 {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"order_id":"ord-1","status":"created"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-trace: ok\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });

    let policy = HttpCheckPolicy {
        base_url: Some(format!("http://{addr}")),
        allowed_methods: vec![HttpMethod::Post],
        allowed_path_prefixes: vec!["/orders".into()],
        allowed_request_headers: vec!["Idempotency-Key".into()],
        max_request_body_bytes: 4096,
        max_response_body_bytes: 4096,
        timeout_ms: 3000,
    };
    let ok_spec = HttpCheckSpec {
        id: "post_order".into(),
        method: HttpMethod::Post,
        path: "/orders".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::from([("Idempotency-Key".into(), "k-1".into())]),
        body: Some(json!({"sku": "a"})),
        extract_headers: vec!["x-trace".into()],
        extract_json: BTreeMap::from([("order_id".into(), "/order_id".into())]),
    };
    let obs = execute_http_check(
        policy.base_url.as_deref(),
        &ok_spec,
        &policy,
        Redactor::builtin(),
    )
    .await
    .expect("http ok");
    assert_eq!(
        obs.scalars.get("http.status"),
        Some(&ScalarValue::Integer(200))
    );
    assert_eq!(
        obs.scalars.get("order_id"),
        Some(&ScalarValue::Text("ord-1".into()))
    );

    // Missing JSON pointer must emit MissingJsonField gap (never silently null).
    let mut missing_spec = ok_spec.clone();
    missing_spec
        .extract_json
        .insert("missing".into(), "/does/not/exist".into());
    let gap = execute_http_check(
        policy.base_url.as_deref(),
        &missing_spec,
        &policy,
        Redactor::builtin(),
    )
    .await
    .expect_err("missing field gap");
    assert_eq!(gap.code, TypedCheckGapCode::MissingJsonField);

    // External URL is refused before any network I/O.
    let ext_gap = execute_http_check(
        Some("http://example.com:80"),
        &ok_spec,
        &policy,
        Redactor::builtin(),
    )
    .await
    .expect_err("external refused");
    assert_eq!(ext_gap.code, TypedCheckGapCode::Refused);
}

struct StubFunctional {
    missing_trace: bool,
}

impl FunctionalActionHandler for StubFunctional {
    fn execute(
        &self,
        _spec: &FunctionalCheckSpec,
    ) -> Result<FunctionalActionOutput, TypedCheckGap> {
        Ok(FunctionalActionOutput {
            exit_code: 0,
            scalars: BTreeMap::from([("emitted".into(), ScalarValue::Integer(1))]),
            events: (!self.missing_trace).then(|| {
                vec![ObservedEvent {
                    name: "order_created".into(),
                    attributes: BTreeMap::new(),
                }]
            }),
        })
    }
}

#[tokio::test]
async fn missing_functional_event_trace_produces_explicit_gap_not_empty_success() {
    let policy = FunctionalCheckPolicy {
        actions: BTreeMap::from([(
            "drain_events".into(),
            ApprovedFunctionalAction {
                description: None,
                inputs: BTreeMap::new(),
                expected_events: vec!["order_created".into()],
            },
        )]),
        timeout_ms: 2000,
    };
    let spec = FunctionalCheckSpec {
        id: "events".into(),
        action_id: "drain_events".into(),
        inputs: BTreeMap::new(),
        expected_events: vec!["order_created".into()],
    };
    let gap = execute_functional_check(
        Some(&StubFunctional {
            missing_trace: true,
        }),
        &spec,
        &policy,
        Redactor::builtin(),
    )
    .expect_err("missing trace must be gap");
    assert_eq!(gap.code, TypedCheckGapCode::MissingEventTrace);

    let profile = TypedChecksProfile {
        http: None,
        sql: None,
        functional: Some(policy),
        browser: None,
        checks: vec![TypedCheckSpec::Functional(spec.clone())],
        derive_expectations: false,
    };
    let plan = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![TypedCheckSpec::Functional(spec)],
    };
    let handler = StubFunctional {
        missing_trace: false,
    };
    let exec = execute_typed_plan(
        &profile,
        &plan,
        &TypedCheckRuntime {
            http_base_url: None,
            sql_db_path: None,
            functional_handler: Some(&handler),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await;
    assert_eq!(exec.gaps, Vec::new());
    assert_eq!(exec.observations.len(), 1);
    assert_eq!(exec.observations[0].events[0].name, "order_created");
}

#[tokio::test]
async fn multi_param_named_sql_binds_in_sql_order_and_enforces_row_cap_on_cte() {
    let params = BTreeMap::from([
        ("customer_id".into(), ScalarType::Text),
        ("status".into(), ScalarType::Text),
    ]);
    // Ambiguous positional `?` with multiple params must be rejected.
    assert!(
        prepare_read_only_sql(
            "SELECT * FROM orders WHERE status = ? AND customer_id = ?",
            &params
        )
        .is_err()
    );

    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("multi.sqlite");
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let mut writer = SqliteConnection::connect_with(&opts).await.expect("open");
    sqlx::query("CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT, customer_id TEXT)")
        .execute(&mut writer)
        .await
        .expect("create");
    for idx in 1..=5 {
        sqlx::query("INSERT INTO orders (id, status, customer_id) VALUES (?1, 'paid', 'cust-9')")
            .bind(idx)
            .execute(&mut writer)
            .await
            .expect("seed");
    }
    writer.close().await.expect("close");

    // `status` appears BEFORE `customer_id` in SQL, opposite to BTreeMap alphabetical order.
    let policy = ReadOnlySqlPolicy {
        database_path: None,
        queries: BTreeMap::from([(
            "by_status_and_customer".into(),
            ApprovedSqlQuery {
                sql: "WITH matched AS (SELECT id FROM orders WHERE status = :status AND customer_id = :customer_id) SELECT id FROM matched ORDER BY id"
                    .into(),
                params,
                max_rows: Some(2),
            },
        )]),
        max_rows: 10,
        timeout_ms: 5000,
    };
    let spec = ReadOnlySqlCheckSpec {
        id: "cte_check".into(),
        query_id: "by_status_and_customer".into(),
        params: BTreeMap::from([
            ("customer_id".into(), ScalarValue::Text("cust-9".into())),
            ("status".into(), ScalarValue::Text("paid".into())),
        ]),
        max_rows: None,
    };
    let obs = execute_read_only_sql(Some(&db_path), &spec, &policy, Redactor::builtin())
        .await
        .expect("named multi-param cte ok");
    assert_eq!(
        obs.scalars.get("sql.row_count"),
        Some(&ScalarValue::Integer(2))
    );
    assert_eq!(
        obs.scalars.get("sql.truncated"),
        Some(&ScalarValue::Bool(true))
    );
    assert!(obs.truncated);
}

#[tokio::test]
async fn browser_executor_refuses_unapproved_origin_and_handles_missing_browser() {
    use sych_core::typed_checks::{
        BrowserCheckPolicy, BrowserCheckSpec, BrowserStep, BrowserViewport, DEFAULT_BROWSER_LOCALE,
        DEFAULT_BROWSER_TIMEZONE,
    };

    let policy = BrowserCheckPolicy {
        allowed_origins: vec!["http://127.0.0.1:4173".into()],
        allowed_path_prefixes: vec!["/checkout".into()],
        viewport: BrowserViewport::default(),
        locale: DEFAULT_BROWSER_LOCALE.into(),
        timezone: DEFAULT_BROWSER_TIMEZONE.into(),
        max_steps: 10,
        timeout_ms: 5000,
        max_output_bytes: 32_768,
        max_artifact_bytes: 1_048_576,
        capture_screenshots: true,
        capture_trace: false,
        mask_selectors: Vec::new(),
    };
    let spec = BrowserCheckSpec {
        id: "checkout_browser".into(),
        origin: None,
        steps: vec![BrowserStep::Navigate {
            path: "/checkout".into(),
            query: BTreeMap::new(),
        }],
    };

    let refused = execute_browser_check(
        &spec,
        &policy,
        BrowserRuntimeConfig {
            origin: Some("https://external.example"),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await
    .expect_err("external origin must be refused");
    assert_eq!(refused.code, TypedCheckGapCode::Refused);

    let wrong_port = execute_browser_check(
        &spec,
        &policy,
        BrowserRuntimeConfig {
            origin: Some("http://127.0.0.1:9999"),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await
    .expect_err("unapproved loopback port must be refused");
    assert_eq!(wrong_port.code, TypedCheckGapCode::Refused);

    let missing_browser = execute_browser_check(
        &spec,
        &policy,
        BrowserRuntimeConfig {
            origin: Some("http://127.0.0.1:4173"),
            browser_executable: Some(Path::new("/nonexistent/chromium-binary")),
            ..Default::default()
        },
        Redactor::builtin(),
    )
    .await
    .expect_err("missing browser binary must report BrowserUnavailable");
    assert_eq!(missing_browser.code, TypedCheckGapCode::BrowserUnavailable);
}
