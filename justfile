# Show available recipes
[private]
default:
    @just --list

[private]
_with-slot +recipes:
    @scripts/with-slot "{{just_executable()}}" --justfile "{{justfile()}}" --working-directory "{{justfile_directory()}}" {{recipes}}

# Install Git hooks (`pre-commit` and `pre-push`)
setup:
    hk install

# Format Rust sources
fmt:
    cargo fmt --all

# Static and diff-based checks CI runs
lint: (_with-slot "_lint")

[private]
_lint:
    cargo fmt --all --check
    cargo machete
    cargo deny check licenses bans sources
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    cargo run --locked -q -p sych-style -- crates
    cargo run --locked -q -p sych-app --bin sych -- config validate --repo .
    cargo run --locked -q -p sych-app --bin sych -- schema check --dialect postgres --config schema-lint.yaml --sql 'migrations/postgres/*.sql'
    cargo run --locked -q -p sych-app --bin sych -- schema check --dialect sqlite --config schema-lint.yaml --sql 'migrations/sqlite/*.sql'
    hk validate
    jactionlint .github/workflows/*.yml .github/dependabot.yml
    shellcheck scripts/* site/public/install.sh
    hadolint --failure-threshold warning Dockerfile
    typos
    rumdl check .
    agnix --strict .
    scripts/check-gates
    node --test .github/scripts/freshness.test.mjs

# Insert the blank lines the house style asks for, then format
style-fix:
    cargo run --locked -q -p sych-style -- --fix crates
    cargo fmt --all

# Run unit, integration and documentation tests
test: (_with-slot "_test")

[private]
_test:
    cargo test --workspace --all-features --locked

# Run the same contracts and PostgreSQL-specific imports/races on a disposable local cluster
test-postgres:
    @test -n "${SYCH_TEST_POSTGRES_URL:-}" || { echo 'Set SYCH_TEST_POSTGRES_URL to a disposable local PostgreSQL admin database.' >&2; exit 1; }
    @scripts/with-slot "{{just_executable()}}" --justfile "{{justfile()}}" --working-directory "{{justfile_directory()}}" _test-postgres

[private]
_test-postgres:
    cargo test --locked -p sych-storage -p sych-app --tests -- --test-threads=1
    cargo test --locked -p sych-storage --test postgres -- --ignored --test-threads=1

# Generate API types, lint, check formatting, type-check, test and build the web UI
web-check: (_with-slot "_web-check")

[private]
_web-check:
    cd web && pnpm install --frozen-lockfile && pnpm check

# Format the web UI and fix what its linters can
web-fmt:
    cd web && pnpm format && pnpm lint:fix

# Everything CI runs
check: (_with-slot "lint" "test" "web-check")

# Build the application
build:
    cargo build --workspace --locked

# Run the CLI (for example: just run --version)
run *args="--help":
    cargo run --locked -p sych-app --bin sych -- {{args}}

# Regenerate JSON Schemas from the Rust DTOs
schemas:
    SYCH_BLESS=1 cargo test --locked -p sych-core --test contracts generated_

# Rebuild the embedded offline HTML report template from web/src/report
report-template:
    cd web && pnpm install --frozen-lockfile && pnpm gen:api && pnpm build:report
