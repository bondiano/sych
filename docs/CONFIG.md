# Configuration, policy and doctor

## Files

| File | Owner | Read from |
|---|---|---|
| `sych.yaml` | process owner / operator | `--config` or the personal config directory for local reviews |
| `.sych/config.yaml` | repository owner | Git objects of the **target tip** (`--base`) |
| `.sych/rules.yaml`, `effects.yaml`, `deploy.yaml` ([DEPLOYMENT.md](DEPLOYMENT.md)), optional `schema-lint.yaml` ([DB_SCHEMA.md](DB_SCHEMA.md)) | repository owner | same; paths are set in `policy.*_file` |
| `.sych/contracts/**` | repository owner | same; hashed as is |

For local reviews, an explicit `--config` takes precedence. Otherwise Sych looks for
`$XDG_CONFIG_HOME/sych/sych.yaml`. When `XDG_CONFIG_HOME` is unset or relative, it uses
`~/.config/sych/sych.yaml` on Linux, `~/Library/Application Support/sych/sych.yaml` on macOS,
or `%APPDATA%/sych/sych.yaml` on Windows. Without a file at that location, Sych uses built-in defaults.

Set the top-level `default_models` in the personal config to a profile name, `roles`, or `fake`.
This setting applies to local reviews that omit `--models`. Without it, Sych uses `fake`, makes
zero model calls, and prints a setup hint to stderr.

The top-level `confirm_above_micro_usd` is the money ceiling over which a review on a terminal asks before its first
model call (100 000, ten cents, when unset; [cost preview](MODELS.md#cost-preview)).

Working examples: [`examples/personal/`](../examples/personal/). Secrets are not stored in the configuration:
`*_env` holds only the environment variable name (`UPPER_SNAKE_CASE`); a secret value in that position
is rejected without printing the value itself.

## First-run setup

`sych setup` writes the personal config above for one model: one provider and one profile of the same name on every
role, `default_models` set to that profile, and, for a metered profile, the price catalog `prices.json` next to it. On
a terminal it asks for what the flags leave out; without one, a missing answer is exit 2.

| `--provider` | Writes | Needs |
|---|---|---|
| `openrouter` | adapter `openrouter`; DeepSeek V4.1 Flash with the example's upstreams and price card unless `--model` | the `--key-env` variable (default `SYCH_OPENROUTER_API_KEY`); `--upstream` and `--input-price`/`--output-price` for a model the example does not price |
| `opencode-go` | adapter `opencode_go`, DeepSeek V4.1 Flash | `SYCH_OPENCODE_GO_KEY`, `--monthly-fee`, confirmation that extra usage is off |
| `chatgpt` | adapter `chatgpt_subscription` | `--model`, `--monthly-fee`; `SYCH_CHATGPT_CONNECTION` holds the token file path, and on a terminal it signs in with `sych auth chatgpt` |
| `glm` | adapter `glm_coding_plan` through Pi | `--model`, `--monthly-fee`, `SYCH_GLM_CODING_PLAN_KEY` and `SYCH_PI_BINARY`, confirmation that extra usage is off |
| `local` | adapter `openai_compatible` to a loopback `http://` `--endpoint` (Ollama, LM Studio, llama.cpp) with a zero price card: the code stays on this machine | `--model`; `--key-env` only if the server wants a key |

- Prices and the fee are micro-USD (`1000000` is $1); prices are per million tokens. A plan's whole fee is allocated
  to the model pool, at most the default `budgets.tenant_monthly` cap. Like the example, the config raises
  `budgets.analysis.max_output_tokens_per_request` to 4 000.
- `--yes` answers yes: that extra usage is off for an OpenCode Go or GLM plan (written as `overage_disabled: true`),
  and to the closing model check.
- Only variable names are written. An existing config or catalog is replaced only with `--force`, which first copies
  it to `<file>.bak-<unix seconds>`.
- Once every variable is set, it says that the check costs one model call, asks (`--yes` skips the question, and
  without a terminal the check is skipped), sends one structured request through `sych doctor --probe-model` and
  prints the next command, `sych review`.

## Parsing rules

- An unknown key is an error with the exact path: `sych.yaml: models.providers.openrouter.endpont: unknown field …`.
- Enums in YAML are lowercase `snake_case`; they are converted to domain JSON in a typed way
  (for example, `severity_on_violation: high` → `Severity::High`).
- `schema_version` is required; an unknown major version is rejected.
- Only `config.yaml`, the files from `policy.*_file` and `contracts/**` are allowed in `.sych/`; an extra file,
  a symlink, a submodule or a file larger than 1 MiB is an error. Symlinks are not resolved.
- A duplicate rule ID is a conflict between required rules and a configuration error; the model does not resolve it.
- `contract_refs` must point to files in `.sych/contracts/` of the accepted policy.
- A repository cannot exceed server ceilings: `context.max_tokens_per_request` ≤
  `budgets.analysis.max_input_tokens`.
- `tooling.dependency_install` (default `false`) allows installing the dependencies of the repository under review
  for semantic analysis: `pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile` with the pinned
  pnpm from `packageManager`, and `cargo fetch` of the workspace and std into a Sych-owned `CARGO_HOME`; easement's
  projects get the same installs for each lockfile directory ([SEMANTIC.md](SEMANTIC.md#pinned-linters)). It runs only in
  `tooling.sandbox.backends` (in order: `bwrap`, `docker`; the first available one is used, the rest are
  fallbacks). `docker` requires `docker_image` with an `@sha256:` digest and currently installs only pnpm.
  `on_unavailable: fail` (default) stops the review with `TOOLING_UNAVAILABLE` (code 3) if no
  backend is available or the installation failed; `degrade` continues without dependencies, with a limitation.
- `tooling.indexers` bounds each run of the pinned SCIP indexers, architecture review's
  ([ARCHITECTURE.md](ARCHITECTURE.md)) and easement's: `timeout_seconds` (600) of wall clock, `memory_mb` (4096) of
  memory the run and every process it starts hold resident together, read from `/proc` every 100 ms (a run may
  pass it for that long, and one shorter than that is not measured); past either the run is killed. Architecture review also reads no index past `max_index_mb` (512), indexes no project past
  `max_files` (5000) source files and analyses at most `max_projects` (4) projects of a change or of a project review. A project past
  a bound is reported as not analysed (an `ARCHITECTURE_PROJECTS_LEFT_OUT` gap names each one), never as clean; 0 is a config error. The bounds are the server's: a repository cannot
  raise them.
- `redaction` extends the built-in secret redaction (private keys, `ghp_`/`sk-`/`AKIA`… tokens,
  values of `password`/`token`/`api_key`… keys) and never replaces it. `token_prefixes` are token
  prefixes (16+ `[A-Za-z0-9_-]` characters are required after the prefix), `secret_keys` are key name substrings
  (case-insensitive), `patterns` are regular expressions (`regex` crate syntax, linear time);
  each match is replaced with `[REDACTED]` in DATA blocks before they are sent to the model. An empty prefix or
  key, an invalid expression or an expression that matches the empty string is a configuration error with the path
  `redaction.patterns[N]`. It is set only in the trusted `sych.yaml`: repository policy cannot weaken or
  pollute redaction. All other places (logs, provider errors, configuration output) use the
  built-in rules.

## Execution profiles

Execution is enabled only in `sych.yaml` together with `execution.allowed_profiles`; it is disabled by default. An
allowed profile must be defined in `execution.profiles`: a docker `image` pinned by `@sha256:`, an absolute `executable` inside it, `args` that are
literals or `{param, one_of: [...]}` choices, `timeout_seconds`, the `report` format of its stdout and limits
(`memory_mb` 2048, `cpu_millis` 2000, `pids` 512 by default). A request can only pick listed values and cannot add
arguments; neither the model nor the repository writes a command line.

When enabled, every allowed profile runs once per review without parameters, unless the review request names
checks: `checks: [{profile, params}]` in `POST /v1/reviews` or `sych review --check PROFILE[:PARAM=VALUE,...]`
(repeatable) runs only those, each argv still built by the server's profile; a check is named `<profile>{"<param>":"<value>",…}`
in its job, gaps and runner. A new generation from a push or a
rerun takes no checks and runs every allowed profile; a successor for CI that arrived after the freeze keeps its
parent's checks. A check runs on the pinned head: the head is materialized into a fresh
workspace (secrets, symlinks, submodules and tool configs left out), mounted as the only volume of a docker
container with `--network none`, `--cap-drop ALL`, `--read-only`, no-new-privileges and the limits; the environment
carries no Sych secret. Docker is the only backend for repository code. The stdout is imported as a CI report bound
to the head (`TrustClass::DerivedLocal`, binding `ENVIRONMENT`, runner `<check> in <image>`, the check named as above); a non-zero exit is a
result, not an error. A refused (`disabled`, `not allowed`, `missing` or `invalid` parameter) or failed run is a
task gap `EXECUTION_REFUSED` / `EXECUTION_FAILED`, never a passed check; a profile with choices that runs without a
request is refused as missing them. A quality eval case may carry its own `execution: {profiles, checks}`, used
instead of the suite config's and validated by `sych eval validate`.

A failure/retry/cancel/unmount check prints `sych_manifest` with `assertions: [{name, expected: [event], observed:
[event]}]`: an assertion passes only when the recorded event order equals the expected one; without `observed` it is
`SKIPPED` (not run, never a pass), so a matching return value alone proves nothing. With `compare_base: true` (needs
`report`) the profile also runs on the diff base in its own workspace; every head outcome whose status differs is
named `BASE_DIFFERS: <suite>/<name> is <base> on the diff base and <head> on the head` (a non-zero base exit or paths left
out of the base workspace are named `BASE: …` beside it), and a base that could not run is
`BASE_NOT_RUN`. The base run only labels the head report; it is never evidence of its own. For example, a relay that
retries `publish` after an injected crash on the base and drops it on the head (the quality case
`relay-retry-trace-unsafe`): the base records `commit, crash, publish`, the head `commit, crash`, so the head's
assertion is `FAILED` and named `BASE_DIFFERS: assertion/publish retried after a crash is Passed on the diff base and
Failed on the head`.

Without runtime evidence the verifier keeps a bounded static argument or a concrete `UNKNOWN`; generating new tests is optional and never done by the tour reader.

### Structured runtime observations

Profiles can opt into structured `DIFF_BASE` vs `HEAD` observations by setting `structured_observations: true` (with
`report: runtime_observation` or `report: sych_manifest`, and `compare_base: true`) plus an optional deterministic
`seed`. Profiles that do not opt in keep their exact previous output and `PolicySnapshotId`.

- Each side runs in its own fresh materialized workspace with `SYCH_OBSERVATION_SIDE` (`diff_base` or `head`),
  `SYCH_OBSERVATION_COMMIT`, `SYCH_OBSERVATION_SCENARIO`, `SYCH_OBSERVATION_INPUT_DIGEST`,
  `SYCH_OBSERVATION_ENV_DIGEST`, and optional `SYCH_OBSERVATION_SEED`.
- The `runtime_observation` JSON schema (`schema_version: 1`, see `schemas/runtime-observation.schema.json`) records
  named scalar values (`null`, `bool`, integer, finite decimal, or bounded redacted string) and ordered event
  sequences (`string` or `{name, attributes}`). `sych_manifest` also accepts an optional `observations` array without
  changing existing manifests that omit it.
- Sych binds every report authoritatively to its actual commit (`DIFF_BASE` or `HEAD`), side, scenario ID, input
  digest, profile name, runner image digest, environment digest, and seed. Base and head evidence records stay
  strictly separate throughout storage and reporting; base evidence can never satisfy a head-bound check. If the base
  side fails to start or only one report parses, usable head evidence remains available and the comparison is marked
  `INCOMPLETE` with a typed gap code.
- `sych-core` compares matching observations purely (`schemas/observation-comparison.schema.json`), surfacing scalar
  diffs, ordered event diffs (`ORDER_CHANGED` when the same events occur in a different order vs `CONTENT_CHANGED`),
  redacted bounded values, truncation markers, and explicit gaps (`MISSING_BASE_OBSERVATION`,
  `MISSING_HEAD_OBSERVATION`, `DUPLICATE_OBSERVATION_ID`, `INPUT_DIGEST_MISMATCH`, `ENVIRONMENT_DIGEST_MISMATCH`,
  `SEED_MISMATCH`, etc.). A raw comparison difference alone is informational evidence and never alters `Recommendation`,
  `blocked_by`, or merge policy.

### Repeated runtime stability and expectations

Structured base-vs-head profiles can opt into bounded multi-round stability classification by adding a `stability`
policy (`schemas/runtime-decision.schema.json`) and optional explicit `expectations`:

- Defaults: `initial_base_rounds: 2`, `initial_head_rounds: 1` (fast path when head matches a stable baseline),
  `confirm_head_rounds: 2` (fresh confirmation rounds when head differs), `max_rounds_per_side: 4` (hard cap 10),
  and `max_total_elapsed_ms: 120000`.
- Each round runs in a fresh materialized workspace (`SYCH_OBSERVATION_ROUND` and `SYCH_OBSERVATION_SEED`) so writes
  from one round never leak into the next. Cancellation or superseding stops the active runner cooperatively and starts
  zero further rounds.
- Optional `eligible_volatile_fields` (field name or `<observation_id>.<field>`) applies audited masking only to
  non-decisive fields (for example `timestamp`); fields referenced by an explicit `expectations` assertion are refused
  with `MASK_REFUSED_DECISIVE_FIELD` and recorded in `masked_fields`.
- The pure classifier in `sych-core` (`decide_runtime_rounds` / offline `replay_runtime_decision`) emits one of:
  `STABLE_EQUAL`, `STABLE_CHANGE_NO_REGRESSION`, `CONFIRMED_REGRESSION` (stable passing baseline plus reproducibly
  violated explicit expectation on head), `PRE_EXISTING_FAILURE`, `FLAKY_BASE`, `FLAKY_HEAD`, or `INCONCLUSIVE` with
  a concrete reason (`RESET_FAILED`, `INCOMPATIBLE_ENVIRONMENT`, `INFRASTRUCTURE_FAILURE`, `PARSE_FAILED`,
  `BUDGET_EXHAUSTED`, `TIME_LIMIT_REACHED`, `CANCELLED`, `SUPERSEDED`, `COMPARISON_GAP`, `MISSING_ROUNDS`). Only
  `CONFIRMED_REGRESSION` unlocks `Support::ExecutedCounterexample` on head-bound evidence.

Working example: [`examples/personal/runtime-observations.yaml`](../examples/personal/runtime-observations.yaml).

### Typed HTTP, read-only SQL, functional, and browser checks

An approved execution profile with `structured_observations: true` and `report: runtime_observation` (or
`sych_manifest`) may opt into a closed `typed_checks` policy (`schemas/typed-check-plan.schema.json`) covering four
machine-checkable operation types:

- **`http`**: bounded loopback-only (`http://127.0.0.1` / `http://localhost`, no userinfo, redirects disabled) requests
  restricted to `allowed_methods`, `allowed_path_prefixes`, `allowed_request_headers`, `max_request_body_bytes` (default
  `65536`, hard ceiling `262144`), `max_response_body_bytes` (default `262144`, hard ceiling `1048576`), and
  `timeout_ms`. Credential headers (`Authorization`, `Cookie`, `Set-Cookie`, `X-Api-Key`) and relative `..` traversal are
  refused. Extracts `http.status`, allowlisted response headers, and RFC 6901 JSON Pointer scalars; missing pointers,
  non-JSON bodies, truncation, or timeouts emit explicit evidence gaps rather than empty values.
- **`read_only_sql`**: references only admin-approved `query_id`s from `typed_checks.sql.queries` with typed bind
  parameters (`null`, `bool`, `integer`, `decimal`, `text`) and `max_rows` (default `64`, hard ceiling `256`). Every
  approved query is verified statically via `sqlparser` to be a single read-only `SELECT`/`WITH` query and executed on a
  strict `read_only(true)` connection with no raw SQL or credentials accepted from scenarios.
- **`functional`**: invokes only admin-approved `action_id`s from `typed_checks.functional.actions` with typed inputs
  and collects ordered events (`ObservedEvent`); a missing event trace produces a `MISSING_EVENT_TRACE` gap rather than
  an empty list.
- **`browser`**: runs a closed declarative Playwright step sequence (`navigate`, `fill`, `select_option`, `click`,
  `wait_visible`, `assert_text`, `assert_url`, `assert_state`, `screenshot`) inside an isolated headless browser
  context against loopback-only `allowed_origins` and `allowed_path_prefixes`. External browsing, off-origin redirects
  (`OFF_ORIGIN_REDIRECT`), arbitrary script evaluation, shared sessions, and host credentials are refused. Each round
  starts a fresh incognito browser context with pinned `viewport` (default `1280x720`, range `320..=3840`), `locale`
  (default `en-US`), `timezone` (default `UTC`), and profile `seed`, resetting browser storage and fixture state
  between rounds. Bounds: `max_steps` (default `32`, hard ceiling `64`), `timeout_ms` (default `15000`, within
  `timeout_seconds`), `max_output_bytes` (default `65536`, hard ceiling `262144`), and `max_artifact_bytes` (default
  `2097152`, hard ceiling `5242880`).

#### Browser runner image, artifacts, and measured latency

- **Runner image and zero browser requirement for non-browser profiles**: package Playwright and headless Chromium in a
  digest-pinned, operator-approved runner image ([`docker/playwright-runner/Dockerfile`](../docker/playwright-runner/Dockerfile),
  built on digest-pinned `node:24.22.2-slim` with `playwright-core@1.65.1` and `chromium-headless-shell` running as
  non-root UID `10001`). Recommended container bounds: `memory_mb: 1024`, `cpu_millis: 1000`, `pids: 128`,
  `--network none --cap-drop ALL --read-only`. Non-browser profiles never invoke the Playwright runner and require no
  browser installation.
- **Artifact handling, redaction, access control, and retention**: browser checks mask `input[type="password"]`,
  secret-like selectors, sensitive `fill` targets, and configured `mask_selectors` before capturing PNG screenshots,
  scrub console logs and observation fields through `Redactor` + sensitive-literal replacement, and omit any trace
  (`OMITTED_UNREDACTABLE_TRACE`) or screenshot (`OMITTED_UNREDACTABLE_SCREENSHOT`) that cannot be safely redacted.
  Stored artifacts are persisted under `ArtifactKind::BrowserArtifact` with 7-day GC retention and tenant/access-scope
  partitioning, and served only through `GET /v1/runs/{id}/browser-artifacts/{artifact_id}` with `ApiRole::Reader` +
  repository visibility checks (`404` outside scope, `409 RESULT_PRUNED` after retention expiry) and
  `Content-Security-Policy: default-src 'none'; sandbox` + `X-Content-Type-Options: nosniff`.
- **Classification and measured time per round**: ordered steps and the first divergent assertion (`expected` vs
  `observed`) flow into `#367` comparisons and `#368` multi-round stability decisions. Screenshot-only differences
  with passing functional assertions classify as `STABLE_CHANGE_NO_REGRESSION` (rendered as a review question, never
  `CONFIRMED_REGRESSION`); failed logins (`PRE_EXISTING_FAILURE`) and missing/unavailable browsers
  (`INCONCLUSIVE / INFRASTRUCTURE_FAILURE`) cannot create a confirmed functional regression. Measured end-to-end round
  time on Linux with headless Chromium against the local checkout fixture: ~1.5–1.65 s per passing round (3 isolated
  rounds in ~4.4–5.0 s) and ~3.0–3.1 s per round when waiting on a 3 s missing-element timeout (4 rounds in ~12.0–12.6 s).

When a profile runs in Docker (`--network none --cap-drop ALL --read-only`), Sych mounts the validated plan read-only
and sets `SYCH_TYPED_CHECKS_SPEC` to its path (plus a fresh per-round writable `SYCH_BROWSER_ARTIFACTS_DIR` for browser
checks), resets workspace and disposable fixture data between rounds, and feeds the emitted `runtime_observation`
report into the multi-round stability classifier.

Working examples and offline reproductions:

- [`examples/personal/typed-checks.yaml`](../examples/personal/typed-checks.yaml) (verified offline without Docker by
  `cargo test --locked -p sych-app --test typed_checks`).
- [`examples/personal/browser-checks.yaml`](../examples/personal/browser-checks.yaml) (verified locally with headless
  Chromium by `cargo test --locked -p sych-app --test browser_checks`).

### Kept regression check limits

Server-level `execution` accepts two optional bounds governing discovery-independent replay of kept regression checks
([SERVER.md](SERVER.md#kept-regression-checks)); omitted when unset so existing configs keep their `PolicySnapshotId`:

- `max_kept_checks_per_review` (default `5`, must be `>= 1` when set): maximum relevant active kept checks launched on
  one pull request; additional relevant checks are recorded as `SKIPPED (BUDGET_EXHAUSTED)`.
- `max_kept_check_seconds` (default `180`, must be `>= 1` when set): wall-clock budget shared across all kept checks
  replayed during one review; remaining checks after expiry are recorded as `SKIPPED (BUDGET_EXHAUSTED)`.

```yaml
execution:
  enabled: false
  max_kept_checks_per_review: 5
  max_kept_check_seconds: 180
  allowed_profiles: [checkout-obs]
  profiles:
    checkout-obs:
      image: "alpine:3.20@sha256:<digest>"
      executable: /bin/sh
      args: [-eu, { param: fixture, one_of: [scripts/observe-checkout.sh] }]
      timeout_seconds: 60
      report: runtime_observation
      compare_base: true
      structured_observations: true
      seed: "checkout-v1"
      stability:
        schema_version: 1
        initial_base_rounds: 2
        initial_head_rounds: 1
        confirm_head_rounds: 2
        max_rounds_per_side: 4
        max_total_elapsed_ms: 120000
        eligible_volatile_fields: [timestamp]
      expectations:
        - kind: scalar_equals
          observation_id: order-1
          field: order_total
          expected: { type: integer, value: 900 }
```

```yaml
execution:
  enabled: false
  allowed_profiles: [go-test]
  profiles:
    go-test:
      image: golang:1.26@sha256:<digest>
      executable: /usr/local/go/bin/go
      args: [test, -json, ./...]
      timeout_seconds: 300
      report: go_test_json
```

## Precedence and effective config

Engine defaults → `sych.yaml` → accepted repository policy. The effective config is normalized (all defaults
filled in) and gets a `config_hash` (server + repository config) and a `rules_hash` (rules, effects,
deployment, contract hashes). `PolicySnapshot.id` depends on the source, both hashes and the authorization
policy version. `provenance` lists the layers with SHA-256 of the source files; it contains no secret values.

The path/domain layer is expressed through rules' `applies_to.paths`; engine generic rules come after repository rules
and are replaced by them by ID. There is no separate layer for personal preferences.

## Review language

`review.language` in `.sych/config.yaml` is `en` (default) or `ru`; any other value is a config error. Every model
prompt asks for human-readable fields (titles, claims, explanations, questions, suggestions) in that language, with
code, identifiers, paths, ids and enum values unchanged, and the static text of the summary and inline
comments is rendered in it. The language is part of the policy snapshot and of every prompt, so a change of language
makes a new policy id and new checkpoint keys.

## Blocking rules

`review.block_on` in `.sych/config.yaml` lists globs of rule ids (`["SEC-*"]`, `["EFFECT-01", "MIG-*"]`) whose open
findings fail the check run instead of leaving it `neutral` ([SERVER.md](SERVER.md#summary-inline-and-check-run));
the result lists them in `blocked_by`. Naming a `kind: preference` rule literally in `review.block_on` is rejected by
`config validate`, and `NIT` / `IMPROVEMENT` findings never enter `blocked_by` even when matched by a glob such as
`API-*`. A run that fails before a result fails the check too, as it checked none of
them, once a run of the change has read a policy with `block_on`; a change none of whose runs got that far stays
`neutral` ([SERVER.md](SERVER.md#summary-inline-and-check-run)). A finding of a waived obligation does not block, as it does not raise the
recommendation. The policy comes from the target tip, so a change cannot lift its own block. Unset, the review stays
advisory, and the key is left out of the policy snapshot. Add it only once the deployed reviewer knows it: an
older one refuses the unknown key.

## Fixture data

`review.fixture_paths` in `.sych/config.yaml` lists globs of labelled data whose code is not the product: eval cases,
golden files, recorded fixtures. Their code may hold planted defects on purpose, so a discovery candidate whose every
anchor lies in these paths is dropped (kept among the refused drafts with `anchored only in labelled fixture data`).
A candidate with one anchor elsewhere is reviewed as usual, and the files are still shown to the model and checked by
the obligations that cover them (`TEST-INTEGRITY` among them). Unset, nothing is dropped; while empty it is left out of
the policy snapshot, so a config without it keeps its policy id.

## Architecture bounds

`architecture` in `.sych/config.yaml` sets the bounds of the architecture checks: `enabled` (default `true`) and
`limits` with `tangle_members` (7), `shallow_functions` (7), `wide_directory` (15) and `long_file` (2000), the
defaults being deslop-please's. A tangle all in one module is reported past `tangle_members` things; a module is
shallow past `shallow_functions` functions shown, at most as many hidden, and a list (of things, or of one thing's
functions) past the same bound; a directory holds at most `wide_directory` files and directories of code, a file at
most `long_file` lines. A bound of 0 is a config error. As every key here, it is read from the target tip, so a change
cannot loosen the bounds its own code is judged by. A required rule `ARCH-<CHECK>` makes a finding of that check a
rule violation, and its exceptions waive it ([ARCHITECTURE.md](ARCHITECTURE.md#in-the-result)). Add the key only once
the deployed reviewer knows it: an older one refuses the unknown key.

## Database schema linting

`schema_lint` in `.sych/config.yaml` enables Sych's built-in database and application schema linter during review
(`enabled: false` by default). Rules, options, exclusions and model extraction settings may live inline under
`schema_lint` or in a separate file referenced by `policy.schema_lint_file` (typically `.sych/schema-lint.yaml`), read
strictly from the target tip so a PR cannot weaken rules or hide violations. Open findings emit `DB-*` rule ids (and
`DB-STALE-EXCLUSION`, `DB-EXPIRED-EXCLUSION`) that integrate with `review.block_on` and waivers. Optional read-only
live database connections on the server are defined only in trusted `sych.yaml` under `schema_lint.connections.<name>`
with `dsn_env`, `timeout_seconds` and a `repositories` allowlist (`[]` denies all repositories on a server). Full
reference: [DB_SCHEMA.md](DB_SCHEMA.md).

## Error-handling contracts

`error_contracts` in `.sych/config.yaml` bounds Sych's base-revision error-handling contract pass
(`ERROR-CONTRACT`, enabled under the default `correctness` profile):

- `enabled` (default `true`): enables or disables collecting `ErrorContractFacts` and activating `ERROR-CONTRACT`.
- `max_functions` (default `8`): maximum triggered functions analyzed per review; extra functions are listed in
  limitations.
- `max_callers_per_function` (default `4`): maximum caller references and caller test references included per function.
- `max_function_lines` (default `160`): maximum lines extracted per enclosing `DIFF_BASE`/`HEAD` function span.
- `max_doc_lines` (default `60`): maximum lines extracted for each function's preceding doc comment or docstring.

Every numeric bound must be at least `1` (`0` is a config error). Like all repository policy, `error_contracts` is read
strictly from the target tip, so a PR cannot disable or weaken the check on its own head. When every field stays at its
default, `error_contracts` is omitted from the serialized policy snapshot so existing configs keep their `PolicySnapshotId`.
Details: [SEMANTIC.md](SEMANTIC.md#error-handling-contract-facts) and [ANALYSIS.md](ANALYSIS.md#passes).

## Deployment and observability context

`deploy_context` in `.sych/config.yaml` bounds automatic and configured retrieval of deployment manifests, permission
declarations (Kubernetes RBAC, `NetworkPolicy`, Terraform/JSON IAM), and metric or alert contracts from the pinned Git
snapshot (`HEAD`, `DIFF_BASE`, `TARGET_TIP`) and imported CI infrastructure artifacts:

- `enabled` (default `true`): enables or disables `DeployContextFacts` collection on change reviews (skipped on `--project`
  reviews and when the repository has no infrastructure/observability surface and no metric changes).
- `run_analyzers` (default `true`): reuses pinned `#246` analyzers (`kubeconform`, `hadolint`, `shellcheck`, plus existing
  `arbitre`/`zizmor` facts) on attached deployment and permission files when `--semantic on`.
- `max_services` (default `4`), `max_files_per_service` (default `8`), `max_spans_per_category` (default `6`),
  `max_span_lines` (default `80`), `max_metric_queries` (default `16`): every bound must be at least `1`.
- `services` (default `[]`): optional explicit package-to-service mappings read strictly from the target tip (highest
  precedence over workspace-graph and convention discovery):

```yaml
deploy_context:
  enabled: true
  run_analyzers: true
  max_services: 4
  services:
    - name: orders
      packages: ["services/orders/**", "crates/orders-core/**"]
      manifests: ["deploy/orders/**", "services/orders/Dockerfile"]
      permissions: ["deploy/orders/rbac.yaml", "infra/iam/orders.tf"]
      observability: ["monitoring/alerts.yaml", "monitoring/orders-*.yaml"]
```

When omitted or left at defaults, `deploy_context` is excluded from the serialized `PolicySnapshot` so existing policy
hashes remain unchanged. Secret paths, `Secret`/`SealedSecret` YAML bodies, `ConfigMap` values, `*.tfvars`, and literal
Kubernetes `env[].value` blocks are never sent to models. Details:
[SEMANTIC.md](SEMANTIC.md#deployment-and-observability-context), [DEPLOYMENT.md](DEPLOYMENT.md), and
[ADR 0003](adr/0003-deployment-and-observability-context.md).

## CI evidence expectations

`ci.expected_checks` in `.sych/config.yaml` (beside `ci.expected_reports`, read strictly from the target tip) declares
GitHub Check Runs or GitLab pipeline jobs that Sych normalizes and matches by tested revision, environment, and
command/config identity ([SERVER.md](SERVER.md#ci-evidence), [ADR 0004](adr/0004-ci-evidence-normalization-and-reuse.md)):

```yaml
ci:
  wait_seconds: 180
  expected_checks:
    - name: unit-tests
      applies_to: ["crates/**"]
      workflow: .github/workflows/ci.yml
      toolchain: "rustc 1.94.1"
      target: x86_64-unknown-linux-gnu
      environment: ubuntu-24.04
      command: "cargo test --locked"
      features: [default]
      config_files: [Cargo.lock]
      require_artifact: false
```

When omitted or empty, `ci.expected_checks` is left out of the serialized `PolicySnapshot` so existing policy hashes stay
unchanged. Any check whose revision (`head` or `target_tip` on a synthetic merge commit), environment, or hashed
configuration does not match is never reused and becomes an explicit `UNKNOWN` (`CI_*`) gap.

## Business invariants

`invariants` in `.sych/config.yaml` bounds Sych's prototype business-invariant pass (`business_invariant@1`) covering
three domains — `state_transition`, `cache_consistency`, and `idempotency` — while preserving the default no-execution
boundary ([ANALYSIS.md](ANALYSIS.md#passes), [ADR 0005](adr/0005-business-invariant-review-and-focused-verification.md)):

```yaml
invariants:
  enabled: true
  required: false
  domains: [state_transition, cache_consistency, idempotency]
  verify_mode: static_only        # default: zero repository code execution
  verification_profile: null      # optional admin-approved execution profile in sych.yaml
  max_cases: 6
  max_sources_per_case: 6
  max_tests_per_case: 4
  max_span_lines: 120
  max_attempts: 4
  max_cost_micro_usd: 100000
  timeout_seconds: 120
```

- `verify_mode` defaults to `static_only` (no repository code is ever executed). Opting into `existing_tests` or
  `focused_test` runs an admin-approved digest-pinned Docker profile (`verification_profile`) **only** when
  `execution.enabled: true` in `sych.yaml` and the head is not a fork; the candidate's structured `FocusedTestSpec` is
  mounted read-only via `SYCH_FOCUSED_TEST_SPEC` and model output never constructs shell commands.
- `max_attempts`, `max_cost_micro_usd`, and `timeout_seconds` enforce explicit per-pass bounds (defaulting at runtime to
  `4`, `100000` micro-USD, and `120`s when omitted; explicit overrides are validated against server `budgets.analysis`
  ceilings); hitting a cap records `INVARIANT_LIMIT_REACHED` without aborting the rest of the review.
- Every numeric bound must be at least `1`. When left at defaults, `invariants` is omitted from the serialized
  `PolicySnapshot` so existing policy hashes stay unchanged.

## Review depth routing

`review_depth` in `.sych/config.yaml` routes each change to `fast_static`, `standard`, or `deep_verification` by target
(and optionally head) branch, change risk, and an explicit budget. Read strictly from the target tip, so a PR or MR
cannot downgrade its own depth, drop an escalation rule, or raise a server budget ceiling. When omitted, routing is
inactive and existing `PolicySnapshotId` hashes and review behavior stay unchanged.

| Mode | What runs | What is skipped |
|---|---|---|
| `fast_static` | security scan (`SEC-*`), AST syntax and effect ledger, pinned linters, deterministic `check:` rules, `schema_lint` (when enabled), and a single-pass bounded model review (`models.roles`, `expansion_rounds: 0`, `risk_audit: false`) | LSP semantic indexing (`semantic_lsp`), SCIP architecture checks (`architecture_scip`; SCIP still runs only if a deterministic `check:` rule needs it), `error_contracts`, `business_invariants`, `discovery_expansion`, `risk_audit`, `deep_roles`, and `execution_profiles` |
| `standard` | full static + LSP semantic + SCIP architecture + `error_contracts` + `business_invariants` + `discovery_expansion` + `risk_audit` using base `models.roles` | `deep_roles` (unless manually requested) and `execution_profiles` (unless passed via `--check`) |
| `deep_verification` | everything in `standard` plus `models.deep_roles` (when configured) and isolated Docker `execution` verification profiles (`verification_profiles`, or all server `execution.allowed_profiles`) | none when verification is available and within budget |

```yaml
review_depth:
  default_mode: fast_static
  branches:
    - match: ["main", "master", "release/**"]
      mode: deep_verification
    - match: ["develop"]
      head_match: ["hotfix/**"]
      mode: deep_verification
    - match: ["feat/**", "develop"]
      mode: fast_static
      budget:
        max_attempts: 4
        max_cost_micro_usd: 150000
  escalate:
    - change_classes: [migration, auth, infrastructure, ci_config, error_handling]
      to: deep_verification
      budget:
        max_attempts: 12
        max_cost_micro_usd: 600000
    - change_classes: [dependency_or_build, policy_change, security]
      paths: ["payments/**"]
      min_changed_files: 20
      min_changed_lines: 500
      to: standard
  budget:
    max_cost_micro_usd: 600000
  budgets:
    fast_static:
      max_attempts: 4
      max_cost_micro_usd: 150000
    deep_verification:
      max_attempts: 12
      max_cost_micro_usd: 600000
  min_verification_budget_micro_usd: 50000
  verification_profiles: []
  on_verification_unavailable: fallback_static   # or fallback_fast_static
  on_budget_exhausted: downgrade                 # or enforce_cap
```

- **Branch matching (`branches`)** evaluates rules in order (first match wins) against the normalized branch names
  (`refs/heads/`, `refs/remotes/<remote>/`, and `refs/remotes/origin/HEAD` are resolved to bare branch names; raw SHAs
  and tags match no branch rule and fall back to `default_mode`). `match` matches target branches (`base.ref` on GitHub,
  `target_branch` on GitLab), `head_match` matches head/source branches (`head.ref` / `source_branch`); when both are set,
  both must match.
- **Escalation (`escalate`)** raises the mode monotonically (`fast_static < standard < deep_verification`, never
  downgrades); a rule fires when any of its configured triggers matches. Supported `change_classes`: `migration`,
  `ci_config`, `infrastructure`, `auth`, `dependency_or_build`, `policy_change`, `test_change`, `security`,
  `error_handling`, `side_effects`, `high_risk_rule`. Optional `paths`, `min_changed_files`, and `min_changed_lines`
  add repository-specific triggers.
- **Explicit budgets (`budget`, `budgets.<mode>`, per-rule `budget`, CLI `--max-cost-micro-usd` / `--max-attempts`)**
  always tighten strictly inside `server.budgets.analysis` and are validated against server ceilings by `config validate`.
  Before model calls start, Sych reuses `#217` price-card math and read-only tenant spend (`tenant_daily`, `tenant_weekly`,
  `tenant_monthly`): if remaining budget cannot cover `deep_verification` (fewer than 3 attempts, below
  `min_verification_budget_micro_usd`, or below one call reservation on the deep route), `on_budget_exhausted: downgrade`
  downgrades to `fast_static`, records `BUDGET_EXHAUSTED` (`coverage: PARTIAL`, `execution_outcome: LIMIT_REACHED`), and
  lists every skipped check. When remaining budget cannot reserve even one fresh call, deterministic static checks and
  `#219` checkpoint reuse still run at zero new cost while fresh model calls are denied atomically by the ledger.
- **Verification fallback (`on_verification_unavailable`)**: when `deep_verification` is requested and execution is
  unavailable (`execution.enabled: false`, no allowed profiles, fork PR/MR, refused parameters, or Docker failure), Sych
  falls back to `standard` (`fallback_static`, default) or `fast_static` (`fallback_fast_static`), records
  `VERIFICATION_UNAVAILABLE` (`coverage: PARTIAL`), and names every skipped verification check.
- **Visibility**: `ReviewResult.routing`, `ReportView.header.routing`, `--estimate`, terminal summary, Markdown, HTML,
  SARIF, and GitHub advisory summaries show the selected mode, requested mode (if degraded), rationale, and `skipped_checks`.

## Policy from head is not applied

`sych review` reads `.sych/` only from the target tip. Changes to `.sych/` in the head under review go into
`policy_diff` (files, rule IDs, errors of the proposed policy after redaction) and do not affect the current run.
An invalid policy on the target tip is exit 2. AGENTS.md, CLAUDE.md and other files outside `.sych/` do not
become policy; `sych config bootstrap` proposes `.sych/` files from them for a maintainer to commit.

A new trusted revision is applied only by a separate explicit operator run: `sych review … --policy-ref REF` reads
`.sych/` from commit `REF` instead of the target tip; the result's `policy.source` is `{ref_name: REF, commit}`, and a warning
is written to stderr. Head still remains only a diff.

## Rules, versions and applicability

A rule ID is stable; a change of meaning bumps `version`. Meaning is `kind`, `required`, `severity_on_violation`,
`applies_to`, `statement`, `acceptance`, `contract_refs`, `check`; title, owner, rationale and exceptions may change within the same
version. A rule proposed in head with a new meaning and the previous version goes into `policy_diff.head_errors`
(«changes its meaning without a version bump»).

Applicability to a change is three-valued:

- `APPLIES` — the old or new path of a changed file matched `applies_to.paths` (moving a file outside the
  paths does not lift the rule), or the changed construct is called or referenced from these paths according to semantic
  facts — then limitations record «applies through a semantic link: `name` is used from path:line».
- `DOES_NOT_APPLY` → `NOT_APPLICABLE` with a verifiable basis (no path, no semantic link).
- `UNKNOWN` — incomplete diff, unresolved `change_kinds`, or a generic domain rule without its input
  (`DEPLOYMENT_INPUT_MISSING`, `TERRAFORM_PLAN_MISSING`, `K8S_MANIFESTS_MISSING`).

### Deterministic rule checks

A rule in `.sych/rules.yaml` may declare a typed `check:` matcher (`kind` in `snake_case`, unknown fields rejected by
`config validate`, compatible with `acceptance.evidence_kinds` when set). Rules with `check:` run deterministically on
pinned `HEAD` before model passes and make zero model calls:

- `forbid_edge` (`from: [...]`, `to: [...]`) — forbidden dependency edges over the SCIP dependency graph
  ([ARCHITECTURE.md](ARCHITECTURE.md)) across Rust, Go, TypeScript/JavaScript and Python, including uses forwarded
  through shallow wrappers. Selectors match normalized module prefixes (`crate::http`, `pkg/api`, `src/ui`) or
  repository-relative path globs (`crates/sych-core/**`).
- `forbid_symbol` (`languages: [...]`, `symbols: [...]`) — forbidden resolved SCIP references and AST imports (including
  import aliases) inside changed constructs on `HEAD` across `rust`, `go`, `typescript`, `javascript` and `python`.
- `effect` (`rule: {kind, ...}`) — matchers over the effect ledger ([SEMANTIC.md](SEMANTIC.md#effect-ledger)) and `HEAD`
  syntax facts:
  - `require_transaction` (`effects`, `kinds`, at least one non-empty): matched effects on `HEAD` must execute inside a
    resolved transaction scope (`none` → `VIOLATED`; `unknown`, non-`resolved` resolution or `implementation_changed` →
    `UNKNOWN`; `transaction` → `SUPPORTED`).
  - `forbid_detached` (`effects`, `kinds`, at least one non-empty): matched effects on `HEAD` must not execute inside a
    `detached:` lifetime scope (`detached:` → `VIOLATED`; `dynamic_unknown` or `implementation_changed` → `UNKNOWN`).
  - `require_companion` (`trigger_effects`, `required_effects`, both non-empty): every `(path, symbol)` on `HEAD` that
    invokes a trigger effect must also invoke at least one required companion effect in the same symbol (missing
    companion → `VIOLATED`; missing enclosing symbol, `dynamic_unknown` or `implementation_changed` → `UNKNOWN`).
- `syntax` (`rule: blank_line_after_if`) — closed AST syntax rules evaluated over pinned `HEAD` Git blobs (`sych-style`
  over `.rs` files).

```yaml
rules:
  - id: ARCH-CORE-DEPS
    version: 1
    kind: invariant
    title: Core stays independent of adapters
    statement: sych-core must not depend on sych-adapters.
    required: true
    severity_on_violation: high
    applies_to:
      paths: ["crates/sych-core/**"]
    check:
      kind: forbid_edge
      from: ["crates/sych-core/**"]
      to: ["crates/sych-adapters/**"]
```

For `kind: invariant`, deterministic assessment is three-valued: `VIOLATED` cites `sych-rule-check` evidence anchored on
the exact `HEAD` `CodeRef`s; `SUPPORTED` is emitted only when the underlying SCIP index, effect ledger or syntax parse
is complete for the checked scope; partial or unavailable SCIP indexing, `EffectLedger` `unknown` / `dynamic_unknown` /
`implementation_changed` gaps or unparseable syntax without an observed violation yield `UNKNOWN` with the gap code,
never `SUPPORTED`. Waivers, `review.block_on` and finding lineage apply identically to model-assessed rules. For
`kind: preference`, a matched violation emits a deterministic `NIT` or `IMPROVEMENT` finding capped at `LOW` with
`support: PREFERENCE` and `rule_id`, keeps active waivers in `limitations`, and is omitted from model prompts.

### Generic rule pack

The engine ships a generic rule pack. A rule is enabled by its `review.profiles` profile and creates an
obligation only when the change concerns it; a repository rule with the same ID replaces the generic one.

| ID | Profile | Activation | Current assessment |
|---|---|---|---|
| EFFECT-01 | side_effects | a path from effect registry `implementation_refs` is changed, or an effect ledger entry is not `preserved` | model, based on the ledger ([SEMANTIC.md](SEMANTIC.md#effect-ledger)) |
| EFFECT-02 | side_effects | syntax shapes of errors, cancellation and lifetime in changed lines (including `swallowed_exception`), or a ledger entry with changed lifetime/failure | model |
| MIG-COMPAT, MIG-RESTART, MIG-CONTRACT, MIG-RECOVERY | migration_compatibility | `**/migrations/**`, `**/migrate/**`, `*.sql` | model, against the deployment model's transition matrix ([DEPLOYMENT.md](DEPLOYMENT.md#migration-rules)); `UNKNOWN` without a required owner input |
| TF-CHANGE | infrastructure | `*.tf`, `*.tfvars` | model, against a Terraform plan imported for the head; `UNKNOWN` (`TERRAFORM_PLAN_MISSING`) without one |
| K8S-ROLLOUT | infrastructure | `k8s/`, `helm/`, `charts/` | model, against rendered manifests imported for the head; `UNKNOWN` (`K8S_MANIFESTS_MISSING`) without them |
| TEST-INTEGRITY | correctness | tests or CI gates changed, or a new skip/`#[ignore]` or suppressed lint in changed lines | model |
| ERROR-CONTRACT | correctness | modified production Rust/TS/JS/Python code introduces `error_fallback`, `swallowed_exception`, or `discarded_result` and `error_contracts.enabled` is true | dedicated `error_contract@1` pass over enclosing `DIFF_BASE`/`HEAD` functions, docs, and callers with separate lint, CI and contract channels ([ANALYSIS.md](ANALYSIS.md#passes)) |

All generic rules are required: a missing input does not make a rule optional but leaves `UNKNOWN` with
the name of the missing evidence. Checking tests does not substitute for an accepted requirement: an assessment that relies only
on a test from the same change is `TEST_ORACLE_ONLY`.

### Security checks

The `security` profile (on by default) scans the lines a change adds, without a model; each hit is a finding with
its rule (`HIGH`, `MEDIUM` for supply-chain signals), one per rule and file, anchored on up to five of its lines. Generated files and `review.fixture_paths`
are skipped.

| ID | Finds |
|---|---|
| SEC-SECRET | a private key block or a token in a well-known format (GitHub, GitLab, Slack, AWS, Google, OpenAI); also an added or changed file that `is_secret_path` denies, which is never read. The value is never quoted. A value assigned to a key such as `password` is redacted but not reported, since `password = os.environ[...]` looks the same |
| SEC-SUPPLY-CHAIN | a manifest line that takes code from outside the package registry or runs it on install: an npm `preinstall`/`install`/`postinstall` script (a version range under those keys is a dependency named `install`, not a script) or a `git+`/`github:`/`file:`/URL dependency in `package.json`; a `git` dependency in `Cargo.toml` or `pyproject.toml` (a Cargo `path` dependency is not reported: every workspace has them); a `git+` or direct-URL requirement or `--index-url`/`--extra-index-url`/`--trusted-host`/`--find-links` in `requirements*.txt`; a `replace` (`=>`) in `go.mod`. Lockfiles and comments are left out. A signal, not proof: an intended git dependency is common |
| SEC-HIDDEN-TEXT | a bidi override or isolate (Trojan Source, CVE-2021-42574) or an invisible character (`U+200B`, `U+2060`, a `U+FEFF` past the start of the file); joiners are allowed |

### Preferences and nitpicks

`kind: preference` is never required, cannot declare `severity_on_violation` above `low`, and never creates an
obligation or ends in `UNKNOWN`. Prompt preferences matched to a review unit (by `applies_to.paths` on either side or a
semantic caller/reference link, excluding rules with `check:`; see [Deterministic rule checks](#deterministic-rule-checks)) are passed to discovery, combined review and verification under
`# Preferences of this change` as `pref-1`, `pref-2`, …, together with any `rationale` and `contract_refs`; units
with no matched preferences omit the section so their prompt hashes stay unchanged. Confirmed preference findings keep
`NIT` or `IMPROVEMENT`, `severity <= LOW`, `support: PREFERENCE`, and `rule_id` set to the preference's id across JSON,
Markdown, SARIF, the GitHub summary and quality analytics; a nitpick without a `rule_id` is still allowed, and zero
nitpicks is a normal result. Active `exceptions[]` and server waivers on a preference keep the finding in
`ReviewResult.findings` and record `{rule_id}: waived by {owner} ({reason}); the finding is kept` in `limitations`
(expired or non-covering exceptions are noted in `limitations` as well), without changing `Coverage` or
`Recommendation`.

### Exceptions

A rule's `exceptions[]`: `paths`, `reason`, `owner`, `author` and `expires_at` or an `until` condition. An exception
whose paths touch the change and which is in force at the time of the run becomes a `waivers[]` entry of an obligation with status
`VIOLATED` or `UNKNOWN`: the status and the rule violation finding are kept, but such an obligation does not raise the
recommendation (neither `ATTENTION_REQUIRED` nor `NEEDS_EVIDENCE`), while coverage still counts it.
An expired exception is not applied and is recorded in limitations.

## Secrets

- `is_secret_path` — default deny for `.env*` (except `*.example|sample|template|dist`), keys
  (`*.pem`, `*.key`, `id_rsa`…), credentials, `.npmrc`/`.netrc`, `*.tfstate*`, `.ssh/.aws/.gnupg/.terraform` directories.
  Such files remain in the diff manifest with the `SECRET_PATH` limitation; their contents must not reach the context/model.
- `redact` replaces private key blocks, known token formats and values of keys like
  `password/secret/token/api_key` with `[REDACTED]`. It is applied to configuration error messages and to the output of
  `config validate`/`doctor`. This is a heuristic, not a guarantee.
- `ServerConfig::egress_allowed` — an allowlist by provider `endpoint` (`https://` or loopback `http://`).
  The URL is parsed: userinfo is forbidden; origin (scheme, host, port) and path segments are compared, not a string prefix.
- A profile's `billing_kind`/`enforcement` must match the provider adapter: `openrouter`/`openai_compatible` —
  `api_usage` + `api_hard`, subscriptions — `subscription_quota` + `subscription_observable`.

## Commands

```sh
sych setup --provider openrouter            # writes the personal config for one model (first-run setup)
sych config init --personal                 # writes ./sych.yaml, leaves an existing file untouched (exit 2)
sych config validate --config sych.yaml --repo .
sych config learn --config sych.yaml --repo . [--source findings|human-reviews] [--repository OWNER/NAME] [--since 90d] [--min-occurrences 3] [--write]
sych config bootstrap --repo . [--config sych.yaml] [--models PROFILE] [--estimate] [--yes] [--write [--force]]
sych doctor --config sych.yaml --repo .
sych review --repo . --base main --head HEAD --config sych.yaml --models fake
```

- `config validate` checks the schema, paths, role → profile → provider references, fallback chains and limits, reads
  `.sych/` from the **working tree** (for authoring) and prints the effective config as JSON. Errors go to stderr, exit 2.

- `config learn` turns recurring settled findings without a rule into proposed `.sych/` entries. It reads, from the
  store of `--config` (the server's, where lineage and feedback live), the repository's findings with no `rule_id`
  that settled in the `--since` window: `RESOLVED`, or `DISMISSED` with a `FALSE_POSITIVE`/`WONT_FIX` rationale.
  Without a model it groups them by category, directory glob (`dir/**`) and the informative words of the title, and
  keeps a cluster of at least `--min-occurrences` findings on at least two changes (the largest 8). No cluster — no
  model call, and it says why; `--models fake` prints the clusters and stops. Otherwise one structured call
  (`config-learn@1`, the reviewer role's chain, `Purpose::ConfigLearn` in a run of its own with access scope
  `config-learn`) gets the clusters' titles and rationales as redacted DATA and proposes `preference`/`invariant`
  rules or effects, each citing at least two finding ids of its cluster. Each proposal is appended to the working
  tree's `rules.yaml`/`effects.yaml` (after the existing entries, never `required`, owner of the first rule or
  `maintainers`) and the whole `.sych/` is parsed again by the validators of `config validate`; one that fails, or a
  file whose `rules:`/`effects:` list cannot take an appended item, is reported and left out. Stdout is a unified
  diff with a `# derived from findings …` comment over each entry; `--write` appends it. `--repository OWNER/NAME`
  picks the repository when the store holds several. Proposals are derived from authors' rationales: review them like
  any policy change.

- `config learn --source human-reviews --repository OWNER/REPO [--since 90d] [--min-occurrences 3] [--models fake|roles|PROFILE] [--write]`
  extends the same workflow to recurring human review comments on closed GitHub pull requests (the default
  `--source findings` behavior is unchanged). It uses strictly read-only GitHub REST `GET` requests bounded by
  pagination, time window (`--since`), pull-request count (100 PRs / 5 pages), and comment volume (1 000 comments / 5
  pages per PR).
  - **Required GitHub permissions:** public repositories work anonymously or with `GH_TOKEN`/`GITHUB_TOKEN` (or
    `gh auth login`) for higher rate limits; private repositories require a token with read-only pull request access
    (`pull_requests: read` on a fine-grained PAT or GitHub App, or `repo` read access on a classic PAT). Missing
    permissions (`401`/`403`, exit 4), rate limits (`403`/`429`, exit 3), and pagination/volume caps are reported
    explicitly and never look like an empty history.

  - **Filtering and grouping:** before any model call, Sych excludes duplicate deliveries/comment ids, bots, Sych's own
    comments, PR author replies, comments on secret paths, and non-actionable chatter (`LGTM`, `+1`, `thanks`, etc.),
    then groups remaining guidance deterministically by path scope and topic. Thresholds count **independent PRs**
    (at least `--min-occurrences`, minimum 2), so repeated replies in one thread cannot trigger a proposal. Conflicting
    guidance, duplicates, and overlaps with existing `.sych/rules.yaml` rules are surfaced on stderr for manual review.
    `--models fake` prints the eligible clusters and stops without inference or a local database.

  - **Proposal validation and security:** review comments are sent as hash-fenced, redacted `DATA` blocks under
    `budgets.config_learn` (`config-learn-human@1`). Proposals are always optional (`required: false`), must cite real
    comment ids from at least two distinct PRs in that cluster (any fabricated or foreign id invalidates the candidate),
    reject secret-like values or secret paths, and are re-parsed by `sych config validate` before printing or writing.

  - **Reviewing the preview before adoption:** stdout prints the unified YAML diff with supporting comment permalinks
    and stderr prints each rule's `scope coverage` preview — which historical closed PRs in the window match the
    proposed `applies_to.paths` globs. Scope coverage checks **path filters only**; actual violations require evaluating
    changes against the rule. Inspect the diff, permalinks, conflicts, overlaps, and partial-history warnings first,
    then run with `--write` (which preserves existing `.sych/rules.yaml` entries and refuses symlinks) or copy the
    rule by hand.

    ```diff
    --- a/.sych/rules.yaml
    +++ b/.sych/rules.yaml
    @@ -10,0 +11,13 @@
    +  # derived from human review comments (sych config learn, cluster c1)
    +  # - PR #12: https://github.com/owner/repo/pull/12#discussion_r101
    +  # - PR #15: https://github.com/owner/repo/pull/15#discussion_r201
    +  - id: HTTP-CLIENT-TIMEOUT
    +    version: 1
    +    title: Explicit timeout on HTTP clients
    +    kind: preference
    +    required: false
    +    owner: maintainers
    +    applies_to:
    +      paths:
    +      - src/http/**
    +    statement: Configure an explicit timeout on every HTTP client request.
    +    rationale: Recurring human review guidance across HTTP client changes.
    ```

- `budgets.config_learn` bounds that call (attempts, tokens, money, inside the tenant pools); while unset it is two
  attempts of at most 4 000 output tokens each and 100 000 micro-USD, left out of the config hash.

- `config bootstrap` writes a first `.sych/` policy from what the repository already holds at `HEAD`: it reads Git
  blobs of the `HEAD` commit, never the working tree, and follows no symlink or submodule. It prints each generated
  file under a `==> path <==` line; `--write` also writes them to the working tree, and an existing `config.yaml`,
  `rules.yaml`, `effects.yaml` or `deploy.yaml` is replaced only with `--force` (refused before any model call;
  a symlinked target is never written). Every generated part carries a `# source:` comment, and the whole result is
  parsed by the validators of `config validate`, on top of the working tree's other `.sych/` files, before it is
  printed.
  - The static pass runs with `--models fake` too and calls no model. `review.profiles` are the default ones, except
    that `migration_compatibility` and `infrastructure` are on only when a path of `HEAD` activates one of their
    generic rules (`**/migrations/**`, `**/migrate/**`, `*.sql`; `*.tf`, `*.tfvars`, `k8s/`, `helm/`, `charts/`),
    which the comment names. `review.fixture_paths` gets `**/<dir>/**` for each `fixtures`, `__fixtures__`,
    `testdata`, `golden` or `goldens` directory; `schema_lint.enabled` is on when a `.sql` file lies under a
    `migrations/` or `migrate/` directory; `architecture.enabled` is written as `true`. When the migration rules
    activate, a `deploy.yaml` holds only `schema_version` and commented placeholders: its claims are the environment
    owner's ([DEPLOYMENT.md](DEPLOYMENT.md)). It also lists the linter rules the repository already turns on:
    Cargo `[lints]` and `[workspace.lints]` (not `allow`), `clippy.toml` (`disallowed-*` paths and settings), ESLint
    `rules` in `.eslintrc*`, `package.json` and flat `eslint.config.*` (literal `"error"`/`"warn"` pairs only: rules
    built in code are missed), `.oxlintrc.json`, and golangci-lint `linters.enable`/`default`.
  - With a model, one structured call (`config-bootstrap@1`, the reviewer role's chain, `Purpose::ConfigBootstrap`
    in a run of its own with access scope `config-bootstrap`) reads, as redacted DATA with numbered lines, `AGENTS.md`,
    `CLAUDE.md`, `.github/copilot-instructions.md`, `.cursor/rules/**`, `CONTRIBUTING.md`, nested
    `AGENTS.md`/`CLAUDE.md` and `docs/adr/**` in that order: at most 16 KiB of each (cut at a line break) and 48 KiB
    in all; the rest is listed as left out. Beside them it gets the linter inventory and the built-in checks
    (`SEC-*`, `ARCH-*`, `DB-*` and the generic rules). Each item cites `path`, `start_line` and `end_line` of lines
    that were sent and is one of: a built-in check id, which turns on its switch (`review.profiles`, `architecture`
    or `schema_lint`) with a comment instead of a rule; an inventoried linter rule, which is left out as a
    duplicate; a rule; or an effect. A rule whose title or statement names an inventoried linter rule (a name with
    `_` or `-`) is left out too, as is one with a built-in id, an `invariant` without `criteria` and
    `severity_on_violation`, or an effect in a language other than rust, go, typescript, javascript and python. At
    most 15 rules and effects are written, never `required`, owned by `maintainers`, scoped to `**` when the answer
    gives no paths; an invariant's criteria become `acceptance.criteria` with `source` evidence. What is left out is
    reported on stderr with the reason. No documents, or `--models fake`, makes no call.
  - `--models` defaults to `default_models` of the config, else `fake`, as for `review`. `--estimate` prints the
    upper bound of the call and stops; on a terminal a call whose bound is over `confirm_above_micro_usd` asks first,
    unless `--yes` ([cost preview](MODELS.md#cost-preview)).

- `budgets.config_bootstrap` bounds that call; while unset it is two attempts of at most 8 000 output tokens each,
  160 000 input tokens and 300 000 micro-USD, left out of the config hash.

- `budgets.project` bounds `sych review --project` model runs (separate from `budgets.analysis`, still inside the
  tenant daily/weekly/monthly pools). While unset, it defaults to 1 500 000 micro-USD ($1.50), 48 attempts,
  1 280 000 input tokens, 360 000 output tokens (8 000 per request), 4 parallel calls and a 1 200 s active deadline
  (with 1 attempt and 90 s reserved for advisory synthesis), and is omitted from the config hash so existing snapshots
  keep their hashes.

- `doctor` additionally checks the Git repository, the presence of environment variables (only «set/not set»),
  write access to the artifact store and parsing of the price catalog (format — [MODELS.md](MODELS.md)). It does not deploy, does not publish a comment, and
  calls a model only with `--probe-model PROFILE` (see [MODELS.md](MODELS.md)). With the personal config it checks
  and probes the store a bare `sych review` uses. Exit 0 on `ok/warn`, 4 on `FAIL`, 2 on an invalid configuration.

- `doctor --scm-smoke CONNECTION --pr N` is the one explicit write: through the connection's first repository it
  creates a comment marked `<!-- sych:smoke:<uuid> -->`, reads it back by id, updates it, reads it again, finds it by
  marker as the App's own and deletes it, then prints a JSON report (installation id, permissions, capabilities,
  comment id, body hashes; no tokens). Local checks are skipped, so it runs in the server image. Exit 0 when the
  comment was found and is gone.
