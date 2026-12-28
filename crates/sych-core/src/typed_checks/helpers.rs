//! Low-level lexical and path validation helpers for typed checks (`#369`).

use url::{Host, Url};

/// Returns `true` only for a loopback `http://` URL (`localhost`, `127.0.0.0/8`, `::1`) with no
/// embedded userinfo (`user:pass@host`).
pub(super) fn is_loopback_http(text: &str) -> bool {
    let Ok(url) = Url::parse(text) else {
        return false;
    };
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }

    match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Validates a loopback-only browser origin (`http://127.0.0.1[:port]`, `http://localhost[:port]`,
/// `http://[::1][:port]`) with no userinfo, path segments, query, or fragment.
///
/// # Errors
/// Returns an explanation when `origin` is malformed, external, non-HTTP, or carries credentials
/// or path/query components.
pub fn validate_browser_origin(origin: &str) -> Result<(), String> {
    let url = Url::parse(origin).map_err(|e| format!("invalid origin `{origin}`: {e}"))?;
    if url.scheme() != "http" {
        return Err(format!(
            "origin `{origin}` must use local http:// (external or non-HTTP schemes are forbidden)"
        ));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "origin `{origin}` must not contain embedded credentials"
        ));
    }

    if url.query().is_some()
        || url.fragment().is_some()
        || (url.path() != "/" && !url.path().is_empty())
    {
        return Err(format!(
            "origin `{origin}` must contain only scheme, loopback host, and optional port"
        ));
    }

    let loopback = match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !loopback {
        return Err(format!(
            "origin `{origin}` is not a loopback origin (external browsing is forbidden)"
        ));
    }

    Ok(())
}

/// Returns `true` when `candidate` is a valid loopback origin allowed by `allowed`.
///
/// An `allowed` entry with an explicit port matches only that exact origin; an entry without a
/// port (e.g. `http://127.0.0.1`) matches any port on the same loopback scheme and host.
#[must_use]
pub fn origin_matches_allowed(candidate: &str, allowed: &str) -> bool {
    if validate_browser_origin(candidate).is_err() || validate_browser_origin(allowed).is_err() {
        return false;
    }

    let (Ok(cand), Ok(allow)) = (Url::parse(candidate), Url::parse(allowed)) else {
        return false;
    };
    if cand.scheme() != allow.scheme() || cand.host() != allow.host() {
        return false;
    }

    match allow.port() {
        Some(port) => cand.port() == Some(port),
        None => true,
    }
}

pub(super) fn validate_browser_locale(locale: &str) -> Result<(), String> {
    if locale.is_empty()
        || locale.len() > 35
        || !locale
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(format!("locale `{locale}` must be a valid BCP-47 tag"));
    }

    Ok(())
}

pub(super) fn validate_browser_timezone(tz: &str) -> Result<(), String> {
    if tz.is_empty()
        || tz.len() > 64
        || tz.contains("..")
        || tz.starts_with('/')
        || tz.ends_with('/')
        || !tz
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
    {
        return Err(format!("timezone `{tz}` must be a valid IANA zone name"));
    }

    Ok(())
}

pub(super) fn validate_browser_selector(selector: &str) -> Result<(), String> {
    if selector.trim().is_empty() || selector.len() > 256 || selector.chars().any(char::is_control)
    {
        return Err("selector must be 1..=256 characters without control characters".into());
    }

    Ok(())
}

pub(super) fn validate_artifact_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || name == "."
        || name == ".."
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "screenshot name `{name}` must be 1..=64 safe ASCII characters ([A-Za-z0-9._-])"
        ));
    }

    Ok(())
}

pub(super) fn validate_relative_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err(format!(
            "path `{path}` must be a relative route starting with `/`"
        ));
    }

    if path.starts_with("//") || path.contains("://") || path.contains('\\') {
        return Err(format!(
            "path `{path}` must not contain a scheme, host, or backslash"
        ));
    }

    if path.contains('?') || path.contains('#') {
        return Err(format!(
            "path `{path}` must not embed query or fragment (use the `query` map)"
        ));
    }

    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "path `{path}` must not contain whitespace or control characters"
        ));
    }

    if path.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(format!(
            "path `{path}` must not contain `.` or `..` path traversal"
        ));
    }

    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err(format!(
            "path `{path}` must not contain percent-encoded traversal or separator sequences"
        ));
    }

    Ok(())
}

pub(super) fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }

    let norm = prefix.trim_end_matches('/');
    path.strip_prefix(norm)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub(super) fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Validates RFC 6901 JSON Pointer syntax (`/a/b/0`, `~0`, `~1`).
///
/// # Errors
/// Returns an explanation when `pointer` is empty, lacks a leading `/`, or contains an invalid `~` escape.
pub fn validate_json_pointer(pointer: &str) -> Result<(), String> {
    if !pointer.starts_with('/') {
        return Err("JSON pointer must start with `/`".into());
    }

    let bytes = pointer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'~' {
            match bytes.get(i + 1) {
                Some(b'0' | b'1') => i += 2,
                _ => return Err("invalid `~` escape (only `~0` and `~1` are allowed)".into()),
            }
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Pure lexical pre-check for `sych-core` config validation; `sych-adapters` performs an additional
/// full `sqlparser` AST proof and read-only DB connection enforcement before running any query.
pub(super) fn sql_lexical_read_only_check(sql: &str) -> Result<(), String> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err("approved SQL query must not be empty".into());
    }

    if trimmed.contains(';') {
        return Err("approved SQL query must be a single statement without embedded `;`".into());
    }

    let tokens = sql_identifier_tokens(trimmed);
    let Some(first_word) = tokens.first().map(String::as_str) else {
        return Err("approved SQL query must not be empty".into());
    };
    if first_word != "SELECT" && first_word != "WITH" {
        return Err(format!(
            "approved SQL query must be a read-only SELECT/WITH query (got `{first_word}`)"
        ));
    }

    for token in &tokens {
        if matches!(
            token.as_str(),
            "INSERT"
                | "UPDATE"
                | "DELETE"
                | "DROP"
                | "ALTER"
                | "CREATE"
                | "REPLACE"
                | "ATTACH"
                | "DETACH"
                | "PRAGMA"
                | "VACUUM"
                | "TRUNCATE"
        ) {
            return Err(format!(
                "approved SQL query contains forbidden write/admin keyword `{token}`"
            ));
        }
    }

    Ok(())
}

/// Extracts uppercase ASCII identifier/keyword tokens while skipping single-quoted literals and
/// `--` line comments so identifiers like `last_update` or string values are not misclassified.
fn sql_identifier_tokens(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'\'' {
                        i += 1;
                        continue;
                    }

                    break;
                }

                i += 1;
            }
            continue;
        }

        if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(sql[start..i].to_ascii_uppercase());
            continue;
        }

        i += 1;
    }
    tokens
}
