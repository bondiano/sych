//! The regular files of `HEAD`, read from Git objects rather than the working tree.

use super::parse::{TreeRecord, tree_records};
use super::{Git, SnapshotError};

/// A regular file of a commit's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    pub size: u64,
    oid: String,
}

/// The commit `HEAD` names and its regular files, from one `ls-tree`: symlinks and submodules
/// are never followed, and paths that are not UTF-8 are left out.
pub fn head_files(git: &Git) -> Result<(String, Vec<TreeFile>), SnapshotError> {
    let out = git.output([
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        "HEAD^{commit}",
    ])?;
    if !out.status.success() {
        return Err(SnapshotError::InvalidInput(
            "HEAD names no commit: commit the repository first".into(),
        ));
    }

    let commit = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let listing = git.stdout(["ls-tree", "-r", "-z", "-l", "--full-tree", &commit])?;
    let mut files = Vec::new();
    for record in tree_records(&listing) {
        let bad = || SnapshotError::Git("unparseable ls-tree output".into());
        let TreeRecord {
            mode,
            oid,
            size,
            path,
            ..
        } = record.ok_or_else(bad)?;
        // 100644 and 100755 are blobs; 120000 is a symlink, 160000 a submodule.
        if !mode.starts_with("100") {
            continue;
        }

        let Ok(path) = String::from_utf8(path.to_vec()) else {
            continue;
        };
        files.push(TreeFile {
            path,
            size: size.parse().map_err(|_| bad())?,
            oid: oid.to_owned(),
        });
    }
    Ok((commit, files))
}

/// The content of `file`.
pub fn read_file(git: &Git, file: &TreeFile) -> Result<Vec<u8>, SnapshotError> {
    git.stdout(["cat-file", "blob", &file.oid])
}
