//! Resolving the review target (local refs, or GitHub and GitLab URLs / shorthand) before
//! pinning its snapshot.

use std::fs;
use std::path::Path;
use std::time::Duration;

use sych_adapters::git::{Git, fetch_commits, fetch_ref_commit, prepare_mirror_commits};
use sych_adapters::github::{
    self, GithubReader, GithubTarget, GithubTargetKind, Secret, parse_github_target,
    resolve_github_token,
};
use sych_adapters::gitlab::{
    self, GitlabReader, GitlabTarget, GitlabTargetKind, parse_gitlab_target, resolve_gitlab_token,
};
use sych_adapters::remote::RemoteChange;
use sych_core::scm::{ScmError, ScmErrorKind};
use sych_core::{CiProvider, ReportCodeProvider, ReviewTarget, Timestamp};
use sych_storage::StoreConfig;

use crate::args::{Comparison, ReviewArguments};
use crate::errors::Failure;
use crate::review::RemoteCiContext;
use crate::server::mirrors;
use crate::storage::{block_on, load_local_store_config};

const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct RemoteReview {
    pub target: ReviewTarget,
    pub repository: String,
    pub target_ref: Option<String>,
    pub head_ref: Option<String>,
    pub intent: Option<String>,
    pub ci: RemoteCiContext,
}

pub(super) struct ResolvedTarget {
    pub comparison: Comparison,
    pub remote: Option<RemoteReview>,
}

/// Where a remote target's commits come from, GitHub and GitLab alike.
struct Source<'a> {
    provider: ReportCodeProvider,
    host: &'a str,
    http_port: Option<u16>,
    connection: &'a str,
    base_url: &'a str,
    api_base: &'a str,
    clone_url: &'a str,
    /// The owner (or group path) and the repository (or project), as a local clone's remote
    /// names them.
    owner: &'a str,
    repo: &'a str,
    url: &'a str,
    /// HTTP Basic user of git fetches with the token.
    fetch_user: &'static str,
    /// The provider's ref of a pull or merge request head, fetched when the server does not
    /// serve the head's object id directly.
    request_ref: Option<String>,
}

impl<'a> Source<'a> {
    fn github(t: &'a GithubTarget) -> Self {
        Self {
            provider: ReportCodeProvider::Github,
            host: &t.host,
            http_port: t.http_port,
            connection: &t.connection,
            base_url: &t.base_url,
            api_base: &t.api_base,
            clone_url: &t.clone_url,
            owner: &t.owner,
            repo: &t.repo,
            url: &t.url,
            fetch_user: github::FETCH_USER,
            request_ref: match t.kind {
                GithubTargetKind::Pull { number } => Some(format!("refs/pull/{number}/head")),
                _ => None,
            },
        }
    }

    fn gitlab(t: &'a GitlabTarget) -> Self {
        let (owner, repo) = t.group_and_project();
        Self {
            provider: ReportCodeProvider::Gitlab,
            host: &t.host,
            http_port: t.http_port,
            connection: &t.connection,
            base_url: &t.base_url,
            api_base: &t.api_base,
            clone_url: &t.clone_url,
            owner,
            repo,
            url: &t.url,
            fetch_user: gitlab::FETCH_USER,
            request_ref: match t.kind {
                GitlabTargetKind::MergeRequest { iid } => {
                    Some(format!("refs/merge-requests/{iid}/head"))
                }
                _ => None,
            },
        }
    }
}

pub(super) fn resolve(args: &ReviewArguments) -> anyhow::Result<ResolvedTarget> {
    // A project review needs no base: the committed head's own policy is trusted.
    if args.project.project {
        let head = args.comparison.head.clone();
        return Ok(ResolvedTarget {
            comparison: Comparison {
                base: head.clone(),
                head,
                diff_base: None,
                ..args.comparison.clone()
            },
            remote: None,
        });
    }

    if let Some(raw) = args.target.as_deref() {
        if let Some(target) = parse_gitlab_target(raw).map_err(Failure::invalid)? {
            let store = remote_store(args)?;
            let token = resolve_gitlab_token(&target.host);
            let change = block_on({
                let (target, token) = (target.clone(), token.clone());
                async move {
                    GitlabReader::new(&target.api_base, token)?
                        .resolve(&target)
                        .await
                }
            })?
            .map_err(|e| map_scm_error(&e))?;
            return fetch_remote(&store, &Source::gitlab(&target), token.as_ref(), change);
        }

        if let Some(target) = parse_github_target(raw).map_err(Failure::invalid)? {
            let store = remote_store(args)?;
            let token = resolve_github_token(&target.host);
            let change = block_on({
                let (target, token) = (target.clone(), token.clone());
                async move {
                    GithubReader::new(&target.api_base, token)?
                        .resolve(&target)
                        .await
                }
            })?
            .map_err(|e| map_scm_error(&e))?;
            return fetch_remote(&store, &Source::github(&target), token.as_ref(), change);
        }
    }

    let comparison = resolve_local(&args.comparison, args.target.as_deref())?;
    Ok(ResolvedTarget {
        comparison,
        remote: None,
    })
}

fn map_scm_error(err: &ScmError) -> Failure {
    match err.kind {
        ScmErrorKind::Unauthorized => Failure::permission(err.to_string()),
        ScmErrorKind::NotFound | ScmErrorKind::UnsupportedCapability => {
            Failure::invalid(err.to_string())
        }
        _ => Failure::no_result(err.to_string()),
    }
}

/// The lowercase mirror key: the provider's canonical `owner/repo` or `group/subgroup/project`,
/// else the target's own.
fn canonical_repo_key(full_name: &str, fallback_owner: &str, fallback_repo: &str) -> String {
    let valid_part = |s: &str| {
        !s.is_empty()
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if full_name.contains('/') && full_name.split('/').all(valid_part) {
        return full_name.to_ascii_lowercase();
    }

    format!(
        "{}/{}",
        fallback_owner.to_ascii_lowercase(),
        fallback_repo.to_ascii_lowercase()
    )
}

fn fetch_missing_commits(
    source: &Source<'_>,
    head_sha: &str,
    mirror: &Path,
    auth: Option<(&str, &str)>,
    missing: &[String],
) -> anyhow::Result<()> {
    if missing.is_empty() {
        return Ok(());
    }

    let missing_refs: Vec<&str> = missing.iter().map(String::as_str).collect();
    let Err(first_err) =
        fetch_commits(mirror, source.clone_url, auth, &missing_refs, FETCH_TIMEOUT)
    else {
        return Ok(());
    };

    if let Some(request_ref) = &source.request_ref
        && missing.iter().any(|sha| sha.eq_ignore_ascii_case(head_sha))
    {
        let others: Vec<&str> = missing
            .iter()
            .filter(|sha| !sha.eq_ignore_ascii_case(head_sha))
            .map(String::as_str)
            .collect();
        if !others.is_empty() {
            fetch_commits(mirror, source.clone_url, auth, &others, FETCH_TIMEOUT)?;
        }

        fetch_ref_commit(
            mirror,
            source.clone_url,
            auth,
            request_ref,
            head_sha,
            FETCH_TIMEOUT,
        )
        .map_err(|_| first_err)?;
        Ok(())
    } else {
        Err(first_err.into())
    }
}

/// Refuses the local-only flags of a remote target and opens the local store config.
fn remote_store(args: &ReviewArguments) -> anyhow::Result<StoreConfig> {
    if args.staged || args.worktree {
        return Err(Failure::invalid(
            "--staged and --worktree cannot be used with a remote target",
        )
        .into());
    }

    if args.comparison.repo != Path::new(".") {
        return Err(Failure::invalid("--repo cannot be used with a remote target").into());
    }

    load_local_store_config(args.config.as_deref())
}

fn fetch_remote(
    store: &StoreConfig,
    source: &Source<'_>,
    token: Option<&Secret>,
    resolved: RemoteChange,
) -> anyhow::Result<ResolvedTarget> {
    let repo_key = canonical_repo_key(&resolved.full_name, source.owner, source.repo);
    let mirror = mirrors::path(&store.artifacts, source.connection, &repo_key);
    if let Some(parent) = mirror.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| Failure::no_result(format!("cannot create mirror directory: {e}")))?;
    }

    let mut commit_list = vec![resolved.base_sha.as_str(), resolved.head_sha.as_str()];
    if let Some(diff_base) = resolved.diff_base_sha.as_deref() {
        commit_list.push(diff_base);
    }

    let missing = prepare_mirror_commits(
        Path::new("."),
        source.host,
        source.http_port,
        source.owner,
        source.repo,
        &mirror,
        &commit_list,
        FETCH_TIMEOUT,
    )?;
    let auth = token.map(|t| (source.fetch_user, t.expose()));
    fetch_missing_commits(source, &resolved.head_sha, &mirror, auth, &missing)?;

    if let Err(err) = mirrors::touch(&mirror, Timestamp::now().as_second()) {
        tracing::warn!(error = %err, "cannot record the mirror's use");
    }

    let provider = match source.provider {
        ReportCodeProvider::Github => "github",
        ReportCodeProvider::Gitlab => "gitlab",
    };
    let comparison = Comparison {
        repo: mirror,
        base: resolved.base_sha,
        head: resolved.head_sha,
        diff_base: resolved.diff_base_sha,
        fork: resolved.fork,
    };
    let remote = RemoteReview {
        target: ReviewTarget {
            provider: source.provider,
            base_url: source.base_url.to_owned(),
            repository: resolved.full_name.clone(),
            url: source.url.to_owned(),
            pull_request: resolved.pull_number,
            pull_request_status: resolved.pull_status,
            fork: resolved.fork,
            intent: None,
        },
        repository: format!("{provider}:{}:{repo_key}", source.connection),
        target_ref: resolved.base_ref,
        head_ref: resolved.head_ref,
        intent: resolved.intent,
        ci: RemoteCiContext {
            provider: match source.provider {
                ReportCodeProvider::Github => CiProvider::Github,
                ReportCodeProvider::Gitlab => CiProvider::Gitlab,
            },
            host: source.host.to_owned(),
            api_base: source.api_base.to_owned(),
            clone_url: source.clone_url.to_owned(),
            fetch_user: source.fetch_user,
            repository: resolved.full_name,
            owner: source.owner.to_owned(),
            repo: source.repo.to_owned(),
            project_id: resolved.project_id,
            pull_number: resolved.pull_number,
            token: token.cloned(),
        },
    };

    Ok(ResolvedTarget {
        comparison,
        remote: Some(remote),
    })
}

fn resolve_local(comparison: &Comparison, target: Option<&str>) -> anyhow::Result<Comparison> {
    let mut comparison = comparison.clone();
    if let Some(target) = target {
        if let Some((base, range)) = target.split_once("..") {
            let (head, three_dot) = range
                .strip_prefix('.')
                .map_or((range, false), |head| (head, true));
            if base.is_empty() || head.is_empty() || head.starts_with('.') || head.contains("..") {
                return Err(Failure::invalid("expected REF, A..B or A...B").into());
            }

            base.clone_into(&mut comparison.base);
            head.clone_into(&mut comparison.head);
            if !three_dot {
                comparison.diff_base = Some(base.to_owned());
            }
        } else {
            target.clone_into(&mut comparison.head);
        }
    }

    if comparison.base.is_empty() {
        comparison.base = match &comparison.diff_base {
            Some(base) => base.clone(),
            None => default_base(&Git::open(&comparison.repo)?)?,
        };
    }

    Ok(comparison)
}

fn default_base(git: &Git) -> anyhow::Result<String> {
    for candidate in [
        "refs/remotes/origin/HEAD",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        let out = git.output([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{candidate}^{{commit}}"),
        ])?;
        if out.status.success() {
            return Ok(candidate.to_owned());
        }

        if out.status.code() != Some(1) {
            return Err(Failure::no_result(format!(
                "cannot resolve {candidate}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
    }

    Err(Failure::invalid("no default branch found; specify --base REF").into())
}

pub(super) fn warn_dirty(repo: &Path) {
    match Git::worktree_dirty(repo) {
        Ok(false) => {}
        Ok(true) => eprintln!(
            "warning: reviewing committed changes only; pass --staged or --worktree to include uncommitted edits"
        ),
        Err(_) => eprintln!(
            "warning: could not check for local changes; reviewing committed changes only"
        ),
    }
}
