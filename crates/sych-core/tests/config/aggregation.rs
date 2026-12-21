//! Validation tests for `models.aggregation` reviewer panels and vote thresholds.

use sych_core::config::ServerConfig;

use super::read;

#[test]
fn aggregation_config_validates_panel_slots_thresholds_and_preserves_unset_hash() {
    let base_text = read("examples/personal/sych.yaml");
    let base = ServerConfig::parse("sych.yaml", &base_text).expect("base valid");
    assert!(base.models.aggregation.is_none());

    let with_agg = |block: &str| {
        base_text.replace(
            "  price_catalog_file: \"config/prices.json\"\n",
            &format!("  aggregation:\n{block}  price_catalog_file: \"config/prices.json\"\n"),
        )
    };

    // Valid evidence panel (same-model repeats + mixed project override).
    let valid_evidence = ServerConfig::parse(
        "sych.yaml",
        &with_agg(
            "    mode: evidence\n    reviewers:\n      - { profile: cheap_api, repeat: 3 }\n    project_reviewers:\n      - { profile: cheap_api }\n      - { profile: premium_astra }\n",
        ),
    )
    .expect("valid evidence panel");
    let agg = valid_evidence.models.aggregation.expect("aggregation");
    assert_eq!(agg.change_slots(), ["cheap_api", "cheap_api", "cheap_api"]);
    assert_eq!(agg.project_slots(), ["cheap_api", "premium_astra"]);

    // Valid vote_then_evidence panel.
    ServerConfig::parse(
        "sych.yaml",
        &with_agg(
            "    mode: vote_then_evidence\n    min_votes: 2\n    reviewers:\n      - { profile: cheap_api }\n      - { profile: premium_astra }\n      - { profile: premium_fable }\n",
        ),
    )
    .expect("valid vote_then_evidence");

    // Invalid: min_votes in evidence mode.
    let err = ServerConfig::parse(
        "sych.yaml",
        &with_agg("    mode: evidence\n    min_votes: 2\n    reviewers:\n      - { profile: cheap_api, repeat: 3 }\n"),
    )
    .expect_err("min_votes disallowed in evidence mode");
    assert!(
        err.iter().any(|e| e.path == "models.aggregation.min_votes"),
        "{err:?}"
    );

    // Invalid: min_votes exceeds panel size.
    let err = ServerConfig::parse(
        "sych.yaml",
        &with_agg("    mode: vote_then_evidence\n    min_votes: 4\n    reviewers:\n      - { profile: cheap_api, repeat: 3 }\n"),
    )
    .expect_err("min_votes > panel size rejected");
    assert!(
        err.iter().any(|e| e.path == "models.aggregation.min_votes"),
        "{err:?}"
    );

    // Invalid: unknown profile and too many expanded slots.
    let err = ServerConfig::parse(
        "sych.yaml",
        &with_agg("    reviewers:\n      - { profile: missing, repeat: 9 }\n"),
    )
    .expect_err("unknown profile and >8 slots rejected");
    assert!(
        err.iter()
            .any(|e| e.path == "models.aggregation.reviewers[0].profile"),
        "{err:?}"
    );
    assert!(
        err.iter().any(|e| e.path == "models.aggregation.reviewers"),
        "{err:?}"
    );
}
