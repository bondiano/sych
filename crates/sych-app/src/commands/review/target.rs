//! Resolving the review target (local refs or direct GitHub URLs / shorthand) before pinning
//! its snapshot.

use std::fs;
use std::path::Path;
use std::time::Duration;

use sych_adapters::git::{Git, fetch_commits, fetch_pull_head_commit, prepare_mirror_commits};
use sych_adapters::github::{
    GithubReader, GithubTarget, GithubTargetKind, Secret, parse_github_target, resolve_github_token,
};
use sych_core::scm::{ScmError, ScmErrorKind};
use sych_core::{ReportCodeProvider, ReviewTarget, Timestamp};

use crate::args::{Comparison, ReviewArguments};
use crate::errors::Failure;
use crate::server::mirrors;
use crate::storage::{block_on, load_local_store_config};

const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct RemoteReview {
    pub target: ReviewTarget,
    pub repository: String,
    pub target_ref: Option<String>,
    pub head_ref: Option<String>,
    pub intent: Option<String>,
}

pub(super) struct ResolvedTarget {
    pub comparison: Comparison,
    pub remote: Option<RemoteReview>,
}

pub(super) fn resolve(args: &ReviewArguments) -> anyhow::Result<ResolvedTarget> {
    if let Some(raw) = args.target.as_deref() {
        let parsed = parse_github_target(raw).map_err(Failure::invalid)?;
        if let Some(gh_target) = parsed {
            return resolve_remote(args, &gh_target);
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

fn canonical_repo_key(full_name: &str, fallback_owner: &str, fallback_repo: &str) -> String {
    let valid_part = |s: &str| {
        !s.is_empty()
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if let Some((owner, repo)) = full_name.split_once('/')
        && !repo.contains('/')
        && valid_part(owner)
        && valid_part(repo)
    {
        return format!(
            "{}/{}",
            owner.to_ascii_lowercase(),
            repo.to_ascii_lowercase()
        );
    }

    format!(
        "{}/{}",
        fallback_owner.to_ascii_lowercase(),
        fallback_repo.to_ascii_lowercase()
    )
}

fn fetch_missing_commits(
    gh_target: &GithubTarget,
    head_sha: &str,
    mirror: &Path,
    token_str: Option<&str>,
    missing: &[String],
) -> anyhow::Result<()> {
    if missing.is_empty() {
        return Ok(());
    }

    let missing_refs: Vec<&str> = missing.iter().map(String::as_str).collect();
    let Err(first_err) = fetch_commits(
        mirror,
        &gh_target.clone_url,
        token_str,
        &missing_refs,
        FETCH_TIMEOUT,
    ) else {
        return Ok(());
    };

    if let GithubTargetKind::Pull { number } = gh_target.kind
        && missing.iter().any(|sha| sha.eq_ignore_ascii_case(head_sha))
    {
        let others: Vec<&str> = missing
            .iter()
            .filter(|sha| !sha.eq_ignore_ascii_case(head_sha))
            .map(String::as_str)
            .collect();
        if !others.is_empty() {
            fetch_commits(
                mirror,
                &gh_target.clone_url,
                token_str,
                &others,
                FETCH_TIMEOUT,
            )?;
        }

        fetch_pull_head_commit(
            mirror,
            &gh_target.clone_url,
            token_str,
            number,
            head_sha,
            FETCH_TIMEOUT,
        )
        .map_err(|_| first_err)?;
        Ok(())
    } else {
        Err(first_err.into())
    }
}

fn resolve_remote(
    args: &ReviewArguments,
    gh_target: &GithubTarget,
) -> anyhow::Result<ResolvedTarget> {
    if args.staged || args.worktree {
        return Err(Failure::invalid(
            "--staged and --worktree cannot be used with a remote GitHub target",
        )
        .into());
    }

    if args.comparison.repo != Path::new(".") {
        return Err(Failure::invalid("--repo cannot be used with a remote GitHub target").into());
    }

    let store = load_local_store_config(args.config.as_deref())?;
    let token = resolve_github_token(&gh_target.host);
    let resolved = block_on({
        let api_base = gh_target.api_base.clone();
        let token = token.clone();
        let gh_target = gh_target.clone();
        async move {
            let reader = GithubReader::new(&api_base, token)?;
            reader.resolve(&gh_target).await
        }
    })?
    .map_err(|e| map_scm_error(&e))?;

    let repo_key = canonical_repo_key(&resolved.full_name, &gh_target.owner, &gh_target.repo);
    let mirror = mirrors::path(&store.artifacts, &gh_target.connection, &repo_key);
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
        &gh_target.host,
        gh_target.http_port,
        &gh_target.owner,
        &gh_target.repo,
        &mirror,
        &commit_list,
        FETCH_TIMEOUT,
    )?;
    fetch_missing_commits(
        gh_target,
        &resolved.head_sha,
        &mirror,
        token.as_ref().map(Secret::expose),
        &missing,
    )?;

    if let Err(err) = mirrors::touch(&mirror, Timestamp::now().as_second()) {
        tracing::warn!(error = %err, "cannot record the mirror's use");
    }

    let comparison = Comparison {
        repo: mirror,
        base: resolved.base_sha,
        head: resolved.head_sha,
        diff_base: resolved.diff_base_sha,
        fork: resolved.fork,
    };
    let remote = RemoteReview {
        target: ReviewTarget {
            provider: ReportCodeProvider::Github,
            base_url: gh_target.base_url.clone(),
            repository: resolved.full_name,
            url: gh_target.url.clone(),
            pull_request: resolved.pull_number,
            pull_request_status: resolved.pull_status,
            fork: resolved.fork,
            intent: None,
        },
        repository: format!("github:{}:{repo_key}", gh_target.connection),
        target_ref: resolved.base_ref,
        head_ref: resolved.head_ref,
        intent: resolved.intent,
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
