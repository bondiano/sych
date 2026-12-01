//! URL and shorthand (`OWNER/REPO#N`) parsing for direct GitHub targets.

use std::fmt::Write as _;

use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubTargetKind {
    Pull {
        number: u64,
    },
    Tree {
        branch: String,
    },
    Compare {
        base: String,
        head: String,
        two_dot: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubTarget {
    /// Hostname passed to `gh auth token --hostname` and matched against local clone remotes.
    pub host: String,
    /// Explicit non-default HTTP/HTTPS port, if present in the URL.
    pub http_port: Option<u16>,
    /// Filesystem-safe bucket name under `<data>/mirrors/`.
    pub connection: String,
    /// Web origin without trailing slash, e.g. `https://github.com`.
    pub base_url: String,
    /// REST API base without trailing slash, e.g. `https://api.github.com` or `https://ghe.example/api/v3`.
    pub api_base: String,
    /// Smart-HTTP Git repository URL, e.g. `https://github.com/owner/repo.git`.
    pub clone_url: String,
    pub owner: String,
    pub repo: String,
    /// Canonical web URL of the target.
    pub url: String,
    pub kind: GithubTargetKind,
}

fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn encode_segment(segment: &str) -> String {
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

pub(super) fn encode_compare_side(spec: &str) -> String {
    let mut out = String::with_capacity(spec.len());
    for byte in spec.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn encode_ref_for_web_url(spec: &str) -> String {
    spec.split('/')
        .map(encode_compare_side)
        .collect::<Vec<_>>()
        .join("/")
}

fn decode_percent(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes
                .get(i + 1)
                .and_then(|b| char::from(*b).to_digit(16))
                .ok_or_else(|| "malformed percent-encoding in target URL".to_owned())?;
            let lo = bytes
                .get(i + 2)
                .and_then(|b| char::from(*b).to_digit(16))
                .ok_or_else(|| "malformed percent-encoding in target URL".to_owned())?;
            let decoded = u8::try_from((hi << 4) | lo).expect("two hex nibbles always fit into u8");
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| "target URL path is not UTF-8".to_owned())?;
    if decoded.chars().any(char::is_control) {
        return Err("target URL must not contain control characters".into());
    }

    Ok(decoded)
}

fn decode_ref_segments(tail: &str) -> Result<String, String> {
    if tail.is_empty() {
        return Err("missing ref in target URL".into());
    }

    let mut parts = Vec::new();
    for raw_seg in tail.split('/') {
        if raw_seg.is_empty() {
            return Err("empty path segment in target URL".into());
        }

        let seg = decode_percent(raw_seg)?;
        if seg.is_empty() || matches!(seg.as_str(), "." | "..") {
            return Err("invalid ref segment in target URL".into());
        }

        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn parse_positive_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    raw.parse::<u64>().ok().filter(|&n| n >= 1)
}

fn sanitize_connection(host: &str, port: Option<u16>) -> String {
    let raw = match port {
        Some(p) => format!("{host}_{p}"),
        None => host.to_owned(),
    };
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        "github".into()
    } else {
        trimmed.to_owned()
    }
}

struct ParsedOrigin {
    host: String,
    http_port: Option<u16>,
    connection: String,
    base_url: String,
    api_base: String,
}

fn uses_api_subdomain(host: &str) -> bool {
    host == "github.com"
        || host == "github.localhost"
        || (host.ends_with(".ghe.com")
            && host.len() > ".ghe.com".len()
            && !host.starts_with("api."))
}

fn parse_origin(parsed: &Url) -> Result<ParsedOrigin, String> {
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("target URL must not contain credentials".into());
    }

    if parsed.query().is_some() {
        return Err("target URL must not contain query parameters".into());
    }

    if parsed.fragment().is_some() {
        return Err("target URL must not contain a URL fragment".into());
    }

    let host_raw = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "target URL has no host".to_owned())?
        .to_ascii_lowercase();
    match parsed.scheme() {
        "https" => {}
        "http"
            if matches!(
                host_raw.as_str(),
                "127.0.0.1" | "[::1]" | "::1" | "localhost" | "github.localhost"
            ) => {}
        "http" => return Err("remote GitHub targets require https://".into()),
        _ => return Err("unsupported URL scheme for review target".into()),
    }

    let http_port = parsed.port();
    let base_url = match http_port {
        Some(p) => format!("{}://{host_raw}:{p}", parsed.scheme()),
        None => format!("{}://{host_raw}", parsed.scheme()),
    };
    let host = host_raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host_raw)
        .to_owned();
    let api_base = if uses_api_subdomain(&host) {
        match http_port {
            Some(p) => format!("{}://api.{host}:{p}", parsed.scheme()),
            None => format!("{}://api.{host}", parsed.scheme()),
        }
    } else {
        format!("{base_url}/api/v3")
    };
    let connection = sanitize_connection(&host, http_port);
    Ok(ParsedOrigin {
        host,
        http_port,
        connection,
        base_url,
        api_base,
    })
}

fn parse_action(
    base_url: &str,
    owner: &str,
    repo: &str,
    action: &str,
    tail: &str,
) -> Result<(String, GithubTargetKind), String> {
    let enc_owner = encode_segment(owner);
    let enc_repo = encode_segment(repo);
    match action {
        "pull" => {
            let (num_str, extra) = tail
                .split_once('/')
                .map_or((tail, None), |(n, rest)| (n, Some(rest)));
            if let Some(extra) = extra
                && !matches!(extra, "files" | "commits" | "checks")
            {
                return Err(format!("unsupported pull request sub-path `/{extra}`"));
            }

            let number = parse_positive_u64(num_str)
                .ok_or_else(|| "pull request number must be a positive integer".to_owned())?;
            let url = format!("{base_url}/{enc_owner}/{enc_repo}/pull/{number}");
            Ok((url, GithubTargetKind::Pull { number }))
        }
        "tree" => {
            let branch = decode_ref_segments(tail)?;
            let encoded_branch = branch
                .split('/')
                .map(encode_segment)
                .collect::<Vec<_>>()
                .join("/");
            let url = format!("{base_url}/{enc_owner}/{enc_repo}/tree/{encoded_branch}");
            Ok((url, GithubTargetKind::Tree { branch }))
        }
        "compare" => {
            let spec = decode_ref_segments(tail)?;
            let Some((base, range)) = spec.split_once("..") else {
                return Err("compare URL must use A..B or A...B".into());
            };
            let (head, three_dot) = range
                .strip_prefix('.')
                .map_or((range, false), |h| (h, true));
            if base.is_empty() || head.is_empty() || head.starts_with('.') || head.contains("..") {
                return Err("compare URL must use A..B or A...B".into());
            }

            let dots = if three_dot { "..." } else { ".." };
            let url = format!(
                "{base_url}/{enc_owner}/{enc_repo}/compare/{}{dots}{}",
                encode_ref_for_web_url(base),
                encode_ref_for_web_url(head),
            );
            Ok((
                url,
                GithubTargetKind::Compare {
                    base: base.to_owned(),
                    head: head.to_owned(),
                    two_dot: !three_dot,
                },
            ))
        }
        _ => Err(
            "expected /OWNER/REPO/pull/N, /OWNER/REPO/tree/BRANCH or /OWNER/REPO/compare/A...B"
                .into(),
        ),
    }
}

fn parse_url_target(raw: &str) -> Result<GithubTarget, String> {
    let parsed = Url::parse(raw).map_err(|_| "invalid GitHub target URL".to_owned())?;
    let origin = parse_origin(&parsed)?;
    let path = parsed.path().trim_matches('/');
    let (owner_raw, rest) = path
        .split_once('/')
        .ok_or_else(|| "expected /OWNER/REPO/pull/N, /tree/BRANCH or /compare/A...B".to_owned())?;
    let (repo_raw, action_rest) = rest
        .split_once('/')
        .ok_or_else(|| "expected /OWNER/REPO/pull/N, /tree/BRANCH or /compare/A...B".to_owned())?;
    let owner = decode_percent(owner_raw)?;
    let repo = decode_percent(repo_raw)?;
    if !valid_repo_segment(&owner) || !valid_repo_segment(&repo) {
        return Err("invalid repository owner or name in target URL".into());
    }

    let (action, tail) = action_rest
        .split_once('/')
        .ok_or_else(|| "expected /OWNER/REPO/pull/N, /tree/BRANCH or /compare/A...B".to_owned())?;
    let clone_url = format!(
        "{}/{}/{}.git",
        origin.base_url,
        encode_segment(&owner),
        encode_segment(&repo)
    );
    let (url, kind) = parse_action(&origin.base_url, &owner, &repo, action, tail)?;

    Ok(GithubTarget {
        host: origin.host,
        http_port: origin.http_port,
        connection: origin.connection,
        base_url: origin.base_url,
        api_base: origin.api_base,
        clone_url,
        owner,
        repo,
        url,
        kind,
    })
}

/// Parses a remote GitHub target (`https://...` or `OWNER/REPO#N`), returning `Ok(None)` when
/// `raw` is a local ref or range (`REF`, `A..B`, `A...B`).
pub fn parse_github_target(raw: &str) -> Result<Option<GithubTarget>, String> {
    if raw.starts_with("https://") || raw.starts_with("http://") || raw.contains("://") {
        return parse_url_target(raw).map(Some);
    }

    if raw.contains("..") {
        return Ok(None);
    }

    if let Some((repo_part, num_part)) = raw.split_once('#')
        && let Some((owner, repo)) = repo_part.split_once('/')
        && !repo.contains('/')
        && valid_repo_segment(owner)
        && valid_repo_segment(repo)
    {
        let number = parse_positive_u64(num_part).ok_or_else(|| {
            "pull request number in OWNER/REPO#N must be a positive integer".to_owned()
        })?;
        let base_url = "https://github.com".to_owned();
        let encoded_owner = encode_segment(owner);
        let encoded_repo = encode_segment(repo);
        return Ok(Some(GithubTarget {
            host: "github.com".into(),
            http_port: None,
            connection: "github.com".into(),
            api_base: "https://api.github.com".into(),
            clone_url: format!("{base_url}/{encoded_owner}/{encoded_repo}.git"),
            url: format!("{base_url}/{encoded_owner}/{encoded_repo}/pull/{number}"),
            base_url,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            kind: GithubTargetKind::Pull { number },
        }));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pull_shorthand_tree_compare_and_enterprise_hosts() {
        let shorthand = parse_github_target("bondiano/sych#214")
            .expect("valid")
            .expect("remote");
        assert_eq!(shorthand.host, "github.com");
        assert_eq!(shorthand.api_base, "https://api.github.com");
        assert_eq!(shorthand.url, "https://github.com/bondiano/sych/pull/214");
        assert_eq!(shorthand.kind, GithubTargetKind::Pull { number: 214 });

        let pr_files = parse_github_target("https://github.com/bondiano/sych/pull/214/files/")
            .expect("valid")
            .expect("remote");
        assert_eq!(pr_files.url, "https://github.com/bondiano/sych/pull/214");
        assert_eq!(pr_files.kind, GithubTargetKind::Pull { number: 214 });

        let ghe_cloud = parse_github_target("https://acme.ghe.com/Acme/Shop/pull/9")
            .expect("valid")
            .expect("remote");
        assert_eq!(ghe_cloud.host, "acme.ghe.com");
        assert_eq!(ghe_cloud.api_base, "https://api.acme.ghe.com");

        let gh_localhost = parse_github_target("http://github.localhost:3000/Acme/Shop/pull/9")
            .expect("valid")
            .expect("remote");
        assert_eq!(gh_localhost.host, "github.localhost");
        assert_eq!(gh_localhost.api_base, "http://api.github.localhost:3000");

        let ghe_tree =
            parse_github_target("https://ghe.corp.example/Acme/Shop/tree/feat/nested/branch")
                .expect("valid")
                .expect("remote");
        assert_eq!(ghe_tree.host, "ghe.corp.example");
        assert_eq!(ghe_tree.api_base, "https://ghe.corp.example/api/v3");
        assert_eq!(ghe_tree.clone_url, "https://ghe.corp.example/Acme/Shop.git");
        assert_eq!(
            ghe_tree.kind,
            GithubTargetKind::Tree {
                branch: "feat/nested/branch".into()
            }
        );

        let compare = parse_github_target(
            "https://github.com/bondiano/sych/compare/release/1.0...other:feat/x",
        )
        .expect("valid")
        .expect("remote");
        assert_eq!(
            compare.kind,
            GithubTargetKind::Compare {
                base: "release/1.0".into(),
                head: "other:feat/x".into(),
                two_dot: false,
            }
        );

        let two_dot = parse_github_target("https://github.com/bondiano/sych/compare/v1.0..v2.0")
            .expect("valid")
            .expect("remote");
        assert_eq!(
            two_dot.kind,
            GithubTargetKind::Compare {
                base: "v1.0".into(),
                head: "v2.0".into(),
                two_dot: true,
            }
        );

        // Local refs and ranges pass through untouched.
        assert_eq!(parse_github_target("feature/branch"), Ok(None));
        assert_eq!(parse_github_target("main..HEAD"), Ok(None));
        assert_eq!(parse_github_target("main...HEAD"), Ok(None));

        // Plain HTTP on non-loopback hosts, embedded credentials, and bad PR numbers fail.
        assert!(parse_github_target("http://github.com/bondiano/sych/pull/1").is_err());
        assert!(parse_github_target("http://ghe.corp.example/acme/shop/pull/1").is_err());
        assert!(parse_github_target("https://tok@github.com/bondiano/sych/pull/1").is_err());
        assert!(parse_github_target("bondiano/sych#0").is_err());
        assert!(parse_github_target("bondiano/sych#abc").is_err());
    }
}
