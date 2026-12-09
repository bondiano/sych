//! Local clone object reuse via `objects/info/alternates` and broken-ref cleanup for bare mirrors.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use url::Url;

use super::super::command::command;
use super::super::{Git, SnapshotError};
use super::{ensure_bare_mirror, is_full_commit_oid};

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
    // `owner/repo`, or a GitLab `group/subgroup/project` whose owner is the group path.
    let (owner, repo) = trimmed.rsplit_once('/')?;
    let bad = |segment: &str| matches!(segment, "" | "." | "..");
    if bad(repo) || owner.split('/').any(bad) {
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

fn is_partial_or_promisor_clone(common_dir: &Path, objects: &Path) -> bool {
    if let Ok(entries) = fs::read_dir(objects.join("pack")) {
        for entry in entries.flatten() {
            if entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("promisor"))
            {
                return true;
            }
        }
    }

    let Ok(cfg) = command()
        .arg("--git-dir")
        .arg(common_dir)
        .args([
            "config",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$",
        ])
        .output()
    else {
        return true;
    };

    if cfg.status.code() == Some(1) {
        return false;
    }

    if !cfg.status.success() {
        return true;
    }

    let text = String::from_utf8_lossy(&cfg.stdout);
    text.lines().any(|line| {
        let Some((key, val)) = line.split_once(char::is_whitespace) else {
            return !line.trim().is_empty();
        };
        let val = val.trim();
        if key.ends_with(".promisor") {
            !matches!(
                val.to_ascii_lowercase().as_str(),
                "false" | "0" | "no" | "off" | ""
            )
        } else {
            !val.is_empty()
        }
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
    // Shallow and partial/promisor clones omit ancestor commits or blobs; linking them into a
    // mirror that runs under `GIT_NO_LAZY_FETCH=1` would fail history traversal or blob reads.
    if common_dir.join("shallow").exists() {
        return None;
    }

    let objects = common_dir.join("objects");
    if !objects.is_dir() || is_partial_or_promisor_clone(&common_dir, &objects) {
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

fn sync_alternates(mirror: &Path, extra_objects: Option<&Path>) -> Result<bool, SnapshotError> {
    let info_dir = mirror.join("objects").join("info");
    let alternates_path = info_dir.join("alternates");
    let existing = fs::read_to_string(&alternates_path).unwrap_or_default();
    let existing_dirs: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let mut kept: Vec<String> = existing_dirs
        .iter()
        .filter(|line| Path::new(line.as_str()).is_dir())
        .cloned()
        .collect();
    let pruned_alternate = kept.len() < existing_dirs.len();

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
        return Ok(false);
    }

    if rendered.is_empty() {
        if alternates_path.exists() {
            fs::remove_file(&alternates_path)
                .map_err(|e| SnapshotError::Git(format!("alternates cleanup: {e}")))?;
        }

        return Ok(pruned_alternate);
    }

    fs::create_dir_all(&info_dir)
        .map_err(|e| SnapshotError::Git(format!("alternates directory: {e}")))?;
    fs::write(&alternates_path, rendered)
        .map_err(|e| SnapshotError::Git(format!("alternates write: {e}")))?;
    Ok(pruned_alternate)
}

fn collect_loose_sych_refs(mirror: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_loose_sych_refs(mirror, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(mirror)
            && let Some(parts) = rel
                .components()
                .map(|c| c.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
        {
            let refname = parts.join("/");
            if refname.starts_with("refs/sych/") {
                let oid = fs::read_to_string(&path)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                out.insert(refname, oid);
            }
        }
    }
}

/// Enumerates `refs/sych/*` directly from `packed-refs` and loose ref files so refs whose tip
/// object was pruned or lived in a vanished alternate are still discovered (`git for-each-ref`
/// aborts or omits refs with missing tip objects).
fn collect_sych_refs(mirror: &Path) -> BTreeMap<String, String> {
    let mut refs = BTreeMap::new();
    if let Ok(packed) = fs::read_to_string(mirror.join("packed-refs")) {
        for line in packed.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }

            if let Some((oid, refname)) = line.split_once(char::is_whitespace) {
                let refname = refname.trim();
                if refname.starts_with("refs/sych/") {
                    refs.insert(refname.to_owned(), oid.trim().to_owned());
                }
            }
        }
    }

    collect_loose_sych_refs(mirror, &mirror.join("refs").join("sych"), &mut refs);
    refs
}

fn commit_graph_intact(git: &Git, oid: &str) -> Result<bool, SnapshotError> {
    if !is_full_commit_oid(oid) {
        return Ok(false);
    }

    Ok(git
        .output(["rev-list", "--objects", "--quiet", oid])?
        .status
        .success())
}

fn prune_broken_sych_refs(mirror: &Path, git: &Git) -> Result<(), SnapshotError> {
    for (refname, oid) in collect_sych_refs(mirror) {
        if !commit_graph_intact(git, &oid)? {
            let _ = git.output(["update-ref", "-d", &refname])?;
        }
    }
    Ok(())
}

/// Prepares `mirror`, attaches `cwd`'s object store via `objects/info/alternates` when `cwd` is an
/// unshallowed, non-partial clone of the same repository (never writing to `cwd`), prunes any
/// `refs/sych/*` refs broken by vanished alternates or lending-clone `git gc`, pins intact commits
/// under `refs/sych/` so pack negotiation advertises them, and returns commits still missing.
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
    let pruned_alternate = sync_alternates(mirror, local_objects.as_deref())?;
    let has_alternates = mirror
        .join("objects")
        .join("info")
        .join("alternates")
        .is_file();

    let git = Git::open(mirror)?;
    if pruned_alternate || has_alternates {
        prune_broken_sych_refs(mirror, &git)?;
    }

    let mut seen = Vec::with_capacity(commits.len());
    let mut missing = Vec::new();
    for &commit in commits {
        if seen.iter().any(|s: &String| s.eq_ignore_ascii_case(commit)) {
            continue;
        }

        seen.push(commit.to_owned());
        if commit_graph_intact(&git, commit)? {
            git.stdout(["update-ref", &format!("refs/sych/{commit}"), commit])?;
        } else {
            let _ = git.output(["update-ref", "-d", &format!("refs/sych/{commit}")]);
            missing.push(commit.to_owned());
        }
    }
    Ok(missing)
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
        assert_eq!(
            parse_remote_repo("git@gitlab.example:acme/platform/shop.git"),
            Some(RemoteRepo {
                host: "gitlab.example".into(),
                http_port: None,
                owner: "acme/platform".into(),
                repo: "shop".into(),
            })
        );
        assert_eq!(parse_remote_repo("https://gitlab.com/acme//shop.git"), None);
        assert_eq!(parse_remote_repo("git@host:../../../etc"), None);
        assert_eq!(parse_remote_repo("/local/path/repo"), None);
        assert_eq!(parse_remote_repo("C:\\Users\\repo"), None);
    }
}
