//! Fetching pinned commits into a local bare mirror: exact object ids, no tags,
//! hooks, redirects or lazy fetches; the token travels in origin-scoped `GIT_CONFIG_*`
//! environment, never in argv or the URL. Nothing is checked out or executed.
//!
//! `auth` is the HTTP Basic `(user, token)` of a fetch: GitHub takes `x-access-token`, GitLab
//! `oauth2`.

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use url::Url;

use super::command::{command, run_within};
use super::{Git, SnapshotError};

mod alternates;

pub use alternates::prepare_mirror_commits;

fn is_loopback_http(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "http"
        && parsed.host_str().is_some_and(|h| {
            matches!(
                h.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "[::1]" | "::1" | "localhost" | "github.localhost"
            )
        })
}

pub(super) fn is_full_commit_oid(oid: &str) -> bool {
    oid.len() >= 40 && oid.chars().all(|ch| ch.is_ascii_hexdigit())
}

pub(super) fn ensure_bare_mirror(mirror: &Path, timeout: Duration) -> Result<(), SnapshotError> {
    if !mirror.join("HEAD").exists() {
        let mut init = command();
        init.args(["init", "--bare", "--quiet"]).arg(mirror);
        expect_success(run_within(init, timeout)?, "init", None)?;
    }

    Ok(())
}

fn http_origin_extra_header_key(url: &str) -> Result<String, SnapshotError> {
    let parsed = Url::parse(url)
        .map_err(|_| SnapshotError::InvalidInput("invalid repository fetch URL".into()))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| SnapshotError::InvalidInput("fetch URL has no host".into()))?
        .to_ascii_lowercase();
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    Ok(format!("http.{origin}/.extraHeader"))
}

fn run_git_fetch(
    mirror: &Path,
    url: &str,
    auth: Option<(&str, &str)>,
    refspecs: &[String],
    timeout: Duration,
) -> Result<(), SnapshotError> {
    let https = url.starts_with("https://");
    let loopback_http = !https && is_loopback_http(url);
    if !https && !loopback_http && !url.starts_with("file://") {
        return Err(SnapshotError::InvalidInput(
            "a mirror fetches over https (or file:// for local fixtures)".into(),
        ));
    }

    ensure_bare_mirror(mirror, timeout)?;
    if refspecs.is_empty() {
        return Ok(());
    }

    let mut fetch = command();
    let mut basic_secret = None;
    if let Some((user, token)) = auth.filter(|_| https || loopback_http) {
        let key = http_origin_extra_header_key(url)?;
        let basic = STANDARD.encode(format!("{user}:{token}"));
        fetch
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", key)
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Basic {basic}"),
            );
        basic_secret = Some((token, basic));
    }

    fetch.args([
        "-c",
        "http.followRedirects=false",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.file.allow=always",
    ]);
    if loopback_http {
        fetch.args(["-c", "protocol.http.allow=always"]);
    }

    fetch
        .arg("--git-dir")
        .arg(mirror)
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
        ])
        .arg(url)
        .args(refspecs);
    let scrub = basic_secret
        .as_ref()
        .map(|(tok, basic)| (*tok, basic.as_str()));
    expect_success(run_within(fetch, timeout)?, "fetch", scrub)
}

/// Fetches `commits` (full object ids) from `url` into `mirror`, creating it on first use. The
/// commits stay referenced under `refs/sych/` so later runs read them without the network.
pub fn fetch_commits(
    mirror: &Path,
    url: &str,
    auth: Option<(&str, &str)>,
    commits: &[&str],
    timeout: Duration,
) -> Result<(), SnapshotError> {
    if commits.iter().any(|c| !is_full_commit_oid(c)) {
        return Err(SnapshotError::InvalidInput(
            "only full commit ids are fetched".into(),
        ));
    }

    let refspecs: Vec<String> = commits
        .iter()
        .map(|c| format!("+{c}:refs/sych/{c}"))
        .collect();
    run_git_fetch(mirror, url, auth, &refspecs, timeout)
}

/// Fallback for servers that advertise a request's head ref (`refs/pull/N/head`,
/// `refs/merge-requests/N/head`) without allowing direct OID wants: fetches `source_ref` into a
/// temporary ref and verifies its commit OID matches `expected_head_sha`.
pub fn fetch_ref_commit(
    mirror: &Path,
    url: &str,
    auth: Option<(&str, &str)>,
    source_ref: &str,
    expected_head_sha: &str,
    timeout: Duration,
) -> Result<(), SnapshotError> {
    if !is_full_commit_oid(expected_head_sha) {
        return Err(SnapshotError::InvalidInput(
            "only full commit ids are fetched".into(),
        ));
    }

    if !source_ref.starts_with("refs/") || source_ref.contains(['.', ':', ' ', '^', '~', '*']) {
        return Err(SnapshotError::InvalidInput(format!(
            "unexpected source ref `{source_ref}`"
        )));
    }

    let temp_ref = format!("refs/sych/tmp-{expected_head_sha}");
    let refspecs = [format!("+{source_ref}:{temp_ref}")];
    run_git_fetch(mirror, url, auth, &refspecs, timeout)?;

    let git = Git::open(mirror)?;
    let resolved = git.stdout(["rev-parse", "--verify", &format!("{temp_ref}^{{commit}}")]);
    let _ = git.output(["update-ref", "-d", &temp_ref]);
    let bytes = resolved?;
    let actual = String::from_utf8_lossy(&bytes).trim().to_owned();
    if !actual.eq_ignore_ascii_case(expected_head_sha) {
        return Err(SnapshotError::Git(format!(
            "{source_ref} moved during fetch (expected {expected_head_sha}, got {actual})"
        )));
    }

    let pinned_ref = format!("refs/sych/{expected_head_sha}");
    git.stdout(["update-ref", &pinned_ref, expected_head_sha])?;
    Ok(())
}

fn scrub_secret(text: &str, secret: Option<(&str, &str)>) -> String {
    let Some((token, basic)) = secret else {
        return text.to_owned();
    };
    let mut out = text.to_owned();
    if !basic.is_empty() {
        out = out.replace(basic, "[REDACTED]");
    }

    if !token.is_empty() {
        out = out.replace(token, "[REDACTED]");
    }

    out
}

fn expect_success(
    output: Option<Output>,
    step: &str,
    secret: Option<(&str, &str)>,
) -> Result<(), SnapshotError> {
    match output {
        None => Err(SnapshotError::Git(format!("{step} timed out"))),
        Some(out) if out.status.success() => Ok(()),
        Some(out) => {
            let detail = scrub_secret(String::from_utf8_lossy(&out.stderr).trim(), secret);
            Err(SnapshotError::Git(format!("{step} failed: {detail}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_header_config_key_scopes_to_exact_origin() {
        assert_eq!(
            http_origin_extra_header_key("https://GitHub.COM/bondiano/sych.git").expect("key"),
            "http.https://github.com/.extraHeader"
        );
        assert_eq!(
            http_origin_extra_header_key("http://127.0.0.1:54321/acme/shop.git").expect("key"),
            "http.http://127.0.0.1:54321/.extraHeader"
        );
        assert_eq!(
            http_origin_extra_header_key("https://ghe.corp.example:8443/acme/shop.git")
                .expect("key"),
            "http.https://ghe.corp.example:8443/.extraHeader"
        );
        assert!(is_loopback_http(
            "http://github.localhost:3000/acme/shop.git"
        ));
        assert!(is_loopback_http("http://GitHub.Localhost/acme/shop.git"));
        assert!(!is_loopback_http("https://github.localhost/acme/shop.git"));
        assert!(!is_loopback_http("http://ghe.corp.example/acme/shop.git"));
    }
}
