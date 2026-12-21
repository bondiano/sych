# Sych

Evidence-based code review engine that turns source changes, static facts, and bounded model passes into verified findings and rule-compliance outcomes.

## Language

**Verifier**:
The evidence-based review stage that checks candidates against source spans and bounded repository context to confirm, reject, or leave each candidate unresolved.
_Avoid_: Judge (in runtime review), validator

**Judge**:
The offline evaluation scorer—human or automated—that matches review findings against benchmark ground-truth labels by meaning.
_Avoid_: Verifier

**Candidate**:
An unverified defect, rule-violation, improvement, or nit hypothesis proposed before verification or filtering, carrying its origin and proposer provenance.
_Avoid_: Finding (before verification), draft, alert

**Finding**:
A confirmed defect, rule violation, improvement, or nit backed by verifiable evidence or a deterministic check, never by model agreement alone.
_Avoid_: Candidate, comment, warning

**Reviewer Panel**:
A configured set of reviewer slots that independently propose candidates over the same review scope.
_Avoid_: Ensemble, swarm, committee

**Reviewer Slot**:
A single member of a reviewer panel—identified by its profile and slot index—acting as an independent source of candidates.
_Avoid_: Agent, worker, pass

**Candidate Cluster**:
A group of raw candidates from different reviewer slots mapped to the same underlying concern for vote counting and provenance roll-up.
_Avoid_: Group, bucket, vote group

**Candidate Provenance**:
The pre-filter record linking a candidate to the reviewer slot, profile, resolved model, and generation attempt that produced it.
_Avoid_: Attribution, metadata
