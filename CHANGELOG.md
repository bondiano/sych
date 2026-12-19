# Changelog

All notable changes to Sych are recorded here. The project follows
[Semantic Versioning](https://semver.org/); before 1.0 a minor release may
change CLI flags, JSON schemas, or the database schema.

## Unreleased

### Added

- **Project review with models (`sych review --project`, `--continue`,
  `budgets.project`).** `sych review --project` now runs model-backed review by
  default when a model route is configured (`--models fake` keeps the free
  static-only run):
  - Deterministic risk + breadth file selection picks up to 8 files per run
    from 90-day Git churn and fix commits, free static findings (weighted toward
    defects, rule violations and `MEDIUM+` issues), SCIP fan-in and test
    coverage, and file size, covering every top-level crate/package/module
    first while excluding vendored, generated, lockfile, binary, secret and
    `review.fixture_paths` paths and listing the rest as `PROJECT_UNSELECTED`.
  - Whole-file packet seeding (`SeedMode::WholeFile`, 32 000-byte per-unit
    budget, monotonic split ordering) feeds full `HEAD` files with depth-1
    neighbours into existing-code discovery (`project_discovery@1`, defects
    first, improvements and nits allowed) and unchanged `verify@10`.
  - A new `budgets.project` class (`Purpose::Project`, calibrated defaults:
    `$1.50`, 48 attempts, `1_280_000` in / `360_000` out tokens, `8_000`/req,
    4 parallel calls, `1_200 s` deadline with 1 attempt and `90 s` reserved for
    synthesis) integrates with `--estimate` and terminal confirmation.
  - Bounded advisory synthesis (`project_synthesis@1`, role `explainer`) groups
    verified findings and static-fact counts (never source code) into
    prioritized themes citing only valid finding IDs without affecting
    `recommendation` or `coverage`.
  - `--continue [RUN]` extends an earlier project review to unselected files,
    carrying forward completed unchanged files and their verified findings
    without re-paying while retrying units whose discovery stopped on budget or
    provider errors.

- **`sych config bootstrap`.** It writes a first `.sych/` policy from what the
  repository already holds at `HEAD` (Git blobs, not the working tree). The
  static pass runs without a model: review profiles where the migration,
  Terraform and Kubernetes rules have paths to activate on, test data
  directories as `fixture_paths`, the schema linter where SQL migrations are,
  a `deploy.yaml` stub for the migration rules, and an inventory of the linter
  rules Cargo, clippy, ESLint, oxlint and golangci-lint already enforce. With a
  model, one call under the new `budgets.config_bootstrap` reads `AGENTS.md`,
  `CLAUDE.md`, Copilot and Cursor rules, `CONTRIBUTING.md` and ADRs as
  redacted data: statements a built-in `SEC-*`, `ARCH-*`, `DB-*` or generic
  rule covers turn that check on instead of becoming rules, ones a linter
  already enforces are dropped, and at most 15 rules (invariants with criteria
  and a severity, or preferences) and effects remain. Every generated part
  carries a `# source:` comment and the result is checked by the policy
  validators before it is printed; `--write` writes it, and existing files are
  replaced only with `--force`. `--estimate` and the terminal confirmation work
  as for reviews.

- **Project review history (`--compare`).** Each `sych review --project` now
  compares itself against the previous completed project review of the same
  repository and `--path` filters in the store (or an explicit `--compare RUN`)
  by `Finding.fingerprint`. Findings are classified into `NEW`, `REMAINING`,
  `FIXED`, and `NOT_COMPARABLE` (when outside the `--path` filters or coverage
  of either run, so excluded or unreviewed files never become `FIXED`). Counts
  and lists appear in `review.json` (`project_history`), `report-view`, the
  terminal summary, Markdown, and the offline HTML report; the first project
  review states that it has no prior history.

- **Multi-angle defect hunting and gap-sweep review prompts.** Discovery,
  combined review, risk audit and expansion prompts (`discovery@13`,
  `review@13`, `risk_audit@11`, `discovery_expansion@5`) now guide five
  structured correctness checks — line-by-line diff and enclosing-function
  scans, removed/replaced/moved-code invariant audits, cross-file caller and
  callee contract tracing via typed `context_requests`, concrete JS/TS, Python,
  Go, Rust and cross-language pitfalls, and wrapper/proxy/cache delegation and
  forwarding checks — alongside recall discipline for unrefuted concrete
  failure scenarios, rare-trigger severity calibration and deduplication of
  repeated mistakes. Expansion rounds act as a targeted gap sweep over newly
  fetched spans, and `verify@10` keeps rare-trigger severity calibrated while
  requiring concise user-visible explanations and actionable fixes.

- **Base-revision error-handling contract review (`ERROR-CONTRACT`).** Sych now
  detects error-handling fallbacks and swallowed errors across modified Rust
  (`error_fallback` for `.ok()`, fallback combinators on fallible chains/functions,
  and non-propagating `Err` matches/guards), TypeScript/JavaScript (`catch` and
  `.catch()` classified into `swallowed_exception`, `error_fallback`, and
  `no_op_rethrow`), and Python (log-and-swallow, fallback returns/assignments,
  and `contextlib.suppress`). When triggered on modified production code, Sych
  collects bounded `ErrorContractFacts` from Git objects alone (enclosing
  `DIFF_BASE`/`HEAD` functions, doc comments/docstrings, propagation cues, and
  callers from LSP or a bounded literal-search fallback marked `LSP_UNAVAILABLE`),
  keeps lint status, CI status, and contract evidence strictly separate across
  prompts and Markdown reports, and runs a dedicated `error_contract@1` pass
  under `ReviewProfile::Correctness` (configurable from target-tip
  `error_contracts.*`, zero extra calls on unrelated PRs) that names the
  specific error-path test needed whenever evidence is missing.

- **Dismissal memory across pull requests and `sych config learn`.** The
  server's review of a change now also sees the repository's recent false
  positives: findings of other merged changes dismissed as `FALSE_POSITIVE`
  with a rationale in the last 30 days, on the files a unit reviews, as
  low-trust prompt data checked against HEAD. They never dismiss or unblock a
  finding, `WONT_FIX` stays with its change, and other units keep their prompt
  hashes. `sych config learn` groups a repository's settled findings without
  a rule (resolved, or dismissed with a rationale) by category, directory and
  title words; a cluster seen at least `--min-occurrences` times on two changes
  or more gets one model call under the new `budgets.config_learn`, which
  proposes rules or effects citing their findings. Each proposal is checked
  by the `.sych/` validators and printed as a diff with its provenance;
  `--write` appends it. Below the threshold no model is called.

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

- **Project review.** `sych review --project [--path GLOB]…` reviews the whole
  head instead of a change, with the free checks for now: architecture on
  every project of the head (existing debt raised as improvements), every
  pinned linter on every file it selects (each located diagnostic a low
  improvement), and the secret scan on every file. The rules written for
  changes are not applied, the report shows excerpts without diffs, and a
  project past `tooling.indexers.max_projects` is a named gap, in change
  reviews too. Pinned linters now run in batches of at most 200 files.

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

### Fixed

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
