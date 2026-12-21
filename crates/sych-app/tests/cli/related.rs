//! Exercise the review pipeline with a recorded project index and no language server.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use sych_adapters::tools::{host_target, sole_pinned};
use sych_app::render::Report;
use sych_core::broker::{Priority, Purpose};
use sych_core::{BackendStatus, SourceSide};
use tempfile::{TempDir, tempdir};

use super::{git, store};

fn stub(tools: &Path, name: &str, body: &str) {
    let pin = sole_pinned(name).expect("pin");
    let target = host_target();
    let bin = tools
        .join(name)
        .join(&pin.version)
        .join(&target)
        .join(pin.targets[&target].binary(pin));
    fs::create_dir_all(bin.parent().expect("tool dir")).expect("mkdir");
    fs::write(&bin, format!("#!/bin/sh\n{body}\n")).expect("stub");
    fs::set_permissions(bin, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn changed_queue(fixture: &Path) -> TempDir {
    let repo = tempdir().expect("repo");
    let dir = repo.path();
    git(dir, &["init", "-q", "-b", "main"]);
    for source in [
        "go.mod",
        "queue/queue.go",
        "app/app.go",
        "inventory/inventory.go",
    ] {
        let path = dir.join(source);
        fs::create_dir_all(path.parent().expect("source dir")).expect("mkdir");
        fs::copy(fixture.join(source), path).expect("fixture");
    }

    // Only the literal differs, so the recorded positions hold on both sides.
    let queue = dir.join("queue/queue.go");
    let head = fs::read_to_string(&queue).expect("queue");
    fs::write(&queue, head.replace("Limit: 3", "Limit: 1")).expect("base");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "base"]);
    fs::write(&queue, head).expect("head");
    git(dir, &["commit", "-qam", "raise the limit"]);

    // Only the pinned tree still has the unchanged caller.
    fs::remove_file(dir.join("app/app.go")).expect("remove working copy");
    repo
}

#[test]
fn discovery_shows_an_unchanged_caller_when_only_the_project_index_is_available() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/architecture/go/clean");
    let repo = changed_queue(&fixture);
    let data = store();
    let tools = data.path().join("tools");
    stub(&tools, "go", "exit 1");
    stub(&tools, "gopls", "exit 1");
    let index = fixture
        .join("index.scip")
        .display()
        .to_string()
        .replace('\'', "'\\''");
    stub(
        &tools,
        "scip-go",
        &format!("exec /bin/cp '{index}' \"${{1#--output=}}\""),
    );

    let out = Command::new(env!("CARGO_BIN_EXE_sych"))
        .current_dir(data.path())
        .env("XDG_CONFIG_HOME", data.path().join("user-config"))
        .env("XDG_DATA_HOME", data.path().join("user-data"))
        .env("SYCH_TOOLS_DIR", tools)
        .args(["review", "--repo"])
        .arg(repo.path())
        .args(["--base", "HEAD~1", "--models", "fake"])
        .args(["--semantic", "on", "--depth", "standard"])
        .output()
        .expect("review");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Report = serde_json::from_slice(&out.stdout).expect("report");
    assert_eq!(report.diff_manifest.expect("diff").files.len(), 1);
    assert_eq!(report.architecture_facts[0].status, BackendStatus::Ready);
    assert!(
        report
            .semantic_facts
            .iter()
            .all(|facts| facts.symbols.is_empty())
    );
    let packet = report
        .context_packets
        .iter()
        .find(|p| p.request.purpose == Purpose::Discovery && p.request.question == "queue/queue.go")
        .expect("queue discovery");
    assert!(
        packet.fragments.iter().any(|f| {
            let r = &f.code_ref;
            f.priority == Priority::Supporting
                && r.side == SourceSide::Head
                && r.path.as_str() == "app/app.go"
                && (r.start_line..=r.end_line).contains(&9) // queue.New()
        }),
        "{packet:?}"
    );
}
