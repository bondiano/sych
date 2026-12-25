//! Normalization of GitHub Check Runs, GitHub Actions jobs, and GitLab pipeline jobs into
//! provider-neutral [`CiCheckRun`](sych_core::CiCheckRun) records with strict revision,
//! merge-result SHA, retry, infrastructure failure, artifact, and CI configuration hashing
//! semantics.

mod providers;

pub use providers::{normalize_github_check_runs, normalize_gitlab_jobs};

use std::collections::BTreeMap;
use std::path::Path;

use sych_core::{
    CiBindingKind, CiConfigExpectation, CiRevisionIdentity, RepoPath, Sha256Digest, SourceSide,
    SourceSnapshot, sha256,
};

use crate::git::{Git, LocalSnapshot};

/// Synthetic key storing the aggregate digest of all CI configuration files present on the snapshot.
pub const AGGREGATE_CI_CONFIG_KEY: &str = "__ci_config__";

/// GitLab `failure_reason` values representing CI/runner infrastructure failures rather than
/// repository test or build failures.
const GITLAB_INFRA_FAILURE_REASONS: &[&str] = &[
    "runner_system_failure",
    "stuck_or_timeout_failure",
    "scheduler_failure",
    "api_failure",
    "data_integrity_failure",
    "job_execution_timeout",
    "missing_dependency_failure",
    "unmet_prerequisites",
    "stale_schedule",
    "archived_failure",
    "runner_unsupported",
    "job_router_failure",
    "unknown_failure",
    "forward_deployment_failure",
    "environment_creation_failure",
];

/// GitHub check/job conclusions indicating an infrastructure or runner failure.
#[must_use]
pub fn is_github_infra_conclusion(conclusion: &str) -> bool {
    matches!(
        conclusion,
        "timed_out" | "startup_failure" | "stale" | "action_required"
    )
}

/// GitLab `failure_reason` classifier for infrastructure failures vs script/test failures.
#[must_use]
pub fn is_gitlab_infra_failure(failure_reason: Option<&str>) -> bool {
    failure_reason.is_some_and(|r| GITLAB_INFRA_FAILURE_REASONS.contains(&r))
}

/// Verified relationship between a CI job's tested commit and `(head_sha, target_tip_sha)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitBinding {
    SourceHead,
    /// Two-parent synthetic merge commit `[target_tip_sha, head_sha]`.
    MergeResult {
        target_parent: String,
    },
    /// Two-parent merge commit `[old_target, head_sha]` whose target parent drifted from `target_tip_sha`.
    StaleMergeResult {
        target_parent: String,
    },
    /// Tested commit is absent, unknown, octopus, or does not have `head_sha` as second parent.
    Unverified {
        synthetic_merge: bool,
    },
}

/// Shared provider and snapshot context for normalizing GitHub check runs and GitLab jobs.
pub struct NormalizeContext<'a> {
    pub provider_instance: &'a str,
    pub repository: &'a str,
    pub snapshot: &'a SourceSnapshot,
    pub mirror: Option<&'a Path>,
    pub config_hashes: &'a BTreeMap<String, Sha256Digest>,
    pub expectations: &'a [CiConfigExpectation],
}

/// Verifies `tested_sha` against `head_sha` and `target_tip_sha` using the bare mirror's Git
/// commit graph when `tested_sha != head_sha`.
#[must_use]
pub fn verify_commit_binding(
    mirror: Option<&Path>,
    tested_sha: Option<&str>,
    head_sha: &str,
    target_tip_sha: &str,
    hint_synthetic_merge: bool,
) -> CommitBinding {
    let Some(tested) = tested_sha.filter(|s| !s.is_empty()) else {
        return CommitBinding::Unverified {
            synthetic_merge: hint_synthetic_merge,
        };
    };
    if tested.eq_ignore_ascii_case(head_sha) {
        return CommitBinding::SourceHead;
    }

    let Some(mirror) = mirror else {
        return CommitBinding::Unverified {
            synthetic_merge: hint_synthetic_merge,
        };
    };
    let parents: Vec<String> = Git::open(mirror)
        .and_then(|git| git.stdout(["rev-list", "--parents", "-n", "1", tested]))
        .map(|out| {
            String::from_utf8_lossy(&out)
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    match parents.as_slice() {
        [commit, target, source]
            if commit.eq_ignore_ascii_case(tested) && source.eq_ignore_ascii_case(head_sha) =>
        {
            if target.eq_ignore_ascii_case(target_tip_sha) {
                CommitBinding::MergeResult {
                    target_parent: target.clone(),
                }
            } else {
                CommitBinding::StaleMergeResult {
                    target_parent: target.clone(),
                }
            }
        }
        [_, _, _, ..] => CommitBinding::Unverified {
            synthetic_merge: true,
        },
        _ => CommitBinding::Unverified {
            synthetic_merge: hint_synthetic_merge,
        },
    }
}

/// Computes canonical SHA-256 digests of CI workflow/configuration files present on `HEAD`
/// (with `TARGET_TIP` fallback), plus an aggregate digest under [`AGGREGATE_CI_CONFIG_KEY`].
#[must_use]
pub fn snapshot_ci_config_hashes(
    snapshot: &LocalSnapshot,
    extra_paths: &[String],
) -> BTreeMap<String, Sha256Digest> {
    let mut candidate_paths: Vec<String> = vec![".gitlab-ci.yml".into()];
    if let Ok(all_head) = snapshot.list_paths(SourceSide::Head) {
        for path in all_head {
            let s = path.as_str();
            if s == ".gitlab-ci.yml"
                || (s.starts_with(".github/workflows/")
                    && Path::new(s).extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
                    }))
            {
                candidate_paths.push(s.to_owned());
            }
        }
    }

    for extra in extra_paths {
        if !extra.is_empty() {
            candidate_paths.push(extra.clone());
        }
    }
    candidate_paths.sort();
    candidate_paths.dedup();

    let mut out = BTreeMap::new();
    let mut combined = String::new();
    for raw in candidate_paths {
        let Ok(repo_path) = raw.parse::<RepoPath>() else {
            continue;
        };
        let blob = snapshot
            .blob(SourceSide::Head, &repo_path)
            .or_else(|_| snapshot.blob(SourceSide::TargetTip, &repo_path));
        if let Ok((_, text)) = blob {
            let digest = sha256(text.as_bytes());
            combined.push_str(&raw);
            combined.push('=');
            combined.push_str(&digest.to_string());
            combined.push('\n');
            out.insert(raw, digest);
        }
    }
    if !combined.is_empty() {
        out.insert(
            AGGREGATE_CI_CONFIG_KEY.to_owned(),
            sha256(combined.as_bytes()),
        );
    }

    out
}

/// Combines digests of explicit `config_files` (plus an optional `primary` file) into one
/// deterministic configuration digest.
#[must_use]
pub fn combined_config_hash(
    config_hashes: &BTreeMap<String, Sha256Digest>,
    primary: Option<&str>,
    extra_files: &[String],
) -> Option<Sha256Digest> {
    let mut files: Vec<&str> = Vec::new();
    if let Some(p) = primary {
        files.push(p);
    }

    for f in extra_files {
        files.push(f.as_str());
    }
    files.sort_unstable();
    files.dedup();
    if files.is_empty() {
        return config_hashes.get(AGGREGATE_CI_CONFIG_KEY).cloned();
    }

    if files.len() == 1 {
        return config_hashes.get(files[0]).cloned();
    }

    let mut buf = String::new();
    for file in files {
        buf.push_str(file);
        buf.push('=');
        match config_hashes.get(file) {
            Some(d) => buf.push_str(&d.to_string()),
            None => buf.push_str("MISSING"),
        }
        buf.push('\n');
    }
    Some(sha256(buf.as_bytes()))
}

pub(super) fn revision_from_binding(
    execution_sha: &str,
    head_sha: &str,
    tested_sha: Option<&str>,
    binding: CommitBinding,
) -> CiRevisionIdentity {
    match binding {
        CommitBinding::SourceHead => CiRevisionIdentity {
            execution_sha: execution_sha.to_owned(),
            source_head_sha: head_sha.to_owned(),
            target_tip_sha: None,
            tested_sha: tested_sha.map(str::to_owned),
            binding: CiBindingKind::SourceHead,
            synthetic_merge: false,
        },
        CommitBinding::MergeResult { target_parent }
        | CommitBinding::StaleMergeResult { target_parent } => CiRevisionIdentity {
            execution_sha: execution_sha.to_owned(),
            source_head_sha: head_sha.to_owned(),
            target_tip_sha: Some(target_parent),
            tested_sha: tested_sha.map(str::to_owned),
            binding: CiBindingKind::MergeResult,
            synthetic_merge: true,
        },
        CommitBinding::Unverified { synthetic_merge } => CiRevisionIdentity {
            execution_sha: execution_sha.to_owned(),
            source_head_sha: head_sha.to_owned(),
            target_tip_sha: None,
            tested_sha: tested_sha.map(str::to_owned),
            binding: CiBindingKind::Unverified,
            synthetic_merge,
        },
    }
}
