//! Reading the server config and the working-tree policy for authoring checks.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{env, fs};

use sych_adapters::git::MAX_POLICY_FILE_BYTES;
use sych_core::RepoPath;
use sych_core::config::{
    EffectiveConfig, POLICY_DIR, PolicyFiles, PolicyInput, ServerConfig, ServerInput,
};

use crate::errors::Failure;

/// The personal example `sych config init` writes.
pub const PERSONAL_EXAMPLE: &str = include_str!("../../../examples/personal/sych.yaml");

/// The price catalog of the personal example's metered models.
pub const PERSONAL_PRICES: &str = include_str!("../../../examples/personal/config/prices.json");

/// Where the user config is, whether or not it exists.
pub fn user_path() -> Option<PathBuf> {
    user_dir("XDG_CONFIG_HOME", "APPDATA", ".config").map(|dir| dir.join("sych.yaml"))
}

/// Resolve the local CLI config without looking in the reviewed repository.
pub fn local_path(explicit: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    if let Some(path) = explicit {
        return Ok(Some(path.to_owned()));
    }

    let Some(path) = user_path() else {
        return Ok(None);
    };
    match path.try_exists() {
        Ok(true) => Ok(Some(path)),
        Ok(false) => Ok(None),
        Err(err) => {
            Err(Failure::invalid(format!("cannot locate {}: {err}", path.display())).into())
        }
    }
}

/// The XDG override must be absolute. Otherwise use the platform's user directory.
pub(crate) fn user_dir(xdg: &str, windows: &str, unix: &str) -> Option<PathBuf> {
    let absolute_env = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute_env(xdg)
        .or_else(|| {
            if cfg!(windows) {
                absolute_env(windows)
            } else {
                let home = absolute_env("HOME")?;
                let subdir = if cfg!(target_os = "macos") {
                    "Library/Application Support"
                } else {
                    unix
                };
                Some(home.join(subdir))
            }
        })
        .map(|dir| dir.join("sych"))
}

/// Server config text, or `None` for engine defaults.
pub fn read_server(config: Option<&Path>) -> anyhow::Result<Option<String>> {
    config
        .map(|path| {
            fs::read_to_string(path)
                .map_err(|err| Failure::invalid(format!("cannot read {}: {err}", path.display())))
        })
        .transpose()
        .map_err(Into::into)
}

/// Parsed server config at `config`, or engine defaults.
pub fn server(config: Option<&Path>) -> anyhow::Result<ServerConfig> {
    match read_server(config)? {
        Some(text) => {
            let origin = config.map_or_else(String::new, |p| p.display().to_string());
            Ok(ServerConfig::parse(&origin, &text).map_err(|errors| Failure::config(&errors))?)
        }
        None => Ok(ServerConfig::engine_default()),
    }
}

/// Reads `<repo>/.sych` for authoring checks. Symlinks are reported, never followed.
pub(crate) fn read_policy_dir(repo: &Path) -> io::Result<PolicyFiles> {
    let mut files = PolicyFiles::default();
    let mut dirs = vec![repo.join(POLICY_DIR)];
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            other => other?,
        };
        for entry in entries {
            let full = entry?.path();
            let meta = fs::symlink_metadata(&full)?;
            let invalid = |why: &str| io::Error::new(ErrorKind::InvalidData, why.to_owned());
            let rel = full
                .strip_prefix(repo)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| invalid(&format!("{} is not a UTF-8 path", full.display())))?;
            let path: RepoPath = rel.parse().map_err(|e| invalid(&format!("{e}")))?;
            if meta.is_dir() {
                dirs.push(full);
            } else if meta.file_type().is_symlink() {
                files
                    .unreadable
                    .insert(path, "symlink is not followed".into());
            } else if !meta.is_file() || meta.len() > MAX_POLICY_FILE_BYTES {
                files.unreadable.insert(
                    path,
                    format!("not a regular file of at most {MAX_POLICY_FILE_BYTES} bytes"),
                );
            } else {
                files.files.insert(path, fs::read(&full)?);
            }
        }
    }

    Ok(files)
}

/// The effective server config at `config` as `sych config validate` prints it, secrets
/// redacted; what `GET /v1/admin/config` answers.
pub fn shown(config: &Path) -> anyhow::Result<serde_json::Value> {
    redacted(&effective(Some(config), None)?)
}

/// `effective` as `sych config validate` prints it: secrets redacted.
pub fn redacted(effective: &EffectiveConfig) -> anyhow::Result<serde_json::Value> {
    let json = serde_json::to_string(effective)?;
    let text = sych_core::redact(&json);
    Ok(serde_json::from_str(&text).unwrap_or_else(|_| serde_json::Value::String(text.into())))
}

/// Effective config of the server config and, when given, the working-tree `.sych/`.
pub fn effective(config: Option<&Path>, repo: Option<&Path>) -> anyhow::Result<EffectiveConfig> {
    let server = read_server(config)?;
    let files = repo
        .map(read_policy_dir)
        .transpose()
        .map_err(|err| Failure::invalid(format!("cannot read {POLICY_DIR}: {err}")))?
        .unwrap_or_default();
    let policy_origin = repo.map_or_else(String::new, |r| {
        format!("{} (working tree, not a trusted ref)", r.display())
    });
    build(config, server.as_deref(), &files, &policy_origin)
}

/// Effective config of server config `text` as if read from `path`, without a repository policy.
pub fn effective_text(path: &Path, text: &str) -> anyhow::Result<EffectiveConfig> {
    build(Some(path), Some(text), &PolicyFiles::default(), "")
}

/// Whether `path` is the user config that a bare `sych review` reads.
pub fn is_user_config(path: &Path) -> bool {
    let user = user_path().and_then(|p| fs::canonicalize(p).ok());
    user.is_some_and(|user| fs::canonicalize(path).is_ok_and(|p| p == user))
}

/// Effective config of the server config and the policy `files` read at `policy_origin`, as
/// `sych config validate --repo` builds it; the server reads a run's trusted ref this way.
pub fn with_policy(
    config: Option<&Path>,
    files: &PolicyFiles,
    policy_origin: &str,
) -> anyhow::Result<EffectiveConfig> {
    build(
        config,
        read_server(config)?.as_deref(),
        files,
        policy_origin,
    )
}

fn build(
    config: Option<&Path>,
    server: Option<&str>,
    files: &PolicyFiles,
    policy_origin: &str,
) -> anyhow::Result<EffectiveConfig> {
    let origin = config.map_or_else(|| "<engine defaults>".into(), |p| p.display().to_string());
    EffectiveConfig::build(
        &ServerInput {
            origin: &origin,
            text: server,
        },
        &PolicyInput {
            origin: policy_origin,
            files,
        },
    )
    .map_err(|errors| Failure::config(&errors).into())
}
