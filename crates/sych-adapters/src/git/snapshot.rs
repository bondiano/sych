//! Pins target tip, diff base and head and builds the full diff manifest.

use std::path::Path;
use std::str;
use std::sync::Mutex;

use sych_core::config::PolicyFiles;
use sych_core::{
    BLOB_TOO_LARGE, ChangeStatus, CodeRef, ComparisonMode, ContentKind, DiffManifest, FileChange,
    FileSide, GitHashAlgorithm, GitObjectId, Hunk, ProjectScope, ReadError, RepoPath,
    SchemaVersion, SnapshotHeadKind, SnapshotTrees, SourceSide, SourceSnapshot, SourceSnapshotId,
    Timestamp, canonical_sha256, count_lines, glob_match, is_secret_path, line_range, sha256,
};

use super::attributes::mark_generated;
use super::parse::{self, RawEntry};
use super::policy::read_policy_files;
use super::reader::BlobCache;
use super::revs::{
    empty_tree, head_branch, merge_base, object_format, resolve, target_branch, tree_of,
};
use super::{Git, Materialized, SnapshotError};

/// Recorded in the manifest and therefore in snapshot identity.
const DIFF_METHOD: &str = "git diff-tree -r -M; blob diff -U0 --diff-algorithm=myers";
const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
/// Same window Git uses to detect binary content.
const BINARY_PROBE: usize = 8000;
const GENERATED_PROBE: usize = 1024;
const GENERATED_MARKERS: &[&[u8]] = &[b"@generated", b"DO NOT EDIT", b"Code generated"];

pub struct SnapshotRequest<'a> {
    pub repo: &'a Path,
    /// Target ref; its tip is pinned and merge-base is computed from it.
    pub base: &'a str,
    pub head: &'a str,
    /// Explicit two-dot comparison base instead of merge-base.
    pub diff_base: Option<&'a str>,
    /// Larger blobs stay in the manifest as `NOT_READ` with a limitation.
    pub max_blob_bytes: u64,
}

/// A pinned snapshot that reads its content only from Git objects.
pub struct LocalSnapshot {
    pub(super) git: Git,
    pub snapshot: SourceSnapshot,
    pub manifest: DiffManifest,
    /// Texts already read in this run; the broker, verifier and syntax facts reread blobs.
    pub(super) blobs: Mutex<BlobCache>,
}

/// The revisions one snapshot pins.
struct Positions<'a> {
    target_tip: GitObjectId,
    diff_base: GitObjectId,
    head: GitObjectId,
    comparison: ComparisonMode,
    /// A project review's globs.
    project: Option<&'a [String]>,
}

impl LocalSnapshot {
    /// Clones the pinned snapshot metadata and Git directory handle with an empty blob cache
    /// so isolated blocking tasks can materialize trees without blocking an async runtime.
    #[must_use]
    pub fn clone_handle(&self) -> Self {
        Self {
            git: self.git.clone(),
            snapshot: self.snapshot.clone(),
            manifest: self.manifest.clone(),
            blobs: Mutex::new(BlobCache::default()),
        }
    }

    pub fn capture(request: &SnapshotRequest<'_>) -> Result<Self, SnapshotError> {
        Self::capture_with_kind(request, SnapshotHeadKind::Committed)
    }

    /// Captures committed positions, preserving the provenance of a synthetic head.
    pub fn capture_with_kind(
        request: &SnapshotRequest<'_>,
        head_kind: SnapshotHeadKind,
    ) -> Result<Self, SnapshotError> {
        let git = Git::open(request.repo)?;
        let algorithm = object_format(&git)?;
        let target_tip = resolve(&git, algorithm, request.base, "--base")?;
        let head = resolve(&git, algorithm, request.head, "--head")?;
        let (diff_base, comparison) = match request.diff_base {
            Some(rev) => (
                resolve(&git, algorithm, rev, "--diff-base")?,
                ComparisonMode::ExplicitDiffBase,
            ),
            None => (
                merge_base(&git, algorithm, &target_tip, &head)?,
                ComparisonMode::MergeBase,
            ),
        };
        let positions = Positions {
            target_tip,
            diff_base,
            head,
            comparison,
            project: None,
        };
        Self::pin(git, algorithm, request, head_kind, positions)
    }

    /// A project review: the whole head, or the files `paths` globs match, against the empty
    /// tree. `request.base` names the committed revision whose policy is trusted.
    pub fn capture_project(
        request: &SnapshotRequest<'_>,
        head_kind: SnapshotHeadKind,
        paths: &[String],
    ) -> Result<Self, SnapshotError> {
        let git = Git::open(request.repo)?;
        let algorithm = object_format(&git)?;
        let positions = Positions {
            target_tip: resolve(&git, algorithm, request.base, "--base")?,
            diff_base: empty_tree(algorithm)?,
            head: resolve(&git, algorithm, request.head, "--head")?,
            comparison: ComparisonMode::ExplicitDiffBase,
            project: Some(paths),
        };
        Self::pin(git, algorithm, request, head_kind, positions)
    }

    fn pin(
        git: Git,
        algorithm: GitHashAlgorithm,
        request: &SnapshotRequest<'_>,
        head_kind: SnapshotHeadKind,
        positions: Positions<'_>,
    ) -> Result<Self, SnapshotError> {
        let Positions {
            target_tip,
            diff_base,
            head,
            comparison,
            project,
        } = positions;
        let paths = project.unwrap_or_default();
        let trees = SnapshotTrees {
            target_tip: tree_of(&git, algorithm, &target_tip)?,
            diff_base: tree_of(&git, algorithm, &diff_base)?,
            head: tree_of(&git, algorithm, &head)?,
        };
        let raw = git.stdout([
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-abbrev",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            "--no-commit-id",
            diff_base.hex(),
            head.hex(),
        ])?;
        let mut entries = parse::raw_diff(&raw)
            .ok_or_else(|| SnapshotError::Git("unparseable diff-tree output".into()))?;
        if !paths.is_empty() {
            entries.retain(|e| {
                let path = String::from_utf8_lossy(&e.new_path);
                paths.iter().any(|g| glob_match(g, &path))
            });
        }

        let mut files = entries
            .iter()
            .map(|entry| {
                file_change(
                    &git,
                    algorithm,
                    entry,
                    request.max_blob_bytes,
                    project.is_some(),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        files.sort_by(|a, b| sort_key(a).cmp(sort_key(b)));
        mark_generated(&git, &trees.target_tip, &mut files)?;

        let manifest = DiffManifest {
            schema_version: SchemaVersion,
            method: DIFF_METHOD.to_owned(),
            diff_base: diff_base.clone(),
            head: head.clone(),
            files,
            omissions: Vec::new(),
        };
        let hash_failed = |e: serde_json::Error| SnapshotError::Git(format!("hashing: {e}"));
        let source_manifest_hash = canonical_sha256(&trees).map_err(hash_failed)?;
        let diff_manifest_hash = canonical_sha256(&manifest).map_err(hash_failed)?;
        let repository = format!(
            "local:{}",
            sha256(git.git_dir().as_os_str().as_encoded_bytes())
        );
        let mut snapshot = SourceSnapshot {
            schema_version: SchemaVersion,
            id: SourceSnapshotId(diff_manifest_hash.clone()),
            repository,
            target_ref: Some(request.base.to_owned()),
            target_tip,
            diff_base,
            head,
            head_ref: head_branch(&git, request.head, head_kind),
            head_kind,
            comparison,
            project: project.map(|p| ProjectScope { paths: p.to_vec() }),
            source_manifest_hash,
            diff_manifest_hash,
            created_at: Timestamp::now(),
        };
        snapshot.id = snapshot.identity().map_err(hash_failed)?;
        tracing::info!(
            snapshot = %snapshot.id.0,
            target_tip = %snapshot.target_tip,
            diff_base = %snapshot.diff_base,
            head = %snapshot.head,
            files = manifest.files.len(),
            "comparison pinned"
        );
        Ok(Self {
            git,
            snapshot,
            manifest,
            blobs: Mutex::default(),
        })
    }

    /// Rebinds a captured snapshot to a remote repository identity and optional ref names,
    /// recomputing its content-addressed [`SourceSnapshotId`].
    pub fn with_remote(
        mut self,
        repository: String,
        target_ref: Option<String>,
        head_ref: Option<String>,
    ) -> Result<Self, SnapshotError> {
        self.snapshot.repository = repository;
        if target_ref.is_some() {
            self.snapshot.target_ref = target_ref;
        }

        if head_ref.is_some() {
            self.snapshot.head_ref = head_ref;
        }

        self.snapshot.id = self
            .snapshot
            .identity()
            .map_err(|e| SnapshotError::Git(format!("hashing: {e}")))?;
        Ok(self)
    }

    /// Attaches symbolic target/head ref names (for example from a server PR payload) without
    /// altering repository identity or [`SourceSnapshotId`].
    #[must_use]
    pub fn with_refs(mut self, target_ref: Option<String>, head_ref: Option<String>) -> Self {
        if target_ref.is_some() {
            self.snapshot.target_ref = target_ref;
        }

        if head_ref.is_some() {
            self.snapshot.head_ref = head_ref;
        }

        self
    }

    /// Normalized target branch name resolved through Git symbolic refs when available.
    #[must_use]
    pub fn resolved_target_branch(&self) -> Option<String> {
        self.snapshot
            .target_ref
            .as_deref()
            .and_then(|raw| target_branch(&self.git, raw))
    }

    /// Normalized head branch name.
    #[must_use]
    pub fn resolved_head_branch(&self) -> Option<String> {
        self.snapshot
            .head_ref
            .as_deref()
            .and_then(|raw| target_branch(&self.git, raw))
    }

    /// The `.sych/` tree at `side`; only the target tip is trusted policy.
    pub fn policy_files(&self, side: SourceSide) -> Result<PolicyFiles, SnapshotError> {
        read_policy_files(&self.git, self.commit(side).hex())
    }

    /// Policy files of another revision, for an explicit run with a new trusted policy.
    pub fn policy_files_at(&self, rev: &str) -> Result<(GitObjectId, PolicyFiles), SnapshotError> {
        let algorithm = self.snapshot.target_tip.algorithm();
        let commit = resolve(&self.git, algorithm, rev, "--policy-ref")?;
        let files = read_policy_files(&self.git, commit.hex())?;
        Ok((commit, files))
    }

    /// Up to `max_commits` author messages between `diff_base` and `head`, newest first.
    /// A synthetic head and merge commits contribute no message.
    pub fn commit_messages(&self, max_commits: usize) -> Result<Vec<String>, SnapshotError> {
        let parent = if self.snapshot.head_kind.is_committed() {
            ""
        } else {
            "^"
        };
        let range = format!(
            "{}..{}{parent}",
            self.snapshot.diff_base.hex(),
            self.snapshot.head.hex()
        );
        let out = self.git.stdout([
            "log",
            "--no-merges",
            "--format=%B%x00",
            &format!("--max-count={max_commits}"),
            &range,
        ])?;
        Ok(String::from_utf8_lossy(&out)
            .split('\0')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Writes the tree at `side` under `dest` for a semantic backend.
    pub fn materialize(
        &self,
        side: SourceSide,
        dest: &Path,
        max_blob_bytes: u64,
    ) -> Result<Materialized, SnapshotError> {
        let commit = self.commit(side);
        self.git
            .materialize(commit.algorithm(), commit, dest, max_blob_bytes)
    }

    pub(super) fn commit(&self, side: SourceSide) -> &GitObjectId {
        match side {
            SourceSide::TargetTip => &self.snapshot.target_tip,
            SourceSide::DiffBase => &self.snapshot.diff_base,
            SourceSide::Head => &self.snapshot.head,
        }
    }

    pub(super) fn file_side(&self, side: SourceSide, path: &RepoPath) -> Option<&FileSide> {
        self.manifest
            .files
            .iter()
            .filter_map(|f| f.side(side))
            .find(|s| &s.path == path)
    }

    /// Builds a [`CodeRef`] for lines of any text file on `side`; the harness, not a model,
    /// owns coordinates.
    pub fn code_ref(
        &self,
        side: SourceSide,
        path: &RepoPath,
        start_line: u32,
        end_line: u32,
    ) -> Result<CodeRef, ReadError> {
        let (oid, text) = self.blob(side, path)?;
        let span = span(&text, start_line, end_line)?;
        Ok(CodeRef {
            snapshot_id: self.snapshot.id.clone(),
            side,
            path: path.clone(),
            blob_oid: oid,
            start_line,
            end_line,
            content_sha256: sha256(span.as_bytes()),
        })
    }

    pub(super) fn text(&self, file: &FileSide) -> Result<String, ReadError> {
        if file.content != ContentKind::Text {
            return Err(ReadError::NotText {
                path: file.path.to_string(),
                kind: file.content,
            });
        }

        let bytes = self
            .git
            .stdout(["cat-file", "blob", file.oid.hex()])
            .map_err(|e| ReadError::Unavailable(e.to_string()))?;
        String::from_utf8(bytes).map_err(|_| ReadError::NotText {
            path: file.path.to_string(),
            kind: ContentKind::NonUtf8Text,
        })
    }
}

pub(super) fn span(text: &str, start: u32, end: u32) -> Result<&str, ReadError> {
    line_range(text, start, end).ok_or(ReadError::LineRange {
        start,
        end,
        line_count: count_lines(text.as_bytes()),
    })
}

fn sort_key(file: &FileChange) -> &str {
    file.new
        .as_ref()
        .or(file.old.as_ref())
        .map_or("", |side| side.path.as_str())
}

fn repo_path(raw: &[u8], limitations: &mut Vec<String>) -> Result<RepoPath, SnapshotError> {
    let text = String::from_utf8_lossy(raw);
    if str::from_utf8(raw).is_err() {
        limitations.push("PATH_NOT_UTF8".into());
    }

    text.parse()
        .map_err(|e: sych_core::FormatError| SnapshotError::Git(e.to_string()))
}

fn classify(bytes: &[u8]) -> ContentKind {
    if bytes.starts_with(LFS_POINTER) {
        ContentKind::LfsPointer
    } else if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        ContentKind::Binary
    } else if str::from_utf8(bytes).is_ok() {
        ContentKind::Text
    } else {
        ContentKind::NonUtf8Text
    }
}

fn is_generated(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(GENERATED_PROBE)];
    GENERATED_MARKERS
        .iter()
        .any(|m| head.windows(m.len()).any(|w| w == *m))
}

struct SideContent {
    side: FileSide,
    generated: bool,
}

fn read_side(
    git: &Git,
    algorithm: GitHashAlgorithm,
    mode: &str,
    oid_hex: &str,
    raw_path: &[u8],
    max_blob_bytes: u64,
    limitations: &mut Vec<String>,
) -> Result<Option<SideContent>, SnapshotError> {
    if mode == "000000" {
        return Ok(None);
    }

    let path = repo_path(raw_path, limitations)?;
    let oid =
        GitObjectId::new(algorithm, oid_hex).map_err(|e| SnapshotError::Git(e.to_string()))?;
    let make_side = |content, line_count| FileSide {
        path: path.clone(),
        mode: mode.to_owned(),
        oid: oid.clone(),
        content,
        line_count,
    };
    let fixed = match mode {
        "160000" => Some(ContentKind::Submodule),
        // The link target is data; it is never resolved on the host.
        "120000" => Some(ContentKind::Symlink),
        _ => None,
    };
    if let Some(kind) = fixed {
        return Ok(Some(SideContent {
            side: make_side(kind, None),
            generated: false,
        }));
    }

    let size: u64 = String::from_utf8_lossy(&git.stdout(["cat-file", "-s", oid_hex])?)
        .trim()
        .parse()
        .map_err(|_| SnapshotError::Git(format!("cannot read size of {oid_hex}")))?;
    if size > max_blob_bytes {
        limitations.push(format!("{BLOB_TOO_LARGE}: {size} bytes > {max_blob_bytes}"));
        return Ok(Some(SideContent {
            side: make_side(ContentKind::NotRead, None),
            generated: false,
        }));
    }

    let bytes = git.stdout(["cat-file", "blob", oid_hex])?;
    let kind = classify(&bytes);
    if kind == ContentKind::NonUtf8Text {
        limitations.push("CONTENT_NOT_UTF8".into());
    }

    let lines =
        matches!(kind, ContentKind::Text | ContentKind::NonUtf8Text).then(|| count_lines(&bytes));
    Ok(Some(SideContent {
        side: make_side(kind, lines),
        generated: is_generated(&bytes),
    }))
}

fn is_text(side: Option<&SideContent>) -> bool {
    side.is_some_and(|s| matches!(s.side.content, ContentKind::Text | ContentKind::NonUtf8Text))
}

/// `project`: there is no diff base, so the head's own markers are the only word on what is
/// generated.
fn file_change(
    git: &Git,
    algorithm: GitHashAlgorithm,
    entry: &RawEntry,
    max_blob_bytes: u64,
    project: bool,
) -> Result<FileChange, SnapshotError> {
    let mut limitations = Vec::new();
    let old = read_side(
        git,
        algorithm,
        &entry.old_mode,
        &entry.old_oid,
        &entry.old_path,
        max_blob_bytes,
        &mut limitations,
    )?;
    let new = read_side(
        git,
        algorithm,
        &entry.new_mode,
        &entry.new_oid,
        &entry.new_path,
        max_blob_bytes,
        &mut limitations,
    )?;
    if [&old, &new]
        .into_iter()
        .flatten()
        .any(|s| is_secret_path(s.side.path.as_str()))
    {
        // Kept in the manifest; context and model egress must skip its content.
        limitations.push("SECRET_PATH".into());
    }

    limitations.dedup();
    if entry.status == ChangeStatus::Unknown {
        limitations.push("UNKNOWN_GIT_STATUS".into());
    }

    let line_count = |s: &Option<SideContent>| s.as_ref().and_then(|s| s.side.line_count);
    let hunks = match (is_text(old.as_ref()), is_text(new.as_ref())) {
        (true, true) if entry.old_oid != entry.new_oid => blob_hunks(git, entry)?,
        (false, true) => whole_file(0, line_count(&new).unwrap_or(0), true),
        (true, false) => whole_file(line_count(&old).unwrap_or(0), 0, false),
        _ => Vec::new(),
    };
    // A marker the change itself writes is the author's word, not the target's: it hides the
    // file from the models but the review says so.
    let generated = old.as_ref().is_some_and(|s| s.generated)
        || (project && new.as_ref().is_some_and(|s| s.generated));
    Ok(FileChange {
        status: entry.status,
        generated,
        generated_claim: !generated && new.as_ref().is_some_and(|s| s.generated),
        old: old.map(|s| s.side),
        new: new.map(|s| s.side),
        similarity: entry.similarity,
        hunks,
        limitations,
    })
}

fn whole_file(old_lines: u32, new_lines: u32, added: bool) -> Vec<Hunk> {
    if old_lines == 0 && new_lines == 0 {
        return Vec::new();
    }

    vec![Hunk {
        old_start: u32::from(!added),
        old_lines,
        new_start: u32::from(added),
        new_lines,
    }]
}

fn blob_hunks(git: &Git, entry: &RawEntry) -> Result<Vec<Hunk>, SnapshotError> {
    let patch = git.stdout([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--diff-algorithm=myers",
        "-U0",
        &entry.old_oid,
        &entry.new_oid,
    ])?;
    parse::hunks(&patch).ok_or_else(|| SnapshotError::Git("unparseable hunk header".into()))
}
