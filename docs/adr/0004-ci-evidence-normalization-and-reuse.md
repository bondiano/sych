# ADR 0004. CI evidence normalization and strict revision/config reuse

**Status:** accepted, December 25, 2026. **Affects:** `sych-core` (`ci`, `config`, `analysis`), `sych-adapters` (`ci::normalize`, `github`, `gitlab`), `sych-app` (`server::ci`, `review`, `render`), `sych.yaml` (`scm.github[].ci_reports`, `ci_checks`), and `.sych/config.yaml` (`ci.expected_checks`).

## Context

Sych previously authenticated GitHub Actions workflow artifact downloads (`ci_reports`) and imported local CI files (`--ci-facts`), but left four gaps:

1. **Provider normalization:** GitHub Check Runs (`GET /repos/{r}/commits/{sha}/check-runs`) and GitLab CI pipeline jobs (`#215`) had no shared normalized check model, no validated links to original jobs (`html_url` / `web_url`), and no classification for infrastructure failures (`timed_out`, `startup_failure`, GitLab `runner_system_failure`, `stuck_or_timeout_failure`, etc.) or GitLab `allow_failure: true`.
2. **Synthetic merge-result SHA drift:** GitHub `pull_request` runs test synthetic merge commits (`refs/pull/N/merge`) and GitLab merged-results pipelines test `refs/merge-requests/N/merge` whose `pipeline.sha` differs from `diff_refs.head_sha`. Checking only that the second parent equals `head` missed target-branch drift when `target_tip` advanced after the merge commit was built.
3. **Retries and artifact correlation:** Re-running a workflow attempt or retrying a GitLab job creates multiple runs/jobs and potentially multiple artifacts with the same name. Selecting the first matching artifact or job in API order risked pairing an attempt-1 artifact with an attempt-2 job.
4. **Cross-run reuse (`#219`):** Local re-reviews and server successors reused model checkpoints, but had no strict predicate to reuse prior CI evidence only when tested revision, environment, and command/config identity still matched — and to report unmatched prior CI evidence explicitly as `UNKNOWN`.

## Research Comparison

### 1. Merge-result SHA mapping

| Strategy | Strengths | Weaknesses | Role in Sych |
|---|---|---|---|
| **1. Match `head_sha` only** | Simple, zero extra Git fetches | Misses GitLab merged-results pipelines (`pipeline.sha` is the synthetic merge commit) and cannot prove what GitHub `pull_request` checked out | **Source-head path only** (`CiBindingKind::SourceHead`) |
| **2. Trust provider PR/MR association without parent check** | Handles merged-results pipelines automatically | Accepts stale merges after `target_tip` moves, merge trains with extra commits, and rebased/wrong checkouts | **Rejected** |
| **3. Verify 2-parent merge commit `[target_parent, head]` ignoring `target_parent`** | Proves `head` was merged | Silently accepts stale merge results after `target_tip` advances | **Rejected** |
| **4. Verify exact 2-parent merge commit `[target_tip, head]` in bare mirror** | Proves both `head` and current `target_tip`; detects target drift (`CI_STALE_MERGE_RESULT`) and rejects octopus/merge-train/unproven commits (`CI_BINDING_UNVERIFIED`) | Requires fetching the merge commit OID (or `refs/merge-requests/:iid/merge`) into the bare mirror | **Selected design** |

### 2. Retries and artifact correlation

| Strategy | Strengths | Weaknesses | Role in Sych |
|---|---|---|---|
| **1. First match in API order** | Constant work | Picks stale attempt-1 artifacts or superseded jobs depending on provider sort order | **Rejected** |
| **2. Latest by `(run.id, run.run_attempt)` / highest job ID + attempt-timestamp artifact match** | Deterministic latest attempt; records `retried_count`; prefers artifacts created at or after `job.started_at` (tie-break highest `artifact.id`) | Requires reading `include_retried=true` on GitLab and `created_at` on GitHub artifacts | **Selected design** |

### 3. Missing / expired artifacts and non-execution conclusions

| Strategy | Strengths | Weaknesses | Role in Sych |
|---|---|---|---|
| **1. Treat green check run as full report substitute** | Fewer gaps when artifacts expire | Hides missing test/diagnostic details and conflates `neutral` / `allow_failure` / skipped jobs with executed passes | **Rejected** |
| **2. Explicit gap codes + normalized check records (`UNKNOWN` when unmatched)** | Preserves original job links, distinguishes `CI_JOB_SKIPPED`, `CI_JOB_CANCELLED`, `CI_INFRA_FAILURE`, `CI_ARTIFACT_MISSING`, `CI_ARTIFACT_EXPIRED`, `CI_ALLOW_FAILURE_UNVERIFIED`, and never treats non-execution as a pass | Leaves coverage `PARTIAL` until a valid run completes | **Selected design** |

### 4. Cross-run CI evidence reuse (`#219` and server successors)

| Strategy | Strengths | Weaknesses | Role in Sych |
|---|---|---|---|
| **1. Reuse latest green CI on the branch** | High reuse rate | Reuses stale results across commits, target-tip drift, toolchain upgrades, or workflow edits | **Rejected** |
| **2. Reuse by `head` SHA only** | Catches source edits | Reuses stale CI after `.github/workflows/*.yml`, `.gitlab-ci.yml`, `target_tip`, toolchain, or feature changes | **Rejected** |
| **3. Strict 3-tuple reuse: `(tested_revision, environment, command/config identity)`** | Reuses exact matches with `reused_from` provenance and preserved `job_url`; rejects any drift as explicit `CI_STALE_RESULT` / `CI_STALE_MERGE_RESULT` / `CI_ENV_MISMATCH` / `CI_CONFIG_MISMATCH` (`UNKNOWN`) | Requires hashing active CI config files from the pinned snapshot and validating optional selector expectations | **Selected design** |

## Decision

1. **Provider-neutral `CiCheckRun` model:** Normalize GitHub Check Runs, GitHub Actions jobs, and GitLab pipeline jobs into `sych_core::CiCheckRun` carrying `CiRevisionIdentity`, `CiEnvironmentIdentity`, `CiCommandConfigIdentity`, canonical `identity_sha256` (recorded in `Evidence.producer.config_hash`), `artifact_status`, `retried_count`, `allow_failure`, validated `job_url` (`safe_http_url`), `reused_from`, and `CiMatchStatus::Matched | Unmatched { reasons }`.
2. **Strict synthetic merge-commit verification:** `verify_commit_binding` verifies `tested_sha == head` (`SourceHead`), or a 2-parent merge commit `[target_tip, head]` (`MergeResult`). A 2-parent merge commit `[old_target, head]` where `old_target != target_tip` is marked `TargetTipDrift` (`CI_STALE_MERGE_RESULT`, `Validity::Stale`), and octopus/merge-train/unproven checkouts stay `Unverified` (`CI_BINDING_UNVERIFIED`).
3. **Explicit infrastructure failure and `allow_failure` handling:** GitHub `timed_out`, `startup_failure`, `stale`, `action_required` and GitLab infrastructure `failure_reason` values map to `CiCheckOutcome::InfrastructureFailure` (`CI_INFRA_FAILURE`, `Validity::Failed`). GitHub `neutral` maps to `Skipped` (`CI_JOB_SKIPPED`). GitLab `failed` with `allow_failure: true` maps to `AllowFailureUnverified` (`CI_ALLOW_FAILURE_UNVERIFIED`, `UNKNOWN`).
4. **Strict `#219` & `#215` integration:**
   - `#215` (`sych review <GitLab URL>` with `--ci-checks` or target-tip `ci.expected_checks`) reads MR pipelines (including merged-results pipelines), fetches synthetic merge commits into the mirror when needed for parent verification, reads jobs with `include_retried=true`, and normalizes them with `web_url` job links.
   - `#219` local re-reviews and server successors load parent `RunFacts` and run `reuse_parent_ci`: exact matches on revision + environment + command/config identity (including hashed `.github/workflows/*` and `.gitlab-ci.yml`) are reused with `reused_from = Some(parent_run_id)` and preserved `job_url`; mismatches emit concrete `CI_*` gaps (`UNKNOWN`).

## Consequences

- Leaving `ci.expected_checks` empty and omitting optional `CiManifest` / `CiOrigin` / `CiReportSelector` fields keeps existing `PolicySnapshotId` hashes, v1 golden fixtures, and `/v1` OpenAPI compatibility intact.
- Every unmatched, stale, skipped, cancelled, infrastructure-failed, or config-drifted CI result stays explicitly `UNKNOWN` with a link to its original CI job.
