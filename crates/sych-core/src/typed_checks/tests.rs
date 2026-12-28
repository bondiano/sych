//! Unit tests for typed HTTP, read-only SQL, and functional check contracts (`#369`).

use std::collections::BTreeMap;

use serde_json::json;

use crate::SchemaVersion;
use crate::runtime_obs::ScalarValue;

use super::{
    ApprovedFunctionalAction, ApprovedSqlQuery, BrowserCheckPolicy, BrowserCheckSpec, BrowserStep,
    BrowserViewport, DEFAULT_BROWSER_LOCALE, DEFAULT_BROWSER_TIMEZONE, FunctionalCheckPolicy,
    FunctionalCheckSpec, HttpCheckPolicy, HttpCheckSpec, HttpMethod, ReadOnlySqlCheckSpec,
    ReadOnlySqlPolicy, ScalarType, TypedCheckPlan, TypedCheckSpec, TypedChecksProfile,
    validate_json_pointer,
};

fn sample_profile() -> TypedChecksProfile {
    TypedChecksProfile {
        http: Some(HttpCheckPolicy {
            base_url: Some("http://127.0.0.1:8080".into()),
            allowed_methods: vec![HttpMethod::Get, HttpMethod::Post],
            allowed_path_prefixes: vec!["/orders".into()],
            allowed_request_headers: vec!["Idempotency-Key".into()],
            max_request_body_bytes: 4096,
            max_response_body_bytes: 32_768,
            timeout_ms: 5000,
        }),
        sql: Some(ReadOnlySqlPolicy {
            database_path: Some("data/orders.db".parse().expect("path")),
            queries: BTreeMap::from([(
                "orders_by_key".into(),
                ApprovedSqlQuery {
                    sql: "SELECT COUNT(*) AS row_count FROM orders WHERE idempotency_key = ?1"
                        .into(),
                    params: BTreeMap::from([("key".into(), ScalarType::Text)]),
                    max_rows: Some(10),
                },
            )]),
            max_rows: 64,
            timeout_ms: 5000,
        }),
        functional: Some(FunctionalCheckPolicy {
            actions: BTreeMap::from([(
                "drain_order_events".into(),
                ApprovedFunctionalAction {
                    description: Some("Collect emitted order events".into()),
                    inputs: BTreeMap::from([("order_key".into(), ScalarType::Text)]),
                    expected_events: vec!["order_created".into()],
                },
            )]),
            timeout_ms: 5000,
        }),
        browser: None,
        checks: Vec::new(),
        derive_expectations: false,
    }
}

fn valid_plan() -> TypedCheckPlan {
    TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![
            TypedCheckSpec::Http(HttpCheckSpec {
                id: "create_order_1".into(),
                method: HttpMethod::Post,
                path: "/orders".into(),
                query: BTreeMap::new(),
                headers: BTreeMap::from([("Idempotency-Key".into(), "order-key-1".into())]),
                body: Some(json!({"sku": "widget", "qty": 2})),
                extract_headers: vec!["x-request-id".into()],
                extract_json: BTreeMap::from([("order_id".into(), "/order_id".into())]),
            }),
            TypedCheckSpec::ReadOnlySql(ReadOnlySqlCheckSpec {
                id: "db_order_count".into(),
                query_id: "orders_by_key".into(),
                params: BTreeMap::from([("key".into(), ScalarValue::Text("order-key-1".into()))]),
                max_rows: Some(5),
            }),
            TypedCheckSpec::Functional(FunctionalCheckSpec {
                id: "emitted_events".into(),
                action_id: "drain_order_events".into(),
                inputs: BTreeMap::from([(
                    "order_key".into(),
                    ScalarValue::Text("order-key-1".into()),
                )]),
                expected_events: vec!["order_created".into()],
            }),
        ],
    }
}

#[test]
fn valid_profile_and_plan_pass_validation() {
    let profile = sample_profile();
    assert_eq!(profile.problems(30), Vec::new());
    assert_eq!(profile.validate_plan(&valid_plan()), Ok(()));
}

#[test]
fn policy_rejects_external_urls_secret_db_paths_and_write_sql() {
    let mut profile = sample_profile();
    profile.http.as_mut().expect("http").base_url =
        Some("http://localhost:8080@evil.example/api".into());
    profile.sql.as_mut().expect("sql").database_path = Some(".env".parse().expect("path"));
    profile.sql.as_mut().expect("sql").queries.insert(
        "bad_write".into(),
        ApprovedSqlQuery {
            sql: "DELETE FROM orders WHERE id = ?1".into(),
            params: BTreeMap::new(),
            max_rows: None,
        },
    );
    let problems = profile.problems(30);
    assert!(
        problems.iter().any(|(f, _)| f == "http.base_url"),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|(f, _)| f == "sql.database_path"),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|(f, _)| f == "sql.queries.bad_write.sql"),
        "{problems:?}"
    );
}

#[test]
fn plan_validation_refuses_disallowed_targets_headers_queries_and_actions() {
    let profile = sample_profile();
    let bad_plan = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![
            TypedCheckSpec::Http(HttpCheckSpec {
                id: "bad_http".into(),
                method: HttpMethod::Delete,
                path: "/orders/../admin".into(),
                query: BTreeMap::new(),
                headers: BTreeMap::from([
                    ("Authorization".into(), "Bearer nope".into()),
                    ("X-Unapproved".into(), "1".into()),
                ]),
                body: None,
                extract_headers: Vec::new(),
                extract_json: BTreeMap::from([("x".into(), "missing-slash".into())]),
            }),
            TypedCheckSpec::ReadOnlySql(ReadOnlySqlCheckSpec {
                id: "bad_sql".into(),
                query_id: "unapproved_query".into(),
                params: BTreeMap::new(),
                max_rows: None,
            }),
            TypedCheckSpec::ReadOnlySql(ReadOnlySqlCheckSpec {
                id: "wrong_sql_param_type".into(),
                query_id: "orders_by_key".into(),
                params: BTreeMap::from([("key".into(), ScalarValue::Integer(42))]),
                max_rows: Some(99),
            }),
            TypedCheckSpec::Functional(FunctionalCheckSpec {
                id: "bad_func".into(),
                action_id: "rm_rf".into(),
                inputs: BTreeMap::new(),
                expected_events: Vec::new(),
            }),
        ],
    };
    let errs = profile.validate_plan(&bad_plan).expect_err("must refuse");
    let joined = errs.join("\n");
    assert!(joined.contains("HTTP method `DELETE`"), "{joined}");
    assert!(joined.contains("path traversal"), "{joined}");
    assert!(joined.contains("credential-bearing header"), "{joined}");
    assert!(joined.contains("allowed_request_headers"), "{joined}");
    assert!(
        joined.contains("JSON pointer must start with `/`"),
        "{joined}"
    );
    assert!(
        joined.contains("not an approved read-only query"),
        "{joined}"
    );
    assert!(joined.contains("wrong type"), "{joined}");
    assert!(joined.contains("max_rows (99)"), "{joined}");
    assert!(
        joined.contains("not an approved fixture action"),
        "{joined}"
    );
}

#[test]
fn json_pointer_validation_checks_escapes() {
    assert!(validate_json_pointer("/order/items/0").is_ok());
    assert!(validate_json_pointer("/a~1b/c~0d").is_ok());
    assert!(validate_json_pointer("no_slash").is_err());
    assert!(validate_json_pointer("/bad~2escape").is_err());
}

#[test]
fn rejects_percent_encoded_traversal_and_allows_keyword_substrings_in_column_names() {
    let mut profile = sample_profile();
    profile.sql.as_mut().expect("sql").queries.insert(
        "last_update_col".into(),
        ApprovedSqlQuery {
            sql: "SELECT last_update FROM orders WHERE status = 'UPDATE'".into(),
            params: BTreeMap::new(),
            max_rows: Some(5),
        },
    );
    assert_eq!(profile.problems(30), Vec::new());

    let encoded_traversal = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![TypedCheckSpec::Http(HttpCheckSpec {
            id: "encoded".into(),
            method: HttpMethod::Get,
            path: "/orders/%2e%2e/admin".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
            extract_headers: Vec::new(),
            extract_json: BTreeMap::new(),
        })],
    };
    let errs = profile
        .validate_plan(&encoded_traversal)
        .expect_err("must reject percent-encoded traversal");
    assert!(
        errs.iter().any(|e| e.contains("percent-encoded")),
        "{errs:?}"
    );
}

#[test]
fn browser_policy_and_plan_validate_bounds_origins_and_closed_actions() {
    let browser_policy = BrowserCheckPolicy {
        allowed_origins: vec!["http://127.0.0.1".into()],
        allowed_path_prefixes: vec!["/checkout".into()],
        viewport: BrowserViewport::default(),
        locale: DEFAULT_BROWSER_LOCALE.into(),
        timezone: DEFAULT_BROWSER_TIMEZONE.into(),
        max_steps: 6,
        timeout_ms: 10_000,
        max_output_bytes: 32_768,
        max_artifact_bytes: 1_048_576,
        capture_screenshots: true,
        capture_trace: false,
        mask_selectors: vec!["[data-secret]".into()],
    };
    let profile = TypedChecksProfile {
        browser: Some(browser_policy),
        ..TypedChecksProfile::default()
    };
    assert_eq!(profile.problems(30), Vec::new());

    let valid = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![TypedCheckSpec::Browser(BrowserCheckSpec {
            id: "checkout_ui".into(),
            origin: Some("http://127.0.0.1:4173".into()),
            steps: vec![
                BrowserStep::Navigate {
                    path: "/checkout".into(),
                    query: BTreeMap::new(),
                },
                BrowserStep::Fill {
                    selector: "#email".into(),
                    value: "buyer@fixture.local".into(),
                    sensitive: false,
                },
                BrowserStep::Click {
                    selector: "#submit".into(),
                },
                BrowserStep::WaitVisible {
                    selector: "#confirmation".into(),
                    timeout_ms: Some(3000),
                },
                BrowserStep::AssertText {
                    selector: "#confirmation".into(),
                    expected: "Order confirmed".into(),
                    exact: false,
                },
                BrowserStep::Screenshot {
                    name: "confirmed".into(),
                },
            ],
        })],
    };
    assert_eq!(profile.validate_plan(&valid), Ok(()));

    // Reject external origin, off-prefix path, excessive steps, and duplicate screenshot names.
    let bad = TypedCheckPlan {
        schema_version: SchemaVersion,
        checks: vec![TypedCheckSpec::Browser(BrowserCheckSpec {
            id: "bad_ui".into(),
            origin: Some("https://evil.example".into()),
            steps: vec![
                BrowserStep::Navigate {
                    path: "/admin/../secret".into(),
                    query: BTreeMap::new(),
                },
                BrowserStep::Click {
                    selector: "#a".into(),
                },
                BrowserStep::Click {
                    selector: "#b".into(),
                },
                BrowserStep::Click {
                    selector: "#c".into(),
                },
                BrowserStep::Click {
                    selector: "#d".into(),
                },
                BrowserStep::Screenshot { name: "dup".into() },
                BrowserStep::Screenshot { name: "dup".into() },
            ],
        })],
    };
    let errs = profile
        .validate_plan(&bad)
        .expect_err("must reject invalid browser plan");
    let joined = errs.join("\n");
    assert!(joined.contains("local http://"), "{joined}");
    assert!(joined.contains("exceeding browser.max_steps"), "{joined}");
    assert!(joined.contains("path traversal"), "{joined}");
    assert!(joined.contains("duplicate screenshot name"), "{joined}");

    // Unsupported actions (e.g. arbitrary JS evaluation) fail closed at deserialization.
    let unsupported_json = r#"{"action": "evaluate", "script": "alert(1)"}"#;
    assert!(
        serde_json::from_str::<BrowserStep>(unsupported_json).is_err(),
        "arbitrary JS evaluation step must be refused"
    );

    // Non-browser profile omits `browser` from canonical JSON so policy hashes stay identical.
    let non_browser = sample_profile();
    let encoded = serde_json::to_string(&non_browser).expect("serialize");
    assert!(
        !encoded.contains("\"browser\""),
        "non-browser profile must omit browser field: {encoded}"
    );
}
