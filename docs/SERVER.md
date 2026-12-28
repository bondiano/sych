# Server: GitHub App, admission, scheduling and publication

`sych serve --config sych.yaml` runs webhook intake, the scheduler, the worker and the publisher in a single process.
A webhook only accepts a durable signal; the model is not called in the handler. This repository reviews its own pull
requests with a pinned build ([below](#self-review-bondianosych)).

## Connecting a GitHub App

Trusted server config defines each connection; the webhook URL selects only the `:connection`, not the API address,
credentials or tenant:

```yaml
scm:
  github:
    - id: sandbox                 # POST /hooks/github/sandbox
      tenant_id: local            # default
      provider_instance: github.com
      api_base_url: https://api.github.com
      app_id: 123456
      private_key_file_env: SYCH_GITHUB_APP_KEY_FILE   # path to the PEM, not the key itself
      webhook_secret_env: SYCH_GITHUB_WEBHOOK_SECRET   # differs from the API credential
      repositories: [your-org/your-repo]               # others get a receipt without work
      bot_login: your-app[bot]                         # its comments never schedule work
      checks: false                                    # Checks write only with checks enabled
      publish: false                                   # advisory publication; off by default
      max_body_bytes: 2097152                          # default 2 MiB
```

The validator rejects a duplicate `id`, a non-https `api_base_url` (http only for loopback), the same env for the webhook
secret and the key, an empty repositories list and an empty `bot_login`. Secrets are read at startup; a missing secret
stops startup and is not substituted.

### Permissions and capabilities

| Capability | App permission | Endpoint |
|---|---|---|
| change_refs, reconciliation, own_comments | Pull requests: read | `GET /repos/{r}/pulls/{n}`, `GET /repos/{r}/pulls?state=open`, `GET /repos/{r}/issues/{n}/comments` |
| full_diff | Pull requests + Contents: read | `GET /repos/{r}/pulls/{n}/files` (no more than 3000 files) |
| blobs | Contents: read | git fetch with the installation token |
| ci_runs, ci_artifacts | Actions: read | workflow runs/jobs/artifacts |
| summary_write, inline_write | Pull requests: write | issue comment, review comments |
| actor_permissions | Metadata: read | `GET /repos/{r}/collaborators/{login}/permission` |
| checks_write | Checks: write — only with `checks: true` | check runs |
| events `issue_comment`, `check_suite` | Issues: read, Checks: read | without them GitHub does not allow subscribing to these events |

`ProviderCapabilities` is computed from the installation `permissions` (`GET /repos/{r}/installation`) and
stored in the binding; a missing capability yields a limitation, not a guess. The installation token is requested
for a single repository (`POST /app/installations/{id}/access_tokens` with `repositories: [name]`) and one scope, with
`permissions` capped by what the installation was granted (`GET /app/installations/{id}`): **read** (contents, pull
requests, actions, checks, issues, metadata; all read) for fetching, reading the change and its CI and reconciliation
of changes, **publish** (pull requests, checks, issues: write; metadata: read) only for the publisher and its
reconciliation. The token that fetches untrusted code therefore cannot write. Tokens live in memory per repository and
scope and are refreshed 5 minutes before expiry — independently of the run. The App JWT (RS256) is signed with the key from the PEM (PKCS#1, as
GitHub issues it, or PKCS#8) and is valid for 9 minutes.

### Admission

`POST /hooks/github/:connection`, in order, before JSON parsing:

| Check | Response |
|---|---|
| no such connection | 404 |
| body larger than `max_body_bytes` | 413 |
| `Content-Type` is not `application/json` | 415 |
| `X-Hub-Signature-256` does not match the HMAC-SHA256 of the raw body (constant-time, `ring`) | 401 |
| no `X-GitHub-Event`/`X-GitHub-Delivery`, invalid JSON | 400 |
| signed event not in the list (the App may subscribe to more) | 202 `{ignored}`, nothing stored |
| storage error | 503 — no ACK; GitHub marks the delivery failed, reconciliation catches up |
| new delivery | 202 `{inbox_id, duplicate: false, intents}` |
| repeat of `provider_instance + connection + X-GitHub-Delivery` | 200 `{inbox_id, duplicate: true}`, nothing changes |

Accepted events: `ping`, `pull_request`, `issue_comment`, `workflow_run`, `check_suite`, `installation`,
`installation_repositories`. GitHub does not sign a timestamp, so there is no replay window: a repeat is recognized by the delivery id.
Errors use the API error envelope (`error.code/message/retryable/correlation_id/details`), without secrets or payload.

A single storage transaction stores the receipt (`inbox_events`: delivery key, payload digest, normalized event,
significance decision), the binding (`repositories`: tenant + connection + instance + external id), the change and the
intent. The raw payload is not stored: PR text is untrusted and is re-read from the API. Normalization:

| Event | Signal | Intent |
|---|---|---|
| `pull_request` opened/reopened/ready_for_review | `OPENED` (draft → `DRAFT`) | `REFRESH`, debounce 5 s |
| `pull_request` synchronize | `SOURCE_PUSH` | `REFRESH`, 5 s |
| `pull_request` edited with `changes.base` | `TARGET_CHANGED` | `REFRESH`, 5 s |
| `pull_request` converted_to_draft | `DRAFT` | `REFRESH`, 5 s |
| `pull_request` closed | `CLOSED {merged}` | `CLOSE`, immediately |
| `workflow_run`/`check_suite` completed | `CI_COMPLETED` | `CI`, 10 s |
| `issue_comment` `/sych rerun|deep|stop` | `COMMAND` | `COMMAND_*`, immediately; the scheduler checks permissions |
| `issue_comment` `/sych dismiss N reason` lines | `COMMAND` (`argument`: the lines) | `COMMAND_DISMISS:<inbox id>`, one per comment, immediately |
| `issue_comment` `/sych keep <N\|finding_id>` lines | `COMMAND` (`argument`: the lines) | `COMMAND_KEEP:<inbox id>`, one per comment, immediately |
| comment from `bot_login` | `BOT_COMMENT` | none |

Debounce: one open intent per change and kind; each new event moves the deadline, but no further than
`first event + 6 × debounce` (30 s for PRs, 60 s for CI) — a continuous stream does not postpone work indefinitely.

In a pull request, `/sych dismiss N reason` (one line per problem, several in one comment) dismisses problem `N` of the
latest summary, as numbered there, as a false positive with that reason: the same feedback as the UI's, by the
comment's author. No run starts. The summary is rendered again without it, and the publication of every later revision
of the change leaves it out (summary, inline plan, `blocked_by` of the check run) while its fingerprint is found again;
from the next revision on its inline comment carries the "no longer reported" note.
A line naming no problem, giving no reason or refused by feedback is logged as `DISMISS_REFUSED` with the line's first
word; an author without write access gets `SKIPPED:UNAUTHORIZED_COMMAND`, as for every command. A comment carries one
command, and its dismiss lines take precedence: `/sych rerun|deep|stop` goes in a comment of its own.

A repository outside `repositories` gets a `REPOSITORY_NOT_ALLOWED` receipt without
work. A fork (`head.repo` ≠ base, or deleted) is flagged and analyzed read-only: its code never runs, so each
execution profile the review would run is an `EXECUTION_REFUSED` gap instead.

Isolation: access scope = `provider_instance/connection/external_id`, so the same repository in two tenants or
connections has separate changes, generations, artifacts and publication state; an artifact with the same hash in a foreign
scope is not read.

### Adapter errors

| HTTP | Read | Write | Inline comment |
|---|---|---|---|
| 401 | `UNAUTHORIZED` | `UNAUTHORIZED` | `UNAUTHORIZED` |
| 403 | `UNAUTHORIZED` (or `RATE_LIMITED` with `x-ratelimit-remaining: 0`/`Retry-After`) | same | same |
| 404, 410 | `NOT_FOUND` | `NOT_FOUND` | `NOT_FOUND` |
| 429 | `RATE_LIMITED` + `retry_after_seconds` | same | same |
| 422, 400, 409, 415 | `UNSUPPORTED_CAPABILITY`, not retryable | same | `INVALID_ANCHOR` |
| 5xx, connection drop | `TRANSIENT` | `PUBLICATION_UNKNOWN` (outcome unknown) | `PUBLICATION_UNKNOWN` |
| > 3000 files | `INCOMPLETE_DIFF` | | |

Only `RATE_LIMITED` and `TRANSIENT` are retryable; `PUBLICATION_UNKNOWN` goes to the reconciler, not to a retry.
The client does not follow redirects and does not use environment proxies: credentials go only to `api_base_url`.

## Scheduler, jobs and freeze

`sych serve --config sych.yaml [--models roles|PROFILE|fake] [--semantic on|off]` starts in a single process
admission, the scheduler (once per second), reconcile (at startup and every 10 minutes), the reaper (every 15 s) and the worker.

**Intent decision** is the pure function `sych_core::schedule::decide` over the change state from the API (the webhook
is only a signal) and the latest generation:

| Intent / state | Decision |
|---|---|
| change closed or merged (per the API) | `CANCEL`: active runs and their jobs are cancelled, the committed result remains |
| `REFRESH`, draft | `SKIP:DRAFT` (`draft_policy: manual_only`) |
| `REFRESH`, same `base_sha..head_sha` | `SKIP:SAME_INPUTS` — generation does not grow, no inference |
| `REFRESH`, new head or moved target | new generation; the active old one is `SUPERSEDED`, its lease revoked |
| `COMMAND_RERUN/DEEP` from an actor with `write/maintain/admin` | new generation with the same inputs, trigger `MANUAL` (`deep` is recorded in the trigger; roles start with `models.deep_roles.<role>`, a role without it — with `models.roles`, budgets are the same; a pinned `--models PROFILE` takes precedence) |
| command without permissions | `SKIP:UNAUTHORIZED_COMMAND`; the bot does not respond |
| `COMMAND_STOP` | `CANCEL` of the active run |
| `CI` for an old head | `SKIP:CI_FOR_OLD_HEAD` |
| `CI`, run waiting for evidence | `WAKE` |
| `CI` after freeze, when an expected source did not arrive before the deadline | successor generation with `parent_run_id` |
| `CI` after freeze with nothing missing (a repeat of the same artifact or a report the policy does not expect) | `SKIP:CI_NOT_SIGNIFICANT`, generation does not grow (`tests/scheduler.rs`) |

Every decision is written to `change_events` (`GENERATED`, `SUPERSEDED`, `CANCELLED`, `SKIPPED:<reason>`, `WOKEN`,
`SCM_READ_FAILED`). API read error: `RATE_LIMITED`/`TRANSIENT` postpone the intent (backoff, `Retry-After`),
others are recorded and consumed, without retry.

**Jobs and fence.** The generation, the supersede of the old one and the job (`ANALYSIS`) are committed in one transaction. Claim is one
transaction: `QUEUED` and due → `CLAIMED`, `lease_epoch + 1`, lease 60 s. The worker renews the lease every 15 s;
a lost lease (cancel, supersede, reaper) stops analysis. The reaper returns expired leases to the queue with a
new epoch; after `max_attempts` (1 + 2 retries) or the job deadline, the job and run are `FAILED`. Every authoritative run write —
artifact pin, prepare, freeze, result — carries the fence: `job_id + owner + lease_epoch`, a live lease, an active state and
`run.generation == change.desired_generation`; a late worker does not pin artifacts and does not commit a result.

**Worker.** Fetches `head_sha` and `base_sha` into a bare mirror (`<data>/mirrors/<connection>/<owner>__<repo>.git`) with the
installation token in `GIT_CONFIG_*` env (not argv, not the URL), without tags/hooks; nothing is checked out or executed —
a fork is read the same way. Then it pins the snapshot and the trusted target tip policy: `ci.expected_reports` whose `applies_to`
matched the changed paths put the run into `WAITING_EVIDENCE` with deadline `ci.wait_seconds` (default 180 s); the job
is released until the deadline and woken by a CI event. Freeze records `expected`, the CI runs that arrived and `missing`;
after that, review runs in a separate thread (without an SQL transaction across git/model). The lease is renewed every
`workers.heartbeat_seconds` for the whole claim, from token and fetch through CI collection to the end of the analysis; a
lost lease abandons the job to its new holder. A fetch/token error is retried per the classifier (`RATE_LIMITED`,
`TRANSIENT`; up to two retries, backoff + jitter, `Retry-After`, not past the job deadline), otherwise the run is
`FAILED`. The job deadline starts at 180 + 300 + 120 s and PREPARE moves it to the evidence deadline + 300 + 120 s, so
a longer `ci.wait_seconds` still leaves room for retries.

**Reconciliation.** At startup and periodically, for each repository in `repositories`: installation and
capabilities (recorded in the binding), the list of open PRs → synthetic receipt `reconcile:<n>:<head>:<base>` (a repeat is a
no-op); a change considered open but not found → `reconcile-closed` → `CLOSE` after an API check. GitHub does not
retry failed deliveries itself; reconciliation closes this gap.

**Checkpoints and successor.** Each accepted model response is immediately pinned to the run as artifact
`checkpoint/<key>` under the fence, so the parent's work survives its supersede. The task's dependency record: template,
schema name, role, chain, sha256 of the sent messages (after redaction: all spans, evidence, gaps and answers to
context asks, i.e. including the search scope/completeness for a negative conclusion), sha256 of the output schema and the digest of
`models`; `key` is the digest of this record. A successor (`Trigger::Successor`) reads the parent's checkpoints only in its own
partition and takes a response without a model call only on an exact record match, then re-validates it against its own
context and facts. New CI, policy, source, model config or deep-route change the prompt or the record → a fresh call.
The pass and hop are marked `reused_from`/`REUSED`, with no attempts and no spend; the response is written again to the successor's checkpoints.
A checkpoint write failure does not fail the task (the response is kept); it is written to the pass as `checkpoint_error` and to the log; a
store error is retried once. A fence rejection (run superseded/cancelled/lease lost) is final: from that
point `RunLedger` refuses reserve, so the run makes no more paid calls whose result it could no longer commit.
The successor's result references the parent's result (`parent_result_id`) if the parent completed. The successor re-derives
derived evidence (syntax/semantic facts, `DERIVED_LOCAL`) from its own snapshot; it does not enter the external input manifest,
and the parent's frozen `evidence_manifest` does not change (`tests/ci_evidence.rs`). A manual rerun/deep
does not take checkpoints — it is a deliberate repeat inference. Limitation: analysis of a single run happens in a single worker.

## CI evidence

Repository policy (the `.sych/config.yaml` of the target tip) lists expected artifact reports (`ci.expected_reports`: id,
`applies_to`, format) and optional expected check runs or GitLab jobs (`ci.expected_checks`: `name`, `applies_to`, optional
`workflow`, `stage`, `toolchain`, `target`, `environment`, `command`, `features`, `config_files`, `require_artifact`). Where
each artifact report or trusted check comes from is decided only by the connection's trusted server config — not by an
untrusted job name:

```yaml
scm:
  github:
    - id: sandbox
      # ...
      ci_reports:
        - report: tests                       # expected_reports[].id
          workflow: .github/workflows/ci.yml  # exact workflow file
          event: pull_request                 # default
          job: test                           # exact job name
          artifact: reports                   # exact artifact name
          path: junit.xml                     # entry in the zip
          checkout_manifest: sych-ci.json     # CiManifest with tested_oid; without it the checkout is not proven
          expected_toolchain: rustc 1.94.1    # optional environment check
          expected_target: x86_64-unknown-linux-gnu
          expected_environment: ubuntu-24.04
          command: cargo test --locked        # optional command/config check
          expected_features: [default]
          config_files: [Cargo.lock]          # hashed with workflow file on HEAD
      ci_checks:
        - check_name: unit-tests              # normalized via GET /commits/{sha}/check-runs
          app_slug: github-actions            # optional trusted GitHub App slug
          config_files: [.github/workflows/ci.yml]
      artifact_hosts: ["*.blob.core.windows.net", "*.actions.githubusercontent.com"]  # default
```

The worker looks up the run by the exact `head_sha` (`GET /actions/runs?head_sha=`), workflow and event, selecting the
latest run and `run_attempt` (`(run.id, run.run_attempt)`). The job is chosen from that exact attempt, and the artifact is
matched by name and attempt creation time (`artifact.created_at >= job.started_at`, highest artifact ID) so an earlier failed
attempt's upload never masks a retried attempt. Download:
`GET /actions/artifacts/{id}/zip` responds with a redirect to signed storage — the request goes there **without** a token, only
over https to a host from `artifact_hosts`; no more than 64 MiB. When `ci.expected_checks` or `ci_checks` are configured,
the worker also reads `GET /repos/{owner}/{repo}/commits/{sha}/check-runs`, collapses retries by `(name, app_slug)` onto the
latest check run (`retried_count`), and normalizes each check into a provider-neutral `CiCheckRun` alongside GitLab job
normalization ([ADR 0004](adr/0004-ci-evidence-normalization-and-reuse.md)).

The zip is read in memory and nothing is written to disk: any name with `..`, an absolute path, `\`, `:` or a symlink
rejects the whole archive; no more than 1000 entries; decompression of a single entry stops at 32 MiB (zip bomb);
CRC is verified; zip64 and encryption are not supported. Parsers: `cargo --message-format=json`, JUnit, SARIF 2.1, GitLab Code Quality, LCOV,
Cobertura and the project JSON manifest (`{"schema_version": 1, "commands": [{"name", "exit_code"}], "tests": [...]}`);
no more than 2000 records, XML — depth 64, external entities are not resolved (quick-xml does not read DTDs); paths outside the
repository are dropped.

**Binding, matching and reuse.** The checkout manifest's `tested_oid` (or a GitLab merged-results pipeline SHA) is verified
against the bare mirror's Git commit graph: equal to `head` — `SOURCE_HEAD`; a two-parent synthetic merge commit whose first
parent equals the reviewed `target_tip` and whose second parent equals `head` — `MERGE_RESULT`; a merge commit whose first
parent drifted from `target_tip` — `CI_STALE_MERGE_RESULT` (`Validity::Stale`, never valid evidence); octopus merges, missing
manifests, or unknown commits — `UNVERIFIED` (`Validity::Stale`, gap `CI_BINDING_UNVERIFIED`). `CiOrigin` and `CiCheckRun`
preserve validated `http(s)` links (`job_url`) to the original job or check run across evidence records, gaps, prompts and
Markdown reports. Optional environment (`toolchain`, `target`, `environment`) and command/config expectations (`command`,
`features`, and SHA-256 of the workflow and `config_files`) are checked before evidence is accepted or reused: mismatches
produce `CI_ENV_MISMATCH` / `CI_CONFIG_MISMATCH` (`Validity::Stale`). On successors and local re-reviews (`#219`), prior CI
evidence is reused (`reused_from` / `CI_REUSED_FROM`) **only** when revision (`head` and, for `MERGE_RESULT`, `target_tip`),
environment and command/config identity match identically; any drift or deletion becomes an explicit `UNKNOWN` (`CI_*`) gap.
Evidence is `AUTHENTICATED_CI`: this is provenance, not oracle independence (a limitation in the evidence);
coverage is execution, not correctness of assertions; a test changed in the reviewed diff is flagged `TEST_CHANGED`.
The job conclusion and the test results are counted separately: a failed job neither hides nor replaces JUnit.

**Gaps** (each is a task gap: coverage `PARTIAL`, text in `unresolved_questions`): `CI_NOT_MAPPED`,
`CI_JOB_MISSING`, `CI_JOB_INCOMPLETE`, `CI_JOB_SKIPPED`, `CI_JOB_CANCELLED`, `CI_INFRA_FAILURE` (GitHub `timed_out` /
`startup_failure` / `stale` / `action_required`, GitLab runner/timeout/scheduler/API infrastructure `failure_reason`s),
`CI_ALLOW_FAILURE_UNVERIFIED`, `CI_STALE_RESULT`, `CI_STALE_MERGE_RESULT`, `CI_ENV_MISMATCH`, `CI_CONFIG_MISMATCH`,
`CI_ARTIFACT_MISSING`, `CI_ARTIFACT_EXPIRED`, `CI_ARCHIVE_REJECTED`, `CI_REPORT_MISSING`, `CI_REPORT_MALFORMED`,
`CI_BINDING_UNVERIFIED`, `CI_UNAVAILABLE`. Before the evidence deadline, `CI_JOB_MISSING`/`CI_JOB_INCOMPLETE` keep
waiting; after it — freeze with gaps, and a late report yields a successor. Freeze records the expected, the imported
(run/attempt/job/artifact/binding) and the gaps.

Limitations: no comparison with baseline diagnostics (a diagnostic disappearing between producer/version) is made —
such conclusions are not claimed. Go reports (`go_test_json`, `go_cover`, `go_vet_json`), `terraform_plan`,
`kubernetes_rendered`, `db_schema_snapshot` and `db_model_manifest` go through the same downloader/parser/binding as the
other formats ([DB_SCHEMA.md](DB_SCHEMA.md)).

**Terraform plan** (`terraform_plan`, `terraform show -json` of a saved plan, `format_version` 1.x; another major is
`CI_REPORT_MALFORMED`). It is reduced on import to allowlisted structure — address, actions, replacement order
(`delete_before_create` / `create_before_delete`), `replace_paths`, the *names* of changed, unknown-after-apply and
sensitive attributes, `previous_address`, root-module `depends_on`, `terraform_version`, the plan `timestamp`, provider
version constraints and a digest of the variables. Provider lock hashes are not part of plan JSON: a limitation says so. No attribute or variable
value is kept, so none reaches a prompt, log or artifact; a resource change without address or actions is a
limitation, not an empty plan. `TF-CHANGE` uses only a plan bound to the head: each deleted or replaced resource
becomes a criterion; without one the obligation stays `UNKNOWN`/`TERRAFORM_PLAN_MISSING`. Workspace and environment are
not part of the plan JSON: they are proven by the job binding (`ci_reports` selector + checkout manifest).

**Rendered Kubernetes manifests** (`kubernetes_rendered`: `helm template` / `kustomize build` output, multi-document
YAML, `*List` kinds unpacked). For `Deployment`, `StatefulSet`, `DaemonSet`, `Job`, `CronJob` and `Pod` it keeps:
selector vs pod-template labels, containers without a readiness probe, replicas, strategy, termination grace and
`preStop`, persistent claims, the *names* of referenced Secrets/ConfigMaps, hook and sync-wave annotations
(`helm.sh/hook`, `argocd.argoproj.io/hook`, `argocd.argoproj.io/sync-wave`) and a keep/no-prune policy. Env values and
ConfigMap/Secret data are never read. Passive built-ins (Service, Ingress, RBAC, …) are skipped; any other kind (CRDs)
is listed as not normalized. The report's evidence stage is read from the documents — `rendered` (plain YAML),
`dry_run` (`uid`/`creationTimestamp` without `status`, as a server dry-run returns them), `runtime` (objects with
`status`) — and the weakest document wins. `K8S-ROLLOUT` uses manifests bound to the head: each risky object becomes a
criterion (a persistent claim notes that a Pod-template rollback does not restore its data), with a limitation for the
stage — rendered is structure only, a dry-run is admission, not a successful rollout, runtime objects are a snapshot of
the live state — and one that controller-specific ordering and inventory are not known. Without them: `UNKNOWN`/`K8S_MANIFESTS_MISSING`. The reviewer never deploys or
asks for cluster credentials; StatefulSet- and controller-specific profiles are not claimed.

## Outbox and publication reconciliation

Finalization with `publish: true` puts one operation per summary revision into the outbox (`publication_objects` — the
`summary` slot on a change with marker `sych:summary:<change>`; `publication_operations` — a revision with a generation). A newer
revision of the same object that has not been sent yet makes the older one `SUPERSEDED`.

```text
PENDING ──claim──▶ (gates) ──▶ PUBLISHING ──reply──▶ DELIVERED
   ▲                   │            │ lost reply / 5xx / crash / lease loss
   │ definite refusal  │ gate       ▼
   └── (429, retry) ◀──┘ closed ─▶ UNCERTAIN ──found by id/marker──▶ DELIVERED
                         superseded  │ complete read empty after 5 min (audit) ─▶ PENDING
                         ─▶ CANCELLED/SUPERSEDED   │ window exhausted without one
                                                   ▼
                                     operator `--allow-create` (audit) ─▶ PENDING
```

- **Before the network**: the `PUBLISHING` operation with the body, request digest, attempt id and fence (owner + `lease_epoch`) —
  in a single write. No more than one operation in flight per object.
- **Gates**: locally — the operation's generation equals the change's `desired_generation` and the change is open; via the API — the PR
  is open right now (a lost close blocks the write, intent `CANCELLED`), and the binding has `summary_write`.
- **Reply**: `DELIVERED` and the observed remote id/generation/body digest — one transaction. A known id —
  `PATCH`; the first time — `POST`. A 404 on `PATCH` (comment deleted) — the id is forgotten, and the next attempt creates it
  anew: the absence is known, not assumed. 429 — `PENDING` with `Retry-After`, no more than 5 attempts.
- **Unknown outcome** (connection drop, 5xx on write, process death, lease loss in `PUBLISHING` — the reaper moves it
  only to `UNCERTAIN`, never to `PENDING`): every 30 s the reconciler looks up the comment by the stored id, otherwise by
  marker across all pages, and only one written by the bot itself (`type: Bot`, `login == bot_login`); a marker copied by a
  human grants nothing. Found — `DELIVERED` (if the body differs, it is restored with `PATCH` by the known id). A
  comment with no stored id whose list was read to the end without a match, at least 5 minutes after the outcome became
  unknown (time for a write applied despite the 5xx to show up), is known absent: the reconciler returns it to `PENDING`
  with an `audit_events` row `PUBLICATION_RECREATE_AUTOMATIC`, within the same 5 attempts. A failed or truncated read,
  a check run (one page, no completeness) or a known id never permit CREATE. The reconciliation window is 1 hour; after
  that the operation stays `UNCERTAIN` with `RECONCILIATION_WINDOW_EXHAUSTED` and waits for the operator.
- **Relevance** is separate from delivery: an object delivered for an older generation than the change's desired one is
  `STALE`, delivery of the current one — `CURRENT`. Closing the change cancels `PENDING`; `UNCERTAIN` stays for read-only reconciliation.
- **Late old UPDATE**: every 10 minutes delivered summaries are checked against the last sent body;
  a divergence in the bot's comment is repaired and written to `change_events` as `PUBLICATION_REPAIRED`.

### Operator runbook

1. `sych reconcile --config sych.yaml [--change ID]` — list of `PUBLISHING`/`UNCERTAIN`: age, attempts,
   "reconciling for N s more" or "operator decision (window exhausted)", the last error. The SCM is not called.
2. While the window has not expired — do nothing: the server reconciles on its own, including a new CREATE once a complete
   read shows the comment absent.
3. After the window: open the PR and check whether there is a bot comment with marker `sych:summary:<change>`. If there is, but
   reconciliation did not find it (for example, the list was truncated) — leave it as is and investigate access.
4. If the comment is definitely absent: `sych reconcile --allow-create OP --actor NAME --reason TEXT`. The decision
   is written to `audit_events` (`PUBLICATION_RECREATE_AUTHORIZED`) with the risk of a duplicate; the operation returns to `PENDING`.
   This is forbidden for an operation with a known remote id: there reconciliation restores the body by id.

Outbox lag / uncertain age / repairs metrics and the alert — see "Metrics and alerts" below.

## Summary, inline and check run

Publication is advisory: Sych never approves, requests changes or merges; the adapter has no such calls. The only
gate is opt-in: rules `review.block_on` names fail the check run, which a branch rule can then require. Everything is rendered from the run's immutable result and diff manifest (`sych_core::publication`),
not from model prose; only findings that passed engine verification enter the result.

**Summary** is one updatable comment per change: the reviewed head and target, result and revision; coverage
(`partial` states plainly that this is not "no problems", `unavailable` — that there was no review); recommendation and execution;
profiles; a table of problems (Defect/RuleViolation by severity — all HIGH/CRITICAL are always here) with a "where
shown" column (`inline` or `here (<reason>)`); specific `UNKNOWN`s (required ones are marked) and open questions, including
CI gaps. An unverified candidate the previous revision of the change also left open at the same code (same side and path,
overlapping lines or the same lines' content; the result keeps its open candidates in `unresolved_candidates`) is listed
apart under "Still open from the previous revision", so a question the author already answered does not read as new;
collapsed improvements/nitpicks with a rule or "preference"; cost (known + unknown attempts), the number of
attempts, the number of high/critical; a link to the run's page in the dashboard (`/ui/runs/:id`) if `http.public_base_url` is set. Golden files:
`fixtures/publication/summary-*.md`.

**Inline** — only Defect and RuleViolation; no more than 8 new ones per revision (already published ones are not counted), by
severity, then fingerprint; the rest go to the summary with a reason. Position — explicit `commit_id` (head), `path`, `line`,
`side` and `start_line`/`start_side` for a range; the deprecated `position` is not used:

| Anchor | Inline |
|---|---|
| head side, same blob, lines in a hunk ± 3 lines of context | `RIGHT`, head path |
| diff-base side of a modified/renamed file | `LEFT`, head path (as GitHub shows it) |
| deleted file | `LEFT`, old path |
| different blob, target tip, file outside the diff, line outside the shown diff | summary with a reason; a neighbouring line is not substituted |
| provider diff > 3000 files | all go to the summary ("provider diff is incomplete") |
| GitHub responded 422 | operation `FAILED (INVALID_ANCHOR)`, the summary is re-rendered by the known id with the reason "the provider rejected the inline position" |

Each inline is a separate outbox object (`inline:<fingerprint>`, marker `sych:inline:<fingerprint>`), with the same
`PUBLISHING`/`UNCERTAIN`/reconciliation (review comments, bot comments only). The new comments of one revision are
sent together as one `COMMENT` review with an empty body, so the timeline shows them as one review; each comment's id
is then read from that review by its marker. GitHub refuses the whole review when one position is invalid (422), so
then each comment is sent alone and only the refused one moves to the summary. A comment reads as a reviewer's note:
`[P0]`…`[P4]` (Critical…Info) and the title, one paragraph of explanation and consequence, the suggested action and
code, and a collapsed prompt for coding agents.

A comment outlives its revision. When a later summary is rendered, every delivered comment whose finding lineage has
recorded is decided again (`publication::revisit` over `lineage::decide`): one whose finding the new result no longer
has and lineage closes (`RESOLVED`, `OBSOLETE`, `CONTINUED` — including when a later open finding explicitly links to
its fingerprint as `ADVICE_REVISION` or `ADVICE_REGRESSION`) is edited in place to "Sych no longer reports this finding
at `<head>`" with `<!-- sych:resolved -->`, its earlier text folded below; one whose finding comes back gets its text
again. A finding still `OPEN` (a partial review, a file not reviewed again) leaves its comment as it is. The edit is
an operation of the summary's generation on the same object, so a newer push supersedes it with the summary. GitHub
still lists the conversation as unresolved: resolving it needs the GraphQL API, which the adapter does not use.

**Check run** — off by default; `checks: true` (together with `publish: true`) requires Checks write. One check
`Sych (advisory)` per change, pinned to the head SHA, `external_id` = marker; the conclusion is `neutral` —
both for a result (`Advisory review`) and for a run failure (`Sych could not complete this review`), so a failure
is distinguishable by the title rather than passed off as success. It is never `success`. It is `failure`
(`Blocked by review.block_on`) only when the result's `blocked_by` names an open finding of a rule that
`review.block_on` lists; the summary then says it blocks. The gate fails closed: when the run reads the trusted
policy it records whether `review.block_on` names any rule (`runs.block_on`), and a run under such a policy that ends
without a result fails the check (`Sych could not complete this review`), since GitHub's required checks accept
`neutral`. A run that fails before it reads the policy (token, fetch, an unreadable `.sych/config.yaml`) takes the
flag of the change's latest run that read one. Only a change none of whose runs got that far stays `neutral`.
Reconciliation of an unknown outcome is by `external_id` and `app.id`.

## Lineage, feedback and waivers

The **fingerprint** of a model finding is the category, path, length and the hash of the content of the pinned lines, without the line
number or wording: shifting code above does not create a "new" problem. A rule violation — rule id, version and
obligation.

**Lineage** is applied after each committed result (in generation order, once per run): new findings are `OPEN`
with a `found` event; each previously open finding gets a decision from `sych_core::lineage::decide`:

| Situation | Outcome |
|---|---|
| the same fingerprint found again | stays `OPEN` |
| file deleted (not renamed) | `OBSOLETE` |
| file renamed/moved, exactly one finding of the same kind at the new location | the old one `OBSOLETE` "continued as …", the new one has `predecessor_id` |
| renamed, no candidates or several | stays `OPEN` — ambiguity closes nothing |
| new revision is `PARTIAL` (gaps, skipped job, parser error, limit) | `OPEN` |
| file not re-reviewed | `OPEN` |
| rule not re-assessed (analyzer/rule removed) | `OPEN` |
| rule re-assessed on the new snapshot and `SUPPORTED` everywhere | `RESOLVED` with obligation evidence |
| model finding: code changed, unit fully reviewed, no such finding there | `RESOLVED` |
| model finding: code unchanged | `OPEN` — "no diagnostic" by itself is not a fix |

History (`finding_events`) is append-only: state, reason, actor, evidence.

**Feedback** (`USEFUL | NOT_USEFUL | FALSE_POSITIVE | WONT_FIX`, scope, rationale) stores the actor and the policy snapshot;
`FALSE_POSITIVE`/`WONT_FIX` make the finding `DISMISSED` with the author and reason; a repeat finding in the next revision
stays `DISMISSED`. Evidence and obligation statuses do not change.

**Prior-advice continuity and dismissal memory.** The next revision's reviewer and verifier see, as low-trust DATA
checked against the HEAD spans, the change's recent confirmed findings (with stable per-PR suggestion IDs and trusted
run/revision/comment references from earlier completed revisions of the same PR), its dismissals with their rationales
(only these also keep an unchanged or unrefuted repeat finding out of publication and `blocked_by`), and the
repository's false positives: findings of other `MERGED` changes whose latest dismissal in the last 30 days is
`FALSE_POSITIVE` with a rationale. Those go only to units that review the relevant file or rule (15 entries in all),
and never hide a newly demonstrated failure (`EXECUTED_COUNTEREXAMPLE` or a validated `ADVICE_REGRESSION` /
`ADVICE_REVISION` on a changed fingerprint); a stale dismissal loses to new HEAD evidence, and `review.block_on` and
waivers stay the only ways around a block. `WONT_FIX` stays with its change. Reviews and units with no relevant history
retain their existing prompt hashes.

When the verifier links a confirmed finding to an earlier suggestion on the same PR (`Finding.revision_link`,
separate from `severity`, `support`, and `lifecycle`), Sych validates the link deterministically:

- `relation` distinguishes `REPEATED_OCCURRENCE`, `NEW_OCCURRENCE_ELSEWHERE`, `ADVICE_REVISION`,
  `ADVICE_REGRESSION`, and `UNRELATED`.
- Unknown, ambiguous, or foreign suggestion IDs can never create a link: the link is dropped with a limitation note
  while any independently verified defect stays open.
- `ADVICE_REGRESSION` requires a concrete causal trace (`STATIC_TRACE` with at least two anchors or
  `EXECUTED_COUNTEREXAMPLE`) and a non-empty reason; `ADVICE_REVISION` requires a concrete reason and `HEAD` anchor.
- All provenance (`prior_finding_id`, `prior_run_id`, `prior_review_revision`, `prior_fingerprint`,
  `prior_comment_id`, `prior_comment_url`) is populated strictly by the engine from stored earlier runs and
  `publication_objects` of the same PR, rendered in the summary, inline comment, and agent handoff, and counted
  separately in `ReviewResult.revision_continuity` (`advice_revisions`, `confirmed_advice_regressions`,
  `new_occurrences_elsewhere`, `unlinked_prior_claims`).

**Waivers** (rule id, paths, reason, owner, author, `expires_at` or an `until` condition) are recorded on the repository
binding; the worker passes the active ones into the review as rule exceptions: they lower the risk decision, while
`VIOLATED`/`UNKNOWN` stay as assessed.

### Tracked findings across merged pull requests

When a pull request **merges** into a target branch, Sych checks the change's latest completed `REVIEW` run against the
merged head revision (`head_sha`). An unreviewed merge revision (no completed run, or commits pushed after the last
completed review) never creates tracked debt and never resolves existing records. Closing a pull request without merging,
dismissed false positives (`DISMISSED`), `NIT`/`IMPROVEMENT` items, and unresolved hypotheses (`unresolved_candidates`)
create no repository records.

For each confirmed `OPEN` `DEFECT` or `RULE_VIOLATION` carried by a verified merged revision, Sych creates or updates a
single repository-level record in `tracked_findings` scoped to `(tenant_id, repository_id, access_scope, target_branch,
fingerprint)` and appends an idempotent observation in `tracked_finding_observations` without rewriting per-PR
`findings` or `finding_events`:

- **Deduplication and re-observation:** Duplicate webhook deliveries for the same merged `(change_id, run_id)` are
  no-ops. A second merged pull request carrying the same open defect on the same repository and target branch keeps one
  record and appends a `REOBSERVED_MERGED` observation linking both pull requests.
- **Provisional fix on an open PR:** When a later open pull request targeting the same branch completes a comparable
  review that resolves the defect, the repository record stays `OPEN` and links the open pull request as a provisional
  proposed fix (`PROPOSED_FIX`). If a later push on that open PR reintroduces the defect, the provisional link clears.
- **Conservative settlement on merge or project review:** A record closes at most once (`RESOLVED`) when a subsequent
  merged pull request or a comparable project review of the tracked branch supplies comparable evidence (`CompleteForScope`
  coverage, compatible `rule_version`, touched/covered path, required analyzer/model execution, and supported obligation
  when applicable). Unrelated changes, partial reviews, ambiguous renames, missing checks, and incompatible rule versions
  keep the record `OPEN` with the structured `last_check_outcome` and `last_check_reason` visible.
- **Distinct terminal states:** A verified fix (`RESOLVED`), deleted/obsolete code (`OBSOLETE`), and explicit triage risk
  acceptance (`ACCEPTED_RISK` via `POST /v1/tracked-findings/:id/accept-risk`) remain distinct states. Tracked findings
  are strictly independent of automatic publication and `review.block_on`.

### Kept regression checks

Maintainers (`maintain` or `admin`) can retain a confirmed, reproducibly executed regression scenario so Sych replays
it on later pull requests of the same repository independently of model discovery:

- **Commands:**
  - PR comment: `/sych keep N` resolves problem `N` strictly from the current, non-stale published summary's persisted
    `summary_items` numbering (refusing stale generations or comments older than the latest summary edit) to immutable
    `(run_id, finding_id)`. `/sych keep <finding_uuid>` resolves a stable finding ID across all completed revisions of
    the pull request — even after a fix removes the finding from the latest summary.
  - Operator CLI:
    - `sych kept-checks list --config sych.yaml --repository <id> --as <client> [--state ACTIVE|RETIRED]`
    - `sych kept-checks keep --config sych.yaml --repository <id> --run <run_id> --finding <finding_id> --as <client>`
    - `sych kept-checks retire --config sych.yaml --check <check_id> --reason "<why>" --as <client>`
  - HTTP API: `GET/POST /v1/repositories/:id/kept-checks` and `POST /v1/kept-checks/:check_id/retire` (with
    `Idempotency-Key` and `KEPT_CHECK_CREATED` / `KEPT_CHECK_RETIRED` audit events).
- **Eligibility and deduplication:** Only `Support::ExecutedCounterexample` findings with
  `InvariantVerificationKind::ExecutedRegression`, a declarative `FocusedTestSpec`, and a reproducible passing-base /
  failing-head counterexample can be kept. Static-only findings and unverified hypotheses are refused (`KEEP_REFUSED`).
  Duplicate saves with the same `(profile_name, scenario, normalized scope_paths)` deduplicate to one `ACTIVE` check.
- **Scope selection and execution controls:** Only `ACTIVE` checks whose `scope_paths` match a changed file (`old` or
  `new` path via `glob_match`) are selected. Retired checks and unrelated diffs launch zero runners. Replays obey the
  current server's `execution.enabled`, `allowed_profiles`, fork refusal (`ForkRefused`), and per-review bounds
  (`execution.max_kept_checks_per_review` default `5`, `execution.max_kept_check_seconds` default `180`; see
  [CONFIG.md](CONFIG.md#kept-regression-check-limits)). Stored scenarios are passed strictly as read-only JSON
  (`SYCH_FOCUSED_TEST_SPEC`), never shell-interpolated, and can never grant execution permission or cross repository /
  access-scope boundaries.
- **Outcome classification and sample report:**
  - `PASSED` — stable baseline and head both satisfy the kept scenario.
  - `REINTRODUCED_REGRESSION` — stable passing baseline vs reproducibly failing head; emits a confirmed `HIGH`
    `ExecutedCounterexample` finding linking the original PR and `source_finding_id` even when discovery proposes zero
    candidates.
  - `STALE_BASELINE` — the baseline itself now fails the kept expectation (reported explicitly, never as a pass or a new
    regression).
  - `INCONCLUSIVE` (`FLAKY_BASE`, `FLAKY_HEAD`, `TIME_LIMIT_REACHED`, `RESET_FAILED`, `CANCELLED`, etc.) or `SKIPPED`
    (`FORK_REFUSED`, `EXECUTION_DISABLED`, `PROFILE_REVOKED`, `BUDGET_EXHAUSTED`) — recorded with explicit reason and
    partial coverage, never as a pass or regression.

```markdown
## Kept regression checks

- **REINTRODUCED_REGRESSION** `01950000-0000-7000-8000-000000000042` (PR \#12, finding `01950000-0000-7000-8000-000000000007`): Duplicate webhook creates two charges
  - detail: stable passing baseline vs reproducibly failing head (1 expectation(s) violated)
  - evidence: 01950000-0000-7000-8000-000000000091, 01950000-0000-7000-8000-000000000092
```

| Action | Who | Check |
|---|---|---|
| `/sych rerun`, `/sych deep`, `/sych stop` in a PR | `write`, `maintain`, `admin` | permission API at scheduler time; otherwise `SKIPPED:UNAUTHORIZED_COMMAND`, no reply |
| `/sych dismiss N reason` in a PR | `write`, `maintain`, `admin` | as above (`SKIPPED:UNAUTHORIZED_COMMAND`), then feedback's own check per line; a line refused there is `DISMISS_REFUSED`, no reply |
| `/sych keep <N\|finding_id>` in a PR | `maintain`, `admin` | permission API at scheduler time (`SKIPPED:UNAUTHORIZED_COMMAND` below maintainer); stale/ambiguous numbering or ineligible findings log `KEEP_REFUSED`, no reply |
| the bot's own comment | nobody | `BOT_COMMENT`, no work |
| feedback on a finding | `triage` and above | permission API (a person in the UI as well); otherwise a `Permission` refusal |
| waiver | `maintain`, `admin` | permission API; otherwise a `Permission` refusal |
| free PR text | — | does not change policy, budget, credentials or the model |

Tests — `cargo test -p sych-app --test server`
(signature, limit, content/event types, duplicates, health), `--test github` (JWT → scoped token, cache, reads, mapping) on a
loopback fake, `-p sych-storage --test admission` (atomicity, coalescing, two tenants), `--test scheduler`
(supersede/fence, reaper, cancel, waiting for evidence), `-p sych-app --test scheduler` (end-to-end traces on fake GitHub,
origin via `file://` and fake models), `-p sych-adapters --test git_fetch`, `--test ci_reports` (the `fixtures/ci` corpus: valid, corrupted, XXE,
depth), `--lib ci::archive` (traversal, symlink, bomb, CRC), `-p sych-app --test ci_evidence` (binding and gaps), `--test outbox` (a single CREATE on a lost reply,
crash in `PUBLISHING`, a first-publish 5xx re-created after a complete empty read, operator decision, pagination and a copied marker, a lost close, a late UPDATE),
`--test publication` (inline with exact fields, 422 → summary, neutral check), `-p sych-core --test publication`
(anchor corpus and golden summaries), `-p sych-core --test lineage` (lineage corpus), `-p sych-app --test findings`
(feedback/waiver with permissions, `DISMISSED` survives a rerun).

## HTTP API, CLI and operations

Example configuration — [examples/server/sych.yaml](examples/server/sych.yaml); OpenAPI — `schemas/openapi.json`,
generated from the same Rust DTOs (`sych_core::api`, `just schemas`).

**Process roles.** `sych serve` — everything in one (personal default); `sych api` — webhooks and `/v1` without claiming work;
`sych worker` — scheduler, worker, publisher and only health/metrics. The default bind is `127.0.0.1:8080`;
a non-loopback bind without `api_clients` and `behind_tls_proxy: true` is rejected by the validator, as is corporate without
`api_clients`. Use PostgreSQL for the server via `storage.database_url_env`; the local CLI still defaults to
SQLite. All writers serialize under a database lock. Separate machines also need the same artifact files;
PostgreSQL alone does not make local artifact directories shared.

**`/v1`** requires `Authorization: Bearer <token>` of a configured client (constant-time comparison) or a browser
session ([Web UI, sign-in and audit](#web-ui-sign-in-and-audit)), and access to the repository (`connection/owner/name` or
`*` for a client, the roles GitHub grants for a person); a foreign repository — 404. Mutating requests require an
`Idempotency-Key` (scope tenant + actor + endpoint, TTL 24 h): a repeat returns the stored response with
`reused: true`, the same key with a different body or target resource (path parameters) — 409 `IDEMPOTENCY_CONFLICT`, an unfinished first request — 409
`REQUEST_IN_PROGRESS`. Run/publication uniqueness does not depend on the key TTL.

Lists show only repositories in the caller's scope and never changes without a repository (local
runs). They are newest first by id: `limit` is 1–200 (50 by default) and a page's `next_before`, passed
as `before`, gives the next one. Times are Unix seconds, money micro-USD.

| Endpoint | Role | Response |
|---|---|---|
| `POST /v1/reviews` | writer | 202 `{request_id, run_id, status_url, reused}` — durable admission; `publish` defaults to `false` and is enabled only where the connection publishes; optional `checks: [{profile, params}]` run only those execution profiles ([CONFIG.md](CONFIG.md)) |
| `GET /v1/runs/:id` | reader | state, stage, coverage, usage, link to the result |
| `GET /v1/runs/:id/result` | reader | immutable `ReviewResult`; before commit — 409 `NO_RESULT`; once retention deleted it — 409 `RESULT_PRUNED` |
| `GET /v1/runs/:id/snapshots` | reader | `{run_id, source, policy}`: the `SourceSnapshot` (repository, target ref and tip, diff base, head, comparison) and `PolicySnapshot` (source, rule and config hashes) the result is bound to, so a merge gate checks what was reviewed, not only the ids; `source` is `null` once its 7-day retention deleted it; before commit — 409 `NO_RESULT`; result or policy snapshot deleted by retention — 409 `RESULT_PRUNED`; pinned snapshots the result does not name — 409 `SNAPSHOT_MISMATCH` |
| `GET /v1/runs/:id/runtime` | reader | `{run_id, facts_available, comparisons, decisions, browser_artifacts, deploy_context}`: structured `DIFF_BASE` vs `HEAD` runtime comparisons, multi-round stability decisions, redacted browser artifact metadata (`available` turns `false` once retention prunes the blob), and bounded deployment/observability context; `facts_available` is `false` once retention deleted the run's `facts` artifact; before commit — 409 `NO_RESULT` |
| `GET /v1/runs/:id/browser-artifacts/:artifact_id` | reader | redacted browser check artifact bytes (screenshot, log, JSON, or trace) with `Content-Security-Policy: default-src 'none'; sandbox`, `X-Content-Type-Options: nosniff`, and `Cache-Control: private, no-store`; pruned by retention — 409 |
| `GET /v1/runs/:id/attempts` | reader | the run's model attempts as the ledger recorded them; an unknown charge is `null`, never 0 |
| `POST /v1/runs/:id/cancel` | writer | active → `CANCELLED`; a committed one stays in its terminal state |
| `POST /v1/changes/:id/reruns` | writer | 202, a new generation from the current PR state |
| `POST /v1/changes/:id/playground` | maintainer | 202, a playground try of the current PR state (`{profile}`, `deep` or the default); 409 `PLAYGROUND_DISABLED` without `budgets.playground_daily`; see [Playground](#playground) |
| `GET /v1/playground[?repository_id=]` | reader | the 50 newest playground runs of readable repositories |
| `POST /v1/findings/:id/feedback` | triage | 201; `FALSE_POSITIVE`/`WONT_FIX` → `DISMISSED` |
| `POST /v1/waivers` | maintainer | 201; scoped, with an expiry or a condition |
| `GET /v1/waivers[?repository_id=&state=]` | reader | waivers, newest first; `state` is `active`, `expired` or `revoked` |
| `POST /v1/waivers/:id/revoke` | maintainer | 200 with the waiver; the next review no longer applies it; a revoked one keeps its time |
| `GET /v1/publications/:id` | reader | delivery, relevance, remote id, error |
| `GET /v1/publications[?repository_id=]` | reader | `PUBLISHING` and `UNCERTAIN` operations, oldest first, with their pull request, attempts and reconcile deadline |
| `POST /v1/publications/:id/reconcile` | writer | `{reason}`: the decision `sych reconcile --allow-create` records — an `UNCERTAIN` operation with no known remote object goes back to `PENDING` and audit keeps the reason and the duplicate risk; anything else — 409 `NOT_RECREATABLE` |
| `GET /v1/jobs[?repository_id=&state=&before=&limit=]` | writer | jobs, newest first, with the run each serves (state, failure) and the pull request; only repositories the caller writes to; finished jobs while retention keeps them (30 days) |
| `GET /v1/repositories` | reader | repositories the caller may read |
| `GET /v1/repositories/:id/policy` | reader | read only, `{repository, run_id, snapshot, matches_snapshot, effective}`: the `PolicySnapshot` of the repository's newest run that pinned one and, since a snapshot keeps only its source and hashes, `.sych/` read again from the mirror at that source, as `sych config validate --repo` prints it without the server layer (an operator's `GET /v1/admin/config`); the server config as it is now, so `matches_snapshot` is `false` once it or the engine changed since that run; no such run — 404 `NO_RUN`; the mirror pruned or without the commit, or the snapshot deleted by retention — 409 `POLICY_UNAVAILABLE` until the next run fetches it; a policy the current server config refuses — 409 `POLICY_INVALID` |
| `GET /v1/repositories/:id/kept-checks[?state=ACTIVE\|RETIRED]` | reader | persistent kept regression checks of this repository (`{items}`), strictly isolated by tenant and access scope; foreign repository — 404 |
| `POST /v1/repositories/:id/kept-checks` | maintainer | 201 `{check, deduplicated}`: persists an eligible executed regression (`{run_id, finding_id, scope_paths?}`), deduplicating equivalent active checks (`KEPT_CHECK_CREATED` audit); ineligible findings — 422 `KEEP_REFUSED`; foreign repo — 404 |
| `POST /v1/kept-checks/:check_id/retire` | maintainer | 200 `{check_id, state, already_retired}`: idempotently retires an active kept check (`{reason}`, `KEPT_CHECK_RETIRED` audit); foreign tenant/repo — 404 |
| `GET /v1/repositories/:id/suggestions` | reader | rule suggestions computed on every read, without a model, against the repository's current policy (as `GET …/policy` reads it) from the outcomes of the last 90 days of the findings of each rule's current version: each person's latest judgement, and for a finding of a merged pull request nobody judged, how it settled — `RESOLVED` counts for the rule, `OPEN` half against it. A run records the version of the rule behind each finding, so bumping `version` starts the count afresh; findings recorded before the versions were count only for a rule still at version 1. `EXCEPTION` — an expiring exception for `dir/**` where at least 5 outcomes and 60% of a rule's findings there were `FALSE_POSITIVE`, `WONT_FIX` or left open; `DEMOTE` — `required: false` with a version bump for a required rule with at least 10 outcomes and 50% `FALSE_POSITIVE` or left open; `PROMOTE` — `required: true` with a version bump for an optional invariant that declares `severity_on_violation`, with at least 10 outcomes, 85% `USEFUL` or `RESOLVED` and at most 10% `FALSE_POSITIVE`; `RETIRE` — removing a preference with at least 10 outcomes and 70% `FALSE_POSITIVE`, `WONT_FIX`, `NOT_USEFUL` or left open. Exceptions are found first: `DEMOTE` and `RETIRE` count only the outcomes outside the suggested exceptions and those in force, so one noisy directory gets an exception, not a repository-wide edit. Each has a stable `fingerprint`, counts, the findings and `yaml` to put into `.sych/rules.yaml`, built only from the policy, counts and dates — never from feedback text; `state` `PENDING`, `DISMISSED` or `DONE`. Sych never edits `.sych/` |
| `POST /v1/repositories/:id/suggestions/:fingerprint/decision` | maintainer | `{state: DISMISSED\|DONE, pull_request?}`: records what a maintainer did with a current suggestion, in the audit log (`SUGGESTION_DISMISSED`/`SUGGESTION_DONE`); `pull_request` only with `DONE` and only `https://…/<owner>/<name>/pull/<n>` of this repository; a fingerprint that is not a current suggestion — 404. A new rule version gives new fingerprints |
| `GET /v1/changes[?repository_id=&state=&before=&limit=]` | reader | pull requests, newest first, with the latest run and open findings |
| `GET /v1/changes/:id` | reader | every generation's run, the event log and publication attempts; findings are `GET /v1/findings?change_id=` |
| `GET /v1/findings[?repository_id=&change_id=&state=&category=&severity=&rule_id=&before=&limit=&format=]` | reader | findings, newest first, with the `id` feedback is posted to; `format=csv` — a CSV download of up to 10000 rows (`limit`), the next page's cursor in `Sych-Next-Before` |
| `GET /v1/findings/:id` | reader | the lineage row, its history, feedback and the finding as the latest result states it (`null` once that result was pruned) |
| `GET /v1/tracked-findings[?repository_id=&target_branch=&state=&severity=&category=&rule_id=&path=&before=&limit=]` | reader | repository-level tracked findings across merged pull requests with filterable state counts (`{items, next_before, counts}`), strictly scoped by readable repositories and target branch |
| `GET /v1/tracked-findings/:id` | reader | one repository tracked finding with its append-only observation history and original finding payload (`null` once pruned); foreign repository — 404 |
| `POST /v1/tracked-findings/:id/accept-risk` | triage | 200 `{...}`: records explicit risk acceptance (`{reason}`, `TRACKED_FINDING_ACCEPTED_RISK` audit) as `ACCEPTED_RISK`, distinct from `RESOLVED` and `OBSOLETE`; already settled — 409 `INVALID_STATE` |
| `GET /v1/summary[?repository_id=&since=]` | reader | since 30 days ago by default: runs by state and coverage, unknown obligations, finding transitions, known cost and unknown-cost attempts; the queue and `UNCERTAIN` publications are current |
| `GET /v1/me` | any | the caller (`github:<login>` or the client name), `user` or `client`, its role on each readable repository, and `admin` for a maintainer client of `*`; `instances` — `http.instances` with `current` on this server |
| `GET /v1/audit[?action=&before=&limit=&format=]` | maintainer | recorded actions on the repositories the caller maintains, newest first; actions of no repository (sign-in) only for a maintainer client of `*`; `format=csv` as for findings |
| `GET /v1/admin/connections` | maintainer of `*` | the tenant's GitHub connections as configured (no secrets), the build's commit beside a self-review pin, the latest `SCM_READ_FAILED` and the last 30 days' webhook deliveries by decision; a person signed in through GitHub — 403 |
| `GET /v1/admin/deliveries[?connection_id=&decision=&before=&limit=]` | maintainer of `*` | received webhooks, newest first, with the admission decision and no payload; kept 30 days |
| `GET /v1/admin/config` | maintainer of `*` | the effective config as `sych config validate` prints it, read once at start: hashes and env names, never secret values |
| `GET /v1/admin/digests` | maintainer of `*` | the tenant's weekly digest sends, the 50 newest: slot, channel (`SLACK`/`EMAIL`), `SENDING`/`DELIVERED`/`FAILED`, attempts and the last error, redacted |
| `GET /v1/usage[?repository_id=&from=&to=&format=]` | reader | model usage per UTC day (`YYYY-MM-DD`, 30 days by default); the tenant's subscription fees only for a caller of every repository without `repository_id`; `format=csv` — the days as CSV, without fees |
| `GET /v1/analytics/quality[?repository_id=&since=]` | reader | counts behind the usefulness metrics, 30 days by default: `judgements` — feedback given in the period by repository, rule, category, severity and judgement, each person's latest judgement of a finding once; `settled` — findings of merged or closed pull requests updated in the period by state, without `OBSOLETE` (the addressed rate is `RESOLVED` over all of them); `merged_with_open` — merged pull requests by the severity of the findings they left open, among findings updated in the period (a backlog older than the period is not counted). Shares are the client's, from the counts |
| `GET /v1/analytics/honesty[?repository_id=&since=]` | reader | why reviews of runs created in the period stopped short, 30 days by default: `outcomes` — runs by how the plan ended (`PLAN_EXECUTED`, `LIMIT_REACHED`, `RETRIES_EXHAUSTED`, `INPUT_UNAVAILABLE`); `gaps` — paths excluded or left unreviewed by reason code; `unknown` — `UNKNOWN` obligations by reason code; `coverage_by_day` — runs per UTC day and those that did not cover their whole scope. The reasons are recorded when a run completes, so they outlive the pruned result; `unrecorded_runs` counts runs completed before that and in none of the lists |
| `GET /v1/analytics/cost[?repository_id=&since=]` | reader | model calls made in the period, 30 days by default, by repository, model (the one that answered, else the one requested) and purpose, each with attempts, known cost and calls of unknown cost; the ten pull requests of highest known cost; `superseded_micro_usd` — known cost of runs a newer revision superseded; `useful_findings` — findings someone judged `USEFUL` in the period. `budget` only for a caller of every repository without `repository_id`: the tenant's spend today and this UTC month as the ledger counts it (settled charges and held reservations), the `budgets.tenant_daily`/`tenant_monthly` caps and the month's forecast from its elapsed days. Settled calls are kept for `storage.retention` |
| `GET /v1/analytics/latency[?repository_id=&since=]` | reader | `n`, median and p90 in seconds of: `to_delivery` — a run's creation to its first delivered publication; `run_duration` — creation to completion; `queue_wait` — a job's creation to its first claim (jobs are kept 30 days, claims are recorded from this version on) |
| `GET /v1/reports/weekly[?repository_id=&format=json\|markdown]` | reader | the four analytics above over the last seven days in one document, `{since, until, quality, honesty, cost, latency}`; `format=markdown` is the same as `text/markdown` to paste or post, a share only from five outcomes; another format — 400 |
| `POST /v1/runs/:id/handoff` | reader | the run's own findings (`{finding_ids?, all?, min_severity?, categories?, source_snapshot_id?}`) as a `handoff@2` package ([LOCAL_REVIEW.md](LOCAL_REVIEW.md#handing-off-a-fix)), with source excerpts and patches omitted over `/v1`; no model, no change, nothing published; a foreign finding — 400 `FOREIGN_FINDING`, another snapshot — 409 `SNAPSHOT_MISMATCH` |
| `GET /v1/runs/:id/tour[?tour=]` | reader | the newest (or named) tour as the caller's own session sees it: unrevealed answers blanked, `stale` once the result revision or the change's generation moved on; source is not included, only `code_refs`; a pruned tour — 409 `TOUR_UNAVAILABLE` |
| `POST /v1/runs/:id/tours/:tour/reveal\|complete\|dismiss` | reader | the caller's session (the actor is the API client), never published and never an approval; `reveal` takes `{step_id}`; finishing a finished session — 409 `SESSION_FINISHED` |
| `POST /v1/runs/:id/tours/:tour/questions` | reader; `RISK_DECISION` maintainer | a follow-up on one step (`{step_id, kind, question, waiver?}`), stored as the caller's private exchange and listed in their `GET …/tour` (`exchanges`). `COMPREHENSION` asks the engine's models over the mirror's pinned blobs under `budgets.followup_session` per session (503 without an engine, 409 `SOURCE_UNAVAILABLE` / `NO_ANSWER`); `FACT_REQUEST` records the caller's statement; `RISK_DECISION` records a waiver like `POST /v1/waivers` (terms in `waiver`, 403 below maintainer) and never rewrites a status |
| `GET /v1/schema/rules` | reader | catalogue of the 18 built-in database and application schema linter rules ([DB_SCHEMA.md](DB_SCHEMA.md)) |
| `POST /v1/schema/check` | reader | stateless evaluation of `{schema_version, snapshot, manifest?, config?}` against structural DB and model rules; never connects to a live database; invalid config or manifest — 400 `INVALID_REQUEST` |
| `POST /hooks/github/:connection` | webhook signature | see [Admission](#admission) |
| `GET /health/live` | — | the process is alive; does not depend on the model |
| `GET /health/ready` | — | the DB responds and the artifact store is writable; without config or secrets |
| `GET /metrics` | address from `metrics_allow` | Prometheus text; otherwise 403 |

For Kubernetes scraping, `SYCH_METRICS_BIND=0.0.0.0:9464` enables a **separate private**
listener serving only `GET /metrics`; unset means no additional listener. An invalid or
occupied socket fails startup. This listener has no application API or peer allowlist:
restrict it to Prometheus with a NetworkPolicy and never attach a public ingress.
The main listener's `/metrics` still requires `metrics_allow`, so a proxy cannot bypass
that check using forwarded headers. It exports the same bounded storage/webhook metrics,
without tokens, paths or payload labels.

Errors — `{"error": {code, message, retryable, correlation_id, details}}`: 400 `INVALID_REQUEST`, 401
`UNAUTHENTICATED`, 403 `FORBIDDEN`, 404 `NOT_FOUND`, 409 conflicts, 413, 429 `RATE_LIMITED`, 503
`DEPENDENCY_UNAVAILABLE`; without tokens, prompts, sources or stack traces.

| CLI | What it does |
|---|---|
| `sych review --change github:CONN:OWNER/REPO:N --config sych.yaml` | the same server pipeline in-process from the current PR state (using the PR title and non-empty body as intent, or commit messages when the body is empty); publishes nothing; exit codes as for `review`; local comparison and input override flags (`--repo`, `--base`, `--head`, `--diff-base`, `--staged`, `--worktree`, `--intent-file`, `--policy-ref`, `--ci-facts`, `--ci-manifest`, `--fake-responses`, `--schema-lint`, `--db-dsn`, `--db-model-manifest`) exit 2; writes a summary to a terminal by default, or the result as `--format json` or `sarif`; use `sych show --run RUN --format markdown` for Markdown |
| `sych publish --run ID --as CLIENT --config …` | puts the summary of a committed run into the outbox (writer); the server sends it |
| `sych cancel --run ID --as CLIENT --config …` | cancellation before commit — exit 130 and `CANCELLED`; committed — exit 0 and the previous state |
| `sych rerun --change ID [--profile deep] --as CLIENT --config …` | a new generation (writer) |
| `sych reconcile [--change ID] [--allow-create OP --actor … --reason …]` | see [Operator runbook](#operator-runbook) |
| `sych serve` / `api` / `worker --config … [--models …] [--semantic …]` | process roles |
| `sych db migrate`, `sych cache prune --dry-run` | apply server migrations; preview pruning |

Local `publish`/`cancel`/`rerun` act on behalf of a configured client with the required role; an unknown client
or an insufficient role — exit 4.

### Web UI, sign-in and audit

The dashboard is a Vue app in [`web/`](../web), structured by [FEOD](https://feod.dev): `app` → `pages` → `modules` →
`common`, with each module used through its `index.ts` only, which the ESLint plugin enforces. Its API types are
generated from `schemas/openapi.json`. `sych serve` serves the build from `http.ui_dir` at `/ui` on the same origin as
`/v1`, with `/` redirecting there. The image ships it in `/usr/share/sych/ui`. Every page falls back to `index.html`.
A missing hashed asset is a 404. The answers carry a same-origin CSP, `nosniff` and `no-cache` (assets: immutable).

Each server serves its own dashboard. To switch between servers, such as production and a sandbox, list them all in
`http.instances` on each server, this one by its `public_base_url`:

```yaml
http:
  public_base_url: https://sych.example
  instances:
    - {name: production, url: "https://sych.example"}
    - {name: sandbox, url: "https://sandbox.sych.example"}
```

The header then shows a switch that opens the other server's `/ui/`. Each server keeps its own sign-in and data; the
dashboard never calls another origin.

Development needs Node 22.18+ or 24 (CI and the image use 24) and pnpm; `just check` runs `just web-check` (`pnpm check`: generate the API types, oxlint and
ESLint, Knip, Prettier, `tsc --build --runExternalCode`, Vitest, the build and its `size-limit` budgets). `just web-fmt` formats. On a pull
request CI also runs StrykerJS on the changed TypeScript under `web/src` (`scripts/check-web-mutation`). Against a local `sych serve` on
`127.0.0.1:8080`, `cd web && pnpm dev` proxies `/v1` and `/auth` to it (`SYCH_URL` changes the address); sign in there
with an API client's token.

People sign in to the web UI through the GitHub App's user authorization. Configure it per connection; it needs
`http.public_base_url`, the https address people open (http only to loopback):

```yaml
http:
  public_base_url: https://sych.example.com
scm:
  github:
    - id: sych
      # …
      oauth:
        client_id: Iv1.0123456789abcdef
        client_secret_env: SYCH_GITHUB_OAUTH_SECRET
        web_base_url: https://github.com   # the Enterprise host for GHES
```

In the App's settings, set the callback URL to `https://sych.example.com/auth/github/<id>/callback` and generate a
client secret. The user token is used once, at sign-in, to read the login and the repositories of the App's installations
the person reaches with their role; it is never stored.

| Route | Who | What |
|---|---|---|
| `GET /auth/github` | anyone | the connections with sign-in |
| `GET /auth/github/:connection/login[?next=]` | anyone | redirect to GitHub with a state, and the UI page to return to, held in 10-minute `HttpOnly` cookies |
| `GET /auth/github/:connection/callback` | the same browser | a mismatched state — 403; otherwise a session and a redirect to the page in `next` under `/ui`, or to `/ui/` |
| `POST /auth/token` | an API client's bearer token | a session acting as that client, for operators and local checks |
| `POST /auth/logout` | the session, from the UI's origin | ends it, also an expired one |

A session is the `sych_session` cookie (`HttpOnly`, `SameSite=Lax`, `Secure` under https). The database keeps only the token's
SHA-256, and the session lasts 8 hours. A person's roles map from GitHub: admin and maintain → maintainer, write → writer,
triage → triage, read → reader. Reads use the roles from sign-in. **Every change a person makes is checked with GitHub
again** through the collaborator permission API (its `role_name`, since `permission` folds maintain into write and triage
into read). Losing access on GitHub refuses the next change at once, while reads end with the session. A client's session
ends when the client leaves the config. A cookie-authenticated request that changes something must carry `Origin`
equal to `public_base_url`; mutating `/v1` calls also need `Idempotency-Key`, which another site cannot send without CORS.

The audit log records `RUN_REQUESTED` (API, CLI or `/sych` command), `RUN_CANCELLED`, `FINDING_FEEDBACK`, `WAIVER_CREATED`,
`WAIVER_REVOKED`, `PUBLICATION_REQUESTED`, `PUBLICATION_RECREATE_*`, `SESSION_STARTED` and `SESSION_ENDED`. Each entry is
written in the same transaction as its action, with the actor and the repository, and is never pruned. Reconcile
decisions logged before the repository was recorded take it from their publication operation; one whose operation
retention already removed stays without a repository. `sych reconcile
--allow-create` takes `--actor` only as a configured client with the writer role.

### Weekly digest

The server can send `GET /v1/reports/weekly` of one tenant, every repository, once a week to a Slack incoming webhook,
by email, or both; a link to the dashboard's analytics follows when `http.public_base_url` is set.

```yaml
notifications:
  weekly_digest:
    tenant_id: local                 # the default
    weekday: monday                  # the default
    hour_utc: 9                      # the default
    slack:
      webhook_url_env: SYCH_SLACK_WEBHOOK_URL   # the URL is the credential
    email:
      host: smtp.example.com
      port: 587                      # the default; 465 with security: tls
      security: starttls             # starttls (default), tls, or plain to a loopback relay only
      username: sych
      password_env: SYCH_SMTP_PASSWORD
      from: sych@example.com
      to: [team@example.com]
```

A worker checks every minute whether the week's slot has come; a slot is due for a day, so a server down for longer
skips that week rather than send a stale digest. Before each send a worker claims the slot and channel in storage, so
several workers send it once. A send that fails is tried again after 5 minutes, three attempts at most; one that never
reported back stays `SENDING`, an unknown outcome that is not sent twice. `GET /v1/admin/digests` lists the sends, and
`sych_digests_undelivered` counts those of the last eight days that failed for good or never reported back. A missing
webhook URL or SMTP password stops the start, like a missing webhook secret.

### Playground

A maintainer of a repository can try a review of one of its open pull requests from the pull request's page in the
dashboard, with the default or the deep profile and the policy on the target tip as it is now. The try is a run of
mode `PLAYGROUND`:

- it takes the change's current revision and supersedes nothing; a later push does not supersede it either;
- it publishes nothing, not even with `sych publish`;
- it adds no findings and is not in the change's revisions, the analytics, the totals, the weekly report or the
  run metrics. Money, job and attempt metrics count it, because that spend and queue are real.
- `GET /v1/runs/:id` marks it `playground: true`, and the dashboard lists the tries under Playground.

Every try spends money, so it needs a day pool for all playground runs of the tenant, no higher than the tenant day:

```yaml
budgets:
  playground_daily:
    max_cost_micro_usd: 500000     # $0.50 a day across every playground run
```

The per-run analysis caps and the tenant day, week and month pools apply as well. Each try is audited as
`PLAYGROUND_REQUESTED`.

### Slack command

`/sych` in a Slack workspace answers with what the dashboard shows, read only and without a model. Create a Slack app
with a slash command whose request URL is `https://<public_base_url>/slack/commands`, and configure its signing secret:

```yaml
slack:
  signing_secret_env: SYCH_SLACK_SIGNING_SECRET
  tenant_id: local                 # the default
  repositories: [gh/owner/name]    # `connection/owner/name` the workspace may read, or `*`
```

- `/sych owner/name#123` — the pull request's latest review: state, coverage, unknown obligations, open findings,
  known cost and a link to it in the dashboard.
- `/sych digest` — the last seven days as the weekly digest shows them, without the tenant budget.
- `/sych help` — the list.

Every request is checked before anything else: `X-Slack-Signature` over the raw body with the signing secret, and
`X-Slack-Request-Timestamp` within five minutes, otherwise 401. The whole workspace reads as one reader of the listed
repositories; a pull request outside them gets the same answer as one that does not exist. When two listed connections
hold the same `owner/name`, the command answers that the name is ambiguous instead of choosing one. Answers are ephemeral,
only the person who asked sees them. The command cannot rerun, cancel or give feedback. A missing signing secret stops
the start.

### Metrics and alerts

Metrics (only bounded labels — states, coverage, judgement, reasons; no paths or ids): runs by
state and coverage, `UNKNOWN` obligations, jobs by state and queue age, model attempts by ledger state,
tokens, known cost, held reservations/unknown charges, cost of superseded runs, publications by state,
outbox lag, `UNCERTAIN` age, repairs, feedback by judgement, bytes and number of artifacts, tour sessions
by state and follow-up questions, budget spend and caps (`sych_budget_spent_micro_usd` and
`sych_budget_limit_micro_usd` by `scope` `daily`/`monthly`: the highest tenant's spend today and this UTC month,
held reservations included, against `budgets.tenant_daily`/`tenant_monthly`), webhooks
(`stored`/`duplicate`/`rejected` by reason), repositories a reconciliation could not read
(`sych_reconcile_failures`). Rules — [examples/server/alerts.yaml](examples/server/alerts.yaml):
storage failure, a stuck queue, unknown writes and charges, webhook signatures, unreadable repositories, credentials, a mass drop in
completeness, held budget, 80% and 100% of a tenant budget.

### Personal sandbox runbook

1. **App**: create a GitHub App with webhook URL `https://HOST/hooks/github/<connection>` and a webhook secret,
   permissions from the [permissions table](#permissions-and-capabilities) (Checks write — only with `checks: true`),
   events Pull request, Issue comment, Workflow run, Check suite; install it only on the repositories you list.
2. **Secrets** (outside the repository and the Nix store): `SYCH_GITHUB_APP_KEY_FILE` (path to the PEM), `SYCH_GITHUB_WEBHOOK_SECRET`,
   `SYCH_API_TOKEN_OWNER`, `SYCH_DATABASE_URL`, the model key (`SYCH_OPENROUTER_API_KEY`).
3. `sych config validate --config sych.yaml`, then `sych db migrate --config sych.yaml`.
   `serve` exits 3 on an unmigrated database.
4. `sych serve --config sych.yaml`. Check: `curl 127.0.0.1:8080/health/ready`, `curl 127.0.0.1:8080/metrics`.
   In the App settings send a `ping` (Redeliver): expect 202 and an `IGNORED` receipt. Open a PR: receipt `SCHEDULED`,
   intent `REFRESH`.
5. **Provider smoke**: `sych doctor --config sych.yaml --scm-smoke <connection> --pr N` writes, reads back, updates,
   finds by marker and deletes one marked comment on PR `N` of the connection's first repository and prints a JSON
   report; exit 0 means the App can publish.
6. **Shutdown** — Ctrl-C/SIGINT: intake stops, then claiming; in-flight work gives up its lease on expiry,
   and the reaper on the next start returns the job; `PUBLISHING` without a reply becomes `UNCERTAIN`, not "delivered".
   **Startup** resumes the scheduler, reconcile of missed webhooks and the publication reconciler.
7. **Credentials**: an expired/revoked App key or token — `SCM_READ_FAILED` in `change_events` and `UNAUTHORIZED` in the
   log; replace the PEM/secret and restart. Model key — run `FAILED` with a reason; the budget is not spent again.
8. **Incomplete CI**: a run with `CI_*` gaps — coverage `PARTIAL`, the gap in the summary; a late report creates a successor on its own.
9. **Unknown publications**: `sych reconcile` (see the [operator runbook](#operator-runbook)); a new CREATE — automatically after a complete empty read, otherwise
   only `--allow-create`; both with an audit.
10. **Storage**: workers prune artifacts and history daily ([retention](STORAGE.md#retention-and-gc)); for mirrors or
    a prune now — `sych cache prune --dry-run`, then without the flag; backup — see [STORAGE.md](STORAGE.md#backup).
11. **Remote runtime workers (optional)**: off by default; for reproducible environment recipes, worker registration,
    draining, revocation, cleanup, failure diagnosis, disabling remote dispatch and pilot results, see
    [RUNTIME_WORKERS.md](RUNTIME_WORKERS.md).

Late CI, restarts and rerun/feedback with the usage ledger are covered by deterministic `-p sych-app` tests, not by a
recorded live end-to-end run.

## Self-review

A repository can be reviewed by a Sych built from that repository. It is the same engine and publisher — there is no
second bot. A connection with `environment: production` is accepted by the validator only with `self_review: true` and
`reviewer_commit`.

**Trusted reviewer.** Prompts, schemas and the engine are compiled into the binary; policy is taken from the target tip, and
`.sych/` from the PR is only compared (`policy_diff`). A connection with `self_review: true` requires `reviewer_commit` —
the full commit of a trusted build accepted by a human; `sych serve` refuses to start if it was built from a different
commit (`SYCH_BUILD_COMMIT` or `git rev-parse HEAD` at build time). Every result carries
`provenance.engine_version = <version>+<commit>`. A PR cannot substitute the reviewer, model, egress or budget:
all of these are trusted server config.

```yaml
scm:
  github:
    - id: self
      app_id: 123456
      private_key_file_env: SYCH_GITHUB_APP_KEY_FILE
      webhook_secret_env: SYCH_GITHUB_WEBHOOK_SECRET
      repositories: [your-org/your-repo]
      bot_login: your-app[bot]
      publish: true
      self_review: true
      reviewer_commit: "<40-hex commit of the trusted build>"
      ci_reports:
        - report: rust-tests
          workflow: .github/workflows/ci.yml
          job: test
          artifact: reports
          path: outcomes.json
          checkout_manifest: sych-ci.json
```

The repository policy (`.sych/config.yaml` on the target):
`ci: {expected_reports: [{id: rust-tests, applies_to: ["crates/**", "Cargo.lock"], format: sych_manifest}]}`.

**CI** — [examples/server/sandbox-ci.yml](examples/server/sandbox-ci.yml): `pull_request`, not
`pull_request_target`; no secrets or write tokens; Sych does not execute PR code (build scripts, proc-macros and
changed workflows run only in the repository's CI). The report is bound as `MERGE_RESULT` via the parents of the
merge commit; without a checkout manifest — `UNVERIFIED`.

**Models.** A server run runs in `personal_service` mode (corporate — `corporate`): a provider allowed only for
`personal_local` (a subscription signed into on a personal machine) does not enter a hosted route. The route is the
role plan ([MODELS.md](MODELS.md#router-roles-fallback-and-premium)); budgets — `budgets` in the server config; model
keys — env references (`SYCH_OPENROUTER_API_KEY`).

**Scenarios** (deterministic in the `-p sych-app` tests): force-push and late CI (supersede, successor), a duplicate
webhook, the bot's own comment, a lost publication reply and a restart — without extra inference or CREATE; a stale
summary — `STALE`; `RESOLVED` only after re-verification; the bot does not approve/request-changes/merge.

### Self-review bondiano/sych

Every pull request to this repository, including agent-authored ones, is reviewed by Sych itself, so reviewer defects
show up on its own changes. The bot is advisory: it does not approve, request changes or merge. Agents wait for its
summary on the current head (`scripts/wait-sych`, [AGENTS.md](../AGENTS.md)); `main` is protected — PRs with green CI
only.

- **Image.** [image.yml](../.github/workflows/image.yml) on push to `main` builds `ghcr.io/bondiano/sych:<commit>` with
  `SYCH_BUILD_COMMIT`; a PR neither builds nor publishes the image.
- **Pin.** The reviewer runs that image by digest from a separate deployment repository, with `reviewer_commit` set to
  the same commit; updating the reviewer is a deliberate release by a human, not a merge. The server config, App key,
  webhook secret and model keys live only there, so a PR cannot change the reviewer that reviews it.
- **CI evidence.** The `check` job in [ci.yml](../.github/workflows/ci.yml) puts into the `sych-reports` artifact the
  output of `cargo clippy --message-format=json` (`clippy.json`), the results of `just check` and `just test-postgres`
  (`outcomes.json`) and the checkout manifest (`sych-ci.json`); [.sych/config.yaml](../.sych/config.yaml) waits for them
  up to 15 minutes.
