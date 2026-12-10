use super::*;
use crate::FindingCategory;
use crate::learn::SettledFinding;

const RULES: &str = "schema_version: 1
# Kept as written.
rules:
- id: NO-PANIC
  version: 1
  title: No panics
  kind: invariant
  required: false
  owner: backend
  statement: Library code returns errors.";

fn cluster(id: &str, ids: &[i64]) -> Cluster {
    Cluster {
        id: id.into(),
        category: FindingCategory::Defect,
        glob: "src/db/**".into(),
        words: ["retried".to_owned()].into(),
        findings: ids
            .iter()
            .map(|&i| SettledFinding {
                id: i,
                change_id: i,
                category: FindingCategory::Defect,
                path: "src/db/a.rs".into(),
                title: "Connection error is not retried".into(),
                state: "DISMISSED".into(),
                rationale: Some("the pool retries".into()),
            })
            .collect(),
        changes: ids.len(),
    }
}

fn learned(id: &str) -> LearnedRule {
    LearnedRule {
        id: id.into(),
        title: "Connection retries belong to the pool".into(),
        kind: RuleKind::Preference,
        statement: "Database calls do not retry connection errors\nthemselves.".into(),
        rationale: "The pool retries; see the dismissals.".into(),
        paths: Vec::new(),
    }
}

fn candidate(cluster: &str, ids: &[i64], rule: Option<LearnedRule>) -> Candidate {
    Candidate {
        cluster: cluster.into(),
        finding_ids: ids.to_vec(),
        rule,
        effect: None,
    }
}

fn files(rules: Option<&str>) -> PolicyFiles {
    let mut files = PolicyFiles::default();
    if let Some(text) = rules {
        files
            .files
            .insert(".sych/rules.yaml".parse().expect("path"), text.into());
    }

    files
}

fn run(files: &PolicyFiles, answer: &LearnAnswer) -> Proposal {
    let server = ServerConfig::engine_default();
    let current = RepositoryPolicy::parse(files, &server).expect("current policy");
    propose(
        files,
        &server,
        &current,
        &[cluster("c1", &[1, 2, 3]), cluster("c2", &[4, 5])],
        answer,
    )
}

#[test]
fn valid_candidates_are_appended_after_the_unrelated_content_with_their_provenance() {
    let effect = Candidate {
        effect: Some(LearnedEffect {
            id: "orders.save".into(),
            language: "rust".into(),
            symbol: "OrderRepo::save".into(),
            effect_kind: EffectKind::DbWrite,
        }),
        ..candidate("c2", &[4, 5], None)
    };
    let answer = LearnAnswer {
        candidates: vec![
            candidate("c1", &[3, 1, 9], Some(learned("POOL-RETRY"))),
            effect,
        ],
    };
    let p = run(&files(Some(RULES)), &answer);
    assert_eq!(p.rejected, Vec::<String>::new());
    assert_eq!(
        p.accepted,
        [
            "rule POOL-RETRY from cluster c1 (findings 1, 3)",
            "effect orders.save from cluster c2 (findings 4, 5)"
        ]
    );
    let rules = &p.files[0];
    assert!(rules.after.starts_with(RULES));
    let added = &rules.after[RULES.len()..];
    assert_eq!(
        added,
        "
# derived from findings 1, 3 (sych config learn, cluster c1)
- id: POOL-RETRY
  version: 1
  title: Connection retries belong to the pool
  kind: preference
  required: false
  owner: backend
  applies_to:
    paths:
    - src/db/**
  statement: |-
    Database calls do not retry connection errors
    themselves.
  rationale: The pool retries; see the dismissals.
"
    );
    assert!(
        rules
            .diff()
            .starts_with("--- a/.sych/rules.yaml\n+++ b/.sych/rules.yaml\n@@ -10,0 +11,")
    );
    assert!(
        rules.diff().contains("\n+- id: POOL-RETRY\n"),
        "{}",
        rules.diff()
    );

    let effects = &p.files[1];
    assert_eq!(effects.before, "");
    assert!(
        effects
            .after
            .starts_with("schema_version: 1\neffects:\n  # derived from findings 4, 5"),
        "{}",
        effects.after
    );
    assert!(
        effects
            .diff()
            .starts_with("--- /dev/null\n+++ b/.sych/effects.yaml\n@@ -0,0 +1,")
    );

    // What was written parses back to exactly the current policy plus the two entries.
    let mut written = files(Some(&rules.after));
    written
        .files
        .insert(effects.path.clone(), effects.after.clone().into_bytes());
    let parsed = RepositoryPolicy::parse(&written, &ServerConfig::engine_default()).expect("valid");
    assert_eq!(parsed.rules.len(), 2);
    assert_eq!(
        parsed.rules[1].statement,
        "Database calls do not retry connection errors\nthemselves."
    );
    assert_eq!(parsed.rules[1].applies_to.paths, ["src/db/**"]);
    assert!(!parsed.rules[1].required);
    assert_eq!(parsed.effects[0].matcher.symbol, "OrderRepo::save");
}

#[test]
fn invalid_or_unsupported_candidates_are_reported_and_left_out() {
    let both = Candidate {
        effect: Some(LearnedEffect {
            id: "x".into(),
            language: "rust".into(),
            symbol: "x".into(),
            effect_kind: EffectKind::Other,
        }),
        ..candidate("c1", &[1, 2], Some(learned("BOTH")))
    };
    let answer = LearnAnswer {
        candidates: vec![
            candidate("c9", &[1, 2], Some(learned("UNKNOWN-CLUSTER"))),
            candidate("c1", &[1, 4, 5], Some(learned("OTHER-FINDINGS"))),
            candidate("c1", &[1, 2], Some(learned("lower-case"))),
            candidate("c1", &[1, 2], Some(learned("NO-PANIC"))),
            both,
            candidate("c1", &[1, 2], Some(learned("FIRST"))),
            candidate("c2", &[4, 5], Some(learned("FIRST"))),
        ],
    };
    let p = run(&files(Some(RULES)), &answer);
    assert_eq!(p.accepted, ["rule FIRST from cluster c1 (findings 1, 2)"]);
    let rejected = p.rejected.join("\n");
    for expected in [
        "cluster `c9`: not a cluster that was sent",
        "rule OTHER-FINDINGS (cluster c1): cites fewer than two of its findings",
        "rule lower-case: .sych/rules.yaml: rules[1].id",
        "rule NO-PANIC: .sych/rules.yaml: rules[1].id",
        "cluster c1: a candidate is one rule or one effect",
        "rule FIRST: .sych/rules.yaml: rules[2].id",
    ] {
        assert!(rejected.contains(expected), "{expected}\n{rejected}");
    }

    let inline = "schema_version: 1\nrules: []\n";
    let p = run(
        &files(Some(inline)),
        &LearnAnswer {
            candidates: vec![candidate("c1", &[1, 2], Some(learned("A")))],
        },
    );
    assert_eq!(p.files, []);
    assert_eq!(
        p.rejected,
        ["rule A: `rules:` in .sych/rules.yaml is not a block list to append to; add it by hand"]
    );
}
