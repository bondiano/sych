//! Validation and `policy_diff` contracts for deterministic `check:` matchers in `.sych/rules.yaml`.

use sych_core::config::{
    EffectCheck, EffectKind, PolicyFiles, RepositoryPolicy, RuleCheck, ServerConfig, SyntaxCheck,
    policy_diff,
};

use super::{effective, example_policy, read, repo_errors, with};

#[test]
fn all_four_rule_check_kinds_parse_and_validate() {
    let yaml = r#"
schema_version: 1
rules:
  - id: ARCH-EDGE
    version: 1
    title: Core stays independent of adapters
    kind: invariant
    required: true
    severity_on_violation: high
    owner: arch
    statement: sych-core must not depend on sych-adapters.
    check:
      kind: forbid_edge
      from: ["crates/sych-core/**"]
      to: ["crates/sych-adapters/**"]
  - id: SEC-ENV
    version: 1
    title: No process env reads in handlers
    kind: invariant
    required: true
    severity_on_violation: medium
    owner: sec
    statement: Handlers do not read environment variables directly.
    check:
      kind: forbid_symbol
      languages: [rust, go, typescript, javascript, python]
      symbols: ["std::env::var", "os.Getenv", "process.env", "os.environ"]
  - id: EFFECT-TX
    version: 1
    title: Writes run in a transaction
    kind: invariant
    required: true
    severity_on_violation: high
    owner: storage
    statement: Database writes run inside a transaction.
    check:
      kind: effect
      rule:
        kind: require_transaction
        effects: ["orders.insert"]
        kinds: [db_write]
  - id: EFFECT-DETACHED
    version: 1
    title: No detached tasks for billing
    kind: invariant
    required: true
    severity_on_violation: high
    owner: billing
    statement: Billing effects are awaited rather than spawned detached.
    check:
      kind: effect
      rule:
        kind: forbid_detached
        effects: ["billing.charge"]
  - id: EFFECT-COMPANION
    version: 1
    title: Order write emits audit event
    kind: invariant
    required: true
    severity_on_violation: high
    owner: orders
    statement: Writing an order emits its audit event in the same function.
    check:
      kind: effect
      rule:
        kind: require_companion
        trigger_effects: ["orders.insert"]
        required_effects: ["audit.record"]
  - id: STYLE-IF
    version: 1
    title: Blank line after if
    kind: preference
    required: false
    severity_on_violation: low
    owner: rust
    statement: Put a blank line after every if statement followed by another statement.
    check:
      kind: syntax
      rule: blank_line_after_if
"#;
    let files = with(PolicyFiles::default(), ".sych/rules.yaml", yaml);
    let policy = RepositoryPolicy::parse(&files, &ServerConfig::engine_default()).expect("valid");
    assert_eq!(policy.rules.len(), 6);
    assert_eq!(
        policy.rules[0].check,
        Some(RuleCheck::ForbidEdge {
            from: vec!["crates/sych-core/**".into()],
            to: vec!["crates/sych-adapters/**".into()],
        })
    );
    assert_eq!(
        policy.rules[2].check,
        Some(RuleCheck::Effect {
            rule: EffectCheck::RequireTransaction {
                effects: vec!["orders.insert".into()],
                kinds: vec![EffectKind::DbWrite],
            },
        })
    );
    assert_eq!(
        policy.rules[5].check,
        Some(RuleCheck::Syntax {
            rule: SyntaxCheck::BlankLineAfterIf,
        })
    );
}

#[test]
fn invalid_rule_checks_are_rejected_with_exact_paths() {
    let bad = |check: &str, extra: &str| {
        let yaml = format!(
            "schema_version: 1\nrules:\n  - id: R-1\n    version: 1\n    title: T\n    kind: invariant\n    required: true\n    severity_on_violation: medium\n    owner: team\n    statement: S\n{extra}    check:\n{check}"
        );
        repo_errors(&with(PolicyFiles::default(), ".sych/rules.yaml", &yaml))
    };

    let empty_edge = bad(
        "      kind: forbid_edge\n      from: []\n      to: [\"a\"]\n",
        "",
    );
    assert_eq!(empty_edge[0].path, "rules[0].check.from", "{empty_edge:?}");

    let bad_lang = bad(
        "      kind: forbid_symbol\n      languages: [ruby]\n      symbols: [\"Kernel.exec\"]\n",
        "",
    );
    assert_eq!(
        bad_lang[0].path, "rules[0].check.languages[0]",
        "{bad_lang:?}"
    );

    let empty_sym = bad(
        "      kind: forbid_symbol\n      languages: [rust]\n      symbols: [\"  \"]\n",
        "",
    );
    assert_eq!(
        empty_sym[0].path, "rules[0].check.symbols[0]",
        "{empty_sym:?}"
    );

    let empty_tx = bad(
        "      kind: effect\n      rule:\n        kind: require_transaction\n",
        "",
    );
    assert_eq!(empty_tx[0].path, "rules[0].check.rule", "{empty_tx:?}");

    let empty_companion = bad(
        "      kind: effect\n      rule:\n        kind: require_companion\n        trigger_effects: [\"db.write\"]\n        required_effects: []\n",
        "",
    );
    assert_eq!(
        empty_companion[0].path, "rules[0].check.rule.required_effects",
        "{empty_companion:?}"
    );

    let unknown_syntax = bad("      kind: syntax\n      rule: no_tabs\n", "");
    assert!(
        unknown_syntax[0].message.contains("unknown variant"),
        "{unknown_syntax:?}"
    );

    let unknown_field = bad(
        "      kind: syntax\n      rule: blank_line_after_if\n      extra: true\n",
        "",
    );
    assert!(
        unknown_field[0].message.contains("unknown field `extra`"),
        "{unknown_field:?}"
    );

    let incompatible_evidence = bad(
        "      kind: syntax\n      rule: blank_line_after_if\n",
        "    acceptance:\n      evidence_kinds: [test]\n",
    );
    assert_eq!(
        incompatible_evidence[0].path, "rules[0].acceptance.evidence_kinds",
        "{incompatible_evidence:?}"
    );
}

#[test]
fn changing_check_requires_a_rule_version_bump_in_policy_diff() {
    let base_rules = format!(
        "{}\n    check:\n      kind: syntax\n      rule: blank_line_after_if\n",
        read("examples/personal/.sych/rules.yaml").trim_end()
    );
    let trusted_files = with(example_policy(), ".sych/rules.yaml", &base_rules);
    let trusted = effective(&trusted_files);

    let diff_errors = |text: &str| {
        policy_diff(
            &trusted.repository,
            &trusted_files,
            &with(trusted_files.clone(), ".sych/rules.yaml", text),
            &trusted.server,
        )
        .head_errors
    };

    // Removing `check:` from NAMING-01 without bumping its version is rejected.
    let removed = read("examples/personal/.sych/rules.yaml");
    let errs = diff_errors(&removed);
    assert!(
        errs.iter()
            .any(|e| e.contains("`NAMING-01` changes its meaning without a version bump")),
        "{errs:?}"
    );

    // Adding `check:` to EFFECT-01 without bumping its version is rejected.
    let added_to_first = base_rules.replacen(
        "  - id: NAMING-01",
        "    check:\n      kind: forbid_symbol\n      languages: [rust]\n      symbols: [\"std::env::var\"]\n  - id: NAMING-01",
        1,
    );
    let errs = diff_errors(&added_to_first);
    assert!(
        errs.iter()
            .any(|e| e.contains("`EFFECT-01` changes its meaning without a version bump")),
        "{errs:?}"
    );

    // Bumping `EFFECT-01` to version 2 makes the `check:` addition valid.
    let bumped = added_to_first.replacen("    version: 1", "    version: 2", 1);
    let ok = diff_errors(&bumped);
    assert!(ok.is_empty(), "{ok:?}");
}
