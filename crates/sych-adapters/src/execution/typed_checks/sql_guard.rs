//! Static AST verification and safe placeholder binding preparation for read-only SQL checks.

use std::collections::{BTreeMap, BTreeSet};

use sqlparser::ast::{SetExpr, Statement};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer};
use sych_core::typed_checks::ScalarType;

/// Parses `sql` with `sqlparser` and verifies it is a single read-only `SELECT` / `WITH` query
/// with no DML, DDL, locking clauses, `PRAGMA`, `ATTACH`, or multi-statement payloads.
///
/// # Errors
/// Returns an explanation whenever `sql` cannot be parsed or contains any non-read-only syntax.
pub fn validate_read_only_sql(sql: &str) -> Result<(), String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("approved SQL query must not be empty".into());
    }

    let dialect = SQLiteDialect {};
    let statements =
        Parser::parse_sql(&dialect, trimmed).map_err(|e| format!("invalid SQL syntax: {e}"))?;
    if statements.len() != 1 {
        return Err(format!(
            "approved SQL query must contain exactly 1 statement (found {})",
            statements.len()
        ));
    }

    let Statement::Query(query) = &statements[0] else {
        return Err(format!(
            "only read-only SELECT/WITH queries are allowed (got `{}`)",
            statement_kind(&statements[0])
        ));
    };

    if !query.locks.is_empty() {
        return Err("row-locking clauses (FOR UPDATE / FOR SHARE) are forbidden".into());
    }

    validate_set_expr(&query.body)?;
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            if !cte.query.locks.is_empty() {
                return Err("locking clauses inside CTEs are forbidden".into());
            }

            validate_set_expr(&cte.query.body)?;
        }
    }

    Ok(())
}

/// Validates `sql` as a single read-only query and maps its placeholders to an explicit positional
/// bind order matching `declared_params`.
///
/// Single-parameter queries may use `?`, `?1`, or a named `:param`/`$param`/`@param` placeholder.
/// Multi-parameter queries must use named placeholders (`:param`, `$param`, or `@param`) so
/// declaration map ordering can never silently swap bound values.
///
/// # Errors
/// Returns an explanation when `sql` is not read-only or its placeholders do not match `declared_params`.
pub fn prepare_read_only_sql(
    sql: &str,
    declared_params: &BTreeMap<String, ScalarType>,
) -> Result<(String, Vec<String>), String> {
    validate_read_only_sql(sql)?;
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let dialect = SQLiteDialect {};
    let tokens = Tokenizer::new(&dialect, trimmed)
        .tokenize_with_location()
        .map_err(|e| format!("invalid SQL tokens: {e}"))?;

    let collected = collect_placeholders(trimmed, &tokens, declared_params)?;

    for declared in declared_params.keys() {
        if !collected.referenced.contains(declared) {
            return Err(format!(
                "declared SQL parameter `{declared}` is never referenced in the query"
            ));
        }
    }

    let mut rewritten = String::with_capacity(trimmed.len());
    let mut cursor = 0;
    for (start, end, rep) in collected.replacements {
        rewritten.push_str(&trimmed[cursor..start]);
        rewritten.push_str(rep);
        cursor = end;
    }
    rewritten.push_str(&trimmed[cursor..]);
    Ok((rewritten, collected.bind_order))
}

struct CollectedPlaceholders {
    replacements: Vec<(usize, usize, &'static str)>,
    bind_order: Vec<String>,
    referenced: BTreeSet<String>,
}

fn collect_placeholders(
    trimmed: &str,
    tokens: &[TokenWithSpan],
    declared_params: &BTreeMap<String, ScalarType>,
) -> Result<CollectedPlaceholders, String> {
    let mut bind_order = Vec::new();
    let mut replacements: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut referenced = BTreeSet::new();
    let mut i = 0;
    while i < tokens.len() {
        let tws = &tokens[i];
        // `SQLiteDialect` tokenizes `:name` as adjacent `Token::Colon` + unquoted `Token::Word`,
        // while `?`, `?1`, `$name`, and `@name` arrive as `Token::Placeholder`.
        if matches!(tws.token, Token::Colon)
            && let Some(next) = tokens.get(i + 1)
            && let Token::Word(word) = &next.token
            && word.quote_style.is_none()
            && tws.span.end == next.span.start
        {
            let name = word.value.as_str();
            if !declared_params.contains_key(name) {
                return Err(format!(
                    "SQL placeholder `:{name}` is not declared in query params"
                ));
            }

            let (start, end) = span_byte_range(
                trimmed,
                tws.span.start.line,
                tws.span.start.column,
                next.span.end.line,
                next.span.end.column,
            )
            .ok_or_else(|| format!("could not locate SQL placeholder `:{name}`"))?;
            referenced.insert(name.to_owned());
            bind_order.push(name.to_owned());
            replacements.push((start, end, "?"));
            i += 2;
            continue;
        }

        let Token::Placeholder(placeholder) = &tws.token else {
            i += 1;
            continue;
        };
        let (start, end) = span_byte_range(
            trimmed,
            tws.span.start.line,
            tws.span.start.column,
            tws.span.end.line,
            tws.span.end.column,
        )
        .ok_or_else(|| format!("could not locate SQL placeholder `{placeholder}`"))?;
        let name = resolve_placeholder_name(placeholder, declared_params)?;
        referenced.insert(name.clone());
        bind_order.push(name);
        replacements.push((start, end, "?"));
        i += 1;
    }
    Ok(CollectedPlaceholders {
        replacements,
        bind_order,
        referenced,
    })
}

fn resolve_placeholder_name(
    placeholder: &str,
    declared_params: &BTreeMap<String, ScalarType>,
) -> Result<String, String> {
    if placeholder == "?" || placeholder == "?1" {
        if declared_params.len() != 1 {
            return Err(
                "multi-parameter SQL queries must use named :param placeholders (not positional `?`)"
                    .into(),
            );
        }

        return Ok(declared_params.keys().next().expect("len == 1").clone());
    }

    if let Some(name) = placeholder
        .strip_prefix(':')
        .or_else(|| placeholder.strip_prefix('$'))
        .or_else(|| placeholder.strip_prefix('@'))
        && !name.is_empty()
    {
        if !declared_params.contains_key(name) {
            return Err(format!(
                "SQL placeholder `{placeholder}` is not declared in query params"
            ));
        }

        return Ok(name.to_owned());
    }

    Err(format!(
        "unsupported SQL placeholder `{placeholder}`; use named `:param` placeholders"
    ))
}

fn span_byte_range(
    src: &str,
    start_line: u64,
    start_col: u64,
    end_line: u64,
    end_col: u64,
) -> Option<(usize, usize)> {
    let start = line_col_to_byte(src, start_line, start_col)?;
    let end = line_col_to_byte(src, end_line, end_col)?;
    (start <= end && end <= src.len()).then_some((start, end))
}

fn line_col_to_byte(src: &str, target_line: u64, target_col: u64) -> Option<usize> {
    if target_line == 0 || target_col == 0 {
        return None;
    }

    let mut line = 1u64;
    let mut col = 1u64;
    for (idx, ch) in src.char_indices() {
        if line == target_line && col == target_col {
            return Some(idx);
        }

        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line == target_line && col == target_col).then_some(src.len())
}

fn validate_set_expr(body: &SetExpr) -> Result<(), String> {
    match body {
        SetExpr::Select(select) => {
            if select.into.is_some() {
                return Err("SELECT INTO is forbidden in read-only SQL checks".into());
            }

            Ok(())
        }
        SetExpr::Query(inner) => {
            if !inner.locks.is_empty() {
                return Err("locking clauses inside subqueries are forbidden".into());
            }

            validate_set_expr(&inner.body)
        }
        SetExpr::SetOperation { left, right, .. } => {
            validate_set_expr(left)?;
            validate_set_expr(right)
        }
        SetExpr::Values(_) | SetExpr::Table(_) => Ok(()),
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {
            Err("data-modifying query body is forbidden in read-only SQL checks".into())
        }
    }
}

fn statement_kind(stmt: &Statement) -> &'static str {
    match stmt {
        Statement::Insert(_) => "INSERT",
        Statement::Update(_) => "UPDATE",
        Statement::Delete(_) => "DELETE",
        Statement::CreateTable(_) => "CREATE TABLE",
        Statement::Drop { .. } => "DROP",
        Statement::AlterTable(_) => "ALTER TABLE",
        Statement::Pragma { .. } => "PRAGMA",
        Statement::AttachDatabase { .. } => "ATTACH",
        _ => "NON_QUERY",
    }
}
