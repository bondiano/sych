<p align="center">
  <img src="docs/brand/readme-banner-2400x800.png" alt="Sych — deterministic code review" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/bondiano/sych/releases/latest"><img src="https://img.shields.io/github/v/release/bondiano/sych?color=FFC83D" alt="Release" /></a>
  <a href="https://github.com/bondiano/sych/actions/workflows/ci.yml"><img src="https://github.com/bondiano/sych/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://bondiano.github.io/sych/"><img src="https://img.shields.io/badge/docs-bondiano.github.io%2Fsych-F97416" alt="Documentation" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-9CA3AF" alt="Apache-2.0" /></a>
</p>

**Sych** (Russian *сыч*, the little owl) is a code reviewer with a deterministic Rust core and bounded model calls.
The engine decides what must be checked, collects evidence and computes the verdict; models only propose
hypotheses and assessments inside fixed budgets. Every finding cites exact code, and every gap is reported as
`UNKNOWN` instead of silence.

**[Documentation](https://bondiano.github.io/sych/)** · **[Install](https://bondiano.github.io/sych/install/)** ·
**[Changelog](CHANGELOG.md)** · **[Releases](https://github.com/bondiano/sych/releases)**

## Install in one prompt

Paste this into your coding agent (Claude Code, Codex, Cursor…) in the repository you want reviewed. It installs
the CLI and runs a free review without any model calls:

```text
Install Sych (https://github.com/bondiano/sych) and run a free review of this branch.

1. Install the CLI if `sych --version` fails: `brew install bondiano/tap/sych`, or
   `cargo binstall --git https://github.com/bondiano/sych sych-app`.
2. In the repository, run `sych review --models fake`. It finds the base branch itself. Add
   `--worktree` to include uncommitted changes. If HEAD is the default branch, review the last
   commit with `sych review HEAD~1..HEAD --models fake`. The first run downloads pinned language
   servers and linters into ~/.cache/sych/tools.
3. Show the verdict, UNKNOWN/NOT_ASSESSED obligations and coverage gaps. Do not change any source files.
```

More prompts are on the [install page](https://bondiano.github.io/sych/install/): a real model review through
OpenRouter, a rule that makes your agent review before every push, and a self-hosted GitHub App.

In Claude Code, the `sych` plugin adds `/sych:review`, `/sych:fix` and a review-before-push skill (the CLI itself
is installed as above):

```text
/plugin marketplace add bondiano/sych
/plugin install sych@sych
```

To install the verified release binary and run a local review:

```sh
brew install bondiano/tap/sych      # or: cargo binstall --git https://github.com/bondiano/sych sych-app
sych setup                          # optional: one model for real reviews
sych review
```

From source, with Rust 1.94 or newer: `cargo install --git https://github.com/bondiano/sych --branch main --locked sych-app`.
The server image is `ghcr.io/bondiano/sych:0.5.0`.

## How it works

```mermaid
flowchart LR
  S["Pinned snapshot<br/>Git objects only"] --> P["Planner<br/>rules → obligations"]
  P --> F["Facts<br/>semantic · syntax · linters · CI"]
  F --> M["Bounded models<br/>assess · discover · verify"]
  M --> R["Reducer<br/>evidence → status"]
  R --> V["Result<br/>findings · UNKNOWN · coverage"]
```

- **Pinned snapshot.** Reads Git objects only (no work tree, hooks, filters or textconv) and pins `target_tip`,
  `diff_base` and `head`. The policy always comes from the target tip, never from the reviewed head.
- **Obligations, not vibes.** A deterministic planner turns rules into obligations with three-valued applicability.
  The reducer accepts `SUPPORTED` only with complete evidence of an acceptable kind.
- **Facts before models.** Semantic facts come from pinned language servers (rust-analyzer, TypeScript, Go, Python),
  syntax facts from syn, oxc and tree-sitter, plus pinned linters and CI reports (cargo/clippy JSON, JUnit, SARIF,
  LCOV, Cobertura, Terraform plans) bound to the tested commit.
- **Bounded models.** OpenRouter with pinned upstreams and ChatGPT, GLM Coding Plan and OpenCode Go subscriptions.
  Role routing has a bounded fallback. Every call gets a monetary upper bound before it runs and a durable ledger
  entry after it.
- **Deployment-aware rules.** Migration (`MIG-*`), Terraform and Kubernetes rollout rules are checked against a
  deployment model the owner declares and its reachable transition matrix.
- **GitHub App.** Verified webhooks, durable jobs with lease and fencing, and a reconciling outbox. Each revision
  gets a summary plus up to eight inline comments, with findings lineage, feedback and waivers and a `/v1` HTTP API.

Planning and the verdict are deterministic for the same facts and assessments. Model answers are not, so a fresh
review of the same diff can differ.

## Status

**0.5.0 is the current public release** ([changelog](CHANGELOG.md)). It ships zero-flag local, GitHub, and GitLab CLI
reviews (`review`, `review --project`, `setup`, `config bootstrap|learn`, `show`, `explain`, `tour`, `ask`, `handoff`,
`schema`), configurable reviewer panels with evidence-over-voting aggregation, explicit task requirements and head-blind
executable expectations, revision continuity and cross-PR tracked findings, bounded business-invariant and
deployment/observability context passes, base-vs-head runtime observations with multi-round stability classification,
typed HTTP/SQL/functional/browser checks, kept regression checks, reproducible runtime environments and isolated worker
pools, single-file offline HTML reports, SCIP architecture checks, the built-in database/ORM schema linter, and the
GitHub App server (`serve`) with Web UI. Sych reviews its own pull requests through a live GitHub App; see
[self-review](docs/SERVER.md#self-review-bondianosych). Quality is measured by stage on the labelled suite in
`eval/quality`. The numbers and their limits are in
[How the analysis works](https://bondiano.github.io/sych/analysis/#measured-quality). Before 1.0, CLI flags, JSON
documents and the database schema can change between minor versions.

## Documentation

| Guide | Covers |
|---|---|
| [Install](https://bondiano.github.io/sych/install/) | agent prompts, `install.sh`, Homebrew tap, release archives, the server image |
| [Local review](https://bondiano.github.io/sych/local-review/) | `review`, `show`, `explain`, offline HTML report, output formats and exit codes |
| [Configuration](https://bondiano.github.io/sych/config/) | `sych.yaml`, `.sych/*`, rule packs, waivers, secret paths and redaction |
| [Models](https://bondiano.github.io/sych/models/) | providers, routing, budgets and the cost ledger |
| [Deployment model](https://bondiano.github.io/sych/deployment/) | `.sych/deploy.yaml`, transition matrix, `MIG-*` binding |
| [Server](https://bondiano.github.io/sych/server/) | GitHub App, scheduler, CI evidence, `/sych dismiss`, publication, API and operations |
| [Runtime workers](https://bondiano.github.io/sych/runtime-workers/) | reproducible environment templates, isolated worker pools and operator runbook |
| [Storage](https://bondiano.github.io/sych/storage/) | PostgreSQL/SQLite, artifacts, retention |
| [Analysis](https://bondiano.github.io/sych/analysis/) | assessment, discovery, audit, verifier and measured quality |
| [Semantic backends](https://bondiano.github.io/sych/semantic/) | pinned language servers, linters and context facts |
| [Architecture review](https://bondiano.github.io/sych/architecture/) | six SCIP structural checks across Rust, Go, TypeScript and Python |
| [Database schema linter](https://bondiano.github.io/sych/db-schema/) | standalone `sych schema`, opt-in `DB-*` review rules, ORM extractors and `/v1/schema` API |
| [Changelog](https://bondiano.github.io/sych/changelog/) | notable changes and breaking upgrades across releases |

The same pages live in [docs/](docs/README.md). Each crate has its own README with its module map and invariants.

## Development

You need [rustup](https://rustup.rs/), [mise](https://mise.jdx.dev/) (which installs `just`, `hk` and the CLI
linters pinned in `mise.toml`), Node 24 and pnpm. The Rust toolchain (1.100.0, rustfmt, Clippy) is pinned in
`rust-toolchain.toml`, dependencies in `Cargo.lock`, and every Cargo command runs with `--locked`.

```sh
mise install
just setup      # install pre-commit and pre-push git hooks (hk)
just check      # what CI runs: lint + test + web-check
```

| Recipe | Does |
|---|---|
| `just setup` | install `hk` Git hooks (`pre-commit` staged checks and `pre-push` `just check`) |
| `just fmt` | format Rust code |
| `just lint` | rustfmt check, Clippy (warnings are errors), `sych-style`, `cargo machete`, schema/workflow/script/doc gates |
| `just test` | workspace tests; fails on stale `schemas/` |
| `just web-check` | generate API types, lint, Knip, format check, type-check, test, build `web/` and check its size budgets |
| `just schemas` | regenerate JSON Schemas from the Rust DTOs |
| `just style-fix` | apply the house style (blank line after an `if` block) |
| `just run …` | run the CLI |

Heavy local recipes (`lint`, `test`, `test-postgres`, `web-check`, `check`) coordinate through `scripts/with-slot`
(`SYCH_MAX_SLOTS=2` by default across worktrees on one machine; bypassed when `CI=true` or `SYCH_NO_LOCK=1`).

The documentation site is in `site/` (Astro Starlight): `cd site && npm ci && npm run dev`.

- [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/); breaking changes use `!` or a
  `BREAKING CHANGE:` footer.
- `main` is protected: work on a branch, open a PR, wait for green CI and the Sych review of the current head.
  Agents follow [AGENTS.md](AGENTS.md).
- `unsafe` and ignored must-use results are forbidden; Clippy all/pedantic, `unwrap` and absolute-path checks are on.
- External JSON documents carry `schema_version`; an unknown major version is rejected before parsing.

## Layout

```text
crates/sych-app/       CLI and server: args, commands, services; thin bin/sych.rs
crates/sych-core/      domain types, planner, reducer, broker, model routing; no HTTP/SQL/LLM SDK
crates/sych-adapters/  Git snapshot, GitHub, model providers, language servers, syntax/CI facts, sandbox
crates/sych-storage/   PostgreSQL/SQLite runs and pointers, artifact store, ledger, GC
crates/sych-style/     the house style check rustfmt and Clippy lack
migrations/            backend-specific database migrations
schemas/               JSON Schema and OpenAPI generated from the Rust DTOs (do not edit)
fixtures/              frozen documents, Git/config/review fixtures
examples/              working personal and corporate sych.yaml with .sych/
eval/                  smoke and labelled quality suites
docs/                  guides, ADRs, output examples, brand
site/                  the documentation website
```

## License

[Apache-2.0](LICENSE).
