# Changelog

All notable changes to Sych are recorded here. The project follows
[Semantic Versioning](https://semver.org/); before 1.0 a minor release may
change CLI flags, JSON schemas, or the database schema.

## 0.5.0 — 2026-12-28

The fourth public release: configurable reviewer panels with evidence-over-voting
aggregation, bounded deployment/observability context, strict CI evidence reuse,
business-invariant verification, explicit task requirements and head-blind
executable expectations, revision continuity and cross-PR tracked findings,
base-vs-head runtime observations with multi-round stability classification,
typed HTTP/SQL/functional/browser checks, kept regression checks, reproducible
runtime environments with isolated worker pools, full Web UI & offline HTML
report coverage, stage-isolated quality evaluation in CI, and updated pinned
tools and dependencies.

### Added

- **Related `HEAD` source from the project index (#341).** Attaches bounded
  caller and dependency excerpts from unchanged production files near changed
  hunks while keeping required diff spans first and preserving gap semantics.
- **Reviewer panel and evidence-over-voting aggregation (#342, ADR 0002).**
  Runs discovery across a configured panel of independent model members under
  bounded budgets and merges candidates by overlap and evidence strength rather
  than majority voting.
- **Deployment and observability context (#343, ADR 0003).** Attaches bounded,
  redacted deployment topology, SLO/alerting definitions, and observability
  links (`run-facts` and `report-view` schemas) and surfaces them in the Web UI
  and offline HTML report.
- **Normalized CI checks and strict evidence reuse (#359, ADR 0004).**
  Normalizes CI suites/artifacts strictly bound to the reviewed SHA so stale or
  foreign-commit outputs cannot satisfy obligations.
- **Business-invariant pass and focused verification (#360, ADR 0005).** Adds a
  bounded domain-invariant discovery and focused verification pass with explicit
  provenance and severity calibration.
- **Stage-isolated quality evaluation in CI (#373).** Measures review quality
  per stage (`verification`, `deduplication`, `expectations`,
  `revision-continuity`) on scripted offline fixtures gated in CI
  (`eval-quality.yml`) plus optional spend-capped scheduled live runs.
- **Base-vs-head runtime observations and stability classifier (#374, #375).**
  Compares structured runtime observations across `DIFF_BASE` and `HEAD` with
  cooperative cancellation and multi-round classification (`ConfirmedRegression`,
  `StableEqual`, `Flaky`, `Inconclusive`).
- **Kept regression checks (`kept_checks`) and Web UI (#376, #387).** Persists
  and replays confirmed regression scenarios per repository with
  `/v1/repositories/{id}/kept-checks`, `/v1/kept-checks/{check_id}/retire`, and
  a Kept Checks dashboard page.
- **Typed HTTP, read-only SQL, and functional checks (#377).** Adds sandboxed
  execution backends for typed HTTP assertions, read-only SQL queries, and
  functional scenarios.
- **Explicit task requirements and head-blind expectations (#378, #379).**
  Checks changes against explicit task requirements and derives head-blind
  executable expectations before seeing the implementation diff.
- **Revision continuity and traced advice regressions (#381).** Explains when a
  new revision revises prior advice or reintroduces a traced defect, surfacing
  continuity banners in the Web UI and offline HTML report.
- **Rule drafts from GitHub review comments (#382) and cross-PR tracked
  findings (#383).** `sych config learn` clusters recurring human GitHub review
  comments into validated `.sych/` rules; the server tracks unresolved defects
  across merged PRs and verifies later fixes.
- **Isolated Playwright browser checks and Run Detail artifacts (#384, #390).**
  Runs isolated `DIFF_BASE`/`HEAD` browser checks with credential redaction,
  retention-aware artifact storage (`GET /v1/runs/{id}/browser-artifacts/{id}`
  with sandbox CSP headers and `GET /v1/runs/{id}/runtime`), and Run Detail UI.
- **Reproducible runtime environments, isolated worker pools, and Admin UI
  (#385, #388).** Adds environment templates, worker registration/heartbeat,
  lease-based isolated dispatch, drain/revoke controls, Admin UI panels for
  Workers/Environments/Assignments, and `docs/RUNTIME_WORKERS.md`.
- **Expanded Web UI and offline HTML report sections (#390, #392).** Renders
  requirements/expectations, revision continuity, business-invariant provenance,
  kept-check replays, runtime observations, browser artifacts, and deployment
  context in the dashboard and single-file `report.html`.
- **OpenCode Go reasoning effort (#380).** Forwards profile `reasoning_effort`
  (including `max`, restricted to OpenCode Go) while leaving unset profiles
  unchanged.

### Changed

- **Pinned tools refreshed (#320, #389).** Bumped 9 pinned tools (`agnix 0.68.0`,
  `arbitre 3.2.0`, `hadolint 2.18.0`, `mago 1.73.0`, `oxlint 1.100.0`,
  `squawk 2.77.0`, `vacuum 0.44.0`, `pnpm 12.31.0`, `rust-analyzer 2026-12-28`).
- **Dependencies and TypeScript 7.1.2 (#358, #386).** Upgraded `web/` to
  TypeScript 7.1.2 and updated Cargo/web/site packages, clearing all lockfile
  security advisories (#293).
- **Offline HTML template cap (#392).** Raised raw template budget from 320 KiB
  to 350 KiB (brotli stays under 95 kB) for the new review sections.
- **Docs and Starlight site sync (#391).** Synced `docs/ru/` and `site/` with
  `RUNTIME_WORKERS.md`, ADRs `0002`–`0005`, and all post-`0.4.0` docs (41 pages).

### Fixed

- **Architecture indexing (#340) and Homebrew tap (#339).** Handled missing
  `tsconfig` `extends`, empty manifest dirs, and `scip-typescript` stdout
  errors; switched `homebrew.yml` to `HOMEBREW_TAP_KEY` SSH deploy key.

## 0.4.0 — 2026-12-19

The third public release: model-backed whole-project reviews (`--project`,
`--continue`, `--compare`), `sych setup`, `sych config bootstrap` and `learn`,
GitLab targets, cost preview (`--estimate`) and cheap local re-review, review
depth routing, base-revision error-contract checks, cross-PR dismissal memory,
calibrated rule suggestions, and updated pinned linters and language servers.

### Added

- **Whole-project review (`sych review --project`, `--continue`, `--compare`,
  `budgets.project`).** Reviews whole `HEAD` with architecture checks, batched
  pinned linters, secret scanning, and model-backed analysis under
  `budgets.project` (risk + breadth selection up to 8 files per run,
  `project_discovery@1` + `verify@10`, and bounded `project_synthesis@1`).
  `--continue [RUN]` extends prior runs to unselected files; `--compare RUN`
  tracks `NEW`, `REMAINING`, `FIXED`, and `NOT_COMPARABLE` findings across
  `review.json`, `report-view`, Markdown, and HTML reports.

- **`sych config bootstrap`.** Generates `.sych/` policy from `HEAD` Git blobs
  (static pass for profiles, `fixture_paths`, `schema_lint`, `deploy.yaml`, and
  linter inventory; model pass under `budgets.config_bootstrap` reading
  `AGENTS.md`/`CLAUDE.md`/ADRs as redacted data and emitting up to 15 validated
  rules/effects with `# source:` comments).

- **Review depth routing (`review_depth`).** Target-tip `.sych/config.yaml`
  routes changes to `fast_static`, `standard`, or `deep_verification` by branch,
  risk, paths, diff size, and budgets, downgrading cleanly with
  `BUDGET_EXHAUSTED` and named skipped checks.

- **Multi-angle defect hunting and gap-sweep prompts.** `discovery@13`,
  `review@13`, `risk_audit@11`, `discovery_expansion@5`, and `verify@10` add
  five structured correctness checks, gap-sweep expansion rounds, rare-trigger
  severity calibration, and duplicate deduplication.

- **Base-revision error-handling contract review (`ERROR-CONTRACT`).** Detects
  error fallbacks and swallowed errors in Rust, TS/JS, and Python; collects
  bounded `ErrorContractFacts` from Git objects alone; and runs
  `error_contract@1` under `ReviewProfile::Correctness`.

- **Dismissal memory across PRs and `sych config learn`.** Server reviews pass
  recent merged `FALSE_POSITIVE` dismissals (30 days) as low-trust prompt data
  verified against `HEAD`; `sych config learn` clusters recurring ruleless
  findings into validated `.sych/` rules under `budgets.config_learn`.

- **Project ast-grep rules and Python model-loading shapes.** Runs pinned
  `ast-grep` rules from target-tip `sgconfig.yml` on changed files (recording
  edited rule files as a limitation). Python syntax facts add
  `unsafe_model_load` (B614), `unpinned_model_download` (B615), and
  `no_op_rethrow`.

- **More pinned linters.** Added hadolint, shellcheck, offline kubeconform
  (Kubernetes 1.35 schemas), agnix, and arbitre (replacing actionlint; zizmor
  wins overlaps).

- **Plugin, install, and schema exclusion expiry.** Claude Code plugin adds
  `/sych:review` and `/sych:fix`; releases update `bondiano/homebrew-tap` and
  support `cargo binstall`; `.sych/schema-lint.yaml` exclusions support
  `expires_at` (`DB-EXPIRED-EXCLUSION`).

- **First-run setup (`sych setup`) and GitLab targets.** `sych setup` writes a
  personal single-model config and runs a one-call probe (loopback
  `openai_compatible` endpoints may omit `api_key_env`). `sych review` accepts
  GitLab MR, branch, and comparison URLs (`GITLAB_TOKEN`, `glab`, or anonymous).

- **Cheap re-review, cost preview (`--estimate`), and calibrated rule
  suggestions.** Local re-reviews reuse unchanged task answers from the latest
  branch run (`--fresh` / `--parent RUN`); `--estimate` prints cost ceilings
  and confirms above `confirm_above_micro_usd`; rule suggestions track
  `findings.rule_version` with `PROMOTE`, `DEMOTE`, and `RETIRE`.

- **Pinned tool freshness refresh.** Refreshed all 28 pinned tools and added a
  weekly freshness check workflow.

### Fixed

- **Concurrent tool installs (`ETXTBSY`), target-keyed architecture cache,
  model probe store, and split PR summaries.** Detached Unix executables before
  cache rename; keyed SCIP cache by target; aligned `sych doctor` /
  `--probe-model` store paths and `0600` `.host` permissions; split oversized
  PR summaries into `part i/N` comments.

## 0.3.0 — 2026-12-02

The second public release: zero-flag local and remote GitHub CLI reviews, an
offline single-file HTML report, a six-check SCIP architecture reviewer, a
built-in database and ORM schema linter, deterministic `check:` rule matchers,
and `/sych dismiss` lineage on the GitHub App server.

### Breaking

- **`handoff@2` fix brief.** `sych handoff` now emits `schema_version: 2`
  (`handoff@2`) with pinned base and head source excerpts, concrete unified
  replacement hunks, and a top-level `fixes_patch` ready for `git apply`.
  Consumers parsing `handoff@1` JSON must update to `schemas/handoff.schema.json`.
- **Stricter `sych review --change` flag validation.** `--change` now refuses
  local comparison, input-override, and source-backed output flags (`--repo`,
  `--head`, `--diff-base`, `--intent-file`, `--policy-ref`, `--ci-facts`,
  `--ci-manifest`, `--fake-responses`, `--schema-lint`, `--db-dsn`,
  `--db-model-manifest`, `--format html`, `--fixes-patch`, `--out-dir`,
  `--open`) with exit code 2 instead of ignoring them, and validates `--models`
  routing upfront before contacting storage or GitHub.

### Review & CLI

- **Zero-flag local, uncommitted, and remote GitHub reviews.** `sych review`
  runs with sensible defaults in a local checkout, reviews uncommitted changes
  with `--staged` or `--worktree`, and accepts GitHub pull requests, branches,
  and comparisons (`OWNER/REPO#N`, `/pull/N`, `/tree/BRANCH`, `/compare/A...B`
  on `github.com` and GitHub Enterprise) directly from the CLI without a GitHub
  App, reusing local clone objects via Git alternates.
- **Offline single-file HTML report (`--format html`), `--out-dir`, and `--open`.**
  Renders a self-contained, CSP-locked HTML report in the A+C layout separating
  the verdict from review coverage, with priority jump links, file/severity/category
  filters, pinned code and diffs, architecture diagrams, dark and light themes,
  and English/Russian localization. `--out-dir DIR` writes the complete bundle
  (`report.html`, `fix-brief.md`, `review.json`, `review.sarif`), and `--open`
  opens the HTML report in a browser.
- **SARIF 2.1.0 and `--fixes-patch`.** `--format sarif` exports findings for
  GitHub Code Scanning and IDE SARIF viewers; `--fixes-patch PATH` writes
  non-conflicting suggested replacements as a single unified patch.
- **Deterministic `check:` matchers, `RuleKind::Preference`, and per-rule spend.**
  Repository rules in `.sych/rules.yaml` can declare deterministic `check:`
  predicates evaluated without a model, `kind: preference` rules matched through
  semantic links and waived without creating blocking obligations, and per-rule
  model spend tracking.
- **Author intent from `--intent-file` and pull request descriptions.** Discovery,
  review, and context expansion receive the author's description (capped, stripped
  of bidi/control characters, and secret-redacted before truncation as a low-trust
  `DATA` block), while verifiers and risk audits never see it.
- **Precision, move tracking, and security scanning.** Code moved across files
  is tracked as a move fact rather than a deletion; search context names both
  `BASE` and `HEAD` sides; discovery earns extra expansion rounds when requested
  spans add coverage; coverage turns `PARTIAL` whenever a changed line reached
  no model call; and the `security` profile scans added lines for committed
  secrets, hidden Unicode bidi text, and non-registry manifest dependencies.

### Architecture & Schema Linting

- **Six-check SCIP architecture review.** Pinned SCIP indexers build a
  symbol-level dependency graph for Rust, Go, TypeScript/JavaScript, and Python
  without running repository code, bounded in wall-clock time and memory, and
  check `HEAD` against `DIFF_BASE` for layering violations, dependency cycles,
  god modules, hub coupling, leaked internal types, and dead cross-module exports.
- **Built-in database and ORM schema linter (`sych schema`).** Checks PostgreSQL,
  MySQL, and SQLite SQL migrations, live read-only schemas, CI schema snapshots,
  and application ORM models for unindexed foreign keys, lock hazards, destructive
  DDL, and schema drift, both standalone (`sych schema check`) and inside reviews.
  Default `.sych/schema-lint.yaml` policy files are validated alongside
  `.sych/config.yaml`.
- **Pinned contract and migration tools under `bwrap`.** Adds pinned `easement`,
  `squawk`, `vacuum`, and `BASE`/`HEAD` `oasdiff` OpenAPI breaking-change checks;
  language servers and linters run isolated from the network where `bwrap` is
  available and share bounded query time budgets.

### Server & GitHub App

- **`/sych dismiss N <reason>` and cross-revision lineage.** Reviewers can
  dismiss false positives directly from a pull request comment; dismissed
  findings stay suppressed across force-pushes, prior open findings and
  dismissal rationales inform successor revisions, and inline comments whose
  finding disappears on a new head are marked resolved.
- **`review.block_on` and fail-closed checks.** Repository policy can name rule
  IDs whose open findings fail the GitHub check run, and any failed run under a
  `block_on` policy fails its check closed.
- **Least-privilege tokens, fork safety, and neutral prose.** GitHub installation
  tokens request only the permissions each step needs (fetch tokens cannot
  write); fork heads never execute untrusted code and record skipped checks as
  explicit gaps; model prose is neutralized so it never renders HTML, images,
  links, or `@mentions`; and publications run on an independent worker task
  without waiting behind in-flight analyses.

### Models, Docs & Tooling

- **`openai_compatible` adapter and clear quota reporting.** Connects Sych to
  any OpenAI-compatible inference endpoint alongside OpenRouter and ChatGPT
  subscriptions, retries transient provider rejections on assessments and
  verifications, and surfaces `MODEL_QUOTA_EXHAUSTED` explicitly in summaries.
- **Claude Code plugin and `AACR-Bench` evaluation.** Ships the `sych` Claude
  Code plugin (`/sych:review` command and `review-before-push` skill) and adds
  `AACR-Bench` holdout evaluation with semantic model judging.
- **Bilingual documentation site, `install.sh`, and Homebrew tap.** Rebuilds
  `https://bondiano.github.io/sych/` in English and Russian with full-text
  Pagefind search, `llms.txt` / `llms-full.txt`, a standalone `install.sh`
  installer, and `brew install bondiano/tap/sych`.
- **Toolchain, hooks, and dependencies.** Moves to Rust `1.100.0`, `jiff` `1.0`,
  `hk` Git hooks with machine-wide lock slots, scheduled OSV-Scanner security
  audits, and updated Rust and web dependencies.

## 0.2.0 — 2026-11-08

The first public release of Sych: deterministic review planning, evidence
packets, model cost ledger, local CLI (`review`, `show`, `explain`, `tour`,
`ask`, `handoff`), GitHub App server (`serve`) with SQLite and PostgreSQL
storage, `/ui` dashboard with analytics and waivers, Slack `/sych` command,
weekly digests, and maintainer playground.
