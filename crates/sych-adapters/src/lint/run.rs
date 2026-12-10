//! Running a linter in an empty environment with a time bound, and the formats that are not
//! SARIF.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use serde::Deserialize;
use sych_core::CiDiagnostic;

use crate::sandbox::offline;

pub(super) const TIMEOUT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(20);
/// Directories walked looking for oxlint configs; deeper ones are not found.
const MAX_DEPTH: usize = 8;

/// How often a memory bound is checked: reading `/proc` costs more than polling the child.
const MEMORY_POLL: Duration = Duration::from_millis(100);

/// `program args` in `cwd` with only an empty `HOME` (under `scratch`), an empty `PATH` and
/// what `env` sets: no user config, credentials or helper tools reach it. Killed after `timeout`.
pub(crate) fn run(
    program: &Path,
    args: &[String],
    cwd: &Path,
    scratch: &Path,
    env: &[(String, OsString)],
    timeout: Duration,
) -> io::Result<Output> {
    run_within(program, args, cwd, scratch, env, timeout, None)
}

/// [`run`], also killed once it and every process it starts hold more than `memory` bytes
/// resident together (`ErrorKind::OutOfMemory`). The bound is read from `/proc`; where there is
/// none ([`memory_bounded`] is false), only the time bound holds.
pub(crate) fn run_within(
    program: &Path,
    args: &[String],
    cwd: &Path,
    scratch: &Path,
    env: &[(String, OsString)],
    timeout: Duration,
    memory: Option<u64>,
) -> io::Result<Output> {
    let home = scratch.join("home");
    fs::create_dir_all(&home)?;
    let mut child = offline(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }

            bytes
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let mut measured = started;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }

        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }

        if let Some(most) = memory
            && measured.elapsed() >= MEMORY_POLL
        {
            measured = Instant::now();
            if resident(child.id()).is_some_and(|held| held > most) {
                // Under bwrap `--die-with-parent` takes the sandboxed tree with it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::OutOfMemory,
                    format!("held more than {} MiB resident", most >> 20),
                ));
            }
        }

        thread::sleep(POLL);
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Whether a memory bound can be kept here: Linux's `/proc` says what a process holds.
pub(crate) fn memory_bounded() -> bool {
    Path::new("/proc/self/status").is_file()
}

/// The resident bytes of `root` and every process below it, from each process's
/// `/proc/<pid>/status`; `None` without `/proc`.
fn resident(root: u32) -> Option<u64> {
    let mut parent = HashMap::new();
    let mut held = HashMap::new();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // A process may end while it is read.
        let Ok(status) = fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        for line in status.lines() {
            let value = |key: &str| {
                line.strip_prefix(key)
                    .and_then(|v| v.split_whitespace().next())
                    .and_then(|v| v.parse::<u64>().ok())
            };
            if let Some(ppid) = value("PPid:").and_then(|p| u32::try_from(p).ok()) {
                parent.insert(pid, ppid);
            } else if let Some(kib) = value("VmRSS:") {
                held.insert(pid, kib << 10);
            }
        }
    }
    let mut total = 0;
    let mut below = vec![root];
    while let Some(pid) = below.pop() {
        total += held.get(&pid).copied().unwrap_or(0);
        below.extend(
            parent
                .iter()
                .filter(|&(_, &p)| p == pid)
                .map(|(&child, _)| child),
        );
    }
    Some(total)
}

/// Whether an oxlint config in the tree loads JS plugins or is itself JS/TS: either would
/// execute repository code, so the project's config is not used.
pub(super) fn oxlint_runs_code(root: &Path) -> bool {
    fn walk(dir: &Path, depth: usize) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                return depth < MAX_DEPTH
                    && !matches!(name.as_str(), "node_modules" | ".git")
                    && walk(&path, depth + 1);
            }

            name.starts_with("oxlint.config.")
                || (name.starts_with(".oxlintrc")
                    && fs::read_to_string(&path).is_ok_and(|t| t.contains("jsPlugins")))
        })
    }
    walk(root, 0)
}

#[derive(Deserialize)]
struct SquawkFinding {
    file: String,
    /// 0-based line number in squawk's JSON output.
    line: u32,
    level: String,
    message: String,
    note: Option<String>,
    help: Option<String>,
    rule_name: String,
}

/// `squawk --reporter json --no-error-on-unmatched-pattern` output
/// (`[{"file", "line", "level", "message", "help", "rule_name"}]`).
/// `squawk` exits 0 when clean (`[]`, or empty stdout when all files matched `excluded_paths`) and
/// 1 when findings exist (`[...]`); a configuration or CLI failure exits 1 with empty stdout, so
/// empty stdout on non-zero exit, non-JSON stdout, and exit codes outside `0 | 1` fail rather than
/// passing silently.
pub(super) fn squawk(
    text: &str,
    exit_code: Option<i32>,
) -> Result<(Vec<CiDiagnostic>, Vec<String>), String> {
    if !matches!(exit_code, Some(0 | 1)) {
        return Err(format!("exit status {exit_code:?}"));
    }

    let trimmed = text.trim();
    if trimmed.is_empty() && exit_code == Some(0) {
        return Ok((Vec::new(), Vec::new()));
    }

    let findings: Vec<SquawkFinding> = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
    let mut outside = 0usize;
    let mut diagnostics = Vec::with_capacity(findings.len());
    for f in findings {
        let path = f.file.strip_prefix("file://").unwrap_or(&f.file);
        let path = path.strip_prefix("./").unwrap_or(path);
        if path.is_empty() || path.starts_with('/') || path.contains("..") {
            outside += 1;
            continue;
        }

        let level = if f.level.eq_ignore_ascii_case("error") {
            "error"
        } else if f.level.eq_ignore_ascii_case("warning") {
            "warning"
        } else {
            "note"
        };
        let mut message = f.message;
        if let Some(note) = f.note.as_deref().filter(|s| !s.is_empty()) {
            message = format!("{message}; note: {note}");
        }

        if let Some(help) = f.help.as_deref().filter(|s| !s.is_empty()) {
            message = format!("{message}; help: {help}");
        }

        diagnostics.push(CiDiagnostic {
            code_ref: None,
            path: path.to_owned(),
            line: f.line.saturating_add(1),
            level: level.into(),
            code: (!f.rule_name.is_empty()).then_some(f.rule_name),
            message: message.chars().take(300).collect(),
        });
    }
    let mut limitations = Vec::new();
    if outside > 0 {
        limitations.push(format!(
            "{outside} diagnostics outside the repository were dropped"
        ));
    }

    Ok((diagnostics, limitations))
}

#[derive(Deserialize)]
struct ShellcheckReport {
    comments: Vec<ShellcheckComment>,
}

#[derive(Deserialize)]
struct ShellcheckComment {
    file: String,
    line: u32,
    level: String,
    code: u32,
    message: String,
}

/// `shellcheck --format=json1` output (`{"comments": [{"file", "line", "level", "code",
/// "message"}]}`). It exits 0 when clean, 1 with findings and 2 when some file could not be read;
/// anything else is a failure. A file outside the repository (a `source` the project's
/// `.shellcheckrc` follows) is dropped.
pub(super) fn shellcheck(
    text: &str,
    exit_code: Option<i32>,
) -> Result<(Vec<CiDiagnostic>, Vec<String>), String> {
    if !matches!(exit_code, Some(0..=2)) {
        return Err(format!("exit status {exit_code:?}"));
    }

    let report: ShellcheckReport = serde_json::from_str(text.trim()).map_err(|e| e.to_string())?;
    let mut limitations = Vec::new();
    if exit_code == Some(2) {
        limitations.push("shellcheck could not read some files".to_owned());
    }

    let mut outside = 0usize;
    let mut diagnostics = Vec::with_capacity(report.comments.len());
    for c in report.comments {
        if c.file.starts_with('/') || c.file.contains("..") {
            outside += 1;
            continue;
        }

        diagnostics.push(CiDiagnostic {
            code_ref: None,
            path: c.file,
            line: c.line.max(1),
            level: match c.level.as_str() {
                "error" => "error",
                "warning" => "warning",
                _ => "note",
            }
            .into(),
            code: Some(format!("SC{}", c.code)),
            message: c.message.chars().take(300).collect(),
        });
    }
    if outside > 0 {
        limitations.push(format!(
            "{outside} diagnostics outside the repository were dropped"
        ));
    }

    Ok((diagnostics, limitations))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{env, io};

    use super::*;

    fn host(program: &str) -> PathBuf {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(program))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("{program} on the host PATH"))
    }

    #[test]
    fn shellcheck_json_becomes_diagnostics_and_drops_files_outside_the_repository() {
        let text = r#"{"comments":[{"file":"scripts/deploy","line":3,"endLine":3,"column":8,"endColumn":13,"level":"warning","code":2115,"message":"Use \"${var:?}\" to ensure this never expands to / .","fix":null},{"file":"/etc/profile","line":1,"endLine":1,"column":1,"endColumn":2,"level":"info","code":2154,"message":"x is referenced but not assigned.","fix":null}]}"#;
        let (found, limitations) = shellcheck(text, Some(1)).expect("parses");
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].path.as_str(), found[0].line),
            ("scripts/deploy", 3)
        );
        assert_eq!(found[0].code.as_deref(), Some("SC2115"));
        assert_eq!(found[0].level, "warning");
        assert_eq!(
            limitations,
            ["1 diagnostics outside the repository were dropped"]
        );
        assert_eq!(
            shellcheck(r#"{"comments":[]}"#, Some(0)).expect("clean").0,
            [] as [CiDiagnostic; 0]
        );
        assert!(shellcheck("", Some(3)).is_err());
        assert!(shellcheck("not json", Some(1)).is_err());
    }

    #[test]
    fn a_run_past_its_memory_bound_is_killed_and_one_within_it_finishes() {
        if !memory_bounded() {
            return;
        }

        let scratch = tempfile::tempdir().expect("scratch");
        let bounded = |program: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            run_within(
                &host(program),
                &args,
                scratch.path(),
                scratch.path(),
                &[],
                Duration::from_secs(5),
                Some(64 << 20),
            )
        };
        // dd holds its 128 MiB block for as long as it copies: past the bound, and never more,
        // should the bound fail.
        let grown = bounded(
            "dd",
            &["if=/dev/zero", "of=/dev/null", "bs=128M", "count=100000"],
        )
        .expect_err("killed");
        assert_eq!(grown.kind(), io::ErrorKind::OutOfMemory, "{grown}");
        assert!(grown.to_string().contains("64 MiB"), "{grown}");
        let small = bounded("true", &[]).expect("finishes");
        assert!(small.status.success());
    }
}
