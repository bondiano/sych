use std::collections::BTreeMap;

use super::*;
use crate::{
    ChangeStatus, CodeRef, ContentKind, Coverage, DiffManifest, EvidenceManifestId,
    ExecutionOutcome, FileChange, FileSide, Finding, FindingCategory, FindingId, GitHashAlgorithm,
    GitObjectId, Lifecycle, PolicySnapshotId, Provenance, Recommendation, ResultId, ReviewLanguage,
    ReviewResult, RunFacts, RunId, SchemaVersion, ScopeManifest, Severity, SourceSide,
    SourceSnapshotId, Support, Timestamp, UsageSummary, derived_uuid, sha256,
};

fn oid(n: u8) -> GitObjectId {
    GitObjectId::new(GitHashAlgorithm::Sha1, &format!("{n:02x}").repeat(20)).expect("oid")
}

fn file(path: &str, lines: u32, id: u8) -> FileChange {
    FileChange {
        status: ChangeStatus::Added,
        generated: false,
        generated_claim: false,
        old: None,
        new: Some(FileSide {
            path: path.parse().expect("path"),
            mode: "100644".into(),
            oid: oid(id),
            content: ContentKind::Text,
            line_count: Some(lines),
        }),
        similarity: None,
        hunks: Vec::new(),
        limitations: Vec::new(),
    }
}

fn manifest(files: Vec<FileChange>) -> DiffManifest {
    DiffManifest {
        schema_version: SchemaVersion,
        method: "test".into(),
        diff_base: oid(0),
        head: oid(1),
        files,
        omissions: Vec::new(),
    }
}

#[test]
fn selection_is_deterministic_covers_every_crate_and_excludes_vendored_and_secrets() {
    let mut secret = file(".env", 10, 10);
    secret.limitations.push("SECRET_PATH".into());
    let mut generated_file = file("src/gen.rs", 200, 11);
    generated_file.generated = true;
    let m = manifest(vec![
        file("crates/a/src/hot.rs", 300, 1),
        file("crates/a/src/second.rs", 250, 2),
        file("crates/b/src/lib.rs", 120, 3),
        file("crates/c/src/lib.rs", 90, 4),
        file("vendor/third/lib.rs", 500, 5),
        file("Cargo.lock", 1000, 6),
        file("docs/guide.md", 400, 7),
        secret,
        generated_file,
    ]);
    let mut churn = BTreeMap::new();
    churn.insert(
        "crates/a/src/hot.rs".to_owned(),
        FileChurn {
            commits: 10,
            fix_commits: 4,
        },
    );
    churn.insert(
        "crates/a/src/second.rs".to_owned(),
        FileChurn {
            commits: 8,
            fix_commits: 3,
        },
    );
    let mut static_findings = BTreeMap::new();
    static_findings.insert(
        "crates/b/src/lib.rs".to_owned(),
        StaticFileSignal {
            total: 2,
            severe: 2,
        },
    );
    let mut scip = BTreeMap::new();
    scip.insert(
        "crates/c/src/lib.rs".to_owned(),
        ScipFileSignal {
            fan_in: 5,
            tested: false,
        },
    );
    let prev = BTreeMap::new();
    let input = SelectionInput {
        manifest: &m,
        churn: &churn,
        static_findings: &static_findings,
        scip: &scip,
        fixture_paths: &[],
        previous_reviewed: &prev,
        continued_from: None,
        window_days: DEFAULT_CHURN_WINDOW_DAYS,
        max_units: 3,
    };

    let first = select(&input);
    let second = select(&input);
    assert_eq!(first, second);

    // Every crate gets one unit despite crates/a having the two hottest files.
    let picked: Vec<&str> = first
        .meta
        .selected
        .iter()
        .map(|s| s.path.as_str())
        .collect();
    assert_eq!(
        picked,
        [
            "crates/a/src/hot.rs",
            "crates/b/src/lib.rs",
            "crates/c/src/lib.rs",
        ]
    );
    assert!(first.meta.selected.iter().all(|s| s.breadth_pick));
    assert!(
        first
            .excluded
            .iter()
            .any(|g| g.path.as_str() == "vendor/third/lib.rs" && g.reason == "VENDORED")
    );
    assert!(
        first
            .excluded
            .iter()
            .any(|g| g.path.as_str() == "Cargo.lock" && g.reason == "GENERATED")
    );
    assert!(
        first
            .unreviewed
            .iter()
            .any(|g| g.path.as_str() == ".env" && g.reason == "SECRET_PATH")
    );
    assert!(first.unreviewed.iter().any(|g| {
        g.path.as_str() == "crates/a/src/second.rs"
            && g.reason.starts_with("PROJECT_UNSELECTED (rank #")
    }));
}

#[test]
fn continuation_skips_unchanged_reviewed_files_and_picks_next_ranked() {
    let m = manifest(vec![
        file("crates/a/src/first.rs", 300, 1),
        file("crates/a/src/second.rs", 250, 2),
        file("crates/b/src/changed.rs", 120, 3),
    ]);
    let prev_run = RunId(derived_uuid(&["run", "prev"]));
    let mut prev = BTreeMap::new();
    prev.insert(
        "crates/a/src/first.rs".parse().expect("path"),
        (oid(1), prev_run),
    );
    // Blob changed from 99 to 3, so this file must be eligible again.
    prev.insert(
        "crates/b/src/changed.rs".parse().expect("path"),
        (oid(99), prev_run),
    );
    let empty_churn = BTreeMap::new();
    let empty_static = BTreeMap::new();
    let empty_scip = BTreeMap::new();
    let out = select(&SelectionInput {
        manifest: &m,
        churn: &empty_churn,
        static_findings: &empty_static,
        scip: &empty_scip,
        fixture_paths: &[],
        previous_reviewed: &prev,
        continued_from: Some(prev_run),
        window_days: 90,
        max_units: 2,
    });

    assert_eq!(out.meta.carried_forward.len(), 1);
    assert_eq!(
        out.meta.carried_forward[0].path.as_str(),
        "crates/a/src/first.rs"
    );
    let picked: Vec<&str> = out.meta.selected.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        picked,
        ["crates/a/src/second.rs", "crates/b/src/changed.rs"]
    );
    assert_eq!(out.unreviewed, []);
}

fn sample_finding() -> Finding {
    Finding {
        id: FindingId(derived_uuid(&["finding", "f1"])),
        category: FindingCategory::Defect,
        severity: Severity::High,
        support: Support::SemanticArgument,
        title: "Missing retry check".into(),
        explanation: "Retrying client errors".into(),
        triggering_conditions: Vec::new(),
        consequence: "Infinite retries on 400".into(),
        anchors: vec![CodeRef {
            snapshot_id: SourceSnapshotId(sha256(b"snap")),
            side: SourceSide::Head,
            path: "src/client.rs".parse().expect("path"),
            blob_oid: oid(1),
            start_line: 10,
            end_line: 12,
            content_sha256: sha256(b"code"),
        }],
        evidence_ids: Vec::new(),
        rule_id: None,
        obligation_ids: Vec::new(),
        suggested_action: "Check is_server_error".into(),
        validation_expectation: "Test 400".into(),
        fingerprint: sha256(b"fp1"),
        predecessor_finding_id: None,
        lifecycle: Lifecycle::Open,
        scope: "src/client.rs".into(),
        limitations: Vec::new(),
        suggested_change: None,
        also: Vec::new(),
        proposed_by: Vec::new(),
        invariant: None,
        kept_check: None,
        revision_link: None,
    }
}

fn sample_result(finding: Finding) -> ReviewResult {
    ReviewResult {
        schema_version: SchemaVersion,
        result_id: ResultId(derived_uuid(&["res", "1"])),
        run_id: RunId(derived_uuid(&["run", "1"])),
        review_revision: 1,
        parent_result_id: None,
        source_snapshot_id: SourceSnapshotId(sha256(b"snap")),
        policy_snapshot_id: PolicySnapshotId(sha256(b"pol")),
        evidence_manifest_id: EvidenceManifestId(derived_uuid(&["ev", "1"])),
        scope_manifest: ScopeManifest {
            revision: 1,
            units: Vec::new(),
            required_obligation_ids: Vec::new(),
            requested_profiles: Vec::new(),
            excluded: Vec::new(),
        },
        execution_outcome: ExecutionOutcome::PlanExecuted,
        coverage: Coverage::Partial,
        recommendation: Recommendation::AttentionRequired,
        findings: vec![finding],
        obligations: Vec::new(),
        unresolved_questions: Vec::new(),
        excluded_or_unreviewed: Vec::new(),
        rejected_candidates: Vec::new(),
        unresolved_candidates: Vec::new(),
        blocked_by: Vec::new(),
        usage_summary: UsageSummary::default(),
        created_at: Timestamp::now(),
        provenance: Provenance {
            engine_version: "0.3.0".into(),
            model_adapters: vec!["cheap_api:test".into()],
        },
        language: ReviewLanguage::En,
        target: None,
        routing: None,
        project_history: None,
        project_review: None,
        kept_check_results: Vec::new(),
        requirements_check: None,
        revision_continuity: None,
    }
}

#[test]
fn synthesis_validation_keeps_only_known_finding_ids_and_drops_ungrounded_themes() {
    let finding = sample_finding();
    let result = sample_result(finding.clone());
    let meta = ProjectReviewMeta {
        window_days: 90,
        max_units: 8,
        continued_from: None,
        selected: Vec::new(),
        carried_forward: Vec::new(),
        synthesis: None,
    };
    let (prompt, map) = synthesis_prompt(&result, &RunFacts::default(), &meta);
    assert_eq!(prompt.template, PROJECT_SYNTHESIS);
    assert_eq!(map.get("f-1"), Some(&finding.id));

    let validated = validate_synthesis(
        ProjectSynthesisDraft {
            summary: "Fix retry classification first.".into(),
            themes: vec![
                SynthesisThemeDraft {
                    title: "Hallucinated theme".into(),
                    priority: 1,
                    finding_ids: vec!["f-99".into()],
                    recommendation: "Should be dropped.".into(),
                },
                SynthesisThemeDraft {
                    title: "HTTP retry handling".into(),
                    priority: 2,
                    finding_ids: vec!["f-1".into(), "f-1".into(), "f-42".into()],
                    recommendation: "Fix client retry condition first.".into(),
                },
            ],
        },
        &map,
    );
    assert!(validated.advisory);
    assert_eq!(validated.dropped_citations, 2);
    assert_eq!(validated.themes.len(), 1);
    assert_eq!(validated.themes[0].priority, 1);
    assert_eq!(validated.themes[0].finding_ids, [finding.id]);
}

#[test]
fn project_prompts_omit_change_framing_and_allow_nits_on_existing_code() {
    use crate::analysis::{Context, expansion, prompts};

    let ctx = Context::new(ReviewLanguage::En);
    let disc = prompts::project_discovery(&ctx, "crates/a/src/lib.rs");
    assert_eq!(disc.template, prompts::PROJECT_DISCOVERY);
    let disc_rules = disc.rules.join("\n");
    assert!(!disc.task.contains("the change"), "{}", disc.task);
    assert!(!disc.task.contains("BASE"), "{}", disc.task);
    assert!(!disc_rules.contains("Code the change does not touch gets no nits."));
    assert!(disc_rules.contains("Defects come first"));
    assert!(disc_rules.contains("improvements and nits on existing code are welcome"));

    let exp = expansion::project_expansion(&ctx, "crates/a/src/lib.rs", &[]);
    assert_eq!(exp.template, expansion::PROJECT_EXPANSION);
    assert!(!exp.task.contains("the change"));
    assert!(!exp.rules.join("\n").contains("removed BASE lines"));
}

#[test]
fn product_code_outranks_lint_noisy_migrations_agent_scripts_and_docs() {
    let m = manifest(vec![
        file("crates/store/migrations/0001_init.sql", 350, 1),
        file("crates/store/src/lib.rs", 260, 2),
        file(".agents/skills/feod/scripts/feod.mjs", 7500, 3),
        file(".agents/skills/x/lib.umd.js", 500, 4),
        file("justfile", 120, 5),
        file("docs/ANALYSIS.md", 400, 6),
        file("lib/app_a/worker.ex", 180, 7),
        file("lib/app_b/router.ex", 180, 8),
    ]);
    let mut churn = BTreeMap::new();
    churn.insert(
        "docs/ANALYSIS.md".to_owned(),
        FileChurn {
            commits: 25,
            fix_commits: 10,
        },
    );
    churn.insert(
        "justfile".to_owned(),
        FileChurn {
            commits: 12,
            fix_commits: 2,
        },
    );
    let mut static_findings = BTreeMap::new();
    static_findings.insert(
        "crates/store/migrations/0001_init.sql".to_owned(),
        StaticFileSignal {
            total: 300,
            severe: 0,
        },
    );
    static_findings.insert(
        ".agents/skills/feod/scripts/feod.mjs".to_owned(),
        StaticFileSignal {
            total: 15,
            severe: 0,
        },
    );
    let empty_scip = BTreeMap::new();
    let empty_prev = BTreeMap::new();
    let out = select(&SelectionInput {
        manifest: &m,
        churn: &churn,
        static_findings: &static_findings,
        scip: &empty_scip,
        fixture_paths: &[],
        previous_reviewed: &empty_prev,
        continued_from: None,
        window_days: 90,
        max_units: 3,
    });
    let picked: Vec<&str> = out.meta.selected.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        picked,
        [
            "crates/store/src/lib.rs",
            "lib/app_a/worker.ex",
            "lib/app_b/router.ex",
        ],
        "product source buckets must beat noisy migrations, dot-dir scripts, justfile and docs"
    );
    assert!(
        out.excluded
            .iter()
            .any(|g| g.path.as_str() == ".agents/skills/x/lib.umd.js" && g.reason == "GENERATED")
    );
}
