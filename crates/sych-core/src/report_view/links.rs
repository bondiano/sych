//! Provider URL validation and blob link construction for [`super::ReportView`].

use std::fmt::Write as _;

use url::Url;

use super::{ReportCodeLinks, ReportCodeProvider, ReviewTarget, neutralize_prose};
use crate::{CodeRef, SourceSide, SourceSnapshot};

pub(super) fn code_links_for(
    target: Option<&ReviewTarget>,
    snapshot: Option<&SourceSnapshot>,
) -> Option<ReportCodeLinks> {
    let snapshot = snapshot?;
    if let Some(target) = target {
        return Some(ReportCodeLinks {
            provider: target.provider,
            base_url: neutralize_prose(&target.base_url),
            repo: neutralize_prose(&target.repository),
            head: snapshot.head.hex().to_owned(),
            base: snapshot.diff_base.hex().to_owned(),
        });
    }

    default_code_links(snapshot)
}

fn default_code_links(snapshot: &SourceSnapshot) -> Option<ReportCodeLinks> {
    let rest = snapshot.repository.strip_prefix("github:")?;
    let repo = match rest.rsplit_once(':') {
        Some((_, full_name)) => full_name,
        None => rest,
    };
    if !repo.contains('/') {
        return None;
    }

    Some(ReportCodeLinks {
        provider: ReportCodeProvider::Github,
        base_url: "https://github.com".into(),
        repo: neutralize_prose(repo),
        head: snapshot.head.hex().to_owned(),
        base: snapshot.diff_base.hex().to_owned(),
    })
}

fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn encode_repo_path(path: &str) -> Option<String> {
    let mut out = Vec::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        if matches!(segment, "." | "..") {
            return None;
        }

        out.push(encode_segment(segment));
    }
    (!out.is_empty()).then(|| out.join("/"))
}

fn has_scheme_prefix(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

/// Validates and normalizes an `http://` or `https://` URL with no userinfo.
pub fn safe_http_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "https" | "http")
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }

    Some(parsed.as_str().trim_end_matches('/').to_owned())
}

/// Builds a provider blob URL for `reference`, refusing target-tip refs and non-HTTP origins.
pub fn code_link(reference: &CodeRef, links: &ReportCodeLinks) -> Option<String> {
    if reference.side == SourceSide::TargetTip || has_scheme_prefix(reference.path.as_str()) {
        return None;
    }

    let parsed = Url::parse(&links.base_url).ok()?;
    if !matches!(parsed.scheme(), "https" | "http")
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }

    let base_url = parsed.as_str().trim_end_matches('/');
    let repo_path = encode_repo_path(&links.repo)?;
    let file_path = encode_repo_path(reference.path.as_str())?;
    let raw_sha = if reference.side == SourceSide::Head {
        links.head.as_str()
    } else {
        links.base.as_str()
    };
    if raw_sha.is_empty() {
        return None;
    }

    let sha = encode_segment(raw_sha);
    match links.provider {
        ReportCodeProvider::Gitlab => {
            let line_anchor = if reference.start_line < reference.end_line {
                format!("L{}-{}", reference.start_line, reference.end_line)
            } else {
                format!("L{}", reference.start_line)
            };
            Some(format!(
                "{base_url}/{repo_path}/-/blob/{sha}/{file_path}#{line_anchor}"
            ))
        }
        ReportCodeProvider::Github => {
            let line_anchor = if reference.start_line < reference.end_line {
                format!("L{}-L{}", reference.start_line, reference.end_line)
            } else {
                format!("L{}", reference.start_line)
            };
            Some(format!(
                "{base_url}/{repo_path}/blob/{sha}/{file_path}#{line_anchor}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GitHashAlgorithm, GitObjectId, sha256};

    fn sample_ref(side: SourceSide, path: &str, start_line: u32, end_line: u32) -> CodeRef {
        CodeRef {
            snapshot_id: crate::SourceSnapshotId(sha256(b"snap")),
            side,
            path: path.parse().expect("repo path"),
            blob_oid: GitObjectId::new(GitHashAlgorithm::Sha1, &"a".repeat(40)).expect("oid"),
            start_line,
            end_line,
            content_sha256: sha256(b"content"),
        }
    }

    #[test]
    fn code_links_encode_paths_and_refuse_unsafe_origins() {
        let links = ReportCodeLinks {
            provider: ReportCodeProvider::Github,
            base_url: "https://ghe.corp.example/".into(),
            repo: "acme/shop".into(),
            head: "b".repeat(40),
            base: "a".repeat(40),
        };
        assert_eq!(
            code_link(&sample_ref(SourceSide::Head, "src/a (1).rs", 3, 5), &links).as_deref(),
            Some(
                "https://ghe.corp.example/acme/shop/blob/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/src/a%20%281%29.rs#L3-L5"
            )
        );
        assert_eq!(
            code_link(&sample_ref(SourceSide::DiffBase, "src/a.rs", 7, 7), &links).as_deref(),
            Some(
                "https://ghe.corp.example/acme/shop/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/src/a.rs#L7"
            )
        );
        assert_eq!(
            code_link(&sample_ref(SourceSide::TargetTip, "src/a.rs", 1, 2), &links),
            None
        );
        assert_eq!(
            code_link(
                &sample_ref(SourceSide::Head, "javascript:alert(1)", 1, 1),
                &links
            ),
            None
        );

        let mut bad = links;
        bad.base_url = "https://token@ghe.corp.example".into();
        assert_eq!(
            code_link(&sample_ref(SourceSide::Head, "src/a.rs", 1, 1), &bad),
            None
        );
    }
}
