use std::net::TcpListener;
use std::sync::Arc;

use super::*;

/// A tool run through `offline` cannot reach a port the host reaches; where bwrap cannot
/// isolate, it runs as is and says so through `isolated`.
#[test]
fn an_offline_tool_cannot_reach_the_network() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let probe = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
    let Some(bash) = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("bash"))
        .find(|p| p.is_file())
    else {
        return;
    };
    let host = Command::new(&bash)
        .args(["-c", &probe])
        .status()
        .expect("bash");
    assert!(host.success(), "the host reaches the port");
    let offline = offline(&bash)
        .args(["-c", &probe])
        .status()
        .expect("offline");
    assert_eq!(offline.success(), !isolated(), "isolated: {}", isolated());
}

#[test]
fn bwrap_hides_home_and_rebinds_only_listed_mounts() {
    let job = Job {
        program: Path::new("/bin/true"),
        args: Vec::new(),
        cwd: Path::new("/work"),
        mounts: vec![
            Mount {
                path: "/work".into(),
                writable: true,
            },
            Mount {
                path: "/tools".into(),
                writable: false,
            },
        ],
        env: vec![("CARGO_HOME".into(), "/cache/cargo".into())],
        timeout: Duration::from_secs(1),
    };
    let cmd = bwrap(&job);
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let joined = args.join(" ");
    assert!(joined.contains("--ro-bind / /"), "{joined}");
    assert!(joined.contains("--bind /work /work") && joined.contains("--ro-bind /tools /tools"));
    assert!(joined.contains("--clearenv") && joined.contains("--setenv HOME /tmp"));
    assert!(joined.contains("--setenv CARGO_HOME /cache/cargo"));
    let tmpfs = args.iter().position(|a| a == "--tmpfs").expect("tmpfs");
    let bind = args.iter().position(|a| a == "--bind").expect("bind");
    assert!(
        tmpfs < bind,
        "mounts come back after the tmpfs that hides them"
    );
    let container = container_name();
    assert_ne!(container, container_name(), "every job owns its container");
    let docker_args = |isolation: Option<&Isolation>| -> Vec<String> {
        docker(&job, "debian@sha256:00", &container, isolation)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    let dargs = docker_args(None);
    assert!(dargs.join(" ").contains("--network bridge"));
    let isolated = docker_args(Some(&Isolation {
        memory_mb: 512,
        cpu_millis: 1500,
        pids: 64,
    }))
    .join(" ");
    assert!(isolated.contains("--network none"), "{isolated}");
    assert!(isolated.contains("--memory=512m --cpus=1.500 --pids-limit=64"));
    assert!(
        dargs
            .join(" ")
            .contains(&format!("--rm --name {container}"))
    );
    assert!(
        dargs.iter().any(|a| a == "/work:/work:rw")
            && dargs.iter().any(|a| a == "/tools:/tools:ro")
    );
    assert!(dargs.iter().any(|a| a == "ALL") && dargs.iter().any(|a| a == "--read-only"));
}

/// Needs a Docker daemon and `node:24-alpine`: `cargo test -p sych-adapters -- --ignored`.
#[test]
#[ignore = "needs a Docker daemon"]
fn a_timed_out_container_is_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = Job {
        program: Path::new("/bin/sleep"),
        args: vec!["60".into()],
        cwd: dir.path(),
        mounts: vec![Mount {
            path: dir.path().to_owned(),
            writable: true,
        }],
        env: Vec::new(),
        timeout: Duration::from_secs(3),
    };
    let err = run(SandboxBackend::Docker, Some("node:24-alpine"), &job).expect_err("timeout");
    assert!(matches!(err, SandboxError::TimedOut { .. }), "{err}");
    let out = Command::new("docker")
        .args(["ps", "-aq", "--filter"])
        .arg(format!("name=sych-{}-", process::id()))
        .output()
        .expect("docker ps");
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn cooperative_cancellation_stops_an_in_flight_process_before_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(sleep_bin) = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("sleep"))
        .find(|p| p.is_file())
    else {
        return;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&cancel);
    let handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        trigger.store(true, Ordering::SeqCst);
    });
    let job = Job {
        program: &sleep_bin,
        args: vec!["30".into()],
        cwd: dir.path(),
        mounts: Vec::new(),
        env: Vec::new(),
        timeout: Duration::from_secs(30),
    };
    let mut cmd = Command::new(&sleep_bin);
    cmd.arg("30");
    let started = Instant::now();
    let err = execute(cmd, None, SandboxBackend::Bwrap, &job, None, Some(&cancel))
        .expect_err("cancelled");
    handle.join().expect("trigger");
    assert!(matches!(err, SandboxError::Cancelled { .. }), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation took too long: {:?}",
        started.elapsed()
    );
}
