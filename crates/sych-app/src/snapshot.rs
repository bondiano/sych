//! Pinning the comparison an analysis reads.

use std::path::{Path, PathBuf};

use sych_adapters::git::{LocalSnapshot, SnapshotError, SnapshotRequest};
use sych_core::{ComparisonMode, SnapshotHeadKind, SourceSnapshot};

use crate::args::Comparison;
use crate::server::mirrors;
use crate::storage;

/// Blobs above this size stay in the manifest unread.
pub const MAX_BLOB_BYTES: u64 = 4 << 20;

pub fn capture(comparison: &Comparison) -> Result<LocalSnapshot, SnapshotError> {
    capture_with_kind(comparison, SnapshotHeadKind::Committed)
}

fn reopen_at(saved: &SourceSnapshot, repo: &Path) -> Result<LocalSnapshot, SnapshotError> {
    let comparison = Comparison {
        repo: repo.to_owned(),
        base: saved.target_tip.hex().to_owned(),
        head: saved.head.hex().to_owned(),
        diff_base: (saved.comparison == ComparisonMode::ExplicitDiffBase)
            .then(|| saved.diff_base.hex().to_owned()),
        fork: false,
    };
    let mut snap = if saved.comparison == ComparisonMode::Project {
        capture_project(&comparison, saved.head_kind, &saved.paths)?
    } else {
        capture_with_kind(&comparison, saved.head_kind)?
    };
    if !saved.repository.starts_with("local:") {
        snap = snap.with_remote(
            saved.repository.clone(),
            saved.target_ref.clone(),
            saved.head_ref.clone(),
        )?;
    }

    if snap.snapshot.id != saved.id {
        return Err(SnapshotError::InvalidInput(
            "--repo is not the repository this run reviewed".into(),
        ));
    }

    Ok(snap)
}

fn mirror_for_snapshot(saved: &SourceSnapshot, config: Option<&Path>) -> Option<PathBuf> {
    let rest = ["github:", "gitlab:"]
        .into_iter()
        .find_map(|provider| saved.repository.strip_prefix(provider))?;
    let (connection, full_name) = rest.split_once(':')?;
    if !full_name.contains('/') {
        return None;
    }

    let store = storage::load_local_store_config(config).ok()?;
    let mirror = mirrors::path(&store.artifacts, connection, full_name);
    mirror.exists().then_some(mirror)
}

/// Reopen a saved snapshot from its immutable Git object IDs, falling back to the local cache
/// mirror when `repo` is the default `.` and the run reviewed a cached remote repository.
pub fn reopen_with_config(
    saved: &SourceSnapshot,
    repo: &Path,
    config: Option<&Path>,
) -> Result<LocalSnapshot, SnapshotError> {
    match reopen_at(saved, repo) {
        Ok(snap) => Ok(snap),
        Err(first_err) => {
            if repo == Path::new(".")
                && let Some(mirror) = mirror_for_snapshot(saved, config)
                && let Ok(snap) = reopen_at(saved, &mirror)
            {
                return Ok(snap);
            }

            Err(first_err)
        }
    }
}

/// Reopen a saved snapshot from its immutable Git object IDs.
pub fn reopen(saved: &SourceSnapshot, repo: &Path) -> Result<LocalSnapshot, SnapshotError> {
    reopen_with_config(saved, repo, None)
}

pub fn capture_with_kind(
    comparison: &Comparison,
    head_kind: SnapshotHeadKind,
) -> Result<LocalSnapshot, SnapshotError> {
    LocalSnapshot::capture_with_kind(
        &SnapshotRequest {
            repo: &comparison.repo,
            base: &comparison.base,
            head: &comparison.head,
            diff_base: comparison.diff_base.as_deref(),
            max_blob_bytes: MAX_BLOB_BYTES,
        },
        head_kind,
    )
}

/// The whole head, or the files `paths` globs match; `comparison.base` is the committed
/// revision whose policy is trusted.
pub fn capture_project(
    comparison: &Comparison,
    head_kind: SnapshotHeadKind,
    paths: &[String],
) -> Result<LocalSnapshot, SnapshotError> {
    LocalSnapshot::capture_project(
        &SnapshotRequest {
            repo: &comparison.repo,
            base: &comparison.base,
            head: &comparison.head,
            diff_base: None,
            max_blob_bytes: MAX_BLOB_BYTES,
        },
        head_kind,
        paths,
    )
}
