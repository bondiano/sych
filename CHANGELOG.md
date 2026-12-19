# Changelog

All notable changes to Sych are recorded here. The project follows
[Semantic Versioning](https://semver.org/); before 1.0 a minor release may
change CLI flags, JSON schemas, or the database schema.

## 0.4.0 — 2026-12-19

The third public release: model-backed whole-project reviews (`--project`,
`--continue`, `--compare`), `sych setup`, `sych config bootstrap` and `learn`,
GitLab targets, cost preview (`--estimate`) and cheap local re-review, review
depth routing, base-revision error-contract checks, cross-PR dismissal memory,
calibrated rule suggestions, and updated pinned linters and language servers.

### Added

- **Whole-project review (`sych review --project`, `--continue`, `--compare`,
  `budgets.project`).** Reviews the whole `HEAD` instead of a diff: runs
  architecture checks on every project (projects past
  `tooling.indexers.max_projects` are named gaps, in change reviews too),
  pinned linters in batches of up to 200 files, secret scanning, and — when a
  model route is configured (`--models fake` keeps the free static-only run) —
  model-backed review under `budgets.project` (`$1.50`, 48 attempts, `1_280_000`
  in / `360_000` out tokens, 4 parallel calls, `1_200 s` deadline, integrated
  with `--estimate` and confirmation). Deterministic risk + breadth selection
  picks up to 8 files per run (90-day Git churn/fixes, free findings, SCIP
  fan-in/tests, size; covering top-level crates/packages first, excluding
  vendored/generated/secret/`review.fixture_paths` files and listing the rest as
  `PROJECT_UNSELECTED`), feeds full `HEAD` files (`SeedMode::WholeFile`,
  32 000-byte per-unit budget) into `project_discovery@1` + `verify@10`, and
  groups verified findings and static counts via bounded `project_synthesis@1`
  without affecting `recommendation` or `coverage`. `--continue [RUN]` extends a
  prior run to unselected files while carrying forward completed unchanged files
  and retrying stopped units. Each run compares against the previous project
  review with the same `--path` filters (or `--compare RUN`) by fingerprint into
  `NEW`, `REMAINING`, `FIXED`, and `NOT_COMPARABLE` (never marking excluded or
  unreviewed files `FIXED`) across `review.json`, `report-view`, terminal,
  Markdown, and offline HTML reports.

- **`sych config bootstrap`.** Generates an initial `.sych/` policy from `HEAD`
  Git blobs (never the working tree). The static pass runs without a model
  (review profiles for migrations/Terraform/Kubernetes, `fixture_paths`,
  `schema_lint`, `deploy.yaml` stub, and an inventory of rules already enforced
  by Cargo, clippy, ESLint, oxlint, and golangci-lint); with a model, one
  `budgets.config_bootstrap` call reads `AGENTS.md`, `CLAUDE.md`, Copilot/Cursor
  rules, `CONTRIBUTING.md`, and ADRs as redacted data, turns covered built-in
  `SEC-*`/`ARCH-*`/`DB-*`/generic checks on, drops linter-covered rules, and
  emits at most 15 validated rules/effects with `# source:` comments (`--write`,
  `--force`, `--estimate`).

- **Review depth routing (`review_depth`).** `.sych/config.yaml` (read strictly
  from the target tip) routes each change to `fast_static`, `standard`, or
  `deep_verification` by target/head branch, risk classes, paths, diff size, and
  explicit cost/attempt budgets bounded by server limits; downgrades cleanly
  with `BUDGET_EXHAUSTED` and named skipped checks when remaining budget cannot
  cover verification, surfacing the routing decision in `review.json`, Markdown,
  SARIF, and HTML reports.

- **Multi-angle defect hunting and gap-sweep prompts.** `discovery@13`,
  `review@13`, `risk_audit@11`, `discovery_expansion@5`, and `verify@10` add
  five structured correctness checks (line-by-line diff/enclosing function,
  removed/moved-code invariants, cross-file caller/callee contract tracing via
  typed `context_requests`, language pitfalls, and wrapper/proxy/cache
  delegation), gap-sweep expansion rounds, rare-trigger severity calibration,
  and deduplication of repeated mistakes.

- **Base-revision error-handling contract review (`ERROR-CONTRACT`).** Detects
  error fallbacks and swallowed errors in modified Rust, TypeScript/JavaScript,
  and Python code; collects bounded `ErrorContractFacts` from Git objects alone
  (enclosing `DIFF_BASE`/`HEAD` functions, docs, propagation cues, and LSP or
  bounded literal-search callers marked `LSP_UNAVAILABLE`); keeps lint, CI, and
  contract evidence strictly separate; and runs `error_contract@1` under
  `ReviewProfile::Correctness` (configurable from target-tip `error_contracts.*`,
  zero extra calls on unrelated PRs), naming the specific error-path test needed
  when evidence is missing.

- **Dismissal memory across PRs and `sych config learn`.** Server reviews see
  recent `FALSE_POSITIVE` dismissals with rationale from merged changes over the
  last 30 days on the unit's files as low-trust prompt data checked against
  `HEAD` (never auto-dismissing or unblocking; `WONT_FIX` stays per-change).
  `sych config learn` clusters settled ruleless findings across at least
  `--min-occurrences` and two changes and proposes validated `.sych/` rules or
  effects under `budgets.config_learn` (`--write` appends them).

- **Project ast-grep rules and Python model-loading shapes.** When the target
  branch has an `sgconfig.yml`, the pinned ast-grep runs its rules on the
  changed files; the rules are read from the target branch only, so a change
  that edits them is checked by the old ones, with a limitation naming the
  edited files. Python syntax facts gain `unsafe_model_load` (`torch.load`
  without `weights_only=True`, Bandit B614), `unpinned_model_download` (a
  Hugging Face download without a commit `revision`, B615) and `no_op_rethrow`
  (a last `except` that only re-raises); on changed lines they refute.

- **More pinned linters.** hadolint for Dockerfiles, shellcheck for shell
  scripts, kubeconform for Kubernetes manifests (offline, against pinned
  schemas of Kubernetes 1.35; a kind without a schema is a named gap), agnix
  for agent instructions, skills and plugin files, and arbitre (formerly
  jactionlint) in place of actionlint for workflows, composite actions and
  `dependabot.yml`. Where arbitre and zizmor report the same rule on the same
  line, zizmor's finding is kept. agnix has no Intel macOS build and reports
  `UNSUPPORTED` there.

- **Plugin and install on the local defaults.** The Claude Code plugin's
  `/sych:review` runs a bare `sych review` (with `--worktree` on request),
  estimates before any paid call and writes the report bundle; the new
  `/sych:fix` follows the run's `fix-brief.md` with consent at each step.
  `--out-dir` now ignores a directory it creates, as `.sych-output/` does.
  Publishing a release updates the Homebrew formula in `bondiano/homebrew-tap`,
  and `cargo binstall --git https://github.com/bondiano/sych sych-app` takes
  the release archive.

- **Review dates on schema exclusions.** An exclusion in
  `.sych/schema-lint.yaml` may carry `expires_at`. Once it passes, the
  exclusion stops applying, the finding it hid comes back, `sych schema check`
  exits 1 and names it, and `sych review` raises `DB-EXPIRED-EXCLUSION`.
  Exclusions without a date work as before.

- **First-run setup.** `sych setup` writes the personal config for one model
  (OpenRouter, OpenCode Go, a ChatGPT or GLM Coding Plan subscription, or a
  local OpenAI-compatible server with a zero price card) with one profile on
  every role and as `default_models`, plus the price catalog it needs. It asks
  on a terminal and takes flags for scripts, writes only variable names, keeps
  an existing file unless `--force` (then with a backup), and ends with a
  one-call model check after saying what it costs. An `openai_compatible`
  provider on a loopback `http://` endpoint may now leave out `api_key_env`.

- **GitLab targets.** `sych review` takes a GitLab merge request, branch or
  comparison URL (gitlab.com or self-managed, nested groups included) with
  `GITLAB_TOKEN`, `glab` or anonymous access; the MR description becomes the
  intent, fork heads never run, and reports link excerpts to GitLab blobs and
  name the request `!N` (`GROUP/PROJECT!N` in the HTML report).

- **Cheap re-review.** A local review reuses the model answers of the latest
  completed run of the same branch for every task whose input did not change,
  and shows the reused answers and the money not spent again; `--fresh`
  reuses nothing and `--parent RUN` picks the run. Local changes are now keyed
  by their pinned target and head refs, so each branch is its own change and
  existing local stores start new changes.

- **Cost preview.** `sych review --estimate` plans the review and prints its
  upper bound of calls, tokens and money, then stops before the first model
  call with no run stored. On a terminal, a review whose money ceiling is over
  `confirm_above_micro_usd` (ten cents by default) asks first; `--yes` skips
  the question, and without a terminal it never asks.

- **Calibrated rule suggestions.** A run records the version of the rule
  behind each finding, and suggestions count only the findings of a rule's
  current version, so bumping `version` starts the count afresh. Unjudged
  findings of merged pull requests count too: `RESOLVED` for the rule, left
  `OPEN` half against it. A noisy directory gets an exception without a
  repository-wide `DEMOTE`; `PROMOTE` proposes requiring a proven optional
  invariant and `RETIRE` removing a preference people mostly reject. A
  database migration adds `findings.rule_version`.

- **Pinned tool freshness refresh.** Updated all 28 pinned language servers,
  linters, and SCIP indexers across `servers.json`, `pinned.json`,
  `custom-rules.json`, and `indexers.json` to current stable releases (migrating
  `jactionlint` to `arbitre 3.1.0`), adding a weekly freshness check workflow.

### Fixed

- **Prevent `ETXTBSY` during concurrent pinned tool installs.** `ToolCache::install`
  now detaches unpacked Unix executables through a short-lived child `cp`
  process before renaming into the cache, preventing Linux `Text file busy`
  failures when sibling threads fork concurrently.

- **Architecture index cache keys by target.** Cached SCIP architecture indexes
  are now keyed by the target they were built for so cross-target runs do not
  reuse mismatched indexes.

- **The model probe writes to the review store.** With the personal config,
  `sych doctor` and `--probe-model` use the store a bare `sych review` uses
  instead of a `.sych-data` directory next to the config; the ChatGPT
  sign-in's `.host` file is now owner-only (`0600`) like the token file.

- **A long PR summary is split, not cut.** A summary over GitHub's comment
  limit continues in further comments (`part i/N`, each with its own marker)
  instead of hiding most unknowns behind "N more not shown"; a later shorter
  revision rewrites the parts it no longer needs. A summary that fits stays
  one comment, unchanged.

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
