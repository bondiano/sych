//! Manifest pins, archive installs and checksum refusal.

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;
use lzma_rust2::{XzOptions, XzWriter};
use tokio::process::Command;

use super::*;
use crate::ci::archive::tests::zip;

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).expect("gzip");
    encoder.finish().expect("gzip")
}

fn tool(archive: ArchiveKind, binary: &str) -> PinnedTool {
    PinnedTool {
        name: "t".into(),
        version: "1".into(),
        archive,
        binary: binary.into(),
        module: None,
        package: None,
        targets: BTreeMap::new(),
    }
}

fn artifact(bytes: &[u8]) -> Artifact {
    Artifact {
        url: "https://example.invalid/t".into(),
        sha256: sha256(bytes).hex().to_owned(),
        binary: None,
    }
}

#[test]
fn manifest_pins_every_tool_for_supported_hosts() {
    for tool in manifest() {
        for target in [
            "aarch64-linux",
            "x86_64-linux",
            "aarch64-macos",
            "x86_64-macos",
        ] {
            // agnix publishes no Intel macOS build: that host reports it unsupported.
            if (tool.name.as_str(), target) == ("agnix", "x86_64-macos") {
                assert!(!tool.targets.contains_key(target));
                continue;
            }

            let artifact = &tool.targets[target];
            assert!(artifact.url.starts_with("https://"), "{}", tool.name);
            assert_eq!(artifact.sha256.len(), 64, "{}", tool.name);
        }
    }
    assert!(sole_pinned("rust-analyzer").is_ok());
    assert!(sole_pinned("ty").is_ok());
    assert!(sole_pinned("go").is_ok());
    for linter in [
        "ruff",
        "oxlint",
        "sqruff",
        "squawk",
        "vacuum",
        "oasdiff",
        "mago",
        "jarl",
        "clj-kondo",
        "jactionlint",
        "zizmor",
        "hadolint",
        "shellcheck",
        "kubeconform",
        "kubernetes-schemas",
        "agnix",
        "ast-grep",
        "easement",
        "node",
        "scip-go",
        "scip-python",
        "scip-typescript",
    ] {
        assert!(sole_pinned(linter).is_ok(), "{linter}");
    }
    assert!(sole_pinned("gopls").is_ok_and(|t| t.module.is_some()));
    assert!(pinned("typescript", "7.0.2").is_ok());
    assert!(matches!(
        pinned("typescript", "5.9.3"),
        Err(ToolError::Unsupported(_))
    ));
}

#[test]
fn binary_install_writes_executable_binary() {
    let root = tempfile::tempdir().expect("tempdir");
    let bytes = b"#!/bin/sh\necho ok\n";
    let dir = root.path().join("t/1/host");
    install(
        bytes,
        &tool(ArchiveKind::Binary, "t"),
        &artifact(bytes),
        &dir,
    )
    .expect("install");
    assert_eq!(fs::read(dir.join("t")).expect("binary"), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join("t"))
            .expect("metadata")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "installed binary must be executable");
    }
}

#[test]
fn gzip_install_writes_executable_binary() {
    let root = tempfile::tempdir().expect("tempdir");
    let bytes = gzip(b"#!/bin/sh\n");
    let dir = root.path().join("t/1/host");
    install(
        &bytes,
        &tool(ArchiveKind::Gzip, "t"),
        &artifact(&bytes),
        &dir,
    )
    .expect("install");
    assert_eq!(fs::read(dir.join("t")).expect("binary"), b"#!/bin/sh\n");
}

#[test]
fn zip_install_reads_only_the_binary_entry() {
    let root = tempfile::tempdir().expect("tempdir");
    let bytes = zip(&[
        ("README.md", b"docs", true, 0o100_644),
        ("t", b"#!/bin/sh\n", true, 0o100_755),
    ]);
    let dir = root.path().join("t/1/host");
    install(
        &bytes,
        &tool(ArchiveKind::Zip, "t"),
        &artifact(&bytes),
        &dir,
    )
    .expect("install");
    assert_eq!(fs::read(dir.join("t")).expect("binary"), b"#!/bin/sh\n");
    assert!(
        !dir.join("README.md").exists(),
        "only the binary is written"
    );

    let escaping = zip(&[("../t", b"x", false, 0o100_755)]);
    let other = root.path().join("t/2/host");
    assert!(
        install(
            &escaping,
            &tool(ArchiveKind::Zip, "t"),
            &artifact(&escaping),
            &other
        )
        .is_err()
    );
}

#[test]
fn tarball_install_keeps_member_layout() {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "package/lib/tsc", &b"ok"[..])
        .expect("append");
    let bytes = gzip(&tar.into_inner().expect("tar"));
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("t/1/host");
    let tool = tool(ArchiveKind::TarGzip, "package/lib/tsc");
    install(&bytes, &tool, &artifact(&bytes), &dir).expect("install");
    assert!(dir.join("package/lib/tsc").is_file());
}

/// Downloads the pinned Go and builds gopls: `cargo test -p sych-adapters -- --ignored`.
#[tokio::test]
#[ignore = "needs network"]
async fn pinned_gopls_is_built_with_the_pinned_go() {
    let root = tempfile::tempdir().expect("cache");
    let cache = ToolCache::new(root.path().to_owned());
    let gopls = sole_pinned("gopls").expect("pinned");
    let binary = cache.ensure(gopls, &host_target()).await.expect("gopls");
    let out = Command::new(&binary)
        .arg("version")
        .output()
        .await
        .expect("runs");
    assert!(String::from_utf8_lossy(&out.stdout).contains("v0.24.0"));
}

#[test]
fn checksum_mismatch_installs_nothing() {
    let root = tempfile::tempdir().expect("tempdir");
    let bytes = gzip(b"tampered");
    let dir = root.path().join("t/1/host");
    let err = install(
        &bytes,
        &tool(ArchiveKind::Gzip, "t"),
        &artifact(b"original"),
        &dir,
    )
    .expect_err("mismatch");
    assert!(matches!(err, ToolError::Checksum { .. }));
    assert!(!dir.exists());
}

#[test]
fn xz_tarball_install_keeps_member_layout() {
    let root = tempfile::tempdir().expect("tempdir");
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(10);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "pkg/bin/t", &b"#!/bin/sh\n"[..])
        .expect("tar");
    let mut xz = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).expect("xz");
    xz.write_all(&tar.into_inner().expect("tar")).expect("xz");
    let bytes = xz.finish().expect("xz");
    let dir = root.path().join("t/1/host");
    install(
        &bytes,
        &tool(ArchiveKind::TarXz, "pkg/bin/t"),
        &artifact(&bytes),
        &dir,
    )
    .expect("install");
    assert_eq!(
        fs::read(dir.join("pkg/bin/t")).expect("binary"),
        b"#!/bin/sh\n"
    );
}

#[test]
fn a_pnpm_lock_tool_is_pinned_by_its_lockfile() {
    let tool = sole_pinned("scip-typescript").expect("pinned");
    assert_eq!(tool.archive, ArchiveKind::PnpmLock);
    let (manifest, lock) = npm::lock(&tool.name).expect("lockfile");
    assert!(manifest.contains(&format!(
        "\"@sourcegraph/scip-typescript\": \"{}\"",
        tool.version
    )));
    for artifact in tool.targets.values() {
        assert_eq!(artifact.sha256, sha256(lock.as_bytes()).hex());
    }
}

#[test]
fn a_file_list_tool_is_pinned_by_its_list() {
    let tool = sole_pinned("kubernetes-schemas").expect("pinned");
    assert_eq!(tool.archive, ArchiveKind::FileList);
    let list = files::list(&tool.name).expect("list");
    assert!(list.contains("  deployment-apps-v1.json\n"));
    for artifact in tool.targets.values() {
        assert_eq!(artifact.sha256, sha256(list.as_bytes()).hex());
    }
}

#[tokio::test]
async fn a_file_list_installs_each_verified_file_and_refuses_a_tampered_one() {
    let list = format!(
        "{}  a.json\n{}  b.json\n",
        sha256(b"A").hex(),
        sha256(b"B").hex()
    );
    let pinned = tool(ArchiveKind::FileList, "SUMS");
    let artifact = Artifact {
        url: "https://example.invalid/base/".into(),
        sha256: sha256(list.as_bytes()).hex().to_owned(),
        binary: None,
    };
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("t/1/host");
    let mut fetch = |url: String| async move {
        assert!(url.starts_with("https://example.invalid/base/"), "{url}");
        Ok(if url.ends_with("/a.json") { b"A" } else { b"B" }.to_vec())
    };
    files::install_list(&list, &pinned, &artifact, &dir, &mut fetch)
        .await
        .expect("install");
    assert_eq!(fs::read(dir.join("b.json")).expect("b"), b"B");
    assert_eq!(fs::read_to_string(dir.join("SUMS")).expect("list"), list);

    let other = root.path().join("t/2/host");
    let mut tampered = |_: String| async { Ok(b"X".to_vec()) };
    let err = files::install_list(&list, &pinned, &artifact, &other, &mut tampered)
        .await
        .expect_err("tampered");
    assert!(matches!(err, ToolError::Checksum { .. }), "{err}");
    assert!(!other.exists());
}

#[tokio::test]
async fn a_target_without_a_build_is_unsupported() {
    let root = tempfile::tempdir().expect("cache");
    let agnix = sole_pinned("agnix").expect("pinned");
    let err = ToolCache::new(root.path().to_owned())
        .ensure(agnix, "x86_64-macos")
        .await
        .expect_err("no build");
    assert!(matches!(err, ToolError::Unsupported(_)), "{err}");
}

/// Installs the easement indexers that are built or installed rather than unpacked:
/// `cargo test -p sych-adapters -- --ignored`.
#[tokio::test]
#[ignore = "needs network"]
async fn pinned_indexers_install_and_report_their_versions() {
    let root = tempfile::tempdir().expect("cache");
    let cache = ToolCache::new(root.path().to_owned());
    let ensure = |name: &'static str| {
        let cache = &cache;
        async move {
            let tool = sole_pinned(name).expect("pinned");
            cache.ensure(tool, &host_target()).await.expect(name)
        }
    };
    let node = ensure("node").await;
    for (indexer, version) in [("scip-typescript", "0.6.1"), ("scip-python", "0.6.8")] {
        let script = ensure(indexer).await;
        let out = Command::new(&node)
            .arg(&script)
            .arg("--version")
            .output()
            .await
            .expect("runs");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), version);
    }
    let go = ensure("scip-go").await;
    let out = Command::new(&go)
        .arg("--version")
        .output()
        .await
        .expect("runs");
    assert!(String::from_utf8_lossy(&out.stdout).contains("0.2.9"));
}

#[tokio::test]
async fn concurrent_ensure_serializes_install_and_retries_transient_truncation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = tempfile::tempdir().expect("cache");
    let cache = Arc::new(ToolCache::new(root.path().to_owned()));
    let bytes: Arc<[u8]> = Arc::from(&b"#!/bin/sh\necho ok\n"[..]);
    let mut pinned = tool(ArchiveKind::Binary, "t");
    pinned.targets.insert("host".into(), artifact(&bytes));
    let pinned = Arc::new(pinned);
    let attempts = Arc::new(AtomicUsize::new(0));

    let run = || {
        let cache = Arc::clone(&cache);
        let pinned = Arc::clone(&pinned);
        let bytes = Arc::clone(&bytes);
        let attempts = Arc::clone(&attempts);
        tokio::spawn(async move {
            cache
                .ensure_with(&pinned, "host", move |_url| {
                    let bytes = Arc::clone(&bytes);
                    let n = attempts.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n == 0 {
                            Ok(b"truncated".to_vec())
                        } else {
                            Ok(bytes.to_vec())
                        }
                    }
                })
                .await
        })
    };

    let (first, second) = tokio::join!(run(), run());
    let path_a = first.expect("join").expect("first ensure");
    let path_b = second.expect("join").expect("second ensure");
    assert_eq!(path_a, path_b);
    assert_eq!(fs::read(&path_a).expect("binary"), &*bytes);
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "one failed attempt + one retry across both callers"
    );
}

#[cfg(unix)]
#[test]
fn installed_executables_do_not_fail_with_etxtbsy_under_concurrent_spawns() {
    use std::process::{Command as StdCommand, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    struct StopSpawners {
        stop: Arc<AtomicBool>,
        handles: Vec<thread::JoinHandle<()>>,
    }

    impl Drop for StopSpawners {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            for handle in self.handles.drain(..) {
                let _ = handle.join();
            }
        }
    }

    let true_bin = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("true"))
        .find(|p| p.is_file())
        .expect("true on PATH");
    let stop = Arc::new(AtomicBool::new(false));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let stop = Arc::clone(&stop);
            let true_bin = true_bin.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = StdCommand::new(&true_bin)
                        .current_dir("/")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            })
        })
        .collect();
    let _spawners = StopSpawners { stop, handles };

    let mut script = b"#!/bin/sh\nexit 0\n".to_vec();
    script.resize(2 << 20, b'#');
    let binary_artifact = artifact(&script);
    let binary_tool = tool(ArchiveKind::Binary, "t");

    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(script.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "bin/t", script.as_slice())
        .expect("append tar");
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    link.set_mode(0o777);
    link.set_cksum();
    tar.append_link(&mut link, "bin/alias", "t")
        .expect("append symlink");
    let tar_bytes = gzip(&tar.into_inner().expect("tar bytes"));
    let tar_artifact = artifact(&tar_bytes);
    let tar_tool = tool(ArchiveKind::TarGzip, "bin/t");

    let root = tempfile::tempdir().expect("tempdir");
    for i in 0..25 {
        let bin_dir = root.path().join(format!("bin-{i}"));
        install(&script, &binary_tool, &binary_artifact, &bin_dir).expect("binary install");
        let status = StdCommand::new(bin_dir.join("t"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap_or_else(|e| panic!("exec binary iter {i}: {e}"));
        assert!(status.success(), "binary iter {i}: {status}");

        let tar_dir = root.path().join(format!("tar-{i}"));
        install(&tar_bytes, &tar_tool, &tar_artifact, &tar_dir).expect("tar install");
        assert!(
            fs::symlink_metadata(tar_dir.join("bin/alias"))
                .expect("symlink metadata")
                .file_type()
                .is_symlink(),
            "symlink must stay a symlink"
        );
        let status = StdCommand::new(tar_dir.join("bin/alias"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap_or_else(|e| panic!("exec tar iter {i}: {e}"));
        assert!(status.success(), "tar iter {i}: {status}");
    }
}
