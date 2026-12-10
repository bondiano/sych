# Install

Sych is one binary, `sych`. Locally it reviews the commits between a base branch and `HEAD` — or a GitHub pull
request, branch or comparison (`sych review OWNER/REPO#N` or `sych review https://github.com/...`) without a
GitHub App — and never publishes anything. As a server it is a GitHub App that comments on pull requests. The fastest way to
set it up is to paste one of the prompts below into your coding agent (Claude Code, Codex, Cursor…)
in the repository you want reviewed. Each prompt holds every step it needs. If you would rather run
the commands yourself, see [Manual install](#manual-install).

## Prompts

### 1. Try it free

Free: no model calls, no keys.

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

### 2. Real model review

This one makes paid calls through [OpenRouter](https://openrouter.ai/), capped by the budgets in
`sych.yaml`. On a terminal, `sych setup` asks for each answer itself and also sets up OpenCode Go, a ChatGPT or GLM
Coding Plan subscription, or a local server that keeps the code on your machine
([first-run setup](CONFIG.md#first-run-setup)).

```text
Set up Sych for real model reviews through OpenRouter. The `sych` CLI must be installed; if
`sych setup --help` fails, install it from main:
  cargo install --git https://github.com/bondiano/sych --branch main --locked sych-app

1. Ask me for the OpenRouter key and add it to my shell profile:
     export SYCH_OPENROUTER_API_KEY=...
   Never write it into the repository, a commit or a log.
2. Write my personal config outside the repository:
     sych setup --provider openrouter --key-env SYCH_OPENROUTER_API_KEY
   It writes the config with one profile for every role, names the key variable only, adds the
   price catalog next to it and prints the config path. If a config already exists, ask me
   before adding --force; the old file is kept as a backup.
3. Ask me before the first paid call. Then check the model with one small call:
     sych doctor --config <the config path> --probe-model openrouter
4. In the repository:
     sych review --format markdown
5. Summarize the findings, the UNKNOWN obligations and the coverage. Do not edit code yet.
```

### 3. Review before every push

```text
Add a Sych review step to this repository's agent instructions: AGENTS.md, or CLAUDE.md if the
repository uses that; create AGENTS.md if neither exists. Assume `sych` and its personal
config are set up with `sych setup` as in https://bondiano.github.io/sych/install/. Append
this section:

## Review with Sych before every push

1. Run `sych review --format markdown`. It reviews this branch against the default branch.
2. Go through every finding and every UNKNOWN obligation:
   - a real problem: fix it and run the review again;
   - a false positive: do not bend the code to the reviewer; explain why in the pull request;
   - `coverage: partial` or listed gaps: report them, never as "no problems".
3. Put the verdict and the open gaps into the pull request description.

Do not run a review now. Add the section and show me the diff.
```

### 4. Self-host the GitHub App

```text
Help me self-host the Sych 0.3.0 GitHub App for my repositories, following
https://bondiano.github.io/sych/server/ step by step. Use the image ghcr.io/bondiano/sych:0.3.0.
It runs `sych serve --config /etc/sych/sych.yaml` as uid 10001.

1. Walk me through creating a GitHub App with the permissions and webhook events the server page
   lists. I click through GitHub myself; you tell me what to set.
2. Write the server sych.yaml from
   https://github.com/bondiano/sych/blob/v0.3.0/docs/examples/server/sych.yaml: my app id,
   repositories and bot login, and absolute storage paths on a mounted volume. Add the
   `openrouter` provider, the `cheap_api` profile and `price_catalog_file` from
   https://github.com/bondiano/sych/blob/v0.3.0/examples/personal/sych.yaml, with the price
   catalog next to it. Start the container with
   `serve --config /etc/sych/sych.yaml --models cheap_api`.
3. Secrets come only from environment variables: SYCH_GITHUB_APP_KEY_FILE (the path of the App's
   private key file), SYCH_GITHUB_WEBHOOK_SECRET, SYCH_API_TOKEN_OWNER, SYCH_DATABASE_URL and
   SYCH_OPENROUTER_API_KEY. Never put their values into files that get committed.
4. Run `sych config validate --config …` and `sych db migrate --config …` with the same image
   before the first start. A non-loopback `http.bind` needs `api_clients` and
   `behind_tls_proxy: true`; put the server behind TLS before GitHub can reach the webhook.
5. Install the App on one test repository, open a small pull request and check that the summary
   comment arrives.
```

## Claude Code plugin

```text
/plugin marketplace add bondiano/sych
/plugin install sych@sych
```

The plugin needs the `sych` CLI on `PATH` and installs nothing itself.

- `/sych:review [--worktree] [TARGET]` runs a bare `sych review`, which finds the base itself. `--worktree`
  includes uncommitted changes. It runs `--estimate` first and asks before any paid call. The bundle goes to
  `.sych-output/<run id>/`, and it reports the recommendation, coverage, findings, UNKNOWN obligations and
  unreviewed paths. It never runs `db migrate` or edits `.gitignore`.
- `/sych:fix` follows the run's `fix-brief.md`: it verifies each finding against the code, proposes a plan, waits
  for your consent, fixes, verifies and reviews again.
- The `sych-review` skill applies the same steps before a push.

## Manual install

Install the verified release binary on Linux (`x86_64` and `aarch64`, glibc 2.35+) or macOS on Apple
silicon with Homebrew, `cargo binstall` or the installer script:

```sh
brew install bondiano/tap/sych
```

```sh
cargo binstall --git https://github.com/bondiano/sych sych-app
```

```sh
curl -fsSL https://bondiano.github.io/sych/install.sh | sh
```

The tap's formula is updated from each published release's checksums; `cargo binstall` reads the archive name from
`sych-app`'s `[package.metadata.binstall]` and takes the same release archive.

Or download and verify the release archive directly:

```sh
version=0.3.0
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  Linux-aarch64) target=aarch64-unknown-linux-gnu ;;
  Darwin-arm64) target=aarch64-apple-darwin ;;
  *) echo "no prebuilt binary for this platform: build from source" >&2 ;;
esac
base="https://github.com/bondiano/sych/releases/download/v$version"
curl -fsSL -O "$base/sych-$version-$target.tar.gz" -O "$base/sych-$version-$target.tar.gz.sha256"
shasum -a 256 -c "sych-$version-$target.tar.gz.sha256"
tar -xzf "sych-$version-$target.tar.gz"
mkdir -p ~/.local/bin && install -m 0755 "sych-$version-$target/sych" ~/.local/bin/sych
sych --version
```

From source, with Rust 1.94 or newer:

```sh
cargo install --git https://github.com/bondiano/sych --branch main --locked sych-app
```

The server image is `ghcr.io/bondiano/sych:0.3.0`.

At run time Sych needs `git` (2.40 or newer for `.gitattributes` generated-file marking). Language
servers and linters are pinned downloads into `~/.cache/sych/tools`, never taken from `PATH`; Rust
semantic facts also need the host `cargo`. `--semantic off` skips all of them.

Run this in your repository:

```sh
sych review
```

It makes no model calls until a model is set up: `sych setup` writes the personal config for one model
([first-run setup](CONFIG.md#first-run-setup)).

[Local review](LOCAL_REVIEW.md) explains the output, formats and exit codes. [Configuration](CONFIG.md)
covers `sych.yaml` and the repository policy in `.sych/`, and [Models](MODELS.md) covers providers,
profiles and budgets.
