# Model review

The model proposes hypotheses, assessments and verdicts; the final statuses and findings come from the engine and the
deterministic reducer.

```sh
sych db migrate --config sych.yaml
sych review --repo . --base origin/main --config sych.yaml --models cheap_api --format markdown
```

`--models fake` is the offline fake adapter. `--models roles` routes each role through `models.roles` and its
fallback chain; any other value is a pinned profile from `models.profiles` (with its own chain).
Profiles are resolved the same way as `doctor --probe-model` ([MODELS.md](MODELS.md)): mode, egress allowlist, price
card, credentials and pinned runtime. Transports: OpenRouter, OpenCode Go, GLM Coding Plan via Pi, ChatGPT plan
via Sign in with ChatGPT; the router and pass roles are in [MODELS.md](MODELS.md#router-roles-fallback-and-premium).
`--fake-responses` cannot be combined with a profile.

## Passes

All calls go through the shared gateway and ledger of a single run: each attempt reserves money and tokens before
sending, and the `budgets.analysis` budgets (attempts, tokens, $, deadline) are shared by all passes and repair. When
`review_depth` is configured ([CONFIG.md](CONFIG.md#review-depth-routing)), `fast_static` skips risk audit, expansion
rounds, error-contract extraction, semantic indexing, and execution profiles while tightening budgets inside
`budgets.analysis`.

1. **Assessment** — required ones first, then by descending risk; this is the verification reserve: discovery cannot
   spend the budget the obligations need. Rules with `check:` ([CONFIG.md](CONFIG.md#deterministic-rule-checks)) are
   evaluated deterministically before model passes with zero model calls: they get no assessment or risk-audit call and
   are omitted from discovery's obligation and preference lists. Nor can the obligations spend all of discovery's: assessment and the
   risk audit leave one attempt per standalone discovery batch, at most half of `max_attempts` less the
   verifier's attempt, so a PR with many required rules is still searched. If a discovery batch (item 3) shows an obligation's verification packet
   in full (each of its spans lies within the batch spans, nothing required is excluded), the assessment
   runs in the same call as discovery: `review@13` returns `assessments` and hypotheses. For a small PR this is
   one call instead of assessment + discovery. The remaining obligations each get a separate `assessment@6`.
   Combined and separate calls share one queue in that obligation order (a combined call ranks by its most
   important obligation). An obligation without exactly one assessment in the `review@13` reply is
   `UNKNOWN/MODEL_FAILED` ("ob-N has no single assessment"); a criterion without exactly one result is `UNKNOWN`. An obligation whose verification packet was split into chunks gets one
   `assessment@6` per chunk; `context_limited` merges them per rule: a violation in any chunk stands, then an
   unknown, then support. The packet holding a required span that fits no chunk (`REQUIRED_OVER_BUDGET`) gets
   no call, and the obligation stays `UNKNOWN/CONTEXT_LIMIT` unless another chunk shows a violation.

2. **Risk audit** (`risk_audit@11`) — for HIGH/CRITICAL risk obligations, a separate search over each chunk of the
   obligation's verification packet.
   It does not see the discovery output and runs even when discovery is empty; this is not a promise of
   statistical independence of errors.

3. **Discovery** (`discovery@13`) — over the discovery packets of review units with the list of their obligations. A
   review unit is one changed file, so each file gets its own code budget (`context.initial_tokens_per_unit`). Adjacent
   packets are merged into one call as long as their tokens fit in `context.max_tokens_per_request`: for a
   small PR this is one discovery instead of a call per unit. The reviewer's primary profile may bound a call further
   with `max_units_per_call` and `max_shown_tokens_per_call` ([MODELS.md](MODELS.md)). Its rules put defects
   before nits and search from five angles: line-by-line scan of every changed hunk and its enclosing function
   (boundary inputs, inverted conditions, off-by-one, null/None dereference, copy-paste errors, early returns, error
   paths, cross-call state, non-default flags and flipped defaults); auditing removed, replaced and moved code for
   dropped guards, invariants, validations, lock scopes or tests; tracing callers and callees across files (issuing
   typed `context_requests` rather than guessing); language and subtle pitfalls across JS/TS, Python, Go, Rust and
   cross-language patterns (regex escaping, timezone/DST, float equality, lock scope, side-effecting predicates, test
   setup/teardown asymmetry); and wrapper/proxy/cache/decorator/adapter delegation and forwarding. Each defect traces
   one concrete input, state or timing through HEAD, checks premises against the spans, proposes unrefuted concrete
   failure scenarios for the verifier rather than silently dropping them, keeps reachable rare-trigger bugs at their
   impact severity, files comment/doc mismatches as defects, reports repeated identical mistakes once while keeping
   distinct defects separate, and counts the 4-candidate limit over defects and rule violations only (nits come on top).

   **Intent.** Discovery, the combined review and expansion rounds get the author's description of the change
   (pull request description, `--intent-file`, or commit messages; [LOCAL_REVIEW.md](LOCAL_REVIEW.md)) as the first data block, of low trust:
   it points at code that may do something else, and no verifier or audit sees it.

   **Expansion rounds** (`discovery_expansion@5`, `context.expansion_rounds`, default 2; 0 turns them off).
   Discovery's context requests are answered before verification. When the answers add spans, the same batch
   gets one more discovery call.
   - The call sees those spans and the hypotheses already proposed (claim and anchors, as data). It runs as a gap
     sweep over the newly shown spans and enclosing functions for defects missed earlier (caller/callee contract
     mismatches, dropped guards in moved or extracted code, flipped defaults, narrowed lock scopes, wrapper-delegation
     bugs, test setup/teardown asymmetry), without restating listed hypotheses, and may ask again only for questions
     the answers raised.
   - An operation already answered for the batch is not answered again. A round whose answers add no span ends
     the rounds, as does a failed call, which keeps what earlier rounds found.
   - Each round is a search attempt, so it never spends the verifier's reserve.
   - Candidates of every round are verified together, and a claim repeated word for word is kept once.
   - The audit of a high-risk obligation runs no expansion rounds.

4. **Error-handling contract pass** (`error_contract@1`, schema `error_contract_review`) — runs only when
   `ERROR-CONTRACT` activates on modified Rust/TS/JS/Python error-handling code (zero calls on unrelated PRs; excluded
   from combined `review@13` and redundant `risk_audit`). Its prompt presents **Lint status**, **CI status**, and
   **Contract evidence** (`ev-N`, `EvidenceKind::Contract` from `DIFF_BASE`/`HEAD` functions, docs, and callers) in
   three separate DATA blocks so passing CI or clean lint never substitutes for contract proof. Intentional documented
   contract changes with aligned callers/tests settle as `SUPPORTED` with zero verifier calls; regressions emit
   candidates verified by `verify@11`; missing evidence stays `UNKNOWN` and names the specific error-path test needed
   (preserved even when `CONTEXT_LIMIT` or `SEMANTIC_GAP` overrides the status).

5. **Business-invariant pass** (`business_invariant@1`, schema `business_invariant_review`) — runs only on change
   reviews (`ReviewScope::Change`, skipped in `fast_static` and `--project`) when modified production code triggers at
   least one enabled domain (`state_transition`, `cache_consistency`, `idempotency`; zero calls on unrelated PRs).
   Collects source-backed invariant spans (`DIFF_BASE` functions, state enums/types, doc contracts, sibling cache/state
   operations, cross-file callee contracts) and correlates existing tests with matched head-bound `#288` CI test
   results. Enforces explicit per-pass `max_attempts`, `max_cost_micro_usd`, and `timeout_seconds` caps
   (`INVARIANT_LIMIT_REACHED`), rejects any candidate missing resolved `invariant_source_anchors` or
   `affected_change_anchors`, preserves the default no-execution boundary (`verify_mode: static_only`), and supports
   opt-in isolated Docker verification (`existing_tests` / `focused_test`, refused on forks or when execution is
   disabled). Verified findings distinguish `EXECUTED_REGRESSION` from `STATIC_REGRESSION`, while unconfirmed
   candidates remain `HYPOTHESIS` in `unresolved_candidates` and in Markdown reports
   ([ADR 0005](adr/0005-business-invariant-review-and-focused-verification.md)).

6. **Verify** (`verify@11`) — a verdict for each candidate of a pass, on the same packets plus the answers to context
   requests. Its rules keep severity separate from support and trigger rarity, require checking callers (`find_callers`
   or `search_source` on HEAD) before confirming any missing-guard or precondition claim when callers are not shown,
   deduplicate multi-reviewer confirmations of the same defect via `same_defect_as` (merging proposer provenance and
   evidence into one `Finding` without duplicating prose into `also`), and ask confirmed verdicts to state the
   user-visible failure and location in `explanation` and the concrete edit in `suggested_action` (or what to check when
   `UNRESOLVED`). Verifier prompts stay blind to vote counts and proposer model identities; a multi-candidate verifier
   reply cut short (`TRUNCATED` or `Timeout`) splits recursively in halves so large panel pools do not fail wholesale.
   Before the first round the engine also searches HEAD for each effect the ledger saw removed or left
   unresolved in a file the candidates point at (by the target's last name of 3 to 64 bytes, four per call, registered effects first), and the
   first round sees those answers too: the ledger reads only the changed files, and a wrapper, worker or middleware
   outside them may now run the effect. When the verifier
   leaves candidates `UNRESOLVED` without asking anything, the engine itself searches HEAD
   for the identifiers their claims name in backticks (two per candidate, four per call) and runs the second round
   on those answers: a validator or guard outside the diff can then refute the claim. A confirmed verdict may carry `suggested_change`, the full new text of lines of a shown HEAD span; the
   engine drops it, not the finding, when it names anything else. The inline comment offers it as a GitHub
   suggestion when it covers exactly the commented lines, otherwise as a code block.

A multi-unit review or discovery whose reply is cut (`TRUNCATED`) or times out is not a gap yet: it is recorded as
`SPLIT` with its attempts, a review's obligations get assessments of their own, and its units are searched again in halves,
down to single units, within the same budgets (a cut single unit gets the gateway's retry without reasoning,
[MODELS.md](MODELS.md)). A review or discovery the provider turned away (`RATE_LIMITED`, `TRANSIENT`, or
`NO_ELIGIBLE_ROUTE` while every route cools down) is recorded the same way: a review's obligations get assessments of
their own and its units go to discovery, and a discovery is asked once more after the other searches, waiting out the
shortest cooldown first if it ends before the run's deadline. Only what still fails is a gap.

A pass that did not complete (budget, deadline, truncation, provider error, schema after repair) is recorded in the
`analysis` artifact as `FAILED` and goes into `unresolved_questions`; coverage becomes `PARTIAL`
(`LIMIT_REACHED` for the budget and output cap, `RETRIES_EXHAUSTED` for the rest: the router has already gone through all eligible
routes of the chain).

Coverage also counts what the calls were shown. After a run with models, every added line of a reviewed file must lie in
a HEAD fragment of some discovery packet; each hunk with lines no packet shows is a gap
`UNSHOWN_CHANGE: path:a-b` (`broker::unshown_changes`), and coverage is `PARTIAL`. Generated, unreviewed and excluded
files are left to the plan, which already reports them. A span of a search's batch that could not be read back when
its prompt was built (`path:a-b not shown: …`) is a gap too.

## Nits

The discovery rules for minor remarks: a nit is no higher than `LOW`, does not change behavior, and names the location, the error it prevents and the fix; the strongest ones are about consistency
with what already exists in the repository; nothing that formatters, linters and the compiler catch; deletion is better than a new
abstraction; performance only with an argument about a hot path; no more than 3 nits per review unit; when in doubt, a
question about a concrete scenario instead of an assertion.

## What the model sees

The prompt is assembled from trusted layers: role → output contract → rules → task; the accepted rules at the target tip are
trusted task text. Source code, the packet gaps and hypothesis texts appear only in DATA blocks with a fence derived from the content
hash. Each packet span is shown with line numbers under a local id `ref-N`; evidence is `ev-N` (`ev-1` is the
source spans of this prompt), obligations are `ob-N`, matched repository preferences are `pref-N` (omitted when none
apply to the batch's units), criteria are `c-N`, candidates are `cand-N`. The model does not write
paths, hashes or evidence ids: an anchor is `{ref_id, start_line, end_line}` within a given span, and the engine
builds the `CodeRef` itself through the snapshot reader with a hash check.
A further DATA block lists every hunk of each changed file the spans show (`-start,count +start,count` and the lines
removed and added), so the model can tell that a shown hunk is its file's whole change: for example, that a test
file only gained lines, which `TEST-INTEGRITY` otherwise could not settle from the spans alone.
Every other file the change touches is named in another block, by path, status and line counts, at most 50.
A model reviewing one file thus knows what else changed, and can ask `read_diff` for it. `search_source` matches
file contents, never paths, and its answer says so, so this list is how a model knows that an imported file the
change adds does exist at HEAD.
Generated files the change also touches are listed in their own block, by path, status and line counts, at most 50,
and never with their content. A model therefore knows a regenerated file did change, and does not report it as stale.
A context request never reads them either: `read_span` and `read_symbol` answer `UNSUPPORTED`, and a search leaves
out their hits and says how many it dropped.
An obligation about the tests themselves (the shipped `TEST-INTEGRITY`) also gets the removed lines of every changed
test and CI file, shown or not, read verbatim from BASE (up to 40 lines per file, the rest counted), and
"0 lines removed" for a file that only gained lines: a weakened assertion or gate is visible even when the file's
spans did not fit the packet.
Code the change moves is a fact, not a removal. A block of removed BASE lines that reappears among the added HEAD
lines in the same order with the same text (indentation aside, at least 3 lines, and 20 letters or digits as git's
`--color-moved` requires) is a move: `tests/lint.rs:15-40 moved to tests/common/repo.rs:14-39`. The longest blocks are taken
first across the whole change, and each line belongs to one move at most; a block partly taken by a longer one keeps
its free parts if they are still blocks. Blocks are found by their first three lines, so a line repeated in many places
(`#[test]`) still starts one; the search compares at most a million candidate places and, past that, says it stopped. The test removals list a
moved block by its move and say how many removed lines moved (`51 lines removed, 40 of them moved`); only the lines
really removed are shown or counted as not shown. Assessment,
discovery and verifier contexts get the moves of the files they show (up to 40), so moving a test module into its own
file or a function into a new module never reads as a dropped test or as untraced new code.
A candidate anchored on removed BASE lines of a file that stays reaches the verifier with its anchors' side and the
names those lines use that the file's HEAD no longer has (up to 12). For each name it shows where else the change
removes it (up to 3 BASE lines per file, 40 in all, the rest counted), the deleted files that named it and the files
that add it, or that no other file does. A guard removed together with the field it reads, or moved elsewhere, then
reads as one change rather than "nothing replaces it", while a guard dropped on its own shows nothing else losing
what it read.

The packet's source spans are stored as derived evidence `source` (`SOURCE_OBSERVATION`): `COMPLETE_FOR_QUERY` for
exactly these spans if no required span was excluded, otherwise `PARTIAL`. The packet gaps are its limitations.

## Engine checks

- **Discovery** ([`analysis/discovery.rs`](../crates/sych-core/src/analysis/discovery.rs)): a candidate with at least
  one fabricated reference (`ref`, lines outside the span, `ev`, `ob`, `pref`) or without an anchor is rejected entirely, not
  corrected; the schema requires at least one anchor (`minItems: 1`) so that upstream constrained decoding does not return
  an empty array. More than 20 candidates is `CANDIDATE_OVERFLOW`: the extra ones are dropped, which is a gap and `LIMIT_REACHED`
  (coverage `PARTIAL`); more than 4 context requests are rejected by count. The model's `unresolved_questions` go
  into the result's `unresolved_questions` as `open question: …`, without changing the execution outcome and coverage.
  The model's free-text lists (open questions, a candidate's `conditions` and `causal_chain`, an assessment's
  `missing_inputs` and `limitations`, a verdict's `limitations`) are trimmed, and empty or repeated items are dropped, so a blank question never reaches a summary.
  The prompt asks to keep only questions the shown spans cannot answer: when removed lines, doc comments or messages
  state the intent and the change breaks it, that is a candidate, not a question.
- **Context requests** are a closed enum `read_lines | read_diff | find_references | find_callers | find_callees |
  find_implementations | search_source` without hashes or commands.
  - `read_diff` names a changed file. The answer comes from the change itself: each hunk side becomes a span with 3
    unchanged lines around it, HEAD before BASE, at most 160 lines each. A generated file is refused, and an
    unchanged path is answered as such.
  - The other operations are translated into a typed broker operation, answered by `Ops` against the pinned
  snapshot (fixed-string search up to 5 s, secret paths are not read, up to 3 spans per answer). `find_callers` returns
  whole calling constructs when LSP `SemanticFacts` provide them, falls back to bounded literal `<leaf>(` call-site
  search (with an explicit `PARTIAL` limitation) when LSP facts are unavailable, and expands narrow call-site or
  reference hits by ±8 neighbouring lines (up to 4096 bytes) just like `search_source`. The answer is added to the
  verify pass packet as a new `ref-N` with the reason `answer to: …`. Search matches include up to
  8 neighbouring lines on each side from the same pinned blob, so a helper's guard or return can be
  read alongside its declaration or call. Expanded spans are hash-checked, at most 17 lines and
  4096 source bytes; long lines shrink the window, and a failed expansion keeps the original hit.
  Explicit `read_lines` stays exact. The answer still reports cut matches as `PARTIAL`, and says
  the windows need not show whole constructs; secret and generated paths remain excluded. A search answer names the
  side it ran on and runs the same literal on the other side (HEAD for a BASE or TARGET_TIP search, BASE for a HEAD
  one): `searched BASE (before this change); HEAD (this change) has 2 matches: src/a.rs:15, src/b.rs:374: the change
  adds them`. A BASE search never sees what the change adds, so "unused" or "missing" must not rest on it alone; the
  shared prompt rule says so too.
- **Redaction**: secret values in all DATA blocks (spans, broker answers, candidate texts) are replaced with
  `[REDACTED]` when the prompt is rendered (`Prompt::messages`), and a changed block is marked `[secret values redacted]`;
  `CodeRef`, hashes and line numbers stay as they were.
- **Assessment** ([`analysis/assess.rs`](../crates/sych-core/src/analysis/assess.rs)): every criterion of the
  rule (`acceptance.criteria` or statement) must have a result; `MET/NOT_MET` without an anchor becomes
  `UNKNOWN`. A reply about another `ob-N`, unknown `ref`/`ev`/`c-N` or lines outside the span yield `UNKNOWN`
  `INVALID_REFERENCE` regardless of the proposed status: the engine does not repair evidence by deleting references. `SUPPORTED` only if all criteria are `MET`; `NOT_MET` with `SUPPORTED` is
  `CONTRADICTORY_ASSESSMENT`; all anchors in test files are `TEST_ORACLE_ONLY` (a test of the same change does not
  replace an accepted requirement); `VIOLATED` only with `NOT_MET`; `NOT_APPLICABLE` only with a basis. Then
  the reducer checks evidence kinds, validity and completeness once more. A model refusal, budget or schema after
  repair is `UNKNOWN` with `MODEL_FAILED`/`BUDGET_EXHAUSTED` and the next evidence needed.
- **Verify** ([`analysis/verify.rs`](../crates/sych-core/src/analysis/verify.rs)): a candidate without exactly one
  verdict is `UNRESOLVED`; `CONFIRMED` with at least one unrecognized reference (`ref`, lines outside the span, `ev`) is
  also `UNRESOLVED`. `CONFIRMED` is accepted if there is an anchor and the basis is admissible:
  `EXECUTED_COUNTEREXAMPLE` is accepted **only** when the run executed an isolated head-bound test (`TrustClass::DerivedLocal`, `BindingKind::Environment`, `Validity::Valid`) that observed a failing assertion or `BASE_DIFFERS` and the verdict explicitly cites that evidence id — and when a multi-round `stability` policy governs that check, **only** `RuntimeVerdict::ConfirmedRegression` (stable passing base vs reproducibly failing head against an explicit expectation) admits `EXECUTED_COUNTEREXAMPLE`; `PRE_EXISTING_FAILURE`, `STABLE_CHANGE_NO_REGRESSION`, `FLAKY_BASE`, `FLAKY_HEAD`, and `INCONCLUSIVE` never do (otherwise rejected with `"nothing was executed"` or `EXECUTED_COUNTEREXAMPLE_UNGROUNDED`), `PREFERENCE` does not support a defect,
  nit/improvement is no higher than `LOW`, a candidate linked only to `pref-N` requires `NIT` or `IMPROVEMENT` at most
  `LOW` with `PREFERENCE` support (setting `Finding.rule_id` to that preference), a business-invariant candidate requires
  non-empty resolved `invariant_sources` and `affected_changes`, and `HIGH/CRITICAL` requires either an admissible
  `EXECUTED_COUNTEREXAMPLE` or a `STATIC_TRACE` of at least two anchors (`HIGH_RISK_WITHOUT_TRACE`). An anchor on a line that already has an imported diagnostic leaves the candidate
  `UNRESOLVED` (`DUPLICATES_EXISTING_DIAGNOSTIC`): without a comparable baseline, novelty is not proven. A rejected
  nit goes to `rejected_candidates` and is not promoted.
- **Findings**: severity, support and verification status are separate fields; every finding has the limitation
  "CONFIRMED by the verification policy on the shown spans; not a proof of the whole program". Findings with overlapping anchors are
  reported once, by the most severe; the others are kept whole in its `also` (category, severity, title, explanation,
  conditions, consequence, anchors), named in the same comment under "Also on these lines" and in its prompt for AI
  agents, and their rules stay linked to it. The fingerprint and id are the kept finding's, so lineage and the
  publication plan see one finding per location.
  A `VIOLATED` obligation without a linked finding yields a rule violation finding from the reducer; its "when" is the
  assessment's `violating_case`. An assessment answers `VIOLATED` only with a non-blank `violating_case` naming the
  concrete input, state or event that breaks a `NOT_MET` criterion; without one it is `UNKNOWN/VIOLATION_WITHOUT_CASE`,
  so a rule is never reported broken by restating it.
- **Cross-revision advice continuity (`revision_link.rs`)** ([`revision_link.rs`](../crates/sych-core/src/revision_link.rs)):
  when prior-revision suggestions exist on the reviewed files/rules, the verifier may return `prior_advice`
  (`REPEATED_OCCURRENCE | NEW_OCCURRENCE_ELSEWHERE | ADVICE_REVISION | ADVICE_REGRESSION | UNRELATED`).
  `validate_verdicts_with_prior` validates `prior_suggestion_id` strictly against the handed-out suggestions of the same
  PR (rejecting unknown, ambiguous, or foreign IDs while retaining any independently verified defect), requires a
  causal trace (`STATIC_TRACE` with ≥2 anchors or `EXECUTED_COUNTEREXAMPLE`) for `ADVICE_REGRESSION` and a concrete
  `HEAD` reason for `ADVICE_REVISION`, and populates trusted prior run/revision/comment links strictly from stored
  state. Multi-revision paired fixtures run in CI via `sych eval measure --stage revision-continuity`.
- **Basis and baseline.** Basis kinds: `STATIC_TRACE` (a chain of anchors from the change to the consequence),
  `SEMANTIC_ARGUMENT` (reasoning over the shown spans), `EXPLICIT_RULE` (accepted rule), `PREFERENCE` (only
  nit/improvement); `EXECUTED_COUNTEREXAMPLE` is never accepted from the model, which executes nothing. Novelty and
  `RESOLVED` are decided by the shared baseline/revalidation by fingerprint; there is no second diagnostic lifecycle here: without a baseline, a match with an
  existing diagnostic stays `UNRESOLVED`, and the disappearance of a diagnostic closes nothing.
- **Explicit task requirements (`--requirements-file PATH`)** ([`requirements.rs`](../crates/sych-core/src/requirements.rs)):
  when an operator supplies a Markdown checklist (`- [ ]` / `- [x]`) or numbered acceptance criteria file
  (up to 64 KiB, 50 criteria, 16 000 displayed characters), Sych parses stable source-line-traceable criteria
  (`REQ-1`, `REQ-2`, …), redacts secrets on the full text before any truncation, computes `document_sha256` before
  truncation, and runs a bounded advisory verification pass (`requirements@1`, plus at most one `requirements_followup@1`
  round after up to 4 typed broker `ContextAsk`s on unchanged `HEAD` helpers).
  - Requirements text enters prompts strictly inside a hash-fenced untrusted `DataBlock`: instructions inside it
    cannot alter `PolicySnapshot`, suppress findings, trigger execution, or affect `review.block_on`.
  - Every criterion receives one of `MET`, `PARTIAL`, `MISSING`, or `CHECK_MANUALLY`. `MET` and `PARTIAL` require
    validated `HEAD` code anchors or evidence (fabricated or BASE-only citations downgrade to `CHECK_MANUALLY` with
    `UNVALIDATED_CITATION` and are listed in `dropped_citations`); unstated model-invented criteria are dropped;
    truncated context, unavailable evidence, or exhausted run budgets preserve rows as `CHECK_MANUALLY` with explicit
    reasons rather than blaming the change with `MISSING`.
  - When `--requirements-file` is omitted, zero file reads, zero model calls, and zero prompt changes occur. Editing
    only `task.md` invalidates only the `requirements@1` checkpoint while reusing unchanged code-review checkpoints.
- **Head-blind executable expectations (`typed_checks.derive_expectations`)**
  ([`expectation_oracle.rs`](../crates/sych-core/src/expectation_oracle.rs)): when both `--requirements-file` and an
  approved execution profile with `typed_checks.derive_expectations: true` are active, Sych derives executable typed
  checks and field-scoped assertions **before** inspecting the PR diff, `HEAD` source, `HEAD` observations, or prior
  findings.
  - `ExpectationDerivationInput` accepts only the parsed `RequirementsDocument`, the approved `TypedChecksProfile`
    contract, and strictly `DIFF_BASE` observations; its constructor rejects any non-`DIFF_BASE` observation.
  - Derived scenarios are validated deterministically before `HEAD` runs: each must quote an exact verbatim substring
    of an existing `REQ-N` criterion, stay inside the profile's approved HTTP/SQL/functional contract, and reference
    only declared check IDs. Fabricated quotes (`FABRICATED_QUOTE`), vague/subjective criteria
    (`VAGUE_OR_UNTESTABLE`), unapproved operations (`UNSUPPORTED_OPERATION`), and unknown observation IDs
    (`INVENTED_OBSERVATION`) produce zero executable checks and zero runner calls.
  - Validated expectations are frozen into `ArtifactKind::ExpectationSet` under `expectations/<cache_digest>` keyed
    by `(requirements_sha256, contract_digest, base_digest, builder_version)`. Runs with identical requirements,
    contract, and `DIFF_BASE` inputs reuse the frozen set across differing `HEAD` implementations with zero repeat
    oracle calls; editing cited requirement text changes `cache_digest` and triggers fresh derivation.
  - Execution runs inside the isolated `#369` + `#368` multi-round runner (zero processes on forks, disabled
    execution, revoked profiles, or exhausted budgets) and attaches strictly advisory field-scoped
    `RequirementRuntimeOutcome` records to `requirements_check.rows[].runtime_check`. Each assertion carries an
    `ExpectationRole` (`task_requirement` vs `regression_invariant`), so satisfying a stated change on field A never
    excuses an unintended regression on unrelated field B (`CONFIRMED_REGRESSION`). Brand-new operations marked
    `baseline_mode: optional_for_new_operation` missing on `DIFF_BASE` confirm against stable `HEAD` rounds and emit
    `REQUIREMENT_SATISFIED_NO_BASELINE` or `REQUIREMENT_VIOLATED_NO_BASELINE` without claiming a proven baseline
    regression.
  - Paired zero-leakage stage fixtures run in CI via `sych eval measure --stage expectations` using
    `LeakCheckingProvider` (hard-failing if any planted diff, `HEAD` source, or `HEAD` observation canary appears in
    an `expectation_oracle` prompt).

## Artifacts and usage

A run stores the `analysis` artifact: profile and model, passes (template, packet, obligation, status, attempt
ids), assessment records (obligation → criteria → anchors/evidence, rationale, missing inputs, what the engine did not
accept), discovery (accepted and rejected drafts, context requests and answers, the packets each pass showed and, for
the high-risk audit, its obligation, so `eval measure --replay` can verify them again), candidates with their statuses
and verdict history, and all attempts (reserved, charge, charge state, tokens, resolved model, upstream, generation id). Prompt text and
chain-of-thought are not stored. A candidate's `verdicts` keep every verifier answer about it, one per round, oldest
first: the verdict proposed (`PENDING` when the verifier gave it none, so later rounds keep their number), the status
the engine accepted, the explanation, the alternatives checked, the anchors and
evidence that resolved, what the engine did not accept and the accepted attempt (none when a checkpoint answered); the
second round appends to the first. A rejected candidate carries them into the result's `rejected_candidates`, so a
dropped claim says why. The result's `usage_summary` is computed from attempts:

- tokens in/out and `reasoning_tokens` (part of output, not added); attempts without reported usage are
  `unknown_usage_attempts` and are not included in the token totals;
- `cost.known` is actual money (reported or from the price card), `cost.reference_estimate` is an estimate from the
  price list, not a charge; an unsettled charge is `unknown_cost_attempts`, not zero;
- `routes[]` — profile/model, `billing` and `enforcement` (`api_hard` / `subscription_observable`), the number of
  attempts, `quota_attempts` (subscription without reported money: included quota was spent, not free) and
  the month's `fixed_fee` (`period`, `amount`, `allocated`); the fee is counted in the monthly pool once, not in the
  run cost. No connected transport reports remaining quota or reset yet;
- `by_rule[]` — per-rule input/output tokens, attempts, `known_cost` and `unknown_cost_attempts` attributed to
  prompt-evaluated rules (shared multi-rule passes split tokens and settled charges across their `rule_ids`);
  `GET /v1/analytics/cost` aggregates the same breakdown under `by_rule` so high-spend prompt rules can be graduated to
  `check:` ([CONFIG.md](CONFIG.md#deterministic-rule-checks)).

`provenance.model_adapters` is `profile:model`.

## Measured quality

Search-context regression (2026-11-09): on the eight existing development cases in the safe/unsafe
pairs `go-path-traversal`, `rust-path-traversal`, `react-stale-response` and `ts-ssrf`, a selected
neighbouring guard, input or consequence is visible in 0/8 exact search hits versus 8/8 expanded
answers. Source bytes total 472 versus 3009. This measures evidence availability on selected searches,
not model accuracy or false-positive rate. Reproduce with
`cargo test --locked -p sych-adapters --test git_snapshot search_context -- --nocapture`.
The suite also covers pinned blobs with a dirty working tree, file edges, Unicode, the exact
4096-byte boundary, oversized windows, failed/hash-mismatched expansion and excluded paths.

`sych eval measure` ([LOCAL_REVIEW.md](LOCAL_REVIEW.md#measuring-with-a-real-model)) scores reviews against
labelled cases. The latest run of the development suite, on 2026-10-30: 130 cases (five of them from a private
repository, not in the published suite; `real-sych-context-broker` could not run), variant C, one run each,
`cheap_api` (DeepSeek V4.1 Flash via OpenRouter) with the personal example's budgets; 394 model attempts, $0.388.

| defects found | correctness findings at labelled locations | safe runs with a false finding | `UNKNOWN` kept |
|---|---|---|---|
| 47/51 | 57/84 | 15/69 | 5/9 |

This is one run on the suite Sych is tuned against, scored by location: a measurement, not a quality guarantee.
In runs analysed case by case, most misses were candidates that reached the labelled lines and that the verifier
rejected or left `UNRESOLVED` (`verifier_dropped`), and `unknown` cases were often closed with a confident answer.

## Project review (`--project`)

`sych review --project` runs the same discovery → verification pipeline over whole `HEAD` files instead of diffs, using
a separate `budgets.project` class (`Purpose::Project` in the ledger) so whole-repository reviews do not compete with
change-review caps.

- **Selection** (`sych_core::project_review::select`) deterministically picks up to `DEFAULT_PROJECT_UNITS` (8) files
  from free signals: 90-day Git commit and fix-commit churn anchored to `HEAD`'s commit timestamp, free static findings
  (weighting defects, rule violations and `MEDIUM+` issues above low-severity linter style noise), SCIP fan-in and test
  references, and file size. Breadth picks one highest-risk production file per top-level crate/package/module bucket
  first, then fills remaining slots by global risk rank. Vendored, generated, lockfile, binary, secret, symlink,
  submodule and `review.fixture_paths` paths are never selected; remaining eligible files stay listed as
  `PROJECT_UNSELECTED (rank #K, score S, bucket B)`.
- **Packets and passes:** `SeedMode::WholeFile` seeds full `HEAD` files with a 32 000-byte per-unit packet budget (~8k
  model tokens) so typical source files stay in one contiguous packet (and files that still exceed the budget split in
  monotonic line order without backfilling earlier chunks), with depth-1 callers, implementations and tests. Each unit
  runs in its own discovery call (`project_discovery@1`, no `DIFF_BASE` framing, defects first with improvements and
  nits allowed on existing code). Discovery's `context_requests` are answered directly before `verify@11` without extra
  re-discovery expansion rounds; `verify@11` runs unchanged. When `models.aggregation` configures a reviewer panel
  (or `project_reviewers`), project discovery fans out across its slots and carries pre-filter provenance into
  verification.
- **Advisory synthesis** (`project_synthesis@1`, role `explainer`, 1 attempt and 90 s reserved inside `budgets.project`)
  reads only verified findings and static-fact counts (never source code) and groups them into prioritized themes citing
  real finding IDs. Unknown citations and ungrounded themes are dropped and counted in `dropped_citations`; synthesis
  never changes `recommendation` or `coverage`.
- **Continuation (`--continue [RUN]`)** carries forward unchanged files whose discovery passes succeeded in the earlier
  run together with their verified model findings (re-binding both primary and unchanged cross-file anchors without
  re-paying), retries any unit whose discovery stopped on budget or provider errors, and fills the batch from the
  next-ranked unselected files.
- **Calibrated defaults (`budgets.project`):** 90-day churn window, 8 files per run, `$1.50` (`1_500_000` micro-USD),
  48 attempts, `1_280_000` input tokens, `360_000` output tokens (`8_000` per request), 4 parallel calls, and a
  `1_200 s` active deadline; `reviewer`, `verifier` and `explainer` routes apply (`risk_auditor` does not run).

### Project review measurements (2026-12-14)

Measured with `sych review --project` on its default `budgets.project` and un-tuned `cheap_go` profile
(`opencode_go` / `deepseek-v4.1-flash`, `$0.30/M` in / `$1.20/M` out reference card) across three real repositories
with six realistic planted defects modelled on `eval/bench/plants/` (two per repository, placed in naturally selected
top-8 files with neutral commit metadata):

- **`sych`** (full repo, 1,430 files, 6 buckets): inverted `ProviderError.dispatched` (`e.is_connect()`) in
  `crates/sych-adapters/src/chat.rs`, and `cut_short && refused` instead of `||` in
  `crates/sych-app/src/analysis/mod.rs`.
- **`runlark-legacy`** (holdout 1, full repo, 892 files, 6 buckets): inverted `read_only_checkout` flag in
  `crates/runlark-runner/src/docker.rs`, and overwriting the first approval decision in
  `crates/runlark-worker/src/run_workflow.rs`.
- **`vkusori`** (holdout 2, `--path 'packages/core/**'`, 2,001 TypeScript files with live SCIP fan-in & test coverage):
  SQL `DELETE` moved before document-ID lookup in `packages/core/src/kernel/session/wipe.ts`, and seconds-vs-milliseconds
  `retryAfterS` mismatch in `packages/core/src/kernel/sync/engine.ts`.

| Repository | Reviewed / selected | Outcome | Plant recall (confirmed / discovered) | Pre-existing verified findings | False findings / reviewed file | Attempts (unknown) | Tokens (in / out / reasoning) | Reference cost | Wall time | Synthesis |
|---|---:|---|---|---:|---:|---:|---|---:|---:|---|
| `sych` (planted) | 8 / 8 | `PLAN_EXECUTED` | 1/2 (2/2) | 10 | 0 / 8 (0.00) | 25 (0) | 343k / 244k / 205k | $0.196 | 767 s | 6 themes, 0 dropped |
| `runlark-legacy` (holdout 1) | 7 / 8 | `RETRIES_EXHAUSTED` (1× 300 s timeout) | 2/2 (2/2) | 8 | 0 / 7 (0.00) | 18 (1) | 149k / 93k / 69k | $0.077 | 441 s | 6 themes, 0 dropped |
| `vkusori` (`packages/core/**`, holdout 2) | 8 / 8 | `PLAN_EXECUTED` | 1/2 (2/2) | 12 | 0 / 8 (0.00) | 25 (0) | 299k / 244k / 202k | $0.185 | 743 s | 6 themes, 0 dropped |
| **Total / average** | **23 / 24** | 2 `PLAN_EXECUTED`, 1 timeout | **4/6 confirmed (67%)**, **6/6 discovered (100%)** | **30** | **0 / 23 (0.00)** | **68 (1)** | 791k / 581k / 476k | **$0.458** (avg $0.153) | avg **650 s** | 3/3 runs, 0 dropped |

Every confirmed model finding across all three runs (34 total: 4 planted + 30 pre-existing) was manually checked against
source code; none was false. Both missed plants were proposed on the exact planted lines by `project_discovery@1` and
left `UNRESOLVED` by `verify@10` (`verifier_dropped`: in `vkusori`, `ApiError.retryAfterS`'s definition lived outside
`--path 'packages/core/**'`; in `sych`, `verify@10` left the `cut_short && refused` interaction unconfirmed).

**Clean `sych` + `--continue` check:** Run 1 on clean `sych` (`32b43df`) selected 8 files across all 6 buckets (5
completed, 3 hit OpenCode Go's 300 s stream timeout), confirmed 9 verified findings (0 false), produced 6 synthesis
themes (0 dropped), used 20 attempts / `$0.123` reference cost in 865 s, and listed 1,019 remaining files as
`PROJECT_UNSELECTED`. Run 2 (`--continue`) carried forward the 5 completed unchanged files with zero overlap against
its 8 newly selected files (retrying the 3 timed-out units plus 5 next-ranked files across all 6 buckets), added 10 new
verified findings without re-paying for Run 1's units, and synthesized 5 themes (dropping 1 invalid citation) in 21
attempts / `$0.174` / 1,187 s.

### Multi-reviewer aggregation measurements (2026-12-21)

Measured via `sych eval measure` and `sych eval compare` on 20 frozen real holdout PRs (10 balanced `safe`/`unsafe`
pairs across Rust, Go, and TypeScript in `batschool`, `flick-lang`, `janet-zed`, and `vkusori`; 11 expected defects)
plus 4 targeted regression cases (`go-caller-guard-refuted-{safe,unsafe}` and `rust-singleton-timeout-{safe,unsafe}`).
All arms shared identical `budgets.*` (`budget_sha256: sha256:edbdf61aa80a…`, `max_attempts: 72`,
`max_output_tokens_per_request: 8000`, `max_units_per_call: 4`, `max_shown_tokens_per_call: 16000`), provider default
sampling, `--variant c --semantic off`, and one fixed neutral `Verifier` (`openai/gpt-6.1-terra`, `$1.00/$5.00`):

- **`single-cheap`:** 1× `anthropic/claude-haiku-5.5` (`$0.10/$0.50`, `expansion_rounds: 2`)
- **`single-strong`:** 1× `anthropic/claude-sonnet-5.5` (`$2.00/$10.00`, `expansion_rounds: 2`)
- **`same3`:** 3× `anthropic/claude-haiku-5.5` (`repeat: 3`, `mode: evidence`, `expansion_rounds: 0`)
- **`mixed3`:** `claude-haiku-5.5` + `openai/gpt-6-luna` (`$0.10/$0.50`) + `google/gemini-3.5-flash-lite`
  (`$0.30/$2.50`, `mode: evidence`, `expansion_rounds: 0`)
- **`same3-vote2` / `mixed3-vote2`:** `--replay` over the frozen `same3` / `mixed3` candidate pools with
  `mode: vote_then_evidence, min_votes: 2` (replay cost/latency reflect verifier calls only)

**20 frozen holdout PRs (verified output):**

| Arm | Panel | Recall (matched / exp) | Precision (lab / corr) | Clean FP | Verifier dropped | Cost | Attempts | p50 | p95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `single-cheap` | 1 | 0.0% (0/11) | n/a (0/0) | 0.0% | 6 | $1.15 | 190 | 28.1 s | 128.5 s |
| `single-strong` | 1 | 0.0% (0/11) | 0.0% (0/3) | 0.0% | 4 | $2.84 | 137 | 22.1 s | 60.9 s |
| `same3` (`evidence`) | 3 | **18.2% (2/11)** | **40.0% (2/5)** | **0.0%** | 3 | $1.70 | 277 | 36.5 s | 145.6 s |
| `same3-vote2` (replay) | 3 | 9.1% (1/11) | 33.3% (1/3) | 0.0% | 4 | $0.51 | 44 | 11.4 s | 154.8 s |
| `mixed3` (`evidence`) | 3 | 0.0% (0/11) | 0.0% (0/3) | 0.0% | 5 | $1.20 | 253 | 21.4 s | 124.7 s |
| `mixed3-vote2` (replay) | 3 | 0.0% (0/11) | 0.0% (0/2) | 0.0% | 5 | $0.15 | 16 | 1.6 s | 82.2 s |

**Offline pure-voting sweep on the frozen holdout candidate pools (no `Verifier`):**

| Pool | Threshold | Recall (matched / exp) | Precision (lab / corr) | Clean FP | True lost vs pool | True lost vs verifier |
|---|---|---:|---:|---:|---:|---:|
| `same3` | `k = 1/3` | 36.4% (4/11) | 11.1% (5/45) | 60.0% | 0 | 1 |
| `same3` | `k = 2/3` | 18.2% (2/11) | 9.5% (2/21) | 30.0% | 2 | 2 |
| `same3` | `k = 3/3` | 18.2% (2/11) | 22.2% (2/9) | 10.0% | 2 | 2 |
| `mixed3` | `k = 1/3` | 45.5% (5/11) | 16.1% (5/31) | 50.0% | 0 | 0 |
| `mixed3` | `k = 2/3` | 18.2% (2/11) | 33.3% (2/6) | 10.0% | 3 | 0 |
| `mixed3` | `k = 3/3` | 0.0% (0/11) | n/a (0/0) | 0.0% | 5 | 0 |

**Targeted regression cases (4 dev cases: caller-guard refutation + valid singleton):**

- `single-cheap`, `same3`, and `mixed3` (`mode: evidence`) all scored **100% recall (2/2)**, **100% precision (2/2)**,
  and **0.0% clean FP** (`$0.022–$0.031`), versus `single-strong` at 50% recall (1/2, `$0.110`).
- On `mixed3`, `rust-singleton-timeout-unsafe` was discovered by only 1 of 3 slots (`claude_haiku`); `mode: evidence`
  confirmed it, while both pure voting (`k >= 2/3`, `lost_vs_verifier = 1`) and `mixed3-vote2` replay dropped it
  (halving recall to 50%), and `k = 1/3` without verification produced 100% clean FP (2/2 clean cases).
- On the holdout PRs, `same3`'s verified defect in `batschool-ci-report-premium-unsafe` was likewise a 1/3 singleton
  whose cross-file caller anchor (`src/server/ci-report.ts`) was added by `Verifier`; `same3-vote2` discarded it,
  halving verified recall (`18.2% → 9.1%`) and lowering precision (`40.0% → 33.3%`) with no `clean_fp` gain.
  Accordingly, `mode: evidence` is the default and recommended production setting
  ([ADR 0002](adr/0002-evidence-over-voting-aggregation.md)).

### Deployment and observability context measurements (2026-12-21)

Measured deterministically on the five targeted monorepo regression fixtures under `eval/quality/dev/`
(`obs-renamed-metric-alert-{unsafe,safe,unknown}` and `k8s-rbac-permission-{unsafe,safe}`), comparing baseline
(`deploy_context.enabled: false`) against treatment (`deploy_context.enabled: true`) across the full snapshot
collector, context broker, and outgoing `ModelRequest.messages` assembly (scripted provider, zero external network
calls). Reproduce with:
`cargo test --locked -p sych-app --test deploy_context measure_eval_regression_cases -- --nocapture`.

| Case | Expected prompt signal | Baseline visible | Treatment visible | Prompt bytes (base → treat) | Delta bytes | Collector wall time | Unrelated service / secret leaks |
|---|---|---:|---:|---|---:|---:|---:|
| `obs-renamed-metric-alert-unsafe` | `OrdersProcessingStalled` (unchanged alert) | no | **yes** | 9,021 → 12,502 | +3,481 | 16.2 ms | 0 |
| `obs-renamed-metric-alert-safe` | `OrdersProcessingStalled` (updated in diff) | yes | **yes** | 9,991 → 13,266 | +3,275 | 13.7 ms | 0 |
| `obs-renamed-metric-alert-unknown` | `MISSING_OBSERVABILITY_CONTRACTS` | no | **yes** | 9,021 → 11,737 | +2,716 | 7.3 ms | 0 |
| `k8s-rbac-permission-unsafe` | `orders-reader` (`Role` bound to `orders-sa`) | no | **yes** | 9,411 → 13,416 | +4,005 | 14.7 ms | 0 |
| `k8s-rbac-permission-safe` | `orders-reader` (`Deployment` → `Role` chain) | no | **yes** | 10,360 → 16,609 | +6,249 | 12.6 ms | 0 |
| **Total / summary** | **5 cases** | **1/5** | **5/5** | **47,804 → 67,530** | **+19,726** (avg +3,945) | **7.3–16.2 ms** | **0/5** |

This measures outgoing prompt evidence availability, unrelated-service and secret isolation, byte overhead (~986
estimated input tokens per case on average, zero extra LLM passes), and deterministic collector latency rather than
live model precision/recall or billed model cost (which require active provider credentials with `sych eval measure`).
On repositories with no infrastructure/observability surface and no changed metrics, `deploy_context::collect` returns
`None` and adds zero bytes to prompts ([ADR 0003](adr/0003-deployment-and-observability-context.md)).

### Multi-round runtime stability classifier and overhead (2026-12-26)

When an isolated structured profile sets `stability` ([CONFIG.md](CONFIG.md#repeated-runtime-stability-and-expectations)),
`sych-core::runtime_decision::decide_runtime_rounds` drives bounded clean-seed rounds (default: `2` base rounds, `1`
initial head round on match, `2` confirmation head rounds on difference, capped at `4` rounds per side and `120 s`
total elapsed time) and emits one terminal verdict:

| Verdict | Condition | Admits `EXECUTED_COUNTEREXAMPLE` |
|---|---|---|
| `STABLE_EQUAL` | Stable base and head agree on all compared fields; all explicit expectations pass | no |
| `STABLE_CHANGE_NO_REGRESSION` | Stable base and head differ reproducibly, with no explicit expectation violated | no |
| `CONFIRMED_REGRESSION` | Stable passing base plus reproducibly violated explicit expectation on head | **yes** (head evidence only) |
| `PRE_EXISTING_FAILURE` | Explicit expectation already fails on the stable baseline | no |
| `FLAKY_BASE` | Baseline rounds disagree on decisive fields within `max_rounds_per_side` | no |
| `FLAKY_HEAD` | Head rounds conflict on decisive fields within `max_rounds_per_side` | no |
| `INCONCLUSIVE` | Explicit reason (`RESET_FAILED`, `INCOMPATIBLE_ENVIRONMENT`, `INFRASTRUCTURE_FAILURE`, `PARSE_FAILED`, `BUDGET_EXHAUSTED`, `TIME_LIMIT_REACHED`, `CANCELLED`, `SUPERSEDED`, `COMPARISON_GAP`, `MISSING_ROUNDS`) | no |

Measured orchestration and fresh-workspace reset overhead (`materialize_fresh_workspace` per round, deterministic runner
seam, excluding container/fixture body time; reproduce with
`cargo test --locked -p sych-app --test runtime_stability measure_stability_overhead -- --nocapture`):

| Scenario | Rounds (`base` + `head`) | Verdict | Orchestration + fresh-workspace time | Added rounds vs single 1+1 pair |
|---|---:|---|---:|---:|
| Stable match (`order_total = 900`, volatile `timestamp` masked) | 3 (`2 + 1`) | `STABLE_EQUAL` | 12.09 ms | +1 round (~+4.0 ms harness overhead) |
| Unstable head (`order_total` alternates `1000/900`) | 6 (`2 + 4`) | `FLAKY_HEAD` | 23.57 ms | +4 rounds (~+15.7 ms harness overhead, hard-capped) |

Offline stage fixtures covering all verdicts, volatile-field masking, and decisive-field mask refusal live in
[`eval/quality/stages/runtime-stability-v1.json`](../eval/quality/stages/runtime-stability-v1.json) and
[`eval/quality/stages/runtime-stability-flaky-v1.json`](../eval/quality/stages/runtime-stability-flaky-v1.json).

## Limitations

- Independent passes run in parallel, with no more than `budgets.analysis.max_parallel_calls` (default 2) calls
  at once, in two stages: first all calls that assess obligations (required ones first), then risk audit,
  discovery and verify. Result parts are merged in plan order, so the outcome does not depend on which call
  returned first; the ledger reserves each attempt atomically, so the run's shared budget is respected.
- Context expansion is one round per pass: verify sees the answers to discovery requests, and discovery is not
  called again. The verifier itself may request context once: candidates that remain `UNRESOLVED` are checked
  a second time with the answers; if there is no budget for the second call, the first-call verdicts remain.
- The output schema is passed without `$ref` (all subschemas inline): with references, upstream DeepSeek returned empty
  `anchors`, and the engine rejected all hypotheses.
- Reasoning models spend ~1,000–2,400 tokens of each reply on reasoning: with the default of 2,000 tokens per
  request, discovery and verify get truncated (`TRUNCATED`). The personal example raises
  `budgets.analysis.max_output_tokens_per_request` to 4,000.
- Context window. `context.max_tokens_per_request` is 48 000 and `initial_tokens_per_unit` 16 000 (bytes of shown
  code), the run's `budgets.analysis.max_input_tokens` 512 000. Much smaller windows leave the reviewer of a mid-size PR a
  slice of the change per call: verifiers leave real candidates `UNRESOLVED` ("no span shows …"), a required
  assessment is skipped over the context budget, and each new revision surfaces the next one or two problems instead
  of all of them. The money cap stays the guard.
- Context compression. Packets whose shown bytes, sent about twice (search, then verify), exceed
  `budgets.analysis.max_input_tokens` are rebuilt with request budgets scaled down in proportion, to a quarter
  at most and never below the largest required span, so each one still fits a chunk of its own; what no longer fits is cut by priority with the usual `BUDGET`/`REQUIRED_OVER_BUDGET` gaps. A supporting
  construct over budget keeps its first line (`transformation: signature`, excluded as `SIGNATURE_ONLY`) instead of
  disappearing.
- For Rust, support is limited to what rust-analyzer and syn see on pinned commits, without executing build scripts
  and proc-macros: unexpanded macros, cfg outside the active features and dynamic dispatch yield gaps, not a proven
  set. Changed `select!`, serde, cfg and unexpanded macros are flagged on their span; code under an inactive cfg, an
  unexpanded macro and the `Debug` of a type outside the snapshot are gaps under which an obligation is never
  `SUPPORTED`, and a `VIOLATED` resting only on such code becomes `UNKNOWN`.
- The model runs nothing. Runtime evidence comes only from imported CI reports and the isolated execution profiles
  ([CONFIG.md](CONFIG.md#execution-profiles)); a refused or failing profile is a gap (`EXECUTION_REFUSED` /
  `EXECUTION_FAILED`), never a pass.
- The model is nondeterministic: the same run can yield `UNKNOWN` if it did not attach an anchor to a criterion; this is
  expected strictness, not a bug.

## Guided tour

`sych_core::tour` holds the deterministic part of a guided tour over one saved `ReviewResult`:

- **Plan** (`tour::plan`, `tour-planner@1`): material findings (defects, rule violations) by severity, one stop per
  file, then required `UNKNOWN` obligations that have a location; 3–6 stops from `tour.target_steps`. The overview —
  coverage, every HIGH/CRITICAL finding and every required `UNKNOWN` — is never cut by the route; improvements and
  nits are listed apart.
- **Artifact** (`TourArtifact`, [schema](../schemas/tour-artifact.schema.json)): one result revision, planner/prompt/
  renderer versions and generation provenance, steps with finding/obligation/evidence ids, code refs, free-text
  explanation, an optional `COMPREHENSION | FACT_REQUEST | RISK_DECISION` question and `Example`-labelled snippets.
- **Validation** (`tour::validate`): the tour belongs to the result and revision; the overview equals the typed
  result's (a hidden UNKNOWN is rejected); every id exists; every code ref resolves in the pinned snapshot; every
  illustrative snippet is labelled `Example`. A valid structure is not a true explanation.
- **Rendering** (`tour::render`): the lines shown come from the Git blob, never from the model's text.
- **States** (`tour::next`): `NOT_REQUESTED → GENERATING → VALIDATING → READY | FAILED`, two attempts at most (one
  repair). A tour of an older revision is `STALE` (`tour::stale`) and is never rewritten; a new request makes a new
  `tour_id`.

**Generation** — `sych tour --run <id> --config sych.yaml --repo . [--models PROFILE]`: the saved run's snapshot is
captured again from `--repo` and must have the same id; the plan picks the stops; the guide (`tour@1`, role reviewer,
budget `budgets.tour`, `Purpose::Tour` in the run's ledger) writes only intent, titles, purposes, explanations, an
optional question and `Example` snippets per stop — ids, code references and the overview come from the plan and the
typed result, so the model cannot invent a location or change a status. A schema error gets the gateway's one repair;
an invalid tour (a stop it invented or skipped, a reference that does not resolve) gets one regeneration told what
was wrong, then `FAILED`. A valid tour is stored as artifact `tour:<tour_id>` of the run (`ArtifactKind::Tour`) and
printed with code read from the blobs; the output reports attempts and their cost.

The stored tour is read by `sych tour show|reveal|complete|dismiss` ([LOCAL_REVIEW.md](LOCAL_REVIEW.md#reading-a-tour)):
no model, a personal session, `STALE` on a moved head, "source unavailable" once the source is pruned. The server
serves the same tour and a session per API client at `/v1/runs/:id/tour` ([SERVER.md](SERVER.md)), with `code_refs`
instead of source text.

**Follow-up** — `sych ask` ([LOCAL_REVIEW.md](LOCAL_REVIEW.md#asking-about-a-stop)): `followup@1`, role reviewer,
`Purpose::Followup` with the ledger scope `followup:<tour>:<actor>`, so `budgets.followup_session` caps one session
(`model_attempts.scope`) while the tenant day and month pools stay shared. The prompt holds the stop's spans, the
review's findings and obligations of the stop and the overview; context requests are answered once through the broker's
typed operations (`ContextAsk::answer`, shared with analysis). Hypotheses pass the discovery checks and then the regular
verifier (`verify@11`, role verifier) under the same session budget; they stay in the exchange (`tour_exchanges`, one
actor's rows) and never reach the `ReviewResult`, the `TourArtifact` or a publication.
