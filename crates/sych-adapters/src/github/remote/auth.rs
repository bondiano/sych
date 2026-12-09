//! Host-scoped GitHub credential resolution (`GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`,
//! `GITHUB_ENTERPRISE_TOKEN`, and `gh auth token --hostname`).

use std::env;
use std::process::Command;

use super::super::Secret;
use crate::remote::{canonical_host, cli_token};

fn is_default_github_host(norm_host: &str) -> bool {
    norm_host == "github.com"
        || (norm_host.ends_with(".ghe.com")
            && norm_host.len() > ".ghe.com".len()
            && !norm_host.starts_with("api."))
}

fn resolve_env_token_with(
    host: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<(&'static str, Secret)> {
    let norm_host = canonical_host(host)?;
    let gh_host = lookup("GH_HOST").and_then(|v| canonical_host(&v));
    let gh_host_matches = gh_host.as_deref() == Some(norm_host.as_str());
    let default_host = is_default_github_host(&norm_host);

    let candidates: &[&'static str] = match (default_host, gh_host_matches) {
        (true, false) => &["GH_TOKEN", "GITHUB_TOKEN"],
        (true, true) => &[
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ],
        (false, true) => &[
            "GH_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GITHUB_TOKEN",
        ],
        (false, false) => &[],
    };

    for &var in candidates {
        if let Some(val) = lookup(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                return Some((var, Secret::new(trimmed.to_owned())));
            }
        }
    }
    None
}

fn gh_cli_token(host: &str) -> Option<Secret> {
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "--hostname", host])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env_remove("GH_HOST")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1");
    cli_token(cmd)
}

/// Resolves a host-scoped GitHub credential: `GH_TOKEN` / `GITHUB_TOKEN` (for `github.com`,
/// `*.ghe.com`, or matching `GH_HOST`), `GH_ENTERPRISE_TOKEN` / `GITHUB_ENTERPRISE_TOKEN` (only
/// when `GH_HOST` matches `host`), `gh auth token --hostname <host>`, or `None` for anonymous
/// public access.
pub fn resolve_github_token(host: &str) -> Option<Secret> {
    if let Some((source, token)) = resolve_env_token_with(host, |var| env::var(var).ok()) {
        tracing::debug!(host, source, "resolved GitHub credential");
        return Some(token);
    }

    if let Some(token) = gh_cli_token(host) {
        tracing::debug!(host, source = "gh", "resolved GitHub credential");
        return Some(token);
    }

    tracing::debug!(
        host,
        source = "anonymous",
        "no GitHub credential configured"
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_tokens_are_scoped_by_host_and_never_leak_cross_origin() {
        let env_map = |pairs: &[(&str, &str)]| {
            let map: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |key: &str| map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };

        let ambient = env_map(&[
            ("GH_TOKEN", "ghp_ambient_github_com"),
            ("GITHUB_TOKEN", "ghp_fallback"),
            ("GH_ENTERPRISE_TOKEN", "ghe_unscoped"),
            ("GITHUB_ENTERPRISE_TOKEN", "ghe_unscoped_2"),
        ]);
        // Only HTTPS GitHub.com and GHE Cloud data-residency hosts receive ambient GH_TOKEN.
        for host in ["github.com", "GitHub.COM", "acme.ghe.com"] {
            let (src, tok) = resolve_env_token_with(host, &ambient).expect(host);
            assert_eq!((src, tok.expose()), ("GH_TOKEN", "ghp_ambient_github_com"));
        }

        // Arbitrary, unconfigured GHE, github.localhost, and loopback hosts receive NO ambient token.
        for host in [
            "attacker.example",
            "ghe.corp.example",
            "ghe.com",
            "api.acme.ghe.com",
            "github.localhost",
            "127.0.0.1",
            "[::1]",
            "localhost",
        ] {
            assert!(
                resolve_env_token_with(host, &ambient).is_none(),
                "host {host} must not receive ambient tokens"
            );
        }

        // Setting GH_HOST explicitly opts in that exact host (including github.localhost or GHE).
        let ghe_scoped = env_map(&[
            ("GH_HOST", "ghe.corp.example"),
            ("GITHUB_TOKEN", "ghp_actions_github_com"),
            ("GH_ENTERPRISE_TOKEN", "ghe_corp_secret"),
        ]);
        let (src, tok) = resolve_env_token_with("GHE.Corp.Example", &ghe_scoped).expect("ghe");
        assert_eq!(
            (src, tok.expose()),
            ("GH_ENTERPRISE_TOKEN", "ghe_corp_secret")
        );
        let (gh_src, gh_tok) = resolve_env_token_with("github.com", &ghe_scoped).expect("gh.com");
        assert_eq!(
            (gh_src, gh_tok.expose()),
            ("GITHUB_TOKEN", "ghp_actions_github_com")
        );
        assert!(resolve_env_token_with("other-ghe.corp.example", &ghe_scoped).is_none());

        let localhost_scoped = env_map(&[
            ("GH_HOST", "github.localhost"),
            ("GH_TOKEN", "ghp_local_dev"),
        ]);
        let (loc_src, loc_tok) =
            resolve_env_token_with("github.localhost", &localhost_scoped).expect("gh.localhost");
        assert_eq!((loc_src, loc_tok.expose()), ("GH_TOKEN", "ghp_local_dev"));
    }
}
