//! Advisory publication rendering of review-depth routing metadata in EN and RU.

use std::fs;
use std::path::Path;

use sych_core::publication::{SummaryContext, render_summary};
use sych_core::{
    ChangeClass, ReviewDepthMode, ReviewLanguage, ReviewResult, ReviewRouting, SkippedCheck, decode,
};

fn fixture_result() -> ReviewResult {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/core/v1/review-result.json");
    decode(&fs::read_to_string(path).expect("read")).expect("result")
}

fn ctx() -> SummaryContext<'static> {
    SummaryContext {
        marker: "sych:summary:7",
        repo: Some("acme/shop"),
        head_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        base_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        result_url: Some(
            "https://sych.example/ui/runs/01900000-0000-7000-8000-000000000001".into(),
        ),
        duration_seconds: Some(42),
        earlier: &[],
    }
}

#[test]
fn routing_mode_reason_and_skipped_checks_appear_in_both_languages() {
    let mut r = fixture_result();
    r.routing = Some(ReviewRouting {
        selected_mode: ReviewDepthMode::Standard,
        requested_mode: Some(ReviewDepthMode::DeepVerification),
        reason: "branch rule `main` defaults to deep_verification; verification unavailable; fell back to standard".into(),
        target_branch: Some("main".into()),
        head_branch: Some("feat/auth".into()),
        matched_branch_rule: Some("main".into()),
        matched_change_classes: vec![ChangeClass::Auth],
        effective_budget: None,
        skipped_checks: vec![
            SkippedCheck {
                check: "execution_profiles".into(),
                reason: "execution is disabled on this server".into(),
                degraded: true,
            },
            SkippedCheck {
                check: "semantic_lsp".into(),
                reason: "semantic analysis disabled".into(),
                degraded: false,
            },
        ],
        escalated: true,
        budget_exhausted: false,
        verification_fallback: true,
    });
    for (lang, mode_label, from_label, skip_label) in [
        (ReviewLanguage::En, "Mode", "from", "Skipped checks"),
        (
            ReviewLanguage::Ru,
            "Режим",
            "вместо",
            "Пропущенные проверки",
        ),
    ] {
        r.language = lang;
        let text = render_summary(&r, &[], &ctx());
        assert!(
            text.contains(&format!(
                "> {mode_label}: `standard` ({from_label} `deep_verification`)"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "> {skip_label}: `execution_profiles` (execution is disabled on this server); `semantic_lsp`"
            )),
            "{text}"
        );
    }
}
