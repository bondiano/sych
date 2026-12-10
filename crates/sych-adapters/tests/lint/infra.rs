//! hadolint, shellcheck, kubeconform, agnix and jactionlint: their files through stand-ins,
//! planted defects through the real pinned binaries, and a host without a build.

use sych_adapters::lint;
use sych_adapters::semantic::Options;
use sych_adapters::tools::{PinnedTool, ToolCache};
use sych_core::BackendStatus;
use sych_core::broker::context_gaps;
use sych_core::config::Tooling;
use tokio::runtime;

use super::common;
use super::contracts::{find_facts, make_snapshot, packets_for};

const BASE: [(&str, &str); 1] = [("README.md", "init\n")];

const HEAD: [(&str, &str); 8] = [
    (
        "Dockerfile",
        "FROM ubuntu:latest\nRUN apt-get update && apt-get install -y curl\n",
    ),
    (
        "scripts/deploy",
        "#!/usr/bin/env bash\nset -eu\nrm -rf $DIR/\n",
    ),
    (
        "k8s/app.yaml",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\nspec:\n  replicas: \"three\"\n  selector:\n    matchLabels:\n      app: web\n  template:\n    metadata:\n      labels:\n        app: web\n    spec:\n      containers:\n        - name: web\n          image: nginx:1.27\n---\napiVersion: monitoring.coreos.com/v1\nkind: ServiceMonitor\nmetadata:\n  name: web\nspec: {}\n",
    ),
    (
        "AGENTS.md",
        "# Agents\n\nAlways be helpful and do your best.\n\nSee @docs/missing.md before committing.\n",
    ),
    (
        ".claude/skills/deploy/SKILL.md",
        "---\nname: Deploy_Thing\ndescription: deploys\n---\nDeploy it.\n",
    ),
    (
        ".github/workflows/ci.yml",
        "on:\n  pull_request_target:\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: echo \"${{ github.event.pull_request.title }}\"\n      - run: echo ${{ steps.missing.outputs.x }} $UNQUOTED\n",
    ),
    (
        "tools/setup/action.yml",
        "name: Setup\ndescription: x\nruns:\n  using: composite\n  steps:\n    - run: echo hi\n",
    ),
    (
        ".github/dependabot.yml",
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: hourly\n",
    ),
];

#[test]
fn infrastructure_and_agent_linters_run_on_their_files_in_an_empty_environment() {
    let facts = common::repo::collect_with(&BASE, &HEAD, |tool| match tool {
        // zizmor finds nothing, so jactionlint's report stays whole.
        "zizmor" => {
            r#"
printf '{"version":"2.1.0","runs":[{"results":[]}]}'
"#
        }
        _ => super::STAND_IN,
    });
    let tools: Vec<&str> = facts.iter().map(|f| f.producer.name.as_str()).collect();
    assert_eq!(
        tools,
        [
            "hadolint",
            "shellcheck",
            "kubeconform",
            "agnix",
            "jactionlint",
            "zizmor"
        ]
    );
    for f in &facts {
        let name = &f.producer.name;
        assert_eq!(
            f.status,
            BackendStatus::Ready,
            "{name}: {:?}",
            f.limitations
        );
        if name != "zizmor" {
            assert!(
                f.diagnostics[0].code_ref.is_some(),
                "{name} anchored on head"
            );
        }
    }

    let shellcheck = find_facts(&facts, "shellcheck");
    assert_eq!(shellcheck.files, ["scripts/deploy"]);
    let d = &shellcheck.diagnostics[0];
    assert_eq!(
        (d.path.as_str(), d.line, d.code.as_deref()),
        ("scripts/deploy", 2, Some("SC2086"))
    );
    assert!(d.message.starts_with("PATH=[] HOME="), "{}", d.message);

    let d = &find_facts(&facts, "kubeconform").diagnostics[0];
    assert_eq!(
        (d.path.as_str(), d.line),
        ("k8s/app.yaml", 6),
        "at `replicas:`"
    );
    for arg in ["-strict", "-schema-location /", "{{ .ResourceKind }}"] {
        assert!(d.message.contains(arg), "{arg} in {}", d.message);
    }

    let jactionlint = find_facts(&facts, "jactionlint");
    assert_eq!(jactionlint.files.len(), 3, "{:?}", jactionlint.files);
    let args = &jactionlint.diagnostics[0].message;
    for arg in [
        "--no-online",
        "--profile correctness",
        "/shellcheck/shellcheck",
    ] {
        assert!(args.contains(arg), "{arg} in {args}");
    }
}

#[test]
fn a_host_without_a_build_is_unsupported_and_a_lint_unavailable_gap() {
    let (_repo, snap) = make_snapshot(&BASE, &[HEAD[3]]);
    let root = tempfile::tempdir().expect("cache");
    let cache = ToolCache::new(root.path().to_owned());
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // agnix publishes no Intel macOS build: what such a host resolves, without a download.
    let resolve =
        |tool: &'static PinnedTool, _: &str| runtime.block_on(cache.ensure(tool, "x86_64-macos"));
    let state = tempfile::tempdir().expect("state");
    let facts = lint::collect(
        &snap,
        &Options {
            resolve: &resolve,
            cache: None,
            tooling: &Tooling::default(),
            state_dir: state.path(),
        },
    );
    let agnix = find_facts(&facts, "agnix");
    assert_eq!(agnix.status, BackendStatus::Unsupported, "{agnix:?}");
    let gaps = context_gaps(&packets_for(&snap, &facts));
    let expected = "LINT_UNAVAILABLE: agnix for AGENTS.md: unsupported: agnix 0.61.0 has no \
                    x86_64-macos build";
    assert!(gaps.iter().any(|g| g == expected), "{gaps:?}");
}

#[test]
fn pinned_infrastructure_and_agent_linters_report_planted_defects_on_real_binaries() {
    let (_repo, snap) = make_snapshot(&BASE, &HEAD);
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));
    let line = |tool: &str, path: &str, code: &str| {
        let f = find_facts(&facts, tool);
        assert_eq!(
            f.status,
            BackendStatus::Ready,
            "{tool}: {:?}",
            f.limitations
        );
        let d = f
            .diagnostics
            .iter()
            .find(|d| d.path == path && d.code.as_deref() == Some(code))
            .unwrap_or_else(|| panic!("{tool} {code} in {path}: {:?}", f.diagnostics));
        let anchor = d.code_ref.as_ref().expect("anchored on head");
        assert_eq!((anchor.path.as_str(), anchor.start_line), (path, d.line));
        d.line
    };
    assert_eq!(line("hadolint", "Dockerfile", "DL3007"), 1);
    assert_eq!(line("shellcheck", "scripts/deploy", "SC2115"), 3);
    assert_eq!(
        line("kubeconform", "k8s/app.yaml", "kubeconform::schema"),
        6
    );
    assert_eq!(line("agnix", "AGENTS.md", "REF-001"), 5);
    assert_eq!(line("agnix", ".claude/skills/deploy/SKILL.md", "AS-004"), 2);
    let ci = ".github/workflows/ci.yml";
    assert_eq!(line("jactionlint", ci, "undefined-property"), 9);
    assert_eq!(
        line("jactionlint", ci, "shellcheck"),
        9,
        "the pinned shellcheck"
    );
    assert_eq!(
        line("jactionlint", "tools/setup/action.yml", "action-syntax"),
        6
    );
    let dependabot = ".github/dependabot.yml";
    assert_eq!(line("jactionlint", dependabot, "dependabot-syntax"), 6);
    assert_eq!(line("zizmor", ci, "zizmor/template-injection"), 8);
    assert!(
        !find_facts(&facts, "jactionlint")
            .diagnostics
            .iter()
            .any(|d| d.code.as_deref() == Some("template-injection") && d.line == 8),
        "the same rule on the same line is reported once, by zizmor"
    );
    let kubeconform = find_facts(&facts, "kubeconform");
    assert!(
        kubeconform
            .limitations
            .iter()
            .any(|l| l.contains("no pinned schema for monitoring.coreos.com/v1 ServiceMonitor")),
        "{:?}",
        kubeconform.limitations
    );
}
