//! Read-only parameterized SQL observation executor (`#369`).

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{AssertSqlSafe, Column, Connection, Row, SqliteConnection, TypeInfo, ValueRef};
use sych_core::Redactor;
use sych_core::runtime_obs::{ObservedEvent, ScalarValue, ScenarioObservation};
use sych_core::typed_checks::{
    ApprovedSqlQuery, ReadOnlySqlCheckSpec, ReadOnlySqlPolicy, TypedCheckGap, TypedCheckGapCode,
};
use tokio::time::{Instant, timeout_at};

use super::sql_guard::prepare_read_only_sql;
use super::{MAX_SCALARS_PER_CHECK, clean_text};

/// Executes one validated read-only SQL check against a SQLite fixture opened in strict
/// `read_only(true)` mode after `sqlparser` AST verification.
///
/// # Errors
/// Returns an explicit [`TypedCheckGap`] on SQL refusal, missing database, write rejection, or timeout.
pub async fn execute_read_only_sql(
    db_path: Option<&Path>,
    spec: &ReadOnlySqlCheckSpec,
    policy: &ReadOnlySqlPolicy,
    redactor: &Redactor,
) -> Result<ScenarioObservation, TypedCheckGap> {
    let gap = |code: TypedCheckGapCode, detail: String| TypedCheckGap {
        check_id: spec.id.clone(),
        code,
        detail,
    };
    let approved = policy.queries.get(&spec.query_id).ok_or_else(|| {
        gap(
            TypedCheckGapCode::Refused,
            format!("query_id `{}` is not approved", spec.query_id),
        )
    })?;
    let (rewritten_sql, bind_order) = prepare_read_only_sql(&approved.sql, &approved.params)
        .map_err(|why| gap(TypedCheckGapCode::SqlRejected, why))?;

    let path = db_path.ok_or_else(|| {
        gap(
            TypedCheckGapCode::UnreachableFixture,
            "no disposable SQLite database path is available".into(),
        )
    })?;
    if !path.is_file() {
        return Err(gap(
            TypedCheckGapCode::UnreachableFixture,
            format!(
                "SQLite fixture database `{}` does not exist",
                path.display()
            ),
        ));
    }

    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false);
    let deadline = Instant::now() + Duration::from_millis(u64::from(policy.timeout_ms));
    let mut conn = timeout_at(deadline, SqliteConnection::connect_with(&opts))
        .await
        .map_err(|_| {
            gap(
                TypedCheckGapCode::Timeout,
                "SQLite connect timed out".into(),
            )
        })?
        .map_err(|e| {
            gap(
                TypedCheckGapCode::SqlError,
                format!("SQLite open failed: {e}"),
            )
        })?;

    let limit = effective_row_limit(spec, approved, policy);
    let rows = run_bound_sqlite_query(
        &mut conn,
        &rewritten_sql,
        &bind_order,
        spec,
        limit,
        deadline,
    )
    .await
    .map_err(|(code, detail)| gap(code, detail))?;
    let _ = conn.close().await;

    Ok(rows_to_observation(spec, limit, &rows, redactor))
}

fn effective_row_limit(
    spec: &ReadOnlySqlCheckSpec,
    approved: &ApprovedSqlQuery,
    policy: &ReadOnlySqlPolicy,
) -> usize {
    usize::try_from(
        spec.max_rows
            .unwrap_or_else(|| approved.max_rows.unwrap_or(policy.max_rows))
            .min(policy.max_rows),
    )
    .unwrap_or(64)
}

fn rows_to_observation(
    spec: &ReadOnlySqlCheckSpec,
    limit: usize,
    rows: &[SqliteRow],
    redactor: &Redactor,
) -> ScenarioObservation {
    let truncated = rows.len() > limit;
    let shown = rows.len().min(limit);

    let mut scalars = BTreeMap::new();
    scalars.insert(
        "sql.row_count".into(),
        ScalarValue::Integer(i64::try_from(shown).unwrap_or(i64::MAX)),
    );
    scalars.insert("sql.truncated".into(), ScalarValue::Bool(truncated));

    let mut notes = Vec::new();
    if truncated {
        notes.push(format!("SQL rows truncated to {limit}"));
    }

    for (row_idx, row) in rows.iter().take(shown).enumerate() {
        for (col_idx, col) in row.columns().iter().enumerate() {
            if scalars.len() >= MAX_SCALARS_PER_CHECK {
                notes.push(format!("SQL scalars capped at {MAX_SCALARS_PER_CHECK}"));
                break;
            }

            let val = sqlite_cell_to_scalar(row, col_idx, col.name(), redactor);
            let key = if shown == 1 {
                col.name().to_owned()
            } else {
                format!("row.{row_idx}.{}", col.name())
            };
            scalars.insert(key, val);
        }
    }

    let mut ev_attrs = BTreeMap::new();
    ev_attrs.insert("query_id".into(), ScalarValue::Text(spec.query_id.clone()));
    ev_attrs.insert(
        "row_count".into(),
        ScalarValue::Integer(i64::try_from(shown).unwrap_or(i64::MAX)),
    );
    ScenarioObservation {
        id: spec.id.clone(),
        scalars,
        events: vec![ObservedEvent {
            name: "sql_query".into(),
            attributes: ev_attrs,
        }],
        exit_code: Some(0),
        truncated: !notes.is_empty(),
        truncation_notes: notes,
    }
}

async fn run_bound_sqlite_query(
    conn: &mut SqliteConnection,
    rewritten_sql: &str,
    bind_order: &[String],
    spec: &ReadOnlySqlCheckSpec,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<SqliteRow>, (TypedCheckGapCode, String)> {
    // `rewritten_sql` comes strictly from the trusted server config, passed `sqlparser` AST
    // read-only validation, runs on a `read_only(true)` connection, binds every parameter in
    // exact SQL occurrence order, and caps rows inside SQLite at `limit + 1`.
    let fetch_cap = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let bounded_sql = format!("SELECT * FROM ({rewritten_sql}) LIMIT ?");
    let mut query = sqlx::query(AssertSqlSafe(bounded_sql));
    for param_name in bind_order {
        let Some(value) = spec.params.get(param_name) else {
            return Err((
                TypedCheckGapCode::Refused,
                format!("missing required SQL parameter `{param_name}`"),
            ));
        };
        query = match value {
            ScalarValue::Null => query.bind(Option::<String>::None),
            ScalarValue::Bool(b) => query.bind(*b),
            ScalarValue::Integer(i) => query.bind(*i),
            ScalarValue::Decimal(d) => match f64::from_str(d) {
                Ok(n) => query.bind(n),
                Err(_) => query.bind(d.as_str()),
            },
            ScalarValue::Text(t) => query.bind(t.as_str()),
        };
    }
    query = query.bind(fetch_cap);

    timeout_at(deadline, query.fetch_all(conn))
        .await
        .map_err(|_| {
            (
                TypedCheckGapCode::Timeout,
                "SQL query execution timed out".into(),
            )
        })?
        .map_err(|e| {
            (
                TypedCheckGapCode::SqlError,
                format!("SQL query failed: {e}"),
            )
        })
}

fn sqlite_cell_to_scalar(
    row: &SqliteRow,
    idx: usize,
    col_name: &str,
    redactor: &Redactor,
) -> ScalarValue {
    let Ok(raw) = row.try_get_raw(idx) else {
        return ScalarValue::Null;
    };
    if raw.is_null() {
        return ScalarValue::Null;
    }

    match raw.type_info().name() {
        "INTEGER" => row
            .try_get::<i64, _>(idx)
            .map_or(ScalarValue::Null, ScalarValue::Integer),
        "REAL" => row
            .try_get::<f64, _>(idx)
            .map_or(ScalarValue::Null, |v| ScalarValue::Decimal(v.to_string())),
        "BOOLEAN" => row
            .try_get::<bool, _>(idx)
            .map_or(ScalarValue::Null, ScalarValue::Bool),
        _ => row.try_get::<String, _>(idx).map_or_else(
            |_| ScalarValue::Text("<binary>".into()),
            |s| ScalarValue::Text(clean_text(redactor, col_name, &s)),
        ),
    }
}
