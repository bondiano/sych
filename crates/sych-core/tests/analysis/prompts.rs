//! Prompt-layer contracts: defect-hunting angles reach discovery, combined review, risk audit and
//! expansion rounds, while assessment and verify keep their own scoped rule sets.

use sych_core::Redactor;
use sych_core::analysis::{expansion, prompts};
use sych_core::model::Prompt;

use super::{Reader, context, obligation};

fn system_text(prompt: &Prompt) -> String {
    prompt.messages(Redactor::builtin())[0].content.clone()
}

#[test]
fn defect_hunting_rules_reach_search_prompts_and_stay_out_of_assessment_and_verify() {
    let reader = Reader::new();
    let (ctx, _) = context(&reader);
    let planned = obligation(&["returns 0 when items is undefined"]);
    let search_prompts = [
        (
            "discovery",
            prompts::discovery(&ctx, &[&planned], &[], "src/order.ts"),
        ),
        (
            "review",
            prompts::review(&ctx, &[&planned], &[], &[0], "src/order.ts"),
        ),
        ("risk_audit", prompts::risk_audit(&ctx, &planned)),
        (
            "expansion",
            expansion::expansion(&ctx, &[&planned], &[], "src/order.ts", &[]),
        ),
    ];

    let required_markers = [
        "enclosing function",
        "Audit removed, replaced and moved code",
        "Trace callers and callees across files",
        "Check language and subtle pitfalls",
        "wrapper, cache, proxy, decorator or adapter",
        "do not silently drop an unrefuted concrete failure scenario",
        "merely because its trigger is rare",
        "keep distinct defects separate",
    ];

    for (name, prompt) in &search_prompts {
        let system = system_text(prompt);
        for marker in required_markers {
            assert!(
                system.contains(marker),
                "{name} prompt is missing `{marker}`:\n{system}"
            );
        }
    }

    for (name, prompt) in [
        ("assessment", prompts::assessment(&ctx, &planned)),
        ("verify", prompts::verify(&ctx, &[], &[&planned], &[])),
    ] {
        let system = system_text(&prompt);
        for marker in [
            "Audit removed, replaced and moved code",
            "Trace callers and callees across files",
            "wrapper, cache, proxy, decorator or adapter",
        ] {
            assert!(
                !system.contains(marker),
                "{name} prompt should not carry discovery rule `{marker}`:\n{system}"
            );
        }
    }
}

#[test]
fn expansion_prompt_adds_gap_sweep_over_prior_hypotheses() {
    let reader = Reader::new();
    let (ctx, _) = context(&reader);
    let prompt = expansion::expansion(&ctx, &[], &[], "src/order.ts", &[]);
    let messages = prompt.messages(Redactor::builtin());
    let system = &messages[0].content;
    let user = &messages[1].content;

    assert!(system.contains("further round"), "{system}");
    assert!(system.contains("Sweep only for defects"), "{system}");
    assert!(
        system.contains("caller/callee contract mismatches"),
        "{system}"
    );
    assert!(
        user.contains("hypotheses already proposed in this review"),
        "{user}"
    );
}

#[test]
fn verify_prompt_carries_rare_trigger_severity_and_action_rules() {
    let reader = Reader::new();
    let (ctx, _) = context(&reader);
    let system = system_text(&prompts::verify(&ctx, &[], &[], &[]));

    assert!(
        system.contains("merely because its trigger is rare"),
        "{system}"
    );
    assert!(
        system.contains("state the user-visible defect and where it occurs in explanation"),
        "{system}"
    );
    assert!(
        system.contains("name what to check in suggested_action"),
        "{system}"
    );
}
