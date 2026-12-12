//! Revisions a snapshot pins: resolved commits, their trees and merge-bases.

use std::str;

use sych_core::depth::normalize_branch_name;
use sych_core::{GitHashAlgorithm, GitObjectId, SnapshotHeadKind};

use super::{Git, SnapshotError};

pub(super) fn object_format(git: &Git) -> Result<GitHashAlgorithm, SnapshotError> {
    match git
        .stdout(["rev-parse", "--show-object-format"])?
        .as_slice()
    {
        b"sha1\n" => Ok(GitHashAlgorithm::Sha1),
        b"sha256\n" => Ok(GitHashAlgorithm::Sha256),
        other => Err(SnapshotError::Git(format!(
            "unsupported object format {}",
            String::from_utf8_lossy(other).trim()
        ))),
    }
}

pub(super) fn oid(algorithm: GitHashAlgorithm, out: &[u8]) -> Result<GitObjectId, SnapshotError> {
    let hex = str::from_utf8(out).unwrap_or_default().trim_end();
    GitObjectId::new(algorithm, hex).map_err(|e| SnapshotError::Git(e.to_string()))
}

pub(super) fn resolve(
    git: &Git,
    algorithm: GitHashAlgorithm,
    rev: &str,
    flag: &str,
) -> Result<GitObjectId, SnapshotError> {
    let out = git.output([
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &format!("{rev}^{{commit}}"),
    ])?;
    if out.status.success() {
        oid(algorithm, &out.stdout)
    } else {
        Err(SnapshotError::InvalidInput(format!(
            "{flag} `{rev}` does not resolve to a commit in this repository"
        )))
    }
}

pub(super) fn head_branch(git: &Git, rev: &str, head_kind: SnapshotHeadKind) -> Option<String> {
    if rev == "HEAD" || !head_kind.is_committed() {
        let out = git
            .output(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .ok()?;
        if !out.status.success() {
            return None;
        }

        let name = str::from_utf8(&out.stdout).ok()?.trim();
        return (!name.is_empty()).then(|| name.to_owned());
    }

    let out = git
        .output([
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            "--end-of-options",
            rev,
        ])
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let full = str::from_utf8(&out.stdout).ok()?.trim();
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Resolves a symbolic target ref (such as `refs/remotes/origin/HEAD` or `origin/main`) through
/// Git when available, then normalizes it to a branch name; falls back to normalizing the raw ref
/// for bare mirrors whose remote target branch name came from a provider API.
pub(super) fn target_branch(git: &Git, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with("refs/remotes/")
        && trimmed.ends_with("/HEAD")
        && let Ok(out) = git.output(["symbolic-ref", "--quiet", trimmed])
        && out.status.success()
        && let Ok(sym) = str::from_utf8(&out.stdout)
        && let Some(branch) = normalize_branch_name(sym)
    {
        return Some(branch);
    }

    if let Ok(out) = git.output([
        "rev-parse",
        "--verify",
        "--quiet",
        "--symbolic-full-name",
        "--end-of-options",
        trimmed,
    ]) && out.status.success()
        && let Ok(full) = str::from_utf8(&out.stdout)
        && !full.trim().is_empty()
    {
        return normalize_branch_name(full);
    }

    normalize_branch_name(trimmed)
}

pub(super) fn tree_of(
    git: &Git,
    algorithm: GitHashAlgorithm,
    commit: &GitObjectId,
) -> Result<GitObjectId, SnapshotError> {
    oid(
        algorithm,
        &git.stdout([
            "rev-parse",
            "--verify",
            &format!("{}^{{tree}}", commit.hex()),
        ])?,
    )
}

/// Never falls back to an arbitrary commit.
pub(super) fn merge_base(
    git: &Git,
    algorithm: GitHashAlgorithm,
    target_tip: &GitObjectId,
    head: &GitObjectId,
) -> Result<GitObjectId, SnapshotError> {
    let out = git.output(["merge-base", "--all", target_tip.hex(), head.hex()])?;
    let bases: Vec<&[u8]> = out
        .stdout
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    match (out.status.code(), bases.as_slice()) {
        (Some(0), [one]) => oid(algorithm, one),
        (Some(0), _) => Err(SnapshotError::Unavailable {
            reason_code: "AMBIGUOUS_MERGE_BASE",
            detail: format!(
                "{} merge-bases; pass --diff-base for an explicit comparison",
                bases.len()
            ),
        }),
        (Some(1), []) => {
            let shallow = git.stdout(["rev-parse", "--is-shallow-repository"])? == b"true\n";
            Err(SnapshotError::Unavailable {
                reason_code: if shallow {
                    "SHALLOW_HISTORY"
                } else {
                    "NO_MERGE_BASE"
                },
                detail: "target and head share no available history; deepen the clone or pass \
                         --diff-base"
                    .into(),
            })
        }
        _ => Err(SnapshotError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        )),
    }
}

/// The empty tree: a project review's diff base, so every file of the head is added. Git knows
/// it without storing it.
pub(super) fn empty_tree(algorithm: GitHashAlgorithm) -> Result<GitObjectId, SnapshotError> {
    let hex = match algorithm {
        GitHashAlgorithm::Sha1 => "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
        GitHashAlgorithm::Sha256 => {
            "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
        }
    };
    GitObjectId::new(algorithm, hex).map_err(|e| SnapshotError::Git(e.to_string()))
}
