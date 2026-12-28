use super::*;

fn base_prompt() -> Prompt {
    Prompt {
        template: "t@1".into(),
        role: "r".into(),
        output_contract: "c".into(),
        rules: vec!["base".into()],
        task: "task".into(),
        data: vec![DataBlock {
            label: "ref-1".into(),
            content: "code".into(),
        }],
    }
}

#[test]
fn untouched_paths_leave_prompt_identical_for_checkpoint_reuse() {
    let prior = PriorRevisionContext {
        prior_findings: vec![PriorFindingSummary {
            suggestion_id: None,
            finding_id: None,
            run_id: None,
            review_revision: Some(1),
            fingerprint: None,
            comment_id: None,
            comment_url: None,
            category: FindingCategory::Defect,
            rule_id: None,
            path: "src/go_bun.rs".into(),
            start_line: Some(10),
            end_line: Some(15),
            title: "Do not emit dangling join table".into(),
            suggested_action: "Skip join tables without parent".into(),
        }],
        dismissed_findings: vec![DismissedFindingSummary {
            category: FindingCategory::Defect,
            rule_id: None,
            path: Some("src/collect.rs".into()),
            start_line: Some(120),
            end_line: Some(125),
            title: "ORM-only repo".into(),
            rationale: Some("intentional".into()),
        }],
        repository_dismissals: Vec::new(),
    };
    let prompt = base_prompt();
    assert_eq!(
        with_prior_revision(
            prompt.clone(),
            &prior,
            &["src/other.rs"],
            &[],
            HistoryRole::Reviewer
        ),
        prompt
    );
}

#[test]
fn matching_paths_attach_sanitized_prior_and_dismissed_blocks() {
    let prior = PriorRevisionContext {
        prior_findings: vec![PriorFindingSummary {
            suggestion_id: None,
            finding_id: None,
            run_id: None,
            review_revision: Some(1),
            fingerprint: None,
            comment_id: None,
            comment_url: None,
            category: FindingCategory::Defect,
            rule_id: None,
            path: "src/go_bun.rs".into(),
            start_line: Some(10),
            end_line: Some(15),
            title: "Skip dangling\u{202e} join table\nnow".into(),
            suggested_action: "Guard parent table".into(),
        }],
        dismissed_findings: vec![DismissedFindingSummary {
            category: FindingCategory::RuleViolation,
            rule_id: Some("TEST-INTEGRITY".into()),
            path: Some("tests/db.rs".into()),
            start_line: Some(5),
            end_line: Some(7),
            title: "TEST-INTEGRITY violated".into(),
            rationale: Some("opt-in\u{1b}[31m postgres test".into()),
        }],
        repository_dismissals: Vec::new(),
    };
    let reviewer = with_prior_revision(
        base_prompt(),
        &prior,
        &["src/go_bun.rs", "tests/db.rs"],
        &["TEST-INTEGRITY"],
        HistoryRole::Reviewer,
    );
    assert_eq!(reviewer.data.len(), 3);
    assert!(
        reviewer.data[1]
            .content
            .contains("Skip dangling join table now")
    );
    assert!(
        reviewer.data[2]
            .content
            .contains("opt-in[31m postgres test")
    );
    assert!(reviewer.rules.iter().any(|r| r == REVIEWER_PRIOR_RULE));
    assert!(reviewer.rules.iter().any(|r| r == REVIEWER_DISMISSED_RULE));

    let verifier = with_prior_revision(
        base_prompt(),
        &prior,
        &["src/go_bun.rs"],
        &[],
        HistoryRole::Verifier,
    );
    assert_eq!(verifier.data.len(), 2);
    assert!(verifier.rules.iter().any(|r| r == VERIFIER_PRIOR_RULE));
    assert!(!verifier.rules.iter().any(|r| r == VERIFIER_DISMISSED_RULE));
}

fn dismissal(path: &str, title: &str, rationale: &str) -> DismissedFindingSummary {
    DismissedFindingSummary {
        category: FindingCategory::Defect,
        rule_id: None,
        path: Some(path.into()),
        start_line: Some(3),
        end_line: Some(4),
        title: title.into(),
        rationale: Some(rationale.into()),
    }
}

fn hash(prompt: &Prompt) -> crate::Sha256Digest {
    crate::canonical_sha256(&prompt.messages(crate::Redactor::builtin())).expect("hash")
}

#[test]
fn other_changes_dismissals_reach_only_their_files_after_this_changes_own() {
    let own = dismissal(
        "src/a.rs",
        "Unchecked index",
        "bounds checked by the caller",
    );
    let other = dismissal(
        "src/foo.rs",
        "Lock held across await",
        "the guard is dropped first",
    );
    let with_other = PriorRevisionContext {
        dismissed_findings: vec![own.clone()],
        repository_dismissals: vec![other],
        ..PriorRevisionContext::default()
    };
    let without_other = PriorRevisionContext {
        dismissed_findings: vec![own],
        ..PriorRevisionContext::default()
    };
    let attach = |prior: &PriorRevisionContext, path: &str, role| {
        with_prior_revision(base_prompt(), prior, &[path], &[], role)
    };

    // A unit on neither file, and one on this change's own dismissal only, hash as before.
    for path in ["src/other.rs", "src/a.rs"] {
        assert_eq!(
            hash(&attach(&with_other, path, HistoryRole::Reviewer)),
            hash(&attach(&without_other, path, HistoryRole::Reviewer)),
            "{path}"
        );
    }
    assert_eq!(
        hash(&attach(&with_other, "src/other.rs", HistoryRole::Verifier)),
        hash(&base_prompt())
    );

    let reviewer = attach(&with_other, "src/foo.rs", HistoryRole::Reviewer);
    assert_eq!(reviewer.data.len(), 2);
    assert_eq!(reviewer.data[1].label, REPOSITORY_DISMISSED_LABEL);
    assert!(
        reviewer.data[1].content.contains(
            "src/foo.rs:3-4: Lock held across await | rationale: the guard is dropped first"
        ),
        "{}",
        reviewer.data[1].content
    );
    assert!(
        reviewer
            .rules
            .iter()
            .any(|r| r == REVIEWER_REPOSITORY_DISMISSED_RULE)
    );
    assert!(!reviewer.rules.iter().any(|r| r == REVIEWER_DISMISSED_RULE));
    let verifier = attach(&with_other, "src/foo.rs", HistoryRole::Verifier);
    assert!(
        verifier
            .rules
            .iter()
            .any(|r| r == VERIFIER_REPOSITORY_DISMISSED_RULE)
    );
}

#[test]
fn other_changes_dismissals_share_the_bound_and_come_last() {
    let prior = PriorRevisionContext {
        dismissed_findings: (0..MAX_ENTRIES - 1)
            .map(|i| dismissal("src/foo.rs", &format!("own {i}"), "no"))
            .collect(),
        repository_dismissals: vec![
            dismissal("src/foo.rs", "newest elsewhere", "fine"),
            dismissal("src/foo.rs", "older elsewhere", "fine"),
        ],
        ..PriorRevisionContext::default()
    };
    let prompt = with_prior_revision(
        base_prompt(),
        &prior,
        &["src/foo.rs"],
        &[],
        HistoryRole::Reviewer,
    );
    let lines = |i: usize| prompt.data[i].content.lines().count();
    assert_eq!((lines(1), lines(2)), (MAX_ENTRIES - 1, 1));
    assert!(prompt.data[2].content.contains("newest elsewhere"));
}
