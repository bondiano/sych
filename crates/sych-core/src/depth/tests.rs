use super::*;
use crate::config::{Problems, RepoConfig, ServerConfig, parse_yaml};
use crate::{
    ChangeStatus, ContentKind, DiffManifest, FileChange, FileSide, GitHashAlgorithm, GitObjectId,
    Hunk, SchemaVersion,
};

fn oid(ch: char) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &ch.to_string().repeat(40)).expect("oid")
}

fn manifest(paths: &[(&str, u32, u32)]) -> DiffManifest {
    let files = paths
        .iter()
        .map(|(path, additions, deletions)| FileChange {
            old: Some(FileSide {
                path: path.parse().expect("path"),
                oid: oid('a'),
                mode: "100644".into(),
                line_count: Some(10),
                content: ContentKind::Text,
            }),
            new: Some(FileSide {
                path: path.parse().expect("path"),
                oid: oid('b'),
                mode: "100644".into(),
                line_count: Some(12),
                content: ContentKind::Text,
            }),
            status: ChangeStatus::Modified,
            similarity: None,
            hunks: vec![Hunk {
                old_start: 1,
                old_lines: *deletions,
                new_start: 1,
                new_lines: *additions,
            }],
            generated: false,
            generated_claim: false,
            limitations: Vec::new(),
        })
        .collect();
    DiffManifest {
        schema_version: SchemaVersion,
        method: "git".into(),
        diff_base: oid('1'),
        head: oid('2'),
        files,
        omissions: Vec::new(),
    }
}

#[test]
fn normalizes_git_branch_refs_and_ignores_shas_and_tags() {
    assert_eq!(normalize_branch_name("main").as_deref(), Some("main"));
    assert_eq!(
        normalize_branch_name("refs/heads/release/2.0").as_deref(),
        Some("release/2.0")
    );
    assert_eq!(
        normalize_branch_name("refs/remotes/origin/main").as_deref(),
        Some("main")
    );
    assert_eq!(
        normalize_branch_name("refs/remotes/upstream/release/v3").as_deref(),
        Some("release/v3")
    );
    assert_eq!(normalize_branch_name("refs/remotes/origin/HEAD"), None);
    assert_eq!(normalize_branch_name("refs/tags/v1.0.0"), None);
    assert_eq!(normalize_branch_name("HEAD"), None);
    assert_eq!(normalize_branch_name(&"a".repeat(40)), None);
    assert_eq!(normalize_branch_name(&"b".repeat(64)), None);
}

#[test]
fn routes_by_branch_and_escalates_monotonically() {
    let yaml = r#"
default_mode: fast_static
branches:
  - match: ["main", "release/**"]
    mode: deep_verification
  - match: ["develop"]
    head_match: ["hotfix/**"]
    mode: deep_verification
  - match: ["feat/**", "develop"]
    mode: fast_static
    budget:
      max_attempts: 4
      max_cost_micro_usd: 100000
escalate:
  - change_classes: [migration, auth]
    to: deep_verification
    budget:
      max_attempts: 10
      max_cost_micro_usd: 500000
  - paths: ["payments/**"]
    to: standard
budgets:
  fast_static:
    max_attempts: 4
    max_cost_micro_usd: 150000
  deep_verification:
    max_attempts: 12
    max_cost_micro_usd: 600000
"#;
    let settings: ReviewDepthSettings = parse_yaml("test.yaml", yaml).expect("settings");
    let server = ServerConfig::engine_default();
    let diff = manifest(&[("src/lib.rs", 10, 2)]);

    // Protected target branch matches first rule -> deep_verification.
    let main_plan = resolve_depth(&DepthInput {
        settings: &settings,
        server_budget: &server.budgets.analysis,
        target_ref: Some("refs/remotes/origin/main"),
        head_ref: Some("feat/ui"),
        manifest: &diff,
        change_classes: &[],
        explicit_depth: None,
        manual_deep: false,
        budget_override: None,
    })
    .expect("plan");
    assert_eq!(
        main_plan.routing.selected_mode,
        ReviewDepthMode::DeepVerification
    );
    assert_eq!(
        main_plan.routing.matched_branch_rule.as_deref(),
        Some("main")
    );
    assert!(!main_plan.routing.escalated);

    // `develop` + `hotfix/auth` matches combined target+head rule.
    let hotfix_plan = resolve_depth(&DepthInput {
        settings: &settings,
        server_budget: &server.budgets.analysis,
        target_ref: Some("develop"),
        head_ref: Some("hotfix/token-refresh"),
        manifest: &diff,
        change_classes: &[],
        explicit_depth: None,
        manual_deep: false,
        budget_override: None,
    })
    .expect("plan");
    assert_eq!(
        hotfix_plan.routing.selected_mode,
        ReviewDepthMode::DeepVerification
    );
    assert_eq!(
        hotfix_plan.routing.matched_branch_rule.as_deref(),
        Some("target:develop, head:hotfix/**")
    );

    // Feature branch stays fast_static with branch budget when no risky class matches.
    let feat_plan = resolve_depth(&DepthInput {
        settings: &settings,
        server_budget: &server.budgets.analysis,
        target_ref: Some("develop"),
        head_ref: Some("feat/button"),
        manifest: &diff,
        change_classes: &[],
        explicit_depth: None,
        manual_deep: false,
        budget_override: None,
    })
    .expect("plan");
    assert_eq!(feat_plan.routing.selected_mode, ReviewDepthMode::FastStatic);
    assert_eq!(feat_plan.effective_budget.max_attempts, Some(4));
    assert_eq!(
        feat_plan.effective_budget.max_cost_micro_usd,
        Some(MicroUsd(100_000))
    );

    // Risk class escalates `develop` to `deep_verification` and applies escalation budget.
    let escalated = resolve_depth(&DepthInput {
        settings: &settings,
        server_budget: &server.budgets.analysis,
        target_ref: Some("develop"),
        head_ref: Some("feat/add-table"),
        manifest: &manifest(&[("migrations/001.sql", 20, 0)]),
        change_classes: &[ChangeClass::Migration],
        explicit_depth: None,
        manual_deep: false,
        budget_override: None,
    })
    .expect("plan");
    assert_eq!(
        escalated.routing.selected_mode,
        ReviewDepthMode::DeepVerification
    );
    assert!(escalated.routing.escalated);
    assert_eq!(escalated.effective_budget.max_attempts, Some(10));
    assert_eq!(
        escalated.effective_budget.max_cost_micro_usd,
        Some(MicroUsd(500_000))
    );

    // Escalation to `standard` never downgrades `main`'s `deep_verification`.
    let no_downgrade = resolve_depth(&DepthInput {
        settings: &settings,
        server_budget: &server.budgets.analysis,
        target_ref: Some("main"),
        head_ref: Some("feat/payments"),
        manifest: &manifest(&[("payments/charge.rs", 15, 3)]),
        change_classes: &[],
        explicit_depth: None,
        manual_deep: false,
        budget_override: None,
    })
    .expect("plan");
    assert_eq!(
        no_downgrade.routing.selected_mode,
        ReviewDepthMode::DeepVerification
    );
    assert!(!no_downgrade.routing.escalated);
}

#[test]
fn budgets_tighten_strictly_inside_server_ceilings() {
    let server = ServerConfig::engine_default();
    let yaml = r"
schema_version: 1
review_depth:
  default_mode: fast_static
  budget:
    max_cost_micro_usd: 999999999
    max_attempts: 50
  branches:
    - mode: fast_static
  escalate:
    - to: deep_verification
";
    let repo: RepoConfig = parse_yaml(".sych/config.yaml", yaml).expect("parse");
    let mut problems = Problems::new(".sych/config.yaml");
    repo.validate(&server, &mut problems);
    let paths: Vec<&str> = problems.errors.iter().map(|e| e.path.as_str()).collect();
    assert!(
        paths.contains(&"review_depth.budget.max_cost_micro_usd"),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"review_depth.budget.max_attempts"),
        "{paths:?}"
    );
    assert!(paths.contains(&"review_depth.branches[0]"), "{paths:?}");
    assert!(paths.contains(&"review_depth.escalate[0]"), "{paths:?}");
}
