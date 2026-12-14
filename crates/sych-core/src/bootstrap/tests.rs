use super::*;
use crate::config::{
    EffectKind, PolicyFiles, RepositoryPolicy, RuleKind, RuleSeverity, ServerConfig,
};
use crate::learn::LearnedEffect;

const POLYGLOT: &[&str] = &[
    "Cargo.toml",
    "crates/core/src/lib.rs",
    "db/migrations/0001_init.sql",
    "infra/main.tf",
    "svc/main.go",
    "svc/testdata/case.json",
    "web/src/app.ts",
];

fn doc(path: &str, text: &str) -> Doc {
    Doc::new(path, text.as_bytes()).expect("utf-8")
}

fn item(path: &str, lines: (u32, u32), summary: &str) -> DocItem {
    DocItem {
        path: path.into(),
        start_line: lines.0,
        end_line: lines.1,
        summary: summary.into(),
        builtin: None,
        linter_rule: None,
        rule: None,
        effect: None,
    }
}

fn rule(id: &str, kind: RuleKind, statement: &str) -> DocRule {
    DocRule {
        id: id.into(),
        title: format!("{id} title"),
        kind,
        statement: statement.into(),
        rationale: None,
        paths: Vec::new(),
        criteria: Vec::new(),
        severity_on_violation: None,
    }
}

fn file<'a>(b: &'a Bootstrap, path: &str) -> Option<&'a str> {
    (b.files.iter())
        .find(|(p, _)| p.as_str() == path)
        .map(|(_, t)| t.as_str())
}

#[test]
fn profiles_follow_the_paths_generic_rules_activate_on() {
    let d = detect(POLYGLOT);
    let on: Vec<(ReviewProfile, Option<&str>)> = (d.profiles.iter())
        .map(|(p, s)| (*p, s.as_deref()))
        .collect();
    assert_eq!(
        on,
        [
            (ReviewProfile::Correctness, None),
            (ReviewProfile::ProjectRules, None),
            (ReviewProfile::SideEffects, None),
            (
                ReviewProfile::MigrationCompatibility,
                Some("db/migrations/0001_init.sql")
            ),
            (ReviewProfile::Infrastructure, Some("infra/main.tf")),
            (ReviewProfile::Nitpicks, None),
            (ReviewProfile::Security, None),
        ]
    );
    assert_eq!(
        d.fixture_paths,
        [(
            "**/testdata/**".to_owned(),
            "svc/testdata/case.json".to_owned()
        )]
    );
    assert_eq!(
        d.sql_migration.as_deref(),
        Some("db/migrations/0001_init.sql")
    );
    assert_eq!(
        d.languages.keys().copied().collect::<Vec<_>>(),
        ["go", "rust", "typescript"]
    );

    let plain = detect(&["src/main.rs", "README.md"]);
    let names: Vec<ReviewProfile> = plain.profiles.iter().map(|(p, _)| *p).collect();
    assert!(!names.contains(&ReviewProfile::MigrationCompatibility));
    assert!(!names.contains(&ReviewProfile::Infrastructure));
    assert_eq!((plain.migration, plain.sql_migration), (None, None));
}

#[test]
fn the_static_pass_validates_and_stubs_deploy_only_with_migrations() {
    let server = ServerConfig::engine_default();
    let none = PolicyFiles::default();
    let b = propose("abc123", &detect(POLYGLOT), &[], &[], None, &none, &server).expect("valid");
    let config = file(&b, ".sych/config.yaml").expect("config");
    assert!(config.contains("  # source: infra/main.tf\n"), "{config}");
    assert!(config.contains("  fixture_paths: [\"**/testdata/**\"]\n"));
    assert!(config.contains("schema_lint:\n"), "{config}");
    let deploy = file(&b, ".sych/deploy.yaml").expect("deploy");
    assert!(deploy.contains("\nschema_version: 1\n"), "{deploy}");

    let mut written = PolicyFiles::default();
    for (path, text) in &b.files {
        written
            .files
            .insert(path.clone(), text.clone().into_bytes());
    }
    let policy = RepositoryPolicy::parse(&written, &server).expect("parses");
    assert!(policy.config.schema_lint.enabled && policy.config.architecture.enabled);
    assert_eq!(
        policy.config.review.fixture_paths,
        ["**/testdata/**".to_owned()]
    );

    let plain = detect(&["src/main.rs"]);
    let b = propose("abc123", &plain, &[], &[], None, &none, &server).expect("valid");
    let paths: Vec<&str> = b.files.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, [".sych/config.yaml"]);
}

/// An `AGENTS.md`, a Cargo lint and an answer with one item of each kind and the mistakes.
fn answered() -> (Doc, [LintRule; 1], BootstrapAnswer) {
    let agents = doc(
        "AGENTS.md",
        "# Rules\nNo import cycles between modules.\nNever unwrap.\nErrors carry context.\n\
         Prefer small modules.\nAvoid clippy unwrap_used.\nOrders are saved by OrderRepo::save.\n",
    );
    let inventory = [LintRule {
        source: "Cargo.toml".into(),
        name: "clippy::unwrap_used".into(),
        level: "deny".into(),
    }];
    let mut errors = rule(
        "API-ERRORS",
        RuleKind::Invariant,
        "Errors returned across crates carry context.",
    );
    errors.criteria = vec!["Every `?` across a crate boundary adds context.".into()];
    errors.severity_on_violation = Some(RuleSeverity::Medium);
    let items = vec![
        DocItem {
            builtin: Some("ARCH-MODULE-CYCLE".into()),
            ..item("AGENTS.md", (2, 2), "No import cycles\nbetween modules")
        },
        DocItem {
            linter_rule: Some("unwrap-used".into()),
            ..item("AGENTS.md", (3, 3), "Never unwrap")
        },
        DocItem {
            rule: Some(errors),
            ..item("AGENTS.md", (4, 4), "Errors carry context")
        },
        DocItem {
            rule: Some(rule(
                "SMALL-MODULES",
                RuleKind::Preference,
                "Modules stay small.",
            )),
            ..item("AGENTS.md", (5, 5), "Small modules")
        },
        DocItem {
            rule: Some(rule(
                "NO-UNWRAP",
                RuleKind::Preference,
                "Do not call unwrap (`clippy::unwrap_used`).",
            )),
            ..item("AGENTS.md", (6, 6), "No unwrap")
        },
        DocItem {
            rule: Some(rule("VAGUE", RuleKind::Invariant, "Be careful.")),
            ..item("AGENTS.md", (5, 5), "Careful")
        },
        DocItem {
            rule: Some(rule("MIG-COMPAT", RuleKind::Preference, "Compatible.")),
            ..item("AGENTS.md", (5, 5), "Compatible")
        },
        DocItem {
            effect: Some(LearnedEffect {
                id: "ORDER-SAVE".into(),
                language: "rust".into(),
                symbol: "OrderRepo::save".into(),
                effect_kind: EffectKind::DbWrite,
            }),
            ..item("AGENTS.md", (7, 7), "Orders are saved")
        },
        DocItem {
            builtin: Some("ARCH-NOPE".into()),
            ..item("AGENTS.md", (2, 2), "x")
        },
        item("AGENTS.md", (7, 9), "past the end"),
    ];
    (agents, inventory, BootstrapAnswer { items })
}

#[test]
fn items_map_to_builtins_drop_lint_duplicates_and_become_rules() {
    let (agents, inventory, answer) = answered();
    let server = ServerConfig::engine_default();
    let b = propose(
        "abc123",
        &detect(&["src/lib.rs"]),
        &[agents],
        &inventory,
        Some(&answer),
        &PolicyFiles::default(),
        &server,
    )
    .expect("valid");

    let config = file(&b, ".sych/config.yaml").expect("config");
    assert!(
        config.contains(
            "architecture:\n  # ARCH-MODULE-CYCLE covers: No import cycles between modules\n  \
             # source: AGENTS.md:2\n  enabled: true\n"
        ),
        "{config}"
    );
    let rules = file(&b, ".sych/rules.yaml").expect("rules");
    assert!(
        rules.contains("  # source: AGENTS.md:4\n  - id: API-ERRORS\n"),
        "{rules}"
    );
    assert!(rules.contains("severity_on_violation: medium"), "{rules}");
    assert!(rules.contains("  # source: AGENTS.md:5\n  - id: SMALL-MODULES\n"));
    assert!(!rules.contains("NO-UNWRAP") && !rules.contains("VAGUE"));
    let effects = file(&b, ".sych/effects.yaml").expect("effects");
    assert!(
        effects.contains("  # source: AGENTS.md:7\n  - id: ORDER-SAVE\n"),
        "{effects}"
    );

    let rejected = b.rejected.join("\n");
    for expected in [
        "AGENTS.md:3: already enforced by clippy::unwrap_used (Cargo.toml)",
        "rule NO-UNWRAP (AGENTS.md:6): restates clippy::unwrap_used (Cargo.toml)",
        "rule VAGUE (AGENTS.md:5): an invariant needs criteria and severity_on_violation",
        "rule MIG-COMPAT (AGENTS.md:5): a built-in rule id",
        "AGENTS.md:2: `ARCH-NOPE` is not a built-in check",
        "AGENTS.md:7-9: not lines that were sent",
    ] {
        assert!(rejected.contains(expected), "{expected}\n{rejected}");
    }

    let mut written = PolicyFiles::default();
    for (path, text) in &b.files {
        written
            .files
            .insert(path.clone(), text.clone().into_bytes());
    }
    let policy = RepositoryPolicy::parse(&written, &server).expect("parses");
    let kinds: Vec<(&str, RuleKind)> = (policy.rules.iter())
        .map(|r| (r.id.as_str(), r.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("API-ERRORS", RuleKind::Invariant),
            ("SMALL-MODULES", RuleKind::Preference)
        ]
    );
    assert_eq!(policy.rules[0].applies_to.paths, ["**"]);
}

#[test]
fn a_long_document_is_cut_at_a_line_break_and_docs_fit_the_total() {
    let line = "x".repeat(99) + "\n";
    let long = doc("AGENTS.md", &line.repeat(200));
    assert!(long.truncated);
    assert_eq!(long.text.len(), MAX_DOC_BYTES / 100 * 100);
    assert!(long.text.ends_with('\n'));
    let short = doc("CLAUDE.md", "a\nb");
    assert_eq!((short.truncated, short.lines()), (false, 2));
    assert_eq!(Doc::new("x.md", &[0xff, 0xfe]), None);

    let docs = vec![
        long.clone(),
        long.clone(),
        long.clone(),
        long.clone(),
        short,
    ];
    let (sent, left) = fit(docs);
    assert_eq!(sent.len(), 4, "the short one still fits");
    assert_eq!(left, ["AGENTS.md"]);

    assert_eq!(doc_rank("AGENTS.md"), Some(0));
    assert_eq!(doc_rank(".cursor/rules/style.mdc"), Some(3));
    assert_eq!(doc_rank("crates/core/AGENTS.md"), Some(5));
    assert_eq!(doc_rank("docs/adr/0001-record.md"), Some(6));
    assert_eq!(doc_rank("README.md"), None);
}

#[test]
fn the_prompt_numbers_document_lines_as_data_and_lists_built_ins() {
    let p = prompt(
        &[doc("AGENTS.md", "one\ntwo\n")],
        &[],
        &detect(&["src/lib.rs"]),
    );
    assert_eq!(p.template, BOOTSTRAP);
    let block = p.data.iter().find(|b| b.label == "AGENTS.md: lines 1-2");
    assert_eq!(block.map(|b| b.content.as_str()), Some("1| one\n2| two\n"));
    assert!(p.task.contains("- ARCH-MODULE-CYCLE: "), "{}", p.task);
    assert!(p.task.contains("- DB-FK-WITHOUT-INDEX: "));
    assert!(p.task.contains("- SEC-SECRET: "));
    assert!(p.task.contains("- MIG-COMPAT: "));
    assert_eq!(p.data[1].content, "(no linter rules found)\n");

    let flat = prompt(
        &[doc("AGENTS\n.md", "rule\n")],
        &[],
        &detect(&["README.md"]),
    );
    assert!(
        flat.data[0]
            .content
            .contains("Top-level directories: none\n"),
        "{}",
        flat.data[0].content
    );
    assert!(
        flat.data.iter().any(|b| b.label == "AGENTS .md: lines 1-1"),
        "{:?}",
        flat.data
    );
}
