//! Local Git snapshot service.

mod attributes;
mod churn;
mod command;
mod fetch;
mod local_head;
mod local_worktree;
mod parse;
mod policy;
mod reader;
mod revs;
mod snapshot;
mod tree;
mod workspace;

use thiserror::Error;

pub use command::Git;
pub use fetch::{fetch_commits, fetch_ref_commit, prepare_mirror_commits};
pub use local_head::{LocalHead, capture_local_head, delete_local_ref};
pub use policy::{MAX_POLICY_FILE_BYTES, read_policy_files};
pub use snapshot::{LocalSnapshot, SnapshotRequest};
pub use tree::{TreeFile, head_files, read_file};
pub use workspace::Materialized;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SnapshotError {
    /// Bad repository path, ref or flag combination (CLI exit 2).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Substantive review is impossible for a declared reason (coverage `UNAVAILABLE`).
    #[error("snapshot unavailable ({reason_code}): {detail}")]
    Unavailable {
        reason_code: &'static str,
        detail: String,
    },
    #[error("git failed: {0}")]
    Git(String),
}
