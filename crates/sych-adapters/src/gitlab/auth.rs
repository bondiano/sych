//! Host-scoped GitLab credential resolution: `GITLAB_TOKEN` for the host it belongs to, then
//! `glab config get token --host`, else anonymous.

use std::env;
use std::process::Command;

use crate::github::Secret;
use crate::remote::{canonical_host, cli_token};

/// `GITLAB_TOKEN` belongs to the host `GITLAB_HOST` (or `GL_HOST`) names, as for `glab`, then to
/// the instance a GitLab CI job runs on (`CI_SERVER_HOST`), else to gitlab.com; any other host
/// gets no ambient token.
fn env_token_with(host: &str, lookup: impl Fn(&str) -> Option<String>) -> Option<Secret> {
    let host = canonical_host(host)?;
    let token_host = ["GITLAB_HOST", "GL_HOST", "CI_SERVER_HOST"]
        .into_iter()
        .find_map(|var| lookup(var).filter(|v| !v.trim().is_empty()))
        .map_or_else(|| Some("gitlab.com".to_owned()), |v| canonical_host(&v))?;
    if token_host != host {
        return None;
    }

    let value = lookup("GITLAB_TOKEN")?;
    let token = value.trim();
    (!token.is_empty() && !token.chars().any(char::is_control))
        .then(|| Secret::new(token.to_owned()))
}

fn glab_token(host: &str) -> Option<Secret> {
    let mut cmd = Command::new("glab");
    cmd.args(["config", "get", "token", "--host", host])
        .env_remove("GITLAB_TOKEN")
        .env_remove("GITLAB_ACCESS_TOKEN")
        .env_remove("OAUTH_TOKEN")
        // glab authenticates with a CI job token too, which cannot read merge requests.
        .env_remove("CI_JOB_TOKEN")
        .env_remove("GITLAB_HOST")
        .env_remove("GL_HOST")
        .env("NO_PROMPT", "1")
        .env("NO_COLOR", "1");
    cli_token(cmd)
}

/// Resolves a host-scoped GitLab credential: `GITLAB_TOKEN` (for gitlab.com, or the host
/// `GITLAB_HOST`, `GL_HOST` or `CI_SERVER_HOST` names), the token `glab` keeps for `host`, or `None` for anonymous access to
/// public projects. `CI_JOB_TOKEN` is not used: a job token cannot read merge requests through
/// the API.
pub fn resolve_gitlab_token(host: &str) -> Option<Secret> {
    if let Some(token) = env_token_with(host, |var| env::var(var).ok()) {
        tracing::debug!(host, source = "GITLAB_TOKEN", "resolved GitLab credential");
        return Some(token);
    }

    if let Some(token) = glab_token(host) {
        tracing::debug!(host, source = "glab", "resolved GitLab credential");
        return Some(token);
    }

    tracing::debug!(
        host,
        source = "anonymous",
        "no GitLab credential configured"
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key: &str| map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn gitlab_token_goes_only_to_the_host_it_belongs_to() {
        let ambient = env_map(&[("GITLAB_TOKEN", "glpat-ambient")]);
        let token = env_token_with("GitLab.com", &ambient).expect("gitlab.com");
        assert_eq!(token.expose(), "glpat-ambient");
        for host in [
            "attacker.example",
            "git.corp.example",
            "127.0.0.1",
            "localhost",
        ] {
            assert!(env_token_with(host, &ambient).is_none(), "{host}");
        }

        // A self-managed GITLAB_HOST takes the token away from gitlab.com.
        let self_managed = env_map(&[
            ("GITLAB_HOST", "https://git.corp.example"),
            ("GITLAB_TOKEN", "glpat-corp"),
        ]);
        let token = env_token_with("git.corp.example", &self_managed).expect("corp");
        assert_eq!(token.expose(), "glpat-corp");
        assert!(env_token_with("gitlab.com", &self_managed).is_none());

        let ci = env_map(&[
            ("CI_SERVER_HOST", "git.corp.example"),
            ("GITLAB_TOKEN", "glpat-ci"),
        ]);
        assert!(env_token_with("git.corp.example", &ci).is_some());
        assert!(env_token_with("gitlab.com", &ci).is_none());

        let gl_host = env_map(&[("GL_HOST", "127.0.0.1"), ("GITLAB_TOKEN", "glpat-local")]);
        assert!(env_token_with("127.0.0.1", &gl_host).is_some());
        assert!(env_token_with("gitlab.com", env_map(&[("GITLAB_TOKEN", " ")])).is_none());
        // An empty GITLAB_HOST is unset, as for glab.
        let empty_host = env_map(&[("GITLAB_HOST", ""), ("GITLAB_TOKEN", "glpat-ambient")]);
        assert!(env_token_with("gitlab.com", empty_host).is_some());
    }
}
