//! URL parsing for direct GitLab targets (`/-/merge_requests/N`, `/-/tree/BRANCH`,
//! `/-/compare/A...B`) on gitlab.com and self-managed hosts, nested groups included.

use url::Url;

use crate::remote::{
    self, decode_percent, decode_ref_segments, encode_segment, parse_positive_u64, split_compare,
    valid_repo_segment,
};

const EXPECTED: &str =
    "expected /GROUP/PROJECT/-/merge_requests/N, /-/tree/BRANCH or /-/compare/A...B";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitlabTargetKind {
    MergeRequest {
        iid: u64,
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
pub struct GitlabTarget {
    /// Hostname passed to `glab config get token --host` and matched against local clone remotes.
    pub host: String,
    /// Explicit non-default HTTP/HTTPS port, if present in the URL.
    pub http_port: Option<u16>,
    /// Filesystem-safe bucket name under `<data>/mirrors/`.
    pub connection: String,
    /// Web origin without trailing slash, e.g. `https://gitlab.com`.
    pub base_url: String,
    /// REST API base without trailing slash: `{base_url}/api/v4`.
    pub api_base: String,
    /// Smart-HTTP Git repository URL, e.g. `https://gitlab.com/group/project.git`.
    pub clone_url: String,
    /// `group/subgroup/project` as the URL names it.
    pub path: String,
    /// Canonical web URL of the target.
    pub url: String,
    pub kind: GitlabTargetKind,
}

impl GitlabTarget {
    /// The group path and the project, as a local clone's remote URL names them.
    pub fn group_and_project(&self) -> (&str, &str) {
        self.path.rsplit_once('/').unwrap_or(("", &self.path))
    }
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn parse_action(
    project_url: &str,
    action: &str,
    tail: &str,
) -> Result<(String, GitlabTargetKind), String> {
    match action {
        "merge_requests" => {
            let (iid, extra) = tail
                .split_once('/')
                .map_or((tail, None), |(n, rest)| (n, Some(rest)));
            if let Some(extra) = extra
                && !matches!(extra, "diffs" | "commits" | "pipelines")
            {
                return Err(format!("unsupported merge request sub-path `/{extra}`"));
            }

            let iid = parse_positive_u64(iid)
                .ok_or_else(|| "merge request IID must be a positive integer".to_owned())?;
            let url = format!("{project_url}/-/merge_requests/{iid}");
            Ok((url, GitlabTargetKind::MergeRequest { iid }))
        }
        "tree" => {
            let branch = decode_ref_segments(tail)?;
            let url = format!("{project_url}/-/tree/{}", encode_path(&branch));
            Ok((url, GitlabTargetKind::Tree { branch }))
        }
        "compare" => {
            let spec = decode_ref_segments(tail)?;
            let (base, head, two_dot) = split_compare(&spec)?;
            let dots = if two_dot { ".." } else { "..." };
            let url = format!(
                "{project_url}/-/compare/{}{dots}{}",
                encode_path(base),
                encode_path(head)
            );
            Ok((
                url,
                GitlabTargetKind::Compare {
                    base: base.to_owned(),
                    head: head.to_owned(),
                    two_dot,
                },
            ))
        }
        _ => Err(EXPECTED.into()),
    }
}

/// Parses a GitLab target URL, recognised by the `/-/` separator GitLab puts between a project and
/// its pages; `Ok(None)` for anything else (local refs, GitHub URLs).
///
/// shortcut: an instance under a relative URL root (`https://HOST/gitlab/...`) reads that root as
/// a group; supporting it needs the root from the user, for example a `--gitlab-url` flag.
pub fn parse_gitlab_target(raw: &str) -> Result<Option<GitlabTarget>, String> {
    if !raw.contains("://") {
        return Ok(None);
    }

    let Ok(mut parsed) = Url::parse(raw) else {
        return Ok(None);
    };
    // A GitHub branch may contain a bare `-` segment; github.com never serves GitLab pages.
    if parsed.host_str() == Some("github.com") {
        return Ok(None);
    }

    let path = parsed.path().trim_matches('/').to_owned();
    let segments: Vec<&str> = path.split('/').collect();
    let Some(dash) = segments.iter().position(|s| *s == "-") else {
        return Ok(None);
    };
    let action = segments.get(dash + 1).copied().unwrap_or_default();
    // Branch pages carry `?ref_type=heads` when copied from the browser.
    if action == "tree" && parsed.query() == Some("ref_type=heads") {
        parsed.set_query(None);
    }

    let origin = remote::parse_origin(&parsed, "GitLab")?;
    if dash < 2 {
        return Err("expected /GROUP/PROJECT/-/... with a group and a project".into());
    }

    let mut project = Vec::with_capacity(dash);
    for raw_segment in &segments[..dash] {
        let segment = decode_percent(raw_segment)?;
        if !valid_repo_segment(&segment) {
            return Err("invalid group or project name in target URL".into());
        }

        project.push(segment);
    }
    let path = project.join("/");
    let project_url = format!("{}/{}", origin.base_url, encode_path(&path));
    let tail = segments.get(dash + 2..).unwrap_or_default().join("/");
    let (url, kind) = parse_action(&project_url, action, &tail)?;
    Ok(Some(GitlabTarget {
        host: origin.host,
        http_port: origin.http_port,
        connection: origin.connection,
        api_base: format!("{}/api/v4", origin.base_url),
        base_url: origin.base_url,
        clone_url: format!("{project_url}.git"),
        path,
        url,
        kind,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(raw: &str) -> GitlabTarget {
        parse_gitlab_target(raw)
            .expect("valid")
            .expect("gitlab target")
    }

    #[test]
    fn parses_merge_requests_trees_and_compares_with_nested_groups() {
        let mr = target("https://gitlab.com/acme/platform/shop/-/merge_requests/7/diffs");
        assert_eq!(mr.host, "gitlab.com");
        assert_eq!(mr.api_base, "https://gitlab.com/api/v4");
        assert_eq!(mr.clone_url, "https://gitlab.com/acme/platform/shop.git");
        assert_eq!(mr.path, "acme/platform/shop");
        assert_eq!(mr.group_and_project(), ("acme/platform", "shop"));
        assert_eq!(
            mr.url,
            "https://gitlab.com/acme/platform/shop/-/merge_requests/7"
        );
        assert_eq!(mr.kind, GitlabTargetKind::MergeRequest { iid: 7 });

        let self_managed =
            target("https://git.corp.example:8443/acme/platform/shop/-/merge_requests/3");
        assert_eq!(self_managed.host, "git.corp.example");
        assert_eq!(self_managed.path, "acme/platform/shop");
        assert_eq!(
            self_managed.clone_url,
            "https://git.corp.example:8443/acme/platform/shop.git"
        );
        assert_eq!(self_managed.http_port, Some(8443));
        assert_eq!(self_managed.connection, "git.corp.example_8443");
        assert_eq!(
            self_managed.api_base,
            "https://git.corp.example:8443/api/v4"
        );

        let tree = target("https://gitlab.com/acme/shop/-/tree/feat/nested?ref_type=heads");
        assert_eq!(
            tree.kind,
            GitlabTargetKind::Tree {
                branch: "feat/nested".into()
            }
        );
        assert_eq!(tree.url, "https://gitlab.com/acme/shop/-/tree/feat/nested");

        let compare = target("https://gitlab.com/acme/shop/-/compare/main...feat%2Fx");
        assert_eq!(
            compare.kind,
            GitlabTargetKind::Compare {
                base: "main".into(),
                head: "feat/x".into(),
                two_dot: false,
            }
        );
        let two_dot = target("https://gitlab.com/acme/shop/-/compare/v1.0..v2.0");
        assert_eq!(
            two_dot.kind,
            GitlabTargetKind::Compare {
                base: "v1.0".into(),
                head: "v2.0".into(),
                two_dot: true,
            }
        );
    }

    #[test]
    fn leaves_other_targets_alone_and_refuses_bad_gitlab_urls() {
        for other in [
            "feature/branch",
            "main...HEAD",
            "bondiano/sych#214",
            "https://github.com/bondiano/sych/pull/214",
            "https://github.com/bondiano/sych/tree/feat/-/x",
        ] {
            assert_eq!(parse_gitlab_target(other), Ok(None), "{other}");
        }

        for bad in [
            "http://gitlab.com/acme/shop/-/merge_requests/1",
            "https://tok@gitlab.com/acme/shop/-/merge_requests/1",
            "https://gitlab.com/acme/shop/-/merge_requests/1?x=1",
            "https://gitlab.com/acme/shop/-/compare/main...b?from_project_id=9",
            "https://gitlab.com/shop/-/merge_requests/1",
            "https://gitlab.com/acme/shop/-/merge_requests/0",
            "https://gitlab.com/acme/shop/-/merge_requests/1/notes",
            "https://gitlab.com/acme/shop/-/issues/1",
            "https://gitlab.com/acme/../shop/-/tree/main",
            "https://gitlab.com/acme/shop/-/compare/main",
        ] {
            assert!(parse_gitlab_target(bad).is_err(), "{bad}");
        }
    }
}
