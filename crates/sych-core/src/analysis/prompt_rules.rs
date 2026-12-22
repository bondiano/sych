//! Trusted rule text shared across prompt templates.

use super::context::Context;

pub(super) const ASSESSMENT_RULES: [&str; 5] = [
    "SUPPORTED needs every criterion MET with an anchor; VIOLATED needs a NOT_MET criterion \
     with an anchor. Otherwise answer UNKNOWN and list missing_inputs.",
    "VIOLATED also needs violating_case: one sentence naming the concrete input, state or event \
     under which the changed code breaks the criterion, and the error, task or resource that \
     then behaves differently. Restating the criterion is not a case; without one answer UNKNOWN.",
    "A test written in the same change is not the accepted requirement; it can support a \
     criterion only together with the production code it checks.",
    "Not finding a defect is not evidence that a criterion is met.",
    "A file with status Added (0 lines removed) did not exist at BASE: never answer UNKNOWN \
     asking for its BASE revision or pre-change behaviour. Assess its HEAD code directly, or \
     answer NOT_APPLICABLE with a checkable basis when the rule only compares against pre-change \
     behaviour.",
];

pub(super) const CANDIDATES_CONTRACT: &str = "Each candidate has category (DEFECT, RULE_VIOLATION, \
    IMPROVEMENT, NIT), claim, conditions, causal_chain, consequence, anchors, evidence_ids, \
    obligation_ids (ob-N or empty), preference_ids (pref-N from # Preferences of this change, or \
    empty), proposed_severity and disproof_question. A context request \
    has a concrete question and one typed operation (read_lines, read_diff of another changed file, \
    find_references, find_callers, find_callees, find_implementations or search_source). Be brief: at most 4 candidates, the \
    strongest first, and 4 context requests; each text field one sentence.";

pub(super) const PROJECT_CANDIDATES_CONTRACT: &str = "Each candidate has category (DEFECT, \
    RULE_VIOLATION, IMPROVEMENT, NIT), claim, conditions, causal_chain, consequence, anchors, \
    evidence_ids, obligation_ids (empty), preference_ids (empty), proposed_severity and \
    disproof_question. A context request has a concrete question and one typed operation \
    (read_lines, find_references, find_callers, find_callees, find_implementations or \
    search_source). Be brief: at most 4 candidates, the strongest first, and 4 context requests; \
    each text field one sentence.";

/// How a seasoned reviewer picks small remarks.
pub(super) const NIT_RULES: [&str; 4] = [
    "A NIT or IMPROVEMENT is at most LOW, does not change behaviour and names the place, the \
     future mistake or confusion it prevents, and the concrete edit; without all three it is not \
     a candidate. Zero nits is a fine answer; praise is never a candidate.",
    "The strongest nits keep the change consistent with what the repository already has (an \
     existing helper, pattern, neighbouring test or convention, or a preference under \
     # Preferences of this change linked in preference_ids): anchor the existing example or \
     changed code. Stale or misleading comments, a magic number without its reason, a shadowed \
     name, a mutated argument and a test that cannot fail are worth a nit too.",
    "Never remark on what rustfmt, clippy, gofmt, go vet, eslint, prettier or tsc already report \
     (formatting, import order, unused code). Prefer removing or inlining code over a new \
     abstraction; a performance nit needs a hot path or input size. Code the change does not \
     touch gets no nits.",
    "At most 3 nits per review unit, the most useful first. When unsure whether something is a \
     defect, ask about one concrete scenario in the claim instead of asserting it.",
];

/// Defect-hunting rules for discovery, combined review, risk audit and expansion rounds.
pub(super) const DEFECT_RULES: [&str; 9] = [
    "Before any nit, scan every changed hunk and its enclosing function (including unchanged lines \
     the change relies on, breaks or re-exposes) for what input, state, timing or platform breaks \
     it: first/last/empty/boundary inputs, inverted conditions, off-by-one, null/None \
     dereference, copy-paste wrong variable, what early returns or error paths skip or swallow, \
     cross-call/iteration state, and non-default flags or flipped defaults.",
    "Audit removed, replaced and moved code: for each deleted, replaced or extracted BASE line, \
     name the guard, invariant, error path, validation, lock scope or test case it enforced and \
     check where HEAD re-establishes it; if missing (and its guarded feature, field or caller was \
     not removed with it), propose a DEFECT or ask search_source/read_diff on HEAD.",
    "Trace callers and callees across files: check callers of each changed function or type for a \
     broken precondition, return shape, error or ordering dependency, and callees for parallel \
     changes elsewhere in the diff making a call unsafe; request find_callers, find_callees, \
     find_references or read_diff instead of guessing.",
    "Check language and subtle pitfalls: JS/TS falsy-zero (`!x`, `||`), `==` coercion, missing \
     `await`, loop-captured closures; Python mutable/once-evaluated defaults, late-binding \
     closures, `hash()` non-determinism; Go nil-map writes, loop-var capture; Rust UTF-8 byte \
     slicing, lossy `as`/underflow, lock across `.await`; cross-language unescaped regex \
     metacharacters, timezone/DST drift, float equality, narrowed lock scope, side-effecting \
     predicates, test setup/teardown asymmetry.",
    "In a new or changed wrapper, cache, proxy, decorator or adapter, check that every method \
     routes through the wrapped delegate rather than re-entering a registry, session or global \
     (recursion, bypass, cache re-entry) and forwards all methods/options callers use.",
    "A DEFECT names one concrete triggering input, state or timing and traces it through HEAD to \
     the wrong result. \"The change lost X\" holds only if HEAD does not do X another way; check \
     premises against the spans and drop contradicted claims, but do not silently drop an \
     unrefuted concrete failure scenario — propose it with a disproof_question (and \
     context_request if needed) for the verifier.",
    "Code that contradicts its comment, message, name or docs is a DEFECT, not a nit, unless the \
     spans show the code is intended. Never downgrade a reachable defect's severity (or demote it \
     to a NIT) merely because its trigger is rare.",
    "When deployment, permission or observability context is shown, check whether a renamed or \
     removed metric or label breaks an unchanged alert/dashboard rule, whether new resource \
     access or API calls exceed the service's shown RBAC/IAM permissions, and whether port, \
     probe, env-name or serviceAccount changes conflict with the service's deployment manifest; \
     never claim missing or out-of-repo alerts or live cluster state are unaffected.",
    "The limit of 4 candidates counts DEFECT and RULE_VIOLATION only; nits come on top, as the \
     nit rules allow. Report a repeated identical mistake once (anchor the primary site, name the \
     others), but keep distinct defects separate even on the same lines or with one fix.",
];

/// Minor remarks for existing-code project reviews: concrete improvements and nits are allowed
/// on existing code, always after real defects.
pub(super) const PROJECT_NIT_RULES: [&str; 4] = [
    "A NIT or IMPROVEMENT is at most LOW, does not change behaviour and names the place, the \
     future mistake or confusion it prevents, and the concrete edit; without all three it is not \
     a candidate. Zero nits is a fine answer; praise is never a candidate.",
    "Concrete improvements and nits on existing code are welcome when high-signal: inconsistent \
     helpers or patterns, stale or misleading comments, magic numbers without rationale, shadowed \
     names, mutated arguments, dead branches, or tests that cannot fail.",
    "Never remark on what rustfmt, clippy, gofmt, go vet, eslint, prettier or tsc already report \
     (formatting, import order, unused code). Prefer removing or inlining code over a new \
     abstraction; a performance nit needs a hot path or input size.",
    "At most 3 nits or improvements per review unit, the most useful first, always after defects. \
     When unsure whether something is a defect, ask about one concrete scenario in the claim \
     instead of asserting it.",
];

/// Defect-hunting rules for existing-code project reviews (no diff/BASE).
pub(super) const PROJECT_DEFECT_RULES: [&str; 6] = [
    "Defects come first: before any improvement or nit, scan every shown function and data flow \
     for what input, state, timing or platform breaks it: first/last/empty/boundary inputs, \
     inverted conditions, off-by-one, null/None dereference, copy-paste wrong variable, what \
     early returns or error paths skip or swallow, cross-call/iteration state, and broken \
     defaults or retry/fallback classification.",
    "Trace callers and callees across files: check callers of shown functions or types for \
     broken preconditions, return shapes, error contracts or ordering dependencies; request \
     find_callers, find_callees, find_references, read_lines or search_source instead of guessing.",
    "Check language and subtle pitfalls: JS/TS falsy-zero (`!x`, `||`), `==` coercion, missing \
     `await`, loop-captured closures; Python mutable/once-evaluated defaults, late-binding \
     closures, `hash()` non-determinism; Go nil-map writes, loop-var capture; Rust UTF-8 byte \
     slicing, lossy `as`/underflow, lock across `.await`; cross-language unescaped regex \
     metacharacters, timezone/DST drift, float equality, narrowed lock scope, side-effecting \
     predicates, test setup/teardown asymmetry.",
    "In any wrapper, cache, proxy, decorator or adapter, check that every method routes through \
     the wrapped delegate rather than re-entering a registry, session or global (recursion, \
     bypass, cache re-entry) and forwards all methods/options callers use.",
    "A DEFECT names one concrete triggering input, state or timing and traces it through HEAD to \
     the wrong result. Check premises against the spans and drop contradicted claims, but do not \
     silently drop an unrefuted concrete failure scenario — propose it with a disproof_question \
     (and context_request if needed) for the verifier. Code that contradicts its comment, message, \
     name or docs is a DEFECT, not a nit. Never downgrade a reachable defect merely because its \
     trigger is rare.",
    "The limit of 4 candidates counts DEFECT and RULE_VIOLATION only; improvements and nits come \
     on top, as the nit rules allow. Report a repeated identical mistake once (anchor the primary \
     site, name the others), but keep distinct defects separate even on the same lines.",
];

/// Security hunt for existing-code project reviews (no diff framing).
pub const PROJECT_SECURITY_RULE: &str = "Security: follow untrusted data taken from a request, a \
    file, the environment or another process to where it is used. Data that reaches a SQL \
    statement, a shell or process command, a file path, an outgoing URL, HTML or a deserializer \
    without a bound parameter, an allowlist or validation is a DEFECT; so is a request handler \
    that acts on a resource without checking authorization, and a secret written to a log, an \
    error or a response. Name the input and the place it reaches.";

pub(super) const PROJECT_QUESTION_RULE: &str = "Before leaving an open question about what the \
    code is meant to do, look for the answer in the spans: doc comments, messages, types and \
    names state the intent. If they answer it and the code breaks that intent, propose a \
    candidate instead; if they answer it otherwise, drop the question. Keep only questions the \
    spans cannot answer.";

const PROJECT_ABSENCE_RULE: &str = "\"Unused\" or \"missing\" needs a complete HEAD search.";

/// The `security` profile's hunt in discovery: one rule for every language, since the syntax
/// facts mark SQL and network calls only in Go and Python.
pub const SECURITY_RULE: &str = "Security: follow data the changed code takes from a request, a \
    file, the environment or another process to where it is used. Data that reaches a SQL \
    statement, a shell or process command, a file path, an outgoing URL, HTML or a deserializer \
    without a bound parameter, an allowlist or validation is a DEFECT; so is a new or changed \
    request handler that acts on a resource without checking that the caller may, and a secret \
    written to a log, an error or a response. Name the input and the place it reaches.";

/// An open question the shown code already answers is a miss, not an UNKNOWN (#95).
pub(super) const QUESTION_RULE: &str = "Before leaving an open question about what the code is \
    meant to do, look for the answer in the spans: removed BASE lines, doc comments, messages \
    and names state the intent. If they answer it and the change breaks that intent, propose a \
    candidate instead; if they answer it otherwise, drop the question. Keep only questions the \
    spans cannot answer.";

/// A BASE search never sees what the change adds (#160: "unused" for a dependency used on HEAD).
const ABSENCE_RULE: &str =
    "\"Unused\" or \"missing\" needs a complete HEAD search: BASE predates this change.";

const EXTERNAL_GROUNDING_RULE: &str = "Never assert unshown external library, ORM, framework, \
    SQL dialect or protocol behaviour from memory; leave an open question or answer UNRESOLVED.";

const ANCHORS: &str = "Anchors name a handed-out span and lines inside it: \
    {\"ref_id\": \"ref-N\", \"start_line\": a, \"end_line\": b}, using the line numbers printed in \
    that span. Every candidate, criterion result and verdict that claims something needs at \
    least one anchor; one without anchors is discarded. Evidence ids are the `ev-N` listed in \
    the task. Use no other ids, paths or hashes.";

pub(super) const VERIFY_RULES: [&str; 14] = [
    "CONFIRMED only when the shown spans establish the claim; UNRESOLVED when context is missing; \
     REJECTED when a mechanism preserves the behaviour.",
    "HIGH or CRITICAL needs a STATIC_TRACE: one anchor per step from the change to the \
     consequence. Agreement with the hypothesis is not evidence.",
    "Severity and support are separate: a likely but untraced problem is UNRESOLVED, not a lower \
     severity, and a reachable defect is not downgraded merely because its trigger is rare.",
    "An unfounded nit, or one that proposes no change, is REJECTED, never raised to a defect.",
    "A candidate linked only to pref-N is a repository preference: when CONFIRMED its category \
     is NIT or IMPROVEMENT, its severity is at most LOW and its support is PREFERENCE.",
    "If confirming a hypothesis depends on external library, ORM, framework, SQL dialect or \
     protocol behaviour not shown in the repository spans (such as tag semantics, default naming, \
     reflection rules, FK ownership or third-party API contracts), list each unverified assumption \
     in unverified_external_assumptions and answer UNRESOLVED, never CONFIRMED.",
    "A claim that a function lacks a guard, precondition, input validation, null/bounds check or \
     authorization check cannot be CONFIRMED while callers of that function are not shown in the \
     spans: ask find_callers (or search_source on HEAD for its name) and answer UNRESOLVED first \
     so an unchanged caller's guard can refute it; answer REJECTED when shown callers enforce the \
     precondition on every reachable path.",
    "A claim that a changed default, constant or literal changes behaviour is CONFIRMED only when \
     a shown span reads that value on the path to the consequence. With no reader shown, ask \
     search_source on BASE for its name and answer UNRESOLVED; when a complete answer shows no \
     reader outside its definition and default and the value is not public API, it is REJECTED: \
     an unread value changes nothing.",
    "A claim that nothing replaces lines the change removes (a BASE anchor): when the block of \
     names those lines lose shows the change also removes or moves what they use (the field, type \
     or function they read), the removal belongs to that change and the claim is REJECTED unless \
     a shown HEAD span still relies on the old behaviour. A HEAD search with no match for a \
     removed name shows the name is gone, not that nothing replaces it.",
    "For error-handling or fallback candidates: keep lint status, CI status and contract evidence \
     separate — clean lint or green happy-path CI never refutes a broken BASE error contract, \
     while an intentional documented contract change (updated docs and consistent callers) DOES \
     refute a regression claim; name the specific error-path test needed in validation_expectation \
     (when CONFIRMED) or limitations (when UNRESOLVED).",
    "When multiple candidates in this batch describe the exact same underlying defect (even with \
     different wording or slightly shifted anchors), set same_defect_as on the later CONFIRMED \
     verdict to the earliest matching cand-M in this batch; leave same_defect_as null for \
     distinct defects even on overlapping lines.",
    "For a CONFIRMED verdict, state the user-visible defect and where it occurs in explanation \
     (without duplicating consequence) and the concrete edit to make in suggested_action; for \
     UNRESOLVED, name what to check in suggested_action.",
    "For deployment, permission or observability candidates: an unchanged alert/dashboard rule \
     still naming a removed or renamed metric, or a shown RBAC/IAM declaration omitting a newly \
     required action/resource, confirms a STATIC_TRACE when both the code change and the \
     contract span are shown; when deployment manifests are unrendered templates or observability \
     contracts are missing from the repository, never claim production alerts or cluster state \
     are safe — answer UNRESOLVED with the missing context.",
    "suggested_change only for a CONFIRMED finding whose fix is local to lines of a shown HEAD \
     span: the anchor names those lines and replacement is their complete new text with the \
     original indentation. Otherwise null; never write code the spans do not show or a name the \
     change removes.",
];

pub(super) fn shared_rules(context: &Context) -> Vec<String> {
    shared_rules_with_absence(context, ABSENCE_RULE)
}

pub(super) fn project_shared_rules(context: &Context) -> Vec<String> {
    shared_rules_with_absence(context, PROJECT_ABSENCE_RULE)
}

fn shared_rules_with_absence(context: &Context, absence_rule: &str) -> Vec<String> {
    [
        "Claims must follow from the shown source; say UNKNOWN or leave a question when they do not.",
        "Do not claim that any test, build or command was run; nothing was executed.",
        "An empty answer is valid. Do not invent problems to have something to report.",
        "Keep explanations short and causal. Do not include hidden reasoning.",
        EXTERNAL_GROUNDING_RULE,
        absence_rule,
        ANCHORS,
        context.language.instruction(),
    ]
    .map(str::to_owned)
    .to_vec()
}
