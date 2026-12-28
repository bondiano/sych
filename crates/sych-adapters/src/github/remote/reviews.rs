//! Bounded, strictly read-only fetching of GitHub closed pull requests, review thread comments,
//! and changed file paths for `sych config learn --source human-reviews`.

use jiff::Timestamp;
use serde_json::Value;
use sych_core::learn::{HistoricalChange, HumanReviewComment};
use sych_core::scm::{ScmError, ScmErrorKind};

use super::GithubReader;
use crate::remote::encode_segment;

/// Upper bounds for fetching GitHub review history so pagination and comment volume stay bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFetchLimits {
    pub per_page: usize,
    pub max_pull_pages: usize,
    pub max_pulls: usize,
    pub max_comment_pages_per_pull: usize,
    pub max_comments: usize,
    pub max_file_pages_per_pull: usize,
    pub max_files_per_pull: usize,
}

impl Default for ReviewFetchLimits {
    fn default() -> Self {
        Self {
            per_page: 100,
            max_pull_pages: 5,
            max_pulls: 100,
            max_comment_pages_per_pull: 5,
            max_comments: 1_000,
            max_file_pages_per_pull: 3,
            max_files_per_pull: 300,
        }
    }
}

/// Metadata of one closed pull request fetched within the `--since` window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPull {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub html_url: String,
    pub updated_at: i64,
    pub closed_at: i64,
}

/// Result of fetching closed pull requests and their review comments, with explicit truncation
/// gaps whenever pagination or comment volume caps stop reading early.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchedReviewHistory {
    pub pulls: Vec<FetchedPull>,
    pub comments: Vec<HumanReviewComment>,
    pub gaps: Vec<String>,
}

/// Changed file paths for each fetched closed pull request, used for scope-coverage previews.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchedPullFiles {
    pub changes: Vec<HistoricalChange>,
    pub gaps: Vec<String>,
}

fn parse_timestamp(v: &Value, field: &str) -> Result<i64, ScmError> {
    let raw = v[field].as_str().ok_or_else(|| {
        ScmError::new(
            ScmErrorKind::Transient,
            format!("GitHub reply missing timestamp `{field}`"),
        )
    })?;
    raw.parse::<Timestamp>()
        .map(Timestamp::as_second)
        .map_err(|e| {
            ScmError::new(
                ScmErrorKind::Transient,
                format!("GitHub reply malformed timestamp `{field}`: {e}"),
            )
        })
}

fn parse_pull(v: &Value) -> Result<FetchedPull, ScmError> {
    let number = v["number"].as_u64().ok_or_else(|| {
        ScmError::new(
            ScmErrorKind::Transient,
            "GitHub pull request reply missing `number`",
        )
    })?;
    let updated_at = parse_timestamp(v, "updated_at")?;
    let closed_at = v["closed_at"]
        .as_str()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .map_or(updated_at, Timestamp::as_second);
    Ok(FetchedPull {
        number,
        title: v["title"].as_str().unwrap_or_default().to_owned(),
        author: v["user"]["login"].as_str().unwrap_or_default().to_owned(),
        html_url: v["html_url"].as_str().unwrap_or_default().to_owned(),
        updated_at,
        closed_at,
    })
}

fn parse_review_comment(v: &Value, pull: &FetchedPull) -> Result<HumanReviewComment, ScmError> {
    let id = v["id"].as_u64().ok_or_else(|| {
        ScmError::new(
            ScmErrorKind::Transient,
            "GitHub review comment reply missing `id`",
        )
    })?;
    let created_at = v["created_at"]
        .as_str()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .map_or(pull.updated_at, Timestamp::as_second);
    let author = v["user"]["login"].as_str().unwrap_or_default().to_owned();
    let author_is_bot = v["user"]["type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("Bot"));
    let permalink = v["html_url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                if pull.html_url.is_empty() {
                    String::new()
                } else {
                    format!("{}#discussion_r{id}", pull.html_url)
                }
            },
            str::to_owned,
        );
    Ok(HumanReviewComment {
        id,
        pr_number: pull.number,
        pr_author: pull.author.clone(),
        author,
        author_is_bot,
        path: v["path"].as_str().unwrap_or_default().to_owned(),
        body: v["body"].as_str().unwrap_or_default().to_owned(),
        in_reply_to_id: v["in_reply_to_id"].as_u64(),
        permalink,
        created_at,
    })
}

impl GithubReader {
    async fn fetch_closed_pulls(
        &self,
        enc_owner: &str,
        enc_repo: &str,
        since: i64,
        per_page: usize,
        limits: &ReviewFetchLimits,
    ) -> Result<(Vec<FetchedPull>, Vec<String>), ScmError> {
        let mut pulls = Vec::new();
        let mut gaps = Vec::new();
        let mut reached_cutoff = false;
        let mut hit_pull_cap = false;

        for page_num in 1..=limits.max_pull_pages {
            let path = format!(
                "/repos/{enc_owner}/{enc_repo}/pulls?state=closed&sort=updated&direction=desc\
                 &per_page={per_page}&page={page_num}"
            );
            let page = self.api.get_page(&path).await?;
            let items = page.body.as_array().ok_or_else(|| {
                ScmError::new(
                    ScmErrorKind::Transient,
                    "GitHub pulls reply was not a JSON array",
                )
            })?;
            let batch_len = items.len();
            for item in items {
                let pr = parse_pull(item)?;
                if pr.updated_at < since {
                    reached_cutoff = true;
                    break;
                }

                if pr.closed_at < since {
                    continue;
                }

                if pulls.len() >= limits.max_pulls {
                    hit_pull_cap = true;
                    break;
                }

                pulls.push(pr);
            }

            if reached_cutoff {
                break;
            }

            if hit_pull_cap {
                gaps.push(format!(
                    "closed pull request list reached the {}-PR cap; older PRs in the window were not fetched",
                    limits.max_pulls
                ));
                break;
            }

            let maybe_more = page.has_next || batch_len >= per_page;
            if !maybe_more {
                break;
            }

            if page_num == limits.max_pull_pages {
                gaps.push(format!(
                    "closed pull request pagination reached the {}-page limit; older PRs in the window were not fetched",
                    limits.max_pull_pages
                ));
            }
        }

        Ok((pulls, gaps))
    }

    async fn fetch_pull_comments(
        &self,
        enc_owner: &str,
        enc_repo: &str,
        pulls: &[FetchedPull],
        per_page: usize,
        limits: &ReviewFetchLimits,
    ) -> Result<(Vec<HumanReviewComment>, Vec<String>), ScmError> {
        let mut comments = Vec::new();
        let mut gaps = Vec::new();

        for (idx, pull) in pulls.iter().enumerate() {
            let mut hit_comment_cap = false;
            for page_num in 1..=limits.max_comment_pages_per_pull {
                let path = format!(
                    "/repos/{enc_owner}/{enc_repo}/pulls/{}/comments?per_page={per_page}&page={page_num}",
                    pull.number
                );
                let page = self.api.get_page(&path).await?;
                let items = page.body.as_array().ok_or_else(|| {
                    ScmError::new(
                        ScmErrorKind::Transient,
                        format!(
                            "GitHub review comments reply for PR #{} was not a JSON array",
                            pull.number
                        ),
                    )
                })?;
                let batch_len = items.len();
                for item in items {
                    let comment = parse_review_comment(item, pull)?;
                    if comments.len() >= limits.max_comments {
                        hit_comment_cap = true;
                        break;
                    }

                    comments.push(comment);
                }

                if hit_comment_cap {
                    let remaining_prs = pulls.len().saturating_sub(idx + 1);
                    gaps.push(format!(
                        "review comment volume reached the {}-comment cap on PR #{} ({remaining_prs} fetched PR(s) not read)",
                        limits.max_comments, pull.number
                    ));
                    break;
                }

                let maybe_more = page.has_next || batch_len >= per_page;
                if !maybe_more {
                    break;
                }

                if page_num == limits.max_comment_pages_per_pull {
                    gaps.push(format!(
                        "PR #{} review comments reached the {}-page limit; later comments on this PR were not fetched",
                        pull.number, limits.max_comment_pages_per_pull
                    ));
                }
            }

            if hit_comment_cap {
                break;
            }
        }

        Ok((comments, gaps))
    }

    /// Fetches closed pull requests updated since `since` (unix seconds) and their review thread
    /// comments using strictly read-only GET requests, bounded by `limits`.
    ///
    /// Missing permissions, rate limits, and API errors return `Err(ScmError)` so they never look
    /// like an empty history. Pagination and volume caps record explicit entries in `gaps`.
    pub async fn closed_pr_review_history(
        &self,
        owner: &str,
        repo: &str,
        since: i64,
        limits: &ReviewFetchLimits,
    ) -> Result<FetchedReviewHistory, ScmError> {
        let per_page = limits.per_page.clamp(1, 100);
        let enc_owner = encode_segment(owner);
        let enc_repo = encode_segment(repo);

        let (pulls, mut gaps) = self
            .fetch_closed_pulls(&enc_owner, &enc_repo, since, per_page, limits)
            .await?;
        let (comments, comment_gaps) = self
            .fetch_pull_comments(&enc_owner, &enc_repo, &pulls, per_page, limits)
            .await?;
        gaps.extend(comment_gaps);

        Ok(FetchedReviewHistory {
            pulls,
            comments,
            gaps,
        })
    }

    /// Fetches changed file paths for each closed PR in `pulls`, bounded by `limits`, for
    /// scope-coverage previews.
    pub async fn pull_changed_paths(
        &self,
        owner: &str,
        repo: &str,
        pulls: &[FetchedPull],
        limits: &ReviewFetchLimits,
    ) -> Result<FetchedPullFiles, ScmError> {
        let per_page = limits.per_page.clamp(1, 100);
        let enc_owner = encode_segment(owner);
        let enc_repo = encode_segment(repo);

        let mut changes = Vec::with_capacity(pulls.len());
        let mut gaps = Vec::new();

        for pull in pulls {
            let mut paths = Vec::new();
            let mut hit_file_cap = false;
            for page_num in 1..=limits.max_file_pages_per_pull {
                let path = format!(
                    "/repos/{enc_owner}/{enc_repo}/pulls/{}/files?per_page={per_page}&page={page_num}",
                    pull.number
                );
                let page = self.api.get_page(&path).await?;
                let items = page.body.as_array().ok_or_else(|| {
                    ScmError::new(
                        ScmErrorKind::Transient,
                        format!(
                            "GitHub files reply for PR #{} was not a JSON array",
                            pull.number
                        ),
                    )
                })?;
                let batch_len = items.len();
                for item in items {
                    if paths.len() >= limits.max_files_per_pull {
                        hit_file_cap = true;
                        break;
                    }

                    if let Some(filename) = item["filename"].as_str().filter(|s| !s.is_empty()) {
                        paths.push(filename.to_owned());
                    }

                    if let Some(prev) = item["previous_filename"].as_str().filter(|s| !s.is_empty())
                        && paths.len() < limits.max_files_per_pull
                    {
                        paths.push(prev.to_owned());
                    }
                }

                if hit_file_cap {
                    gaps.push(format!(
                        "PR #{} file list reached the {}-file cap; scope preview for this PR may be partial",
                        pull.number, limits.max_files_per_pull
                    ));
                    break;
                }

                let maybe_more = page.has_next || batch_len >= per_page;
                if !maybe_more {
                    break;
                }

                if page_num == limits.max_file_pages_per_pull {
                    gaps.push(format!(
                        "PR #{} file pagination reached the {}-page limit; scope preview for this PR may be partial",
                        pull.number, limits.max_file_pages_per_pull
                    ));
                }
            }

            changes.push(HistoricalChange {
                pr_number: pull.number,
                title: pull.title.clone(),
                paths,
            });
        }

        Ok(FetchedPullFiles { changes, gaps })
    }
}

#[cfg(test)]
#[path = "reviews_tests.rs"]
mod tests;
