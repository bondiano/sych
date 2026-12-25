use std::collections::BTreeMap;

use super::*;
use crate::config::{EffectiveConfig, PolicyFiles, PolicyInput, REPO_CONFIG_FILE, ServerInput};

#[test]
fn settings_default_preserves_no_execution_boundary_and_omits_from_policy() {
    let settings = InvariantSettings::default();
    assert!(settings.is_default());
    assert!(settings.enabled);
    assert!(!settings.required);
    assert_eq!(settings.verify_mode, InvariantVerifyMode::StaticOnly);
    assert_eq!(settings.domains.len(), 3);
    assert_eq!(settings.max_cases, 6);
    assert_eq!(settings.max_attempts, None);
    assert_eq!(settings.max_cost_micro_usd, None);
    assert_eq!(settings.timeout_seconds, None);
    assert_eq!(settings.effective_max_attempts(), 4);
    assert_eq!(settings.effective_max_cost_micro_usd(), 100_000);
    assert_eq!(settings.effective_timeout_seconds(), 120);
}

#[test]
fn default_settings_validate_against_tight_server_budgets() {
    let server_yaml = "\
schema_version: 1
mode: personal
budgets:
  analysis:
    max_attempts: 1
    max_cost_micro_usd: 20
    active_deadline_seconds: 10
";
    let repo_yaml = "schema_version: 1\n";
    let files = PolicyFiles {
        files: BTreeMap::from([(
            REPO_CONFIG_FILE.parse().expect("policy path"),
            repo_yaml.as_bytes().to_vec(),
        )]),
        ..PolicyFiles::default()
    };
    EffectiveConfig::build(
        &ServerInput {
            origin: "sych.yaml",
            text: Some(server_yaml),
        },
        &PolicyInput {
            origin: "main@abc",
            files: &files,
        },
    )
    .expect("default invariants must not reject tight server ceilings");
}

#[test]
fn settings_validate_enforces_positive_bounds_and_server_ceilings() {
    let server_yaml = "\
schema_version: 1
mode: personal
budgets:
  analysis:
    max_attempts: 3
    max_cost_micro_usd: 50000
    active_deadline_seconds: 60
";
    let repo_yaml = "\
schema_version: 1
invariants:
  enabled: true
  domains: []
  max_cases: 0
  max_attempts: 5
  max_cost_micro_usd: 80000
  timeout_seconds: 90
  verification_profile: \"   \"
";
    let files = PolicyFiles {
        files: BTreeMap::from([(
            REPO_CONFIG_FILE.parse().expect("policy path"),
            repo_yaml.as_bytes().to_vec(),
        )]),
        ..PolicyFiles::default()
    };
    let errs = EffectiveConfig::build(
        &ServerInput {
            origin: "sych.yaml",
            text: Some(server_yaml),
        },
        &PolicyInput {
            origin: "main@abc",
            files: &files,
        },
    )
    .expect_err("invalid invariant settings must fail validation");
    let paths: Vec<&str> = errs.iter().map(|e| e.path.as_str()).collect();
    for expected in [
        "invariants.domains",
        "invariants.max_cases",
        "invariants.verification_profile",
        "invariants.max_attempts",
        "invariants.max_cost_micro_usd",
        "invariants.timeout_seconds",
    ] {
        assert!(
            paths.contains(&expected),
            "missing `{expected}` in {paths:?}"
        );
    }
}
