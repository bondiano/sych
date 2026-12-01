//! Fetching pinned commits into a local bare mirror: exact object ids, no tags,
//! hooks or lazy fetches; the token travels in `GIT_CONFIG_*` environment, never in
//! argv or the URL. Nothing is checked out or executed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use url::Url;

use super::command::{command, run_within};
use super::{Git, SnapshotError};

fn is_loopback_http(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "http"
        && matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "[::1]" | "::1" | "localhost")
        )
}

fn is_full_commit_oid(oid: &str) -> bool {
    oid.len() >= 40 && oid.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn ensure_bare_mirror(mirror: &Path, timeout: Duration) -> Result<(), SnapshotError> {
    if !mirror.join("HEAD").exists() {
        let mut init = command();
        init.args(["init", "--bare", "--quiet"]).arg(mirror);
        expect_success(run_within(init, timeout)?, "init", None)?;
    }

    Ok(())
}

/// Fetches `commits` (full object ids) from `url` into `mirror`, creating it on first use. The
/// commits stay referenced under `refs/sych/` so later runs read them without the network.
pub fn fetch_commits(
    mirror: &Path,
    url: &str,
    token: Option<&str>,
    commits: &[&str],
    timeout: Duration,
) -> Result<(), SnapshotError> {
    let https = url.starts_with("https://");
    let loopback_http = !https && is_loopback_http(url);
    if !https && !loopback_http && !url.starts_with("file://") {
        return Err(SnapshotError::InvalidInput(
            "a mirror fetches over https (or file:// for local fixtures)".into(),
        ));
    }

    if commits.iter().any(|c| !is_full_commit_oid(c)) {
        return Err(SnapshotError::InvalidInput(
            "only full commit ids are fetched".into(),
        ));
    }

    ensure_bare_mirror(mirror, timeout)?;
    if commits.is_empty() {
        return Ok(());
    }

    let mut fetch = command();
    let mut basic_secret = None;
    if let Some(token) = token.filter(|_| https || loopback_http) {
        let basic = STANDARD.encode(format!("x-access-token:{token}"));
        fetch
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Basic {basic}"),
            );
        basic_secret = Some((token, basic));
    }

    fetch.args([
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
        .args(commits.iter().map(|c| format!("+{c}:refs/sych/{c}")));
    let scrub = basic_secret
        .as_ref()
        .map(|(tok, basic)| (*tok, basic.as_str()));
    expect_success(run_within(fetch, timeout)?, "fetch", scrub)
}

/// Fallback for servers that advertise `refs/pull/<number>/head` without allowing direct OID wants:
/// fetches the PR ref into a temporary ref and verifies its commit OID matches `expected_head_sha`.
pub fn fetch_pull_head_commit(
    mirror: &Path,
    url: &str,
    token: Option<&str>,
    pull_number: u64,
    expected_head_sha: &str,
    timeout: Duration,
) -> Result<(), SnapshotError> {
    let https = url.starts_with("https://");
    let loopback_http = !https && is_loopback_http(url);
    if !https && !loopback_http && !url.starts_with("file://") {
        return Err(SnapshotError::InvalidInput(
            "a mirror fetches over https (or file:// for local fixtures)".into(),
        ));
    }

    if !is_full_commit_oid(expected_head_sha) {
        return Err(SnapshotError::InvalidInput(
            "only full commit ids are fetched".into(),
        ));
    }

    ensure_bare_mirror(mirror, timeout)?;
    let temp_ref = format!("refs/sych/pull-{pull_number}-tmp");
    let mut fetch = command();
    let mut basic_secret = None;
    if let Some(token) = token.filter(|_| https || loopback_http) {
        let basic = STANDARD.encode(format!("x-access-token:{token}"));
        fetch
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Basic {basic}"),
            );
        basic_secret = Some((token, basic));
    }

    fetch.args([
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
        .arg(format!("+refs/pull/{pull_number}/head:{temp_ref}"));
    let scrub = basic_secret
        .as_ref()
        .map(|(tok, basic)| (*tok, basic.as_str()));
    expect_success(run_within(fetch, timeout)?, "fetch", scrub)?;

    let git = Git::open(mirror)?;
    let resolved = git.stdout(["rev-parse", "--verify", &format!("{temp_ref}^{{commit}}")]);
    let _ = git.output(["update-ref", "-d", &temp_ref]);
    let bytes = resolved?;
    let actual = String::from_utf8_lossy(&bytes).trim().to_owned();
    if !actual.eq_ignore_ascii_case(expected_head_sha) {
        return Err(SnapshotError::Git(format!(
            "pull request #{pull_number} head moved during fetch (expected {expected_head_sha}, got {actual})"
        )));
    }

    let pinned_ref = format!("refs/sych/{expected_head_sha}");
    git.stdout(["update-ref", &pinned_ref, expected_head_sha])?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct RemoteRepo {
    host: String,
    http_port: Option<u16>,
    owner: String,
    repo: String,
}

fn split_owner_repo(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let (owner, repo) = trimmed.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }

    Some((owner.to_owned(), repo.to_owned()))
}

fn parse_remote_repo(raw: &str) -> Option<RemoteRepo> {
    let raw = raw.trim();
    if raw.contains("://") {
        let parsed = Url::parse(raw).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let http_port = matches!(parsed.scheme(), "http" | "https")
            .then(|| parsed.port())
            .flatten();
        let (owner, repo) = split_owner_repo(parsed.path())?;
        return Some(RemoteRepo {
            host,
            http_port,
            owner,
            repo,
        });
    }

    // SCP-like SSH syntax: `[user@]host:owner/repo(.git)` (excluding Windows drive paths like `C:\`).
    let after_at = raw.rsplit_once('@').map_or(raw, |(_, rest)| rest);
    let (host, path) = after_at.split_once(':')?;
    if host.len() <= 1 || host.contains(['/', '\\']) {
        return None;
    }

    let (owner, repo) = split_owner_repo(path)?;
    Some(RemoteRepo {
        host: host.to_ascii_lowercase(),
        http_port: None,
        owner,
        repo,
    })
}

fn matching_local_objects(
    cwd: &Path,
    target_host: &str,
    target_http_port: Option<u16>,
    owner: &str,
    repo: &str,
) -> Option<PathBuf> {
    let out = command()
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let common_str = String::from_utf8(out.stdout).ok()?;
    let common_dir = PathBuf::from(common_str.trim_end_matches(['\n', '\r']));
    // A shallow clone omits ancestor commits from its object dir; linking it into an unshallowed
    // mirror would break history traversal.
    if common_dir.join("shallow").exists() {
        return None;
    }

    let objects = common_dir.join("objects");
    if !objects.is_dir() {
        return None;
    }

    let cfg = command()
        .arg("--git-dir")
        .arg(&common_dir)
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .output()
        .ok()?;
    if !cfg.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&cfg.stdout);
    let matched = text.lines().any(|line| {
        let Some((_, url)) = line.split_once(char::is_whitespace) else {
            return false;
        };
        let Some(remote) = parse_remote_repo(url) else {
            return false;
        };
        let port_matches = match (target_http_port, remote.http_port) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        port_matches
            && remote.host.eq_ignore_ascii_case(target_host)
            && remote.owner.eq_ignore_ascii_case(owner)
            && remote.repo.eq_ignore_ascii_case(repo)
    });
    if !matched {
        return None;
    }

    Some(fs::canonicalize(&objects).unwrap_or(objects))
}

fn sync_alternates(mirror: &Path, extra_objects: Option<&Path>) -> Result<(), SnapshotError> {
    let info_dir = mirror.join("objects").join("info");
    let alternates_path = info_dir.join("alternates");
    let existing = fs::read_to_string(&alternates_path).unwrap_or_default();
    let mut kept: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && Path::new(line).is_dir())
        .map(str::to_owned)
        .collect();
    if let Some(extra) = extra_objects
        && let Some(extra_str) = extra.to_str()
        && !extra_str.contains(['\n', '\r'])
        && extra != mirror.join("objects")
        && !kept.iter().any(|k| k == extra_str)
    {
        kept.push(extra_str.to_owned());
    }

    let rendered = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    if rendered == existing {
        return Ok(());
    }

    if rendered.is_empty() {
        if alternates_path.exists() {
            fs::remove_file(&alternates_path)
                .map_err(|e| SnapshotError::Git(format!("alternates cleanup: {e}")))?;
        }

        return Ok(());
    }

    fs::create_dir_all(&info_dir)
        .map_err(|e| SnapshotError::Git(format!("alternates directory: {e}")))?;
    fs::write(&alternates_path, rendered)
        .map_err(|e| SnapshotError::Git(format!("alternates write: {e}")))?;
    Ok(())
}

/// Prepares `mirror`, attaches `cwd`'s object store via `objects/info/alternates` when `cwd` is a
/// clone of the same repository (never writing to `cwd`), pins already-present commits under
/// `refs/sych/` in `mirror` so pack negotiation advertises them, and returns commits still missing.
#[expect(
    clippy::too_many_arguments,
    reason = "target identity plus mirror and commit list"
)]
pub fn prepare_mirror_commits(
    cwd: &Path,
    target_host: &str,
    target_http_port: Option<u16>,
    owner: &str,
    repo: &str,
    mirror: &Path,
    commits: &[&str],
    timeout: Duration,
) -> Result<Vec<String>, SnapshotError> {
    if commits.iter().any(|c| !is_full_commit_oid(c)) {
        return Err(SnapshotError::InvalidInput(
            "only full commit ids are fetched".into(),
        ));
    }

    ensure_bare_mirror(mirror, timeout)?;
    let local_objects = matching_local_objects(cwd, target_host, target_http_port, owner, repo);
    sync_alternates(mirror, local_objects.as_deref())?;

    let git = Git::open(mirror)?;
    let mut seen = Vec::with_capacity(commits.len());
    let mut missing = Vec::new();
    for &commit in commits {
        if seen.iter().any(|s: &String| s.eq_ignore_ascii_case(commit)) {
            continue;
        }

        seen.push(commit.to_owned());
        let has_commit = git
            .output(["cat-file", "-e", &format!("{commit}^{{commit}}")])?
            .status
            .success();
        let has_tree = has_commit
            && git
                .output(["cat-file", "-e", &format!("{commit}^{{tree}}")])?
                .status
                .success();
        if has_tree {
            git.stdout(["update-ref", &format!("refs/sych/{commit}"), commit])?;
        } else {
            missing.push(commit.to_owned());
        }
    }
    Ok(missing)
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
    fn remote_urls_parse_across_https_ssh_and_scp_forms() {
        assert_eq!(
            parse_remote_repo("https://github.com/Bondiano/Sych.git"),
            Some(RemoteRepo {
                host: "github.com".into(),
                http_port: None,
                owner: "Bondiano".into(),
                repo: "Sych".into(),
            })
        );
        assert_eq!(
            parse_remote_repo("git@github.com:bondiano/sych.git"),
            Some(RemoteRepo {
                host: "github.com".into(),
                http_port: None,
                owner: "bondiano".into(),
                repo: "sych".into(),
            })
        );
        assert_eq!(
            parse_remote_repo("ssh://git@ghe.corp.example:2222/acme/shop/"),
            Some(RemoteRepo {
                host: "ghe.corp.example".into(),
                http_port: None,
                owner: "acme".into(),
                repo: "shop".into(),
            })
        );
        assert_eq!(
            parse_remote_repo("http://127.0.0.1:54321/acme/shop.git"),
            Some(RemoteRepo {
                host: "127.0.0.1".into(),
                http_port: Some(54321),
                owner: "acme".into(),
                repo: "shop".into(),
            })
        );
        assert_eq!(parse_remote_repo("/local/path/repo"), None);
        assert_eq!(parse_remote_repo("C:\\Users\\repo"), None);
    }
}
