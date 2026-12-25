# ADR 0005. Business-invariant review and opt-in focused verification

**Status:** accepted, December 25, 2026. **Affects:** `sych-core` (`invariants`, `finding`, `report_view`, `config::repo`, `broker::invariants`, `analysis::{invariants, verify}`), `sych-adapters` (`invariants`, `execution`), `sych-app` (`analysis::{invariants, verify}`, `review`, `render::invariants`, `storage`), and `.sych/config.yaml` (`invariants`).

## Problem

Generic diff discovery inspects modified hunks line by line, which frequently misses cross-function business-invariant regressions in three recurring classes:

1. **State transitions:** removing or weakening a guard in a state machine, skipping an invalid-transition check, or allowing terminal states to transition back without preserving the invariant established in `DIFF_BASE` or type definitions.
2. **Cache consistency:** mutating persisted state while removing, renaming, or mismatching the cache invalidation / query-key eviction path relative to sibling readers and writers.
3. **Idempotency:** wrapping a non-idempotent side-effecting callee in a retry loop, or removing/weakening deduplication / idempotency-key enforcement on replayable handlers.

At the same time, widening review scope toward logic-bug hunting introduces three severe hazards:

- **Ungrounded speculation:** free-form reasoning about "business logic" fabricates invariants that are not backed by repository source, blurring confirmed regressions and speculative hypotheses.
- **Unbounded cost and latency:** multi-step invariant exploration and test verification can exhaust review budgets or stall PR latency if not bounded by explicit per-pass attempt, spend, and wall-clock caps.
- **Unsafe code execution:** letting an LLM write or run arbitrary test scripts against untrusted PR code (especially forks) violates Sych's default no-execution boundary.

## Decision

Sych implements a **hybrid bounded business-invariant pass** scoped to `state_transition`, `cache_consistency`, and `idempotency`, preserving the default no-execution boundary:

1. **Deterministic source-backed collection (`sych-adapters::invariants`):**
   - Inspects changed non-test, non-fixture Rust, TypeScript/JS, Go, and Python functions (skipping `--project` and `fast_static` runs) and returns `None` when no invariant domain triggers.
   - Collects bounded `InvariantCase` records carrying the `DIFF_BASE` and `HEAD` enclosing functions, `affected_change` `CodeRef`s, source-backed `InvariantSourceRef`s (`base_function`, `state_definition`, `doc_contract`, `sibling_operation`, `callee_contract`, `policy_contract`), and `ExistingTestRef`s correlated with matched head-bound `#288` CI test results.
   - Emits `EvidenceKind::Contract` (`TrustClass::DerivedLocal`, `BindingKind::Source`).

2. **Bounded `business_invariant@1` pass with strict dual-anchor linkage:**
   - Runs only on `ReviewScope::Change` when `facts.invariants` has triggered cases and `.sych/config.yaml` `invariants.enabled` is true (default).
   - Enforces explicit per-pass limits (`invariants.max_attempts`, `invariants.max_cost_micro_usd`, `invariants.timeout_seconds`) inside the run's shared ledger and deadline, reserving verifier capacity and recording `INVARIANT_LIMIT_REACHED` without aborting the rest of the review.
   - Every proposed candidate (`InvariantCandidateDraft`) must resolve **both** non-empty `invariant_source_anchors` and non-empty `affected_change_anchors` inside handed-out spans; any candidate missing either linkage or citing unshown coordinates is dropped.

3. **Strict separation of confirmed regressions and hypotheses (`verify@11`):**
   - Unverified or `UNRESOLVED` invariant candidates remain `InvariantVerificationKind::Hypothesis` in `unresolved_candidates` and are rendered separately from confirmed regressions.
   - `admissible(...)` in `sych-core::analysis::verify` requires non-empty `invariant_sources` and `affected_changes` before confirming an invariant candidate.
   - Confirmed findings record `InvariantVerificationKind::ExecutedRegression` when backed by `Support::ExecutedCounterexample`, or `InvariantVerificationKind::StaticRegression` when backed by `Support::StaticTrace` / `Support::SemanticArgument`.
   - `Support::ExecutedCounterexample` is admissible **only** when the run contains a real head-bound `EvidenceKind::Test` record with `TrustClass::DerivedLocal`, `BindingKind::Environment`, `Validity::Valid`, and a failing assertion or `BASE_DIFFERS` outcome, and the verdict explicitly cites that evidence ID.

4. **Default no-execution boundary with opt-in isolated verification:**
   - `invariants.verify_mode` defaults to `static_only` (zero repository code execution).
   - `verify_mode: existing_tests` correlates matched `#288` head-bound CI test outcomes and optionally invokes an admin-approved profile only when `execution.enabled` is true and `!fork`.
   - `verify_mode: focused_test` invokes `sych-adapters::execution::run_focused_invariant_check` **only** when `execution.enabled` is true, `!fork`, and an admin-approved digest-pinned profile is explicitly configured (`invariants.verification_profile`). It writes the structured `FocusedTestSpec` JSON outside the workspace, mounts it read-only (`:ro`), and exposes its path via `SYCH_FOCUSED_TEST_SPEC` inside a `--network none --cap-drop ALL --read-only` Docker container; model output never constructs shell commands or executable paths. When execution is disabled or the PR is a fork, Sych records `INVARIANT_EXECUTION_DISABLED` / `EXECUTION_REFUSED` and keeps the candidate unverified unless static proof suffices.

## Alternatives Considered

**Prompt-only generic logic-bug discovery.** Asking the existing `discovery@13` pass to "check business invariants" requires no new collector or schema, but research on LLM logic-bug review shows high recall gaps when cross-file invariant sources (callee docstrings, sibling cache readers, state enum definitions) are absent from diff hunks, and high false-positive rates when models invent undocumented invariants. Rejected because it provides neither source-backed context nor structured linkage to invariant sources.

**Pure static pattern rules.** Writing deterministic AST lints for state machines, cache invalidation, and retry loops avoids model cost, but cannot judge domain-specific transition validity, custom query-key namespaces, or semantic idempotency guarantees documented on callees. Rejected as a standalone strategy because rigid syntactic rules either miss real bugs or drown developers in false positives; deterministic AST extraction is instead used only to gather bounded source-backed evidence.

**Unbounded autonomous test generation and execution.** Allowing an agent loop to synthesize arbitrary test files and execute them in a container can produce strong counterexamples, as explored in recent bug-hunting research, but violates Sych's trust boundary for untrusted PRs and forks, introduces unbounded runtime and token spend, and risks arbitrary code execution or flaky environment failures. Rejected in favor of a `static_only` default and an opt-in, admin-approved, digest-pinned Docker profile that accepts only structured read-only scenario data (`FocusedTestSpec`) with explicit attempt, cost, and timeout caps.

## Consequences

- **Bought:** Source-backed cross-file context (callee contracts, state definitions, sibling cache operations, and correlated `#288` existing tests) reaches the model only when a PR touches one of the three target domains (`None` on unrelated PRs); confirmed regressions carry verifiable `(invariant_source, affected_change)` links and distinguish executed counterexamples from static traces and unverified hypotheses; spend, attempts, and wall-clock time are hard-capped; default runs execute zero repository code.
- **Cost:** Opt-in `focused_test` verification requires operators to supply a digest-pinned runner image capable of reading `/sych-focused-test.json` and emitting `sych_manifest` outcomes, and static extraction heuristics cover the three prototype domains across Rust, TypeScript/JS, Go, and Python rather than arbitrary domain-specific invariants.
- **Compatibility:** `invariants` config omits from `PolicySnapshot` at defaults, `RunFacts.invariants` is boxed and omitted when `None`, and `invariant: Option<InvariantLink>` on `Candidate`, `Finding`, `ReportFinding`, and `ReportUnresolved` is additive and omitted when `None`, preserving existing policy hashes, v1 golden fixtures, and `/v1` OpenAPI compatibility.
