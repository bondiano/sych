//! Data files a Sych-owned `sha256sum` list pins one by one, such as the Kubernetes JSON schemas
//! kubeconform validates against offline.

use std::fs;
use std::path::Path;

use sych_core::sha256;

use super::{Artifact, PinnedTool, ToolError};

/// `(tool, list)` of each [`super::ArchiveKind::FileList`] tool; a line is `<sha256>  <name>`.
const LISTS: &[(&str, &str)] = &[(
    "kubernetes-schemas",
    include_str!("kubernetes-schemas.sha256"),
)];

/// The list of `tool`, from the table above.
pub(super) fn list(tool: &str) -> Option<&'static str> {
    LISTS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, list)| *list)
}

pub(super) async fn install<F, Fut>(
    tool: &PinnedTool,
    artifact: &Artifact,
    dir: &Path,
    fetch: &mut F,
) -> Result<(), ToolError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ToolError>>,
{
    let list = list(&tool.name)
        .ok_or_else(|| ToolError::Unsupported(format!("{} has no file list", tool.name)))?;
    install_list(list, tool, artifact, dir, fetch).await
}

/// Checks `list` against the pin, then fetches and verifies every file it names into a staging
/// directory that is renamed into place once all are there.
pub(super) async fn install_list<F, Fut>(
    list: &str,
    tool: &PinnedTool,
    artifact: &Artifact,
    dir: &Path,
    fetch: &mut F,
) -> Result<(), ToolError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, ToolError>>,
{
    let actual = sha256(list.as_bytes());
    if actual.hex() != artifact.sha256 {
        return Err(ToolError::Checksum {
            url: format!("{}.sha256", tool.name),
            expected: artifact.sha256.clone(),
            actual: actual.hex().to_owned(),
        });
    }

    let parent = dir.parent().expect("install dir has a parent");
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    for line in list.lines() {
        let (expected, name) = line
            .split_once("  ")
            .filter(|(_, name)| !name.is_empty() && !name.starts_with('.'))
            .filter(|(_, name)| !name.contains(['/', '\\']))
            .ok_or_else(|| {
                ToolError::Unsupported(format!("{}.sha256: malformed line {line:?}", tool.name))
            })?;
        let url = format!("{}{name}", artifact.url);
        let bytes = fetch(url.clone()).await?;
        let actual = sha256(&bytes);
        if actual.hex() != expected {
            return Err(ToolError::Checksum {
                url,
                expected: expected.to_owned(),
                actual: actual.hex().to_owned(),
            });
        }

        fs::write(staging.path().join(name), bytes)?;
    }
    let marker = artifact.binary(tool);
    fs::write(staging.path().join(marker), list)?;
    match fs::rename(staging.path(), dir) {
        // A concurrent install of the same verified list won.
        Err(_) if dir.join(marker).is_file() => Ok(()),
        other => Ok(other?),
    }
}
