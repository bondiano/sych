# ADR 0002. Evidence-based verification over model-agreement voting

**Status:** accepted, December 21, 2026. **Affects:** multi-reviewer aggregation, `Verifier`, `sych.yaml` (`models.aggregation`), and `sych eval`.

## Context

Running multiple independent reviewers (same-model repeats or mixed models) improves defect recall over a single reviewer, raising the question of how to aggregate their candidates into findings. Majority voting (`k`-of-`N` consensus) is a common pattern in multi-agent code reviewers, but it drops valid singleton findings spotted by only one model and still confirms shared blind-spot false positives when multiple models miss an unchanged caller or guard outside the diff.

## Decision

Production aggregation always confirms findings through the evidence-based **Verifier** (`Role::Verifier`), never by model agreement alone:

- **Default production mode (`evidence`):** every raw candidate from the **Reviewer Panel** is retained with pre-filter **Candidate Provenance** and verified by a blind **Verifier** (which does not see vote counts or proposer model identities, and can request bounded caller and guard context).
- **Pure voting (`k`-of-`N` without verification):** strictly benchmark-only in `sych eval` so we can measure precision, recall, and true findings lost at each voting threshold without violating Sych's evidence invariant in production.
- **Optional vote pre-filter (`vote_then_evidence`):** retained only as an opt-in verifier-cost knob (`min_votes >= 2`) whose surviving candidates still pass through the **Verifier**. Live measurements show `evidence` strictly dominates it on 3-slot panels because `vote_then_evidence` drops valid singleton defects without improving clean-PR false-finding rate.

## Considered Options

- **Allow pure `vote` confirmation in production:** cheaper by skipping verification, but bypasses `STATIC_TRACE` and anchor admissibility rules and promotes unanimous hallucinations when models share a blind spot.
- **Add a separate `Judge` stage/role in front of `Verifier`:** adds latency, spend, a new model role, and terminology collision with offline `eval judge`, while duplicating context-request capabilities `Verifier` already owns.

## Consequences

- `Verifier` stays the single runtime decision-maker; `Judge` remains exclusively the offline evaluation scorer (see `GLOSSARY.md`).
- Candidate provenance is preserved before filtering in the analysis artifact and carried as additive metadata onto candidates and confirmed findings, enabling offline voting-threshold sweeps over frozen candidate pools.
- Live benchmark ([#290](https://github.com/bondiano/sych/issues/290), 20 frozen real holdout PRs + 4 targeted regression cases, fixed `openai/gpt-6.1-terra` verifier, matched `budgets.*`) confirmed the decision:
  - Evidence-based verification held `clean_false_finding_rate` at **0.0%** across all 60 clean-PR runs, whereas unverified voting produced **50–60%** clean FP at `k = 1/3`, **10–30%** at `k = 2/3`, and still **10%** even at unanimous `k = 3/3` on same-model repeats while dropping **50–100%** of discovered true findings at `k >= 2/3`.
  - On the 20 holdout PRs, a 3× cheap panel (`same3`, `$1.70`) achieved the highest verified recall (**18.2%**, **40.0%** precision, **0.0%** clean FP) at 40% lower cost than a single stronger reviewer (`single-strong`, `$2.84`, **0.0%** recall); replaying `vote_then_evidence (min_votes: 2)` over the same frozen candidate pools halved verified recall (`18.2% → 9.1%` on `same3`; `100% → 50%` on `mixed3` targeted dev cases) by discarding valid singleton findings with no `clean_fp` gain.
  - See [docs/ANALYSIS.md](../ANALYSIS.md#multi-reviewer-aggregation-measurements-2026-12-21) for the full comparison tables.
