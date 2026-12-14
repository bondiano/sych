//! Hardened git churn and fix-commit signals over a recent commit window anchored to `HEAD`.

use std::collections::{BTreeMap, BTreeSet};
use std::str;
use std::time::Duration;

use sych_core::FileChurn;

use super::LocalSnapshot;

/// Maximum commits walked for churn scoring; keeps large repositories bounded.
const MAX_CHURN_COMMITS: u32 = 1_000;
/// Wall-clock bound for each churn `git` invocation (`git show` and `git log`).
const CHURN_TIMEOUT: Duration = Duration::from_secs(10);
const SECONDS_PER_DAY: i64 = 86_400;

const FIX_KEYWORDS: &[&str] = &[
    "fix",
    "fixes",
    "fixed",
    "bug",
    "bugfix",
    "hotfix",
    "revert",
    "panic",
    "crash",
    "race",
    "leak",
    "regression",
    "patch",
    "cve",
    "security",
];

impl LocalSnapshot {
    /// Deterministic per-file commit and fix-commit counts over the `window_days` leading up to
    /// `HEAD`'s commit timestamp (anchored to the pinned commit, never wall-clock time).
    /// Returns an empty map if git history is unavailable or times out.
    pub fn file_churn(&self, window_days: u32) -> BTreeMap<String, FileChurn> {
        let rev = if self.snapshot.head_kind.is_committed() {
            self.snapshot.head.hex().to_owned()
        } else {
            format!("{}^", self.snapshot.head.hex())
        };
        let Some(head_ts) = self.commit_timestamp(&rev) else {
            return BTreeMap::new();
        };
        let since_ts = head_ts
            .saturating_sub(i64::from(window_days).saturating_mul(SECONDS_PER_DAY))
            .max(0);
        let max_count = format!("--max-count={MAX_CHURN_COMMITS}");
        let since = format!("--since=@{since_ts}");
        let until = format!("--until=@{head_ts}");
        let out = match self.git.output_within(
            [
                "log",
                "--no-merges",
                "--name-only",
                "-z",
                "--format=%x1e%s%x00",
                &max_count,
                &since,
                &until,
                &rev,
            ],
            CHURN_TIMEOUT,
        ) {
            Ok(Some(out)) if out.status.success() => out.stdout,
            Ok(Some(out)) => {
                tracing::warn!(
                    stderr = %String::from_utf8_lossy(&out.stderr).trim(),
                    "git log churn failed; continuing without churn signals"
                );
                return BTreeMap::new();
            }
            Ok(None) => {
                tracing::warn!(
                    timeout_secs = CHURN_TIMEOUT.as_secs(),
                    "git log churn timed out; continuing without churn signals"
                );
                return BTreeMap::new();
            }
            Err(err) => {
                tracing::warn!(error = %err, "cannot run git log churn");
                return BTreeMap::new();
            }
        };
        parse_churn(&out)
    }

    fn commit_timestamp(&self, rev: &str) -> Option<i64> {
        let out = self
            .git
            .output_within(["show", "-s", "--format=%ct", rev], CHURN_TIMEOUT)
            .ok()??;
        if !out.status.success() {
            return None;
        }

        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<i64>()
            .ok()
    }
}

/// Whether a commit subject line indicates a defect fix, revert, or security patch.
pub(crate) fn is_fix_subject(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| FIX_KEYWORDS.contains(&token))
}

/// Parses `git log --no-merges --name-only -z --format=%x1e%s%x00` output into per-path churn.
pub(crate) fn parse_churn(raw: &[u8]) -> BTreeMap<String, FileChurn> {
    let mut churn: BTreeMap<String, FileChurn> = BTreeMap::new();
    for record in raw.split(|&b| b == 0x1e) {
        if record.is_empty() {
            continue;
        }

        let mut fields = record.split(|&b| b == 0);
        let Some(subject_bytes) = fields.next() else {
            continue;
        };
        let fix = is_fix_subject(&String::from_utf8_lossy(subject_bytes));
        let mut seen_in_commit = BTreeSet::new();
        for path_bytes in fields {
            let trimmed = path_bytes.strip_prefix(b"\n").unwrap_or(path_bytes);
            if trimmed.is_empty() {
                continue;
            }

            let Ok(path) = str::from_utf8(trimmed) else {
                continue;
            };
            let path = path.trim_matches('\n');
            if path.is_empty() || !seen_in_commit.insert(path) {
                continue;
            }

            let entry = churn.entry(path.to_owned()).or_default();
            entry.commits = entry.commits.saturating_add(1);
            if fix {
                entry.fix_commits = entry.fix_commits.saturating_add(1);
            }
        }
    }
    churn
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use sych_core::SnapshotHeadKind;
    use tempfile::TempDir;

    use super::*;
    use crate::git::SnapshotRequest;

    fn git(repo: &Path, date: &str, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn fix_subject_matches_fix_and_regression_keywords() {
        assert!(is_fix_subject("fix(router): prevent retry on 400"));
        assert!(is_fix_subject("Revert \"Enable cache\""));
        assert!(is_fix_subject("Avoid panic on empty slice"));
        assert!(!is_fix_subject("feat: add prefix helper"));
        assert!(!is_fix_subject("docs: update fixture examples"));
    }

    #[test]
    fn file_churn_is_anchored_to_head_timestamp_and_counts_fixes() {
        let dir = TempDir::new().expect("tempdir");
        let repo = dir.path();
        git(repo, "2026-01-01T00:00:00Z", &["init", "-q", "-b", "main"]);
        fs::create_dir_all(repo.join("src")).expect("src");
        fs::write(repo.join("src/old.rs"), "pub fn old() {}\n").expect("old");
        git(repo, "2026-01-01T00:00:00Z", &["add", "."]);
        git(
            repo,
            "2026-01-01T00:00:00Z",
            &["commit", "-qm", "feat: old file"],
        );

        fs::write(repo.join("src/hot.rs"), "pub fn hot() -> u32 { 1 }\n").expect("hot");
        git(repo, "2026-06-01T00:00:00Z", &["add", "."]);
        git(
            repo,
            "2026-06-01T00:00:00Z",
            &["commit", "-qm", "feat: add hot"],
        );

        fs::write(repo.join("src/hot.rs"), "pub fn hot() -> u32 { 2 }\n").expect("hot2");
        git(repo, "2026-06-10T00:00:00Z", &["add", "."]);
        git(
            repo,
            "2026-06-10T00:00:00Z",
            &["commit", "-qm", "fix(core): handle hot edge case"],
        );

        let snap = LocalSnapshot::capture_project(
            &SnapshotRequest {
                repo,
                base: "HEAD",
                head: "HEAD",
                diff_base: None,
                max_blob_bytes: 1 << 20,
            },
            SnapshotHeadKind::Committed,
            &[],
        )
        .expect("project snap");
        let churn = snap.file_churn(90);
        assert_eq!(
            churn.get("src/hot.rs"),
            Some(&FileChurn {
                commits: 2,
                fix_commits: 1
            })
        );
        // Committed > 150 days before HEAD, so outside the 90-day window.
        assert_eq!(churn.get("src/old.rs"), None);
    }
}
