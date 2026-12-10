# Установка

Sych поставляется как один бинарный файл `sych`. Локально он проверяет коммиты между базовой веткой и `HEAD` (а также
пулреквест, ветку или сравнение на GitHub через `sych review OWNER/REPO#N` или `sych review https://github.com/...` без
GitHub App) и ничего никуда не публикует. В серверном режиме он работает как GitHub App и оставляет комментарии к
пулреквестам. Быстрее всего настроить его через один из промптов ниже: вставьте выбранный промпт в вашего агента
разработки (Claude Code, Codex, Cursor…) в репозитории, который нужно проверить. В каждом промпте собраны все нужные
шаги. Если предпочитаете выполнить команды сами, перейдите к разделу [Ручная установка](#ручная-установка).

## Промпты

### 1. Попробовать бесплатно

Бесплатно: без вызовов моделей и без ключей.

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

### 2. Ревью с реальной моделью

Этот вариант делает платные вызовы через [OpenRouter](https://openrouter.ai/) в пределах бюджетов из `sych.yaml`.
В терминале `sych setup` сам задаёт вопросы и умеет настроить также OpenCode Go, подписку ChatGPT или GLM Coding Plan
либо локальный сервер, с которым код не покидает вашу машину ([первая настройка](CONFIG.md#первая-настройка)).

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

### 3. Ревью перед каждым пушем

```text
Add a Sych review step to this repository's agent instructions: AGENTS.md, or CLAUDE.md if the
repository uses that; create AGENTS.md if neither exists. Assume `sych` and its personal
config are set up with `sych setup` as in https://bondiano.github.io/sych/ru/install/. Append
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

### 4. Свой сервер GitHub App

```text
Help me self-host the Sych 0.3.0 GitHub App for my repositories, following
https://bondiano.github.io/sych/ru/server/ step by step. Use the image ghcr.io/bondiano/sych:0.3.0.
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

## Плагин для Claude Code

```text
/plugin marketplace add bondiano/sych
/plugin install sych@sych
```

Плагин требует установленного CLI `sych` в `PATH` и сам ничего не устанавливает.

- `/sych:review [--worktree] [TARGET]` запускает `sych review` без аргументов, и Sych сам находит базу; `--worktree`
  добавляет незакоммиченные изменения. Сначала команда запускает `--estimate` и спрашивает перед любым платным
  вызовом. Пакет отчётов пишется в `.sych-output/<run id>/`, а в ответе выводятся рекомендация, покрытие, замечания,
  обязательства в статусе `UNKNOWN` и непроверенные пути. Команда никогда не запускает `db migrate` и не правит
  `.gitignore`.
- `/sych:fix` следует `fix-brief.md` запуска: сверяет каждое замечание с кодом, предлагает план, ждёт вашего согласия,
  исправляет, проверяет и запускает ревью снова.
- Навык `sych-review` выполняет те же шаги перед пушем.

## Ручная установка

Установите проверенный бинарник для Linux (`x86_64` и `aarch64`, glibc 2.35+) или macOS на Apple silicon через
Homebrew, `cargo binstall` или скриптом установки:

```sh
brew install bondiano/tap/sych
```

```sh
cargo binstall --git https://github.com/bondiano/sych sych-app
```

```sh
curl -fsSL https://bondiano.github.io/sych/install.sh | sh
```

Формула в tap обновляется по контрольным суммам каждого опубликованного релиза; `cargo binstall` берёт имя архива из
`[package.metadata.binstall]` пакета `sych-app` и скачивает тот же архив релиза.

Либо скачайте и проверьте архив релиза вручную:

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

Из исходников (нужен Rust 1.94 или новее):

```sh
cargo install --git https://github.com/bondiano/sych --branch main --locked sych-app
```

Серверный образ: `ghcr.io/bondiano/sych:0.3.0`.

Во время работы Sych требует `git` (2.40 или новее для разметки сгенерированных файлов через `.gitattributes`). Языковые
серверы и линтеры скачиваются по закреплённым версиям в `~/.cache/sych/tools` и никогда не берутся из `PATH`; для
семантических фактов по Rust также нужен системный `cargo`. Флаг `--semantic off` отключает все эти инструменты.

Запустите в репозитории:

```sh
sych review
```

Пока модель не настроена, ревью не вызывает моделей: `sych setup` записывает личный конфиг для одной модели
([первая настройка](CONFIG.md#первая-настройка)).

Вывод, форматы и коды возврата описаны в разделе [Локальное ревью](LOCAL_REVIEW.md). Настройка `sych.yaml` и политика
репозитория в `.sych/` разобраны в разделе [Конфигурация](CONFIG.md), провайдеры, профили и бюджеты описаны в разделе
[Модели](MODELS.md).
