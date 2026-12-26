//! Fixtures and assertions for pinned `squawk`, `vacuum`, and `oasdiff` contract checks.

use sych_adapters::git::{LocalSnapshot, SnapshotRequest};
use sych_adapters::lint;
use sych_core::broker::{BrokerInput, EvidencePacket, Limits, Priority, SeedMode, build_packets};
use sych_core::config::{PolicyFiles, RepositoryPolicy, ServerConfig};
use sych_core::effects::EffectLedger;
use sych_core::{
    BackendStatus, LintFacts, PolicySnapshotId, RunFacts, RunId, SchemaVersion, Sha256Digest,
    SourceSide, plan,
};

use crate::common;

pub const BASE_OPENAPI: &str = "\
openapi: 3.0.3
info:
  title: Users API
  version: 1.0.0
  description: Users contract
  contact:
    name: API
    url: https://example.com
  license:
    name: MIT
    url: https://opensource.org/licenses/MIT
servers:
  - url: https://api.example.com
tags:
  - name: users
    description: Users
paths:
  /users:
    get:
      operationId: listUsers
      description: List users
      tags: [users]
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [id, email]
                properties:
                  id:
                    type: string
                  email:
                    type: string
  /legacy:
    get:
      operationId: getLegacy
      description: Legacy endpoint
      tags: [users]
      responses:
        '200':
          description: ok
";

pub const HEAD_OPENAPI: &str = "\
openapi: 3.0.3
info:
  title: Users API
  version: 1.0.0
  description: Users contract
  contact:
    name: API
    url: https://example.com
  license:
    name: MIT
    url: https://opensource.org/licenses/MIT
servers:
  - url: https://api.example.com
tags:
  - name: users
    description: Users
paths:
  /users:
    get:
      description: List users without operationId
      tags: [users]
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [id]
                properties:
                  id:
                    type: integer
";

pub fn make_snapshot(
    base: &[(&str, &str)],
    head: &[(&str, &str)],
) -> (tempfile::TempDir, LocalSnapshot) {
    let repo = tempfile::tempdir().expect("repo");
    common::repo::git(repo.path(), &["init", "-q", "-b", "main"]);
    common::repo::commit(repo.path(), base, "base");
    common::repo::commit(repo.path(), head, "head");
    let snap = LocalSnapshot::capture(&SnapshotRequest {
        repo: repo.path(),
        base: "HEAD~1",
        head: "HEAD",
        diff_base: None,
        max_blob_bytes: 1 << 20,
    })
    .expect("snapshot");
    (repo, snap)
}

pub fn empty_facts(lint: Vec<LintFacts>) -> RunFacts {
    RunFacts {
        schema_version: SchemaVersion,
        semantic: Vec::new(),
        syntax: Vec::new(),
        ci: Vec::new(),
        ci_checks: Vec::new(),
        ledger: EffectLedger::default(),
        lint,
        architecture: Vec::new(),
        schema_refs: Vec::new(),
        db_schema: Vec::new(),
        error_contracts: None,
        deploy_context: None,
        invariants: None,
        runtime_comparisons: Vec::new(),
        runtime_decisions: Vec::new(),
    }
}

pub fn default_policy() -> RepositoryPolicy {
    RepositoryPolicy::parse(&PolicyFiles::default(), &ServerConfig::engine_default())
        .expect("policy")
}

pub fn packets_for(snap: &LocalSnapshot, lint: &[LintFacts]) -> Vec<EvidencePacket> {
    packets_of(snap, &empty_facts(lint.to_vec()))
}

pub fn packets_of(snap: &LocalSnapshot, facts: &RunFacts) -> Vec<EvidencePacket> {
    let policy = default_policy();
    let limits = Limits::from_settings(&policy.config.context);
    let planned = plan(&snap.snapshot.id, &snap.manifest, &policy, facts);
    let policy_id = PolicySnapshotId(Sha256Digest::from_bytes([0; 32]));
    build_packets(
        &BrokerInput {
            run_id: RunId::new_v7(),
            snapshot_id: &snap.snapshot.id,
            policy_snapshot_id: &policy_id,
            access_scope: "test",
            plan: &planned,
            manifest: &snap.manifest,
            facts: &facts.semantic,
            syntax: &facts.syntax,
            ci: &facts.ci,
            head_compiled: false,
            ledger: &facts.ledger,
            lint: &facts.lint,
            architecture: &facts.architecture,
            db_schema: &facts.db_schema,
            error_contracts: facts.error_contracts.as_ref(),
            deploy_context: facts.deploy_context.as_ref(),
            invariants: None,
            limits,
            seed_mode: SeedMode::DiffHunks,
        },
        snap,
    )
}

pub fn find_facts<'a>(facts: &'a [LintFacts], name: &str) -> &'a LintFacts {
    facts
        .iter()
        .find(|f| f.producer.name == name)
        .unwrap_or_else(|| panic!("missing producer {name} in {facts:?}"))
}

pub fn assert_real_squawk_and_vacuum(facts: &[LintFacts]) {
    let squawk = find_facts(facts, "squawk");
    assert_eq!(squawk.status, BackendStatus::Ready, "{squawk:?}");
    assert_eq!(
        squawk.files,
        ["migrations/002_index.sql"],
        "SQLite migrations are excluded from squawk"
    );
    let concurrent = squawk
        .diagnostics
        .iter()
        .find(|d| d.code.as_deref() == Some("require-concurrent-index-creation"))
        .unwrap_or_else(|| panic!("missing require-concurrent-index-creation: {squawk:?}"));
    assert_eq!(concurrent.path, "migrations/002_index.sql");
    assert_eq!(
        concurrent.line, 2,
        "0-based squawk JSON line mapped to 1-based"
    );
    let squawk_ref = concurrent
        .code_ref
        .as_ref()
        .expect("squawk anchored on HEAD");
    assert_eq!(squawk_ref.side, SourceSide::Head);
    assert_eq!(squawk_ref.start_line, 2);

    let vacuum = find_facts(facts, "vacuum");
    assert_eq!(vacuum.status, BackendStatus::Ready, "{vacuum:?}");
    assert_eq!(
        vacuum.files,
        ["api/added.yaml", "api/users.yaml", "events/orders.yaml"],
        "OpenAPI and AsyncAPI 3 specs selected; package.json and settings.yaml ignored"
    );
    assert!(
        vacuum.diagnostics.iter().any(|d| {
            d.path == "api/users.yaml"
                && d.code.as_deref() == Some("operation-operationId")
                && d.code_ref
                    .as_ref()
                    .is_some_and(|r| r.side == SourceSide::Head)
        }),
        "{:?}",
        vacuum.diagnostics
    );
    assert!(
        vacuum.diagnostics.iter().any(|d| {
            d.path == "events/orders.yaml"
                && d.code
                    .as_deref()
                    .is_some_and(|c| c.starts_with("asyncapi-"))
                && d.code_ref
                    .as_ref()
                    .is_some_and(|r| r.side == SourceSide::Head)
        }),
        "{:?}",
        vacuum.diagnostics
    );
}

pub fn assert_real_oasdiff_and_packets(snap: &LocalSnapshot, facts: &[LintFacts]) {
    let oasdiff = find_facts(facts, "oasdiff");
    assert_eq!(oasdiff.status, BackendStatus::Ready, "{oasdiff:?}");
    assert_eq!(
        oasdiff.files,
        ["api/users.yaml"],
        "newly added OpenAPI specs and AsyncAPI specs are skipped by oasdiff"
    );
    assert!(
        oasdiff.diagnostics.iter().any(|d| {
            d.path == "api/users.yaml"
                && d.code.as_deref() == Some("response-property-type-changed")
                && d.code_ref
                    .as_ref()
                    .is_some_and(|r| r.side == SourceSide::Head)
        }),
        "changed-line breaking change in diagnostics: {:?}",
        oasdiff.diagnostics
    );
    assert!(
        oasdiff.introduced.iter().any(|d| {
            d.path == "api/users.yaml"
                && d.code.as_deref() == Some("api-path-removed-without-deprecation")
                && d.message.contains("GET /legacy")
                && d.code_ref
                    .as_ref()
                    .is_some_and(|r| r.side == SourceSide::Head)
        }),
        "removed endpoint anchored on HEAD in introduced: {:?}",
        oasdiff.introduced
    );

    let packets = packets_for(snap, facts);
    let reasons: Vec<&str> = packets
        .iter()
        .flat_map(|p| &p.fragments)
        .filter(|f| matches!(f.priority, Priority::Required | Priority::Refuting))
        .flat_map(|f| f.reason_selected.iter().map(String::as_str))
        .collect();
    for expected in [
        "lint squawk warning require-concurrent-index-creation",
        "lint vacuum error operation-operationId",
        "lint oasdiff error response-property-type-changed",
        "lint oasdiff error api-path-removed-without-deprecation (new on head)",
    ] {
        assert!(
            reasons.iter().any(|r| r.contains(expected)),
            "missing `{expected}` in {reasons:?}"
        );
    }
}

pub fn assert_changed_configs(facts: &[LintFacts]) {
    for (name, expected_cfg) in [
        ("squawk", ".squawk.toml"),
        ("vacuum", "rules/api.yaml"),
        ("oasdiff", ".oasdiff.yaml"),
    ] {
        let f = find_facts(facts, name);
        assert_eq!(f.status, BackendStatus::Ready, "{name}: {f:?}");
        assert!(
            f.config.iter().any(|c| c == expected_cfg),
            "{name} config: {:?}",
            f.config
        );
        assert!(
            f.limitations.iter().any(|l| {
                l.contains("linter configuration changed in this diff") && l.contains(expected_cfg)
            }),
            "{name} limitations: {:?}",
            f.limitations
        );
    }
}

pub fn assert_squawk_exclusions_and_dotless_oasdiff_config() {
    let base = [
        (
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
        ),
        ("api/users.yaml", BASE_OPENAPI),
    ];
    let head = [
        (
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_users ON users (id);\n",
        ),
        (
            "migrations/002_[v1].sql",
            "CREATE INDEX idx_glob ON users (id);\n",
        ),
        (
            ".squawk.toml",
            "excluded_paths = [\"migrations/001.sql\"]\n",
        ),
        ("api/users.yaml", HEAD_OPENAPI),
        ("oasdiff.yaml", "exclude-extensions:\n  - x-internal\n"),
    ];
    let (_repo, snap) = make_snapshot(&base, &head);
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));

    let squawk = find_facts(&facts, "squawk");
    assert_eq!(squawk.status, BackendStatus::Ready, "{squawk:?}");
    assert!(
        squawk
            .diagnostics
            .iter()
            .all(|d| d.path == "migrations/002_[v1].sql")
            && !squawk.diagnostics.is_empty(),
        "migrations/001.sql excluded by repo-relative excluded_paths while glob-escaped 002_[v1].sql is checked: {:?}",
        squawk.diagnostics
    );
    assert!(
        squawk
            .limitations
            .iter()
            .any(|l| l.contains(".squawk.toml")),
        "{:?}",
        squawk.limitations
    );

    let oasdiff = find_facts(&facts, "oasdiff");
    assert_eq!(oasdiff.status, BackendStatus::Ready, "{oasdiff:?}");
    assert_eq!(oasdiff.config, ["oasdiff.yaml"]);
    assert!(
        oasdiff
            .limitations
            .iter()
            .any(|l| l.contains("linter configuration changed") && l.contains("oasdiff.yaml")),
        "{:?}",
        oasdiff.limitations
    );

    let (_all_excl_repo, all_excl_snap) = make_snapshot(
        &[(
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
        )],
        &[
            (
                "migrations/001.sql",
                "CREATE TABLE users (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_users ON users (id);\n",
            ),
            (
                ".squawk.toml",
                "excluded_paths = [\"migrations/001.sql\"]\n",
            ),
        ],
    );
    let all_excl_facts =
        common::architecture::with_tools(|options| lint::collect(&all_excl_snap, options));
    let all_excl_squawk = find_facts(&all_excl_facts, "squawk");
    assert_eq!(
        all_excl_squawk.status,
        BackendStatus::Ready,
        "{all_excl_squawk:?}"
    );
    assert_eq!(all_excl_squawk.diagnostics, []);
    assert_fail_closed_and_scratch_squawk_config();
}

fn assert_fail_closed_and_scratch_squawk_config() {
    let fail_closed = common::repo::collect_with(
        &[("api/users.yaml", BASE_OPENAPI)],
        &[
            ("api/users.yaml", HEAD_OPENAPI),
            ("vacuum.conf.yaml", "[1, 2]: 3\nfunctions: ./evil.js\n"),
            (".oasdiff.yaml", "[1, 2]: 3\nerr-ignore: /etc/hosts\n"),
        ],
        |_| "\nprintf 'must never invoke tool un-isolated\\n' >&2\nexit 0\n",
    );
    for name in ["vacuum", "oasdiff"] {
        assert_eq!(
            find_facts(&fail_closed, name).status,
            BackendStatus::Failed,
            "{name} must fail closed before spawning: {fail_closed:?}"
        );
    }

    let stand_in_facts = common::repo::collect_with(
        &[(
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\n",
        )],
        &[(
            "migrations/001.sql",
            "CREATE TABLE users (id BIGINT PRIMARY KEY);\nCREATE INDEX idx_users ON users (id);\n",
        )],
        |tool| match tool {
            "squawk" => {
                "\ncase \"$*\" in *--config*\" -- migrations/001.sql\"*) printf '[]\\n' ;; *) printf 'bad squawk args: %s\\n' \"$*\" >&2; exit 2 ;; esac\n"
            }
            _ => "\nprintf '{\"version\":\"2.1.0\",\"runs\":[]}'\n",
        },
    );
    assert_eq!(
        find_facts(&stand_in_facts, "squawk").status,
        BackendStatus::Ready,
        "squawk without .squawk.toml must pass --config and `-- migrations/001.sql`: {stand_in_facts:?}"
    );
}
