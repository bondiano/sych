//! ast-grep with the rules of the target branch only, through a stand-in and the real pinned
//! binary, and the Python syntax shapes (Bandit B614/B615, a no-op re-raise) as refuting packet
//! spans.

use sych_adapters::{lint, syntax};
use sych_core::broker::Priority;
use sych_core::{BackendStatus, Language, RunFacts, SourceSide, SyntaxKind};

use super::common;
use super::contracts::{find_facts, make_snapshot, packets_of};

/// Answers with SARIF citing line 2 of the `.py` file it was given; its message names its
/// arguments, the rule files beside the `--config` it got, and the first line of `no-eval.yml`.
const STAND_IN: &str = r#"
for a in "$@"; do
  [ "$prev" = --config ] && config="$a"
  case "$a" in *.py) target="${a#./}" ;; esac
  prev="$a"
done
rules=""
for r in "${config%/*}"/rules/*.yml; do rules="$rules ${r##*/}"; done
read -r first < "${config%/*}/rules/no-eval.yml"
printf '{"version":"2.1.0","runs":[{"results":[{"ruleId":"no-eval","level":"error","message":{"text":"ARGS=[%s] RULES=[%s] FIRST=[%s]"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"%s"},"region":{"startLine":2}}}]}]}]}' "$*" "$rules" "$first" "$target"
"#;

const RULE: &str = "id: no-eval\nlanguage: python\nseverity: error\nmessage: eval runs text as \
                    code\nfiles: [\"app/**\"]\nrule:\n  pattern: eval($A)\n";

fn base() -> Vec<(&'static str, &'static str)> {
    vec![
        ("sgconfig.yml", "ruleDirs:\n  - rules\n"),
        ("rules/no-eval.yml", RULE),
        ("app/a.py", "x = 1\ny = 2\n"),
    ]
}

/// The change plants `eval`, turns the rule off by editing it and adds a rule of its own.
const HEAD: [(&str, &str); 3] = [
    ("app/a.py", "x = 1\ny = eval(input())\n"),
    (
        "rules/no-eval.yml",
        "id: no-eval\nlanguage: python\nseverity: error\nmessage: off\nrule:\n  pattern: \
         never_called($A)\n",
    ),
    (
        "rules/evil.yml",
        "id: evil\nlanguage: python\nseverity: error\nmessage: evil\nrule:\n  pattern: x = 1\n",
    ),
];

fn ast_grep(tool: &str) -> &'static str {
    match tool {
        "ast-grep" => STAND_IN,
        _ => "\nexit 1\n",
    }
}

#[test]
fn ast_grep_runs_the_target_branch_rules_and_ignores_the_change_edits() {
    let facts = common::repo::collect_with(&base(), &HEAD, ast_grep);
    let f = find_facts(&facts, "ast-grep");
    assert_eq!(f.status, BackendStatus::Ready, "{:?}", f.limitations);
    assert!(f.files.iter().any(|p| p == "app/a.py"), "{:?}", f.files);
    assert_eq!(f.config, ["sgconfig.yml", "rules/no-eval.yml"]);
    let d = &f.diagnostics[0];
    assert_eq!(
        (d.path.as_str(), d.line, d.code.as_deref()),
        ("app/a.py", 2, Some("no-eval"))
    );
    assert!(d.code_ref.is_some(), "anchored on head");
    for part in [
        "ARGS=[scan --format sarif --custom-languages ignore --config /",
        "/ast-grep/sgconfig.yml -- ./app/a.py",
        "RULES=[ no-eval.yml]",
        "FIRST=[id: no-eval]",
    ] {
        assert!(d.message.contains(part), "{part} in {}", d.message);
    }
    assert!(
        f.limitations.iter().any(|l| l.contains(
            "edits the ast-grep configuration or rules (rules/evil.yml, rules/no-eval.yml): \
             those edits were ignored"
        )),
        "{:?}",
        f.limitations
    );

    // No configuration on the target branch: the one the change adds does not run.
    let added: Vec<_> = base().into_iter().chain(HEAD).collect();
    let facts = common::repo::collect_with(&[("README.md", "init\n")], &added, ast_grep);
    assert!(facts.iter().all(|f| f.producer.name != "ast-grep"));

    // A rule directory outside the repository is never read.
    let outside = [("sgconfig.yml", "ruleDirs: [../shared]\n"), base()[2]];
    let facts = common::repo::collect_with(&outside, &HEAD[..1], ast_grep);
    let f = find_facts(&facts, "ast-grep");
    assert_eq!(f.status, BackendStatus::Failed);
    assert!(
        f.limitations
            .iter()
            .any(|l| l.contains("not a directory inside the repository")),
        "{:?}",
        f.limitations
    );
}

#[test]
fn pinned_ast_grep_reports_the_target_branch_rules_on_the_real_binary() {
    let (_repo, snap) = make_snapshot(&base(), &HEAD);
    let facts = common::architecture::with_tools(|options| lint::collect(&snap, options));
    let f = find_facts(&facts, "ast-grep");
    assert_eq!(f.status, BackendStatus::Ready, "{:?}", f.limitations);
    let codes: Vec<(&str, u32, Option<&str>)> = f
        .diagnostics
        .iter()
        .map(|d| (d.path.as_str(), d.line, d.code.as_deref()))
        .collect();
    assert_eq!(
        codes,
        [("app/a.py", 2, Some("no-eval"))],
        "the target branch's rule, with its `files` glob, and not the change's"
    );
    let anchor = f.diagnostics[0].code_ref.as_ref().expect("anchored");
    assert_eq!((anchor.side, anchor.start_line), (SourceSide::Head, 2));
    assert!(
        f.limitations.iter().any(|l| l.contains("were ignored")),
        "{:?}",
        f.limitations
    );
}

#[test]
fn python_model_loads_hub_downloads_and_no_op_rethrows_refute_on_changed_lines() {
    let base = "import torch\n\ndef load(path):\n    return torch.load(path, weights_only=True)\n";
    let head = r#"import torch
from transformers import AutoModel

def load(path):
    model = AutoModel.from_pretrained("org/model")
    pinned = AutoModel.from_pretrained("org/model", revision="0123456789abcdef0123456789abcdef01234567")
    try:
        state = torch.load(path)
    except OSError as e:
        raise e
    return torch.load(path, weights_only=True)
"#;
    let (_repo, snap) = make_snapshot(&[("app/model.py", base)], &[("app/model.py", head)]);
    let syntax = syntax::collect(&snap, &[]);
    let doc = syntax
        .iter()
        .find(|d| d.side == SourceSide::Head && d.language == Language::Python)
        .expect("head Python facts");
    let lines = |kind| -> Vec<u32> {
        doc.facts
            .iter()
            .filter(|f| f.kind == kind && f.in_change)
            .map(|f| f.code_ref.start_line)
            .collect()
    };
    assert_eq!(lines(SyntaxKind::UnpinnedModelDownload), [5]);
    assert_eq!(lines(SyntaxKind::UnsafeModelLoad), [8]);
    assert_eq!(lines(SyntaxKind::NoOpRethrow), [9]);

    let packets = packets_of(
        &snap,
        &RunFacts {
            syntax,
            ..RunFacts::default()
        },
    );
    // Risky shapes rank as refuting; on changed lines they merge into the required hunk span.
    let mut reasons: Vec<&str> = packets
        .iter()
        .flat_map(|p| &p.fragments)
        .filter(|f| matches!(f.priority, Priority::Required | Priority::Refuting))
        .flat_map(|f| &f.reason_selected)
        .map(String::as_str)
        .filter(|r| r.starts_with("syntax "))
        .collect();
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        [
            "syntax no_op_rethrow: except OSError as e:",
            "syntax unpinned_model_download: AutoModel.from_pretrained(\"org/model\")",
            "syntax unsafe_model_load: torch.load(path)",
        ],
        "the pinned download and the weights-only load are not named"
    );
    for kind in [
        SyntaxKind::UnsafeModelLoad,
        SyntaxKind::UnpinnedModelDownload,
        SyntaxKind::NoOpRethrow,
    ] {
        assert!(kind.is_risk(), "{kind:?}");
    }
}
