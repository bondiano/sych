//! Golden tests for `#364` inline and summary rendering of linked and unlinked revision advice.

use std::path::{Path, PathBuf};
use std::{env, fs};

use sych_core::publication::{SummaryContext, inline_body, plan, render_summary};
use sych_core::{
    DiffManifest, ReviewLanguage, ReviewResult, RevisionContinuityCounts, RevisionLink,
    RevisionRelation, decode, sha256,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

fn manifest() -> DiffManifest {
    serde_json::from_str(
        &fs::read_to_string(fixture("publication/diff-manifest.json")).expect("read"),
    )
    .expect("manifest")
}

fn result() -> ReviewResult {
    decode(&fs::read_to_string(fixture("core/v1/review-result.json")).expect("read"))
        .expect("result")
}

fn golden(name: &str, text: &str) {
    let path = fixture(&format!("publication/{name}.md"));
    if env::var_os("SYCH_BLESS").is_some() {
        fs::write(&path, text).expect("write");
    }

    assert_eq!(
        fs::read_to_string(&path).unwrap_or_default(),
        text,
        "{} differs; run with SYCH_BLESS=1",
        path.display()
    );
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
fn golden_linked_and_unlinked_revision_advice_comments() {
    let mut unlinked = result();
    let unlinked_inline = inline_body(&unlinked.findings[0], ReviewLanguage::En);
    golden("inline-unlinked-advice", &unlinked_inline);

    let mut regression_finding = unlinked.findings[0].clone();
    regression_finding.title = "Empty-list fallback wipes rows in sync_catalog".into();
    regression_finding.explanation =
        "Returning Vec::new() on timeout feeds store.retain, deleting all persisted entries."
            .into();
    regression_finding.consequence = "Transient upstream outage wipes the local catalog".into();
    regression_finding.suggested_action =
        "Propagate upstream error and abort sync_catalog instead of returning an empty list."
            .into();
    regression_finding.revision_link = Some(RevisionLink {
        relation: RevisionRelation::AdviceRegression,
        prior_finding_id: Some(regression_finding.id),
        prior_run_id: Some(unlinked.run_id),
        prior_review_revision: Some(1),
        prior_fingerprint: Some(sha256(b"rev1-empty-list")),
        prior_title: Some("Return empty list when upstream times out".into()),
        prior_suggested_action: Some("Catch timeout and return Vec::new()".into()),
        prior_comment_id: Some("41001".into()),
        prior_comment_url: Some("https://github.com/acme/shop/pull/7#discussion_r41001".into()),
        reason:
            "Applying the rev 1 empty-list fallback feeds sync_catalog's delete loop on outage."
                .into(),
    });
    let linked_inline = inline_body(&regression_finding, ReviewLanguage::En);
    golden("inline-linked-advice-regression", &linked_inline);

    let mut revised_finding = unlinked.findings[0].clone();
    revised_finding.fingerprint = sha256(b"rev2-acl-ttl");
    revised_finding.title = "Shorten ACL cache TTL after tenant ACLs moved into this cache".into();
    revised_finding.revision_link = Some(RevisionLink {
        relation: RevisionRelation::AdviceRevision,
        prior_finding_id: None,
        prior_run_id: None,
        prior_review_revision: Some(1),
        prior_fingerprint: Some(sha256(b"rev1-ttl-300")),
        prior_title: Some("Increase cache TTL to 300s".into()),
        prior_suggested_action: None,
        prior_comment_id: Some("41002".into()),
        prior_comment_url: Some("https://github.com/acme/shop/pull/7#discussion_r41002".into()),
        reason:
            "HEAD now caches per-tenant ACL entries here, so 300s delays permission revocation."
                .into(),
    });

    unlinked.findings = vec![regression_finding, revised_finding];
    unlinked.revision_continuity = RevisionContinuityCounts::from_findings_auto(&unlinked.findings);
    let planned = plan(&unlinked, &manifest(), &[], &[], true);
    let summary = render_summary(&unlinked, &planned, &ctx());
    golden("summary-linked-revision-advice", &summary);
}
