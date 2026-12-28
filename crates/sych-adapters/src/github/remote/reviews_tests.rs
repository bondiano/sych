use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

type Handler = Arc<dyn Fn(&str) -> (u16, Vec<(&'static str, &'static str)>, String) + Send + Sync>;

async fn spawn_http(handler: Handler) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            let seen_bg = Arc::clone(&seen_bg);
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default().to_owned();
                let target = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                seen_bg.lock().expect("seen").push(first_line);
                let (status, extra_headers, body) = handler(&target);
                let mut resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n\
                     Connection: close\r\nContent-Length: {}\r\n",
                    body.len()
                );
                for (k, v) in extra_headers {
                    let _ = write!(resp, "{k}: {v}\r\n");
                }
                resp.push_str("\r\n");
                resp.push_str(&body);
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}/api/v3"), seen)
}

#[tokio::test]
async fn fetches_bounded_history_and_reports_pagination_and_volume_caps() {
    let handler: Handler = Arc::new(|path| match path {
        p if p.starts_with("/api/v3/repos/o/r/pulls?") && p.contains("page=1") => (
            200,
            vec![("Link", "<http://x/pulls?page=2>; rel=\"next\"")],
            serde_json::json!([
                {
                    "number": 12,
                    "title": "PR 12",
                    "html_url": "https://github.com/o/r/pull/12",
                    "user": { "login": "dev1" },
                    "updated_at": "2026-03-20T00:00:00Z",
                    "closed_at": "2026-03-20T00:00:00Z"
                },
                {
                    "number": 11,
                    "title": "PR 11",
                    "html_url": "https://github.com/o/r/pull/11",
                    "user": { "login": "dev2" },
                    "updated_at": "2026-03-19T00:00:00Z",
                    "closed_at": "2026-03-19T00:00:00Z"
                }
            ])
            .to_string(),
        ),
        p if p.starts_with("/api/v3/repos/o/r/pulls?") && p.contains("page=2") => (
            200,
            vec![],
            serde_json::json!([
                {
                    "number": 10,
                    "title": "PR 10",
                    "html_url": "https://github.com/o/r/pull/10",
                    "user": { "login": "dev3" },
                    "updated_at": "2026-03-18T00:00:00Z",
                    "closed_at": "2026-03-18T00:00:00Z"
                }
            ])
            .to_string(),
        ),
        p if p.starts_with("/api/v3/repos/o/r/pulls/12/comments") => (
            200,
            vec![],
            serde_json::json!([
                {
                    "id": 101,
                    "path": "src/http/a.rs",
                    "body": "Add timeout to HTTP client.",
                    "html_url": "https://github.com/o/r/pull/12#discussion_r101",
                    "user": { "login": "alice", "type": "User" },
                    "created_at": "2026-03-20T00:00:00Z"
                },
                {
                    "id": 102,
                    "path": "src/http/a.rs",
                    "body": "Second comment hitting cap.",
                    "html_url": "https://github.com/o/r/pull/12#discussion_r102",
                    "user": { "login": "bob", "type": "User" },
                    "created_at": "2026-03-20T00:01:00Z"
                }
            ])
            .to_string(),
        ),
        _ => (200, vec![], "[]".to_owned()),
    });

    let (base, seen) = spawn_http(handler).await;
    let reader = GithubReader::new(&base, None).expect("reader");
    let since = "2026-03-01T00:00:00Z"
        .parse::<Timestamp>()
        .expect("ts")
        .as_second();
    let limits = ReviewFetchLimits {
        per_page: 2,
        max_pull_pages: 1,
        max_pulls: 10,
        max_comment_pages_per_pull: 2,
        max_comments: 1,
        max_file_pages_per_pull: 1,
        max_files_per_pull: 10,
    };
    let history = reader
        .closed_pr_review_history("o", "r", since, &limits)
        .await
        .expect("history");
    assert_eq!(history.pulls.len(), 2);
    assert_eq!(history.comments.len(), 1);
    assert_eq!(history.gaps.len(), 2, "{:?}", history.gaps);
    assert!(history.gaps[0].contains("1-page limit"));
    assert!(history.gaps[1].contains("1-comment cap"));
    assert!(
        seen.lock()
            .expect("seen")
            .iter()
            .all(|req| req.starts_with("GET "))
    );
}

#[tokio::test]
async fn maps_missing_permission_and_rate_limit_errors_never_empty() {
    let forbidden: Handler = Arc::new(|_| {
        (
            403,
            vec![],
            r#"{"message":"Resource not accessible by personal access token"}"#.to_owned(),
        )
    });
    let (base, _) = spawn_http(forbidden).await;
    let reader = GithubReader::new(&base, None).expect("reader");
    let err = reader
        .closed_pr_review_history("o", "r", 0, &ReviewFetchLimits::default())
        .await
        .expect_err("forbidden must error");
    assert_eq!(err.kind, ScmErrorKind::Unauthorized);

    let rate_limited: Handler = Arc::new(|_| {
        (
            403,
            vec![("x-ratelimit-remaining", "0"), ("retry-after", "60")],
            r#"{"message":"API rate limit exceeded"}"#.to_owned(),
        )
    });
    let (base_rl, _) = spawn_http(rate_limited).await;
    let reader_rl = GithubReader::new(&base_rl, None).expect("reader");
    let err_rl = reader_rl
        .closed_pr_review_history("o", "r", 0, &ReviewFetchLimits::default())
        .await
        .expect_err("rate limit must error");
    assert_eq!(err_rl.kind, ScmErrorKind::RateLimited);
    assert_eq!(err_rl.retry_after_seconds, Some(60));
}
