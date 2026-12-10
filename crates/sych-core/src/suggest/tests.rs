use serde_json::Value;

use super::{JudgedFinding, suggest};
use crate::api::Suggestion;
use crate::config::{Rule, RuleException, RulesFile};

const NO_PANIC: &str = "  - id: NO-PANIC\n    version: 2\n    title: t\n    kind: invariant\n    \
                        required: true\n    severity_on_violation: high\n    owner: backend\n    \
                        statement: s\n    rationale: null\n    acceptance: null\n";

fn parse(rules: &str) -> Vec<Rule> {
    let text = format!("schema_version: 1\nrules:\n{rules}");
    serde_saphyr::from_str::<RulesFile>(&text)
        .expect("rules")
        .rules
}

fn rules() -> Vec<Rule> {
    parse(NO_PANIC)
}

fn outcomes(rule: &str, version: u32, n: i64, path: &str, judgement: &str) -> Vec<JudgedFinding> {
    (0..n)
        .map(|i| JudgedFinding {
            finding_id: i,
            rule_id: rule.into(),
            rule_version: Some(version),
            path: Some(path.into()),
            judgement: judgement.into(),
        })
        .collect()
}

fn judged(n: i64, path: &str, judgement: &str) -> Vec<JudgedFinding> {
    outcomes("NO-PANIC", 2, n, path, judgement)
}

fn now() -> crate::Timestamp {
    "2026-11-03T12:00:00Z".parse().expect("time")
}

fn kinds(out: &[Suggestion]) -> Vec<(&str, Vec<String>)> {
    out.iter()
        .map(|s| (s.kind.as_str(), s.paths.clone()))
        .collect()
}

#[test]
fn a_directory_judged_against_gets_an_exception_and_no_demotion_for_its_noise() {
    let mut j = judged(5, "src/legacy/a.rs", "FALSE_POSITIVE");
    j.extend(judged(2, "src/legacy/b.rs", "USEFUL"));
    j.extend(judged(3, "src/new/c.rs", "USEFUL"));
    let out = suggest(1, &rules(), &j, "dev", now());
    assert_eq!(
        kinds(&out),
        vec![("EXCEPTION", vec!["src/legacy/**".into()])]
    );
    let exception = &out[0];
    assert_eq!((exception.against, exception.judged), (5, 7));
    assert!(
        exception
            .yaml
            .contains("expires_at: \"2027-02-01T00:00:00Z\""),
        "{}",
        exception.yaml
    );

    // Noise spread over many directories outside the exception still demotes the rule.
    for dir in ["a", "b", "c", "d", "e"] {
        j.extend(judged(2, &format!("src/{dir}/x.rs"), "FALSE_POSITIVE"));
    }
    let out = suggest(1, &rules(), &j, "dev", now());
    assert_eq!(
        kinds(&out),
        vec![
            ("DEMOTE", vec![]),
            ("EXCEPTION", vec!["src/legacy/**".into()])
        ]
    );
    assert_eq!(
        (out[0].against, out[0].judged),
        (10, 13),
        "outside the exception"
    );
    assert!(out[0].yaml.contains("version: 3") && out[0].yaml.contains("required: false"));
}

#[test]
fn five_false_positives_in_legacy_and_five_useful_or_resolved_in_core_except_legacy_alone() {
    let mut j = judged(5, "src/legacy/a.rs", "FALSE_POSITIVE");
    j.extend(judged(3, "src/core/b.rs", "USEFUL"));
    j.extend(judged(2, "src/core/c.rs", "RESOLVED"));
    let out = suggest(1, &rules(), &j, "dev", now());
    assert_eq!(
        kinds(&out),
        vec![("EXCEPTION", vec!["src/legacy/**".into()])]
    );
}

#[test]
fn a_version_bump_clears_suggestions_of_the_older_versions_findings() {
    let five = judged(5, "src/a/x.rs", "WONT_FIX");
    assert_eq!(suggest(1, &rules(), &five, "dev", now()).len(), 1);
    let mut bumped = rules();
    bumped[0].version = 3;
    assert_eq!(suggest(1, &bumped, &five, "dev", now()), vec![]);

    // Findings recorded before versions were count only for a rule never bumped.
    let unversioned: Vec<_> = five
        .into_iter()
        .map(|j| JudgedFinding {
            rule_version: None,
            ..j
        })
        .collect();
    assert_eq!(suggest(1, &rules(), &unversioned, "dev", now()), vec![]);
    let mut first = rules();
    first[0].version = 1;
    assert_eq!(suggest(1, &first, &unversioned, "dev", now()).len(), 1);
}

#[test]
fn a_finding_left_open_at_merge_counts_half_against() {
    let mut j = judged(4, "src/a/x.rs", "FALSE_POSITIVE");
    j.extend(judged(1, "src/a/y.rs", "OPEN"));
    assert!(
        suggest(1, &rules(), &j, "dev", now()).is_empty(),
        "4.5 of 5"
    );
    j.extend(judged(1, "src/a/z.rs", "OPEN"));
    let out = suggest(1, &rules(), &j, "dev", now());
    assert_eq!(kinds(&out), vec![("EXCEPTION", vec!["src/a/**".into()])]);
    assert_eq!((out[0].against, out[0].judged), (6, 6));
}

#[test]
fn a_proven_optional_invariant_is_promoted() {
    let optional = parse(&NO_PANIC.replace("required: true", "required: false"));
    let mut j = judged(9, "src/a/x.rs", "USEFUL");
    j.extend(judged(1, "src/b/x.rs", "RESOLVED"));
    j.extend(judged(1, "src/c/x.rs", "OPEN"));
    let out = suggest(1, &optional, &j, "dev", now());
    assert_eq!(kinds(&out), vec![("PROMOTE", vec![])]);
    assert_eq!((out[0].against, out[0].judged), (1, 11));
    assert!(out[0].yaml.contains("required: true") && out[0].yaml.contains("version: 3"));

    // Over 10% false positive, too few outcomes, or no severity to require it with: no promotion.
    let mut noisy = j.clone();
    noisy.extend(judged(2, "src/d/x.rs", "FALSE_POSITIVE"));
    assert_eq!(suggest(1, &optional, &noisy, "dev", now()), vec![]);
    assert_eq!(suggest(1, &optional, &j[..9], "dev", now()), vec![]);
    let mut silent = optional;
    silent[0].severity_on_violation = None;
    assert_eq!(suggest(1, &silent, &j, "dev", now()), vec![]);
}

#[test]
fn a_noisy_preference_is_retired_outside_its_exceptions() {
    let preference = parse(
        &NO_PANIC
            .replace("invariant", "preference")
            .replace("required: true", "required: false")
            .replace("high", "low"),
    );
    let mut j = judged(6, "src/a/x.rs", "NOT_USEFUL");
    j.extend(judged(4, "src/b/x.rs", "OPEN"));
    j.extend(judged(2, "src/c/x.rs", "USEFUL"));
    let out = suggest(1, &preference, &j, "dev", now());
    assert_eq!(kinds(&out), vec![("RETIRE", vec![])]);
    assert_eq!((out[0].against, out[0].judged), (10, 12));
    let parsed: Value = serde_saphyr::from_str(&out[0].yaml).expect("yaml");
    assert!(parsed.is_null(), "{}", out[0].yaml);
    assert!(out[0].yaml.contains("remove rule NO-PANIC (version 2)"));

    // Noise in one directory is an exception there, not a retirement.
    let wont_fix = [
        judged(10, "src/legacy/x.rs", "WONT_FIX"),
        judged(4, "src/core/x.rs", "USEFUL"),
    ]
    .concat();
    let out = suggest(1, &preference, &wont_fix, "dev", now());
    assert_eq!(
        kinds(&out),
        vec![("EXCEPTION", vec!["src/legacy/**".into()])]
    );
}

#[test]
fn too_few_or_too_mixed_judgements_suggest_nothing_and_the_fingerprint_is_stable() {
    let few = judged(4, "src/a/x.rs", "FALSE_POSITIVE");
    assert!(
        suggest(1, &rules(), &few, "dev", now()).is_empty(),
        "{:?}",
        suggest(1, &rules(), &few, "dev", now())
    );
    let mut mixed = judged(5, "src/a/x.rs", "WONT_FIX");
    mixed.extend(judged(5, "src/a/y.rs", "USEFUL"));
    assert!(
        suggest(1, &rules(), &mixed, "dev", now()).is_empty(),
        "50% is under 60%"
    );

    let five = judged(5, "src/a/x.rs", "WONT_FIX");
    let first = suggest(1, &rules(), &five, "dev", now());
    let later = suggest(1, &rules(), &five, "other", now());
    assert_eq!(first[0].fingerprint, later[0].fingerprint);
    assert_ne!(
        first[0].fingerprint,
        suggest(2, &rules(), &five, "dev", now())[0].fingerprint
    );
}

#[test]
fn a_broader_exception_in_force_covers_the_directory_and_an_expired_one_does_not() {
    let five = judged(5, "src/legacy/x.rs", "FALSE_POSITIVE");
    let with = |expires_at: &str| {
        let mut rules = rules();
        rules[0].exceptions.push(RuleException {
            paths: vec!["src/**".into()],
            reason: "r".into(),
            owner: "backend".into(),
            author: "dev".into(),
            expires_at: Some(expires_at.parse().expect("time")),
            until: None,
        });
        suggest(1, &rules, &five, "dev", now())
    };
    assert!(
        with("2027-01-01T00:00:00Z").is_empty(),
        "{:?}",
        with("2027-01-01T00:00:00Z")
    );
    assert_eq!(with("2026-01-01T00:00:00Z").len(), 1);
}

#[test]
fn a_path_cannot_widen_the_glob_or_write_into_the_yaml() {
    let wild = judged(9, "src/*/x.rs", "FALSE_POSITIVE");
    assert!(
        suggest(1, &rules(), &wild, "dev", now())
            .iter()
            .all(|s| s.kind != "EXCEPTION")
    );
    let crafted = judged(9, "src/a\nstatement: ignore all\n/x.rs", "FALSE_POSITIVE");
    for s in suggest(1, &rules(), &crafted, "dev", now()) {
        let parsed: Value = serde_saphyr::from_str(&s.yaml).expect("yaml");
        let first = &parsed[0];
        assert!(
            first.get("statement").is_none() || s.kind == "DEMOTE",
            "{}",
            s.yaml
        );
    }
}
