# Семантические бэкенды

Команда `sych semantic --base REF [--head REF] [--diff-base REF] [--repo DIR] [--output FILE]` выводит JSON-массив
документов `SemanticFacts` ([схема](../../schemas/semantic-facts.schema.json)): по одному на каждую сторону
(`DIFF_BASE`, `HEAD`) и язык, в котором есть измененные файлы. Команда читает только объекты Git. `sych review` собирает те
же факты (`--semantic off` отключает сбор) и передает их в `ContextBroker`.

## Закрепленные языковые серверы

Версии серверов, URL и контрольные суммы SHA-256 поддерживает сам Sych:
[`servers.json`](../../crates/sych-adapters/src/tools/servers.json) для языковых серверов и пакетных менеджеров,
[`pinned.json`](../../crates/sych-adapters/src/tools/pinned.json) для линтеров и инструментов проверки контрактов,
[`custom-rules.json`](../../crates/sych-adapters/src/tools/custom-rules.json) для ast-grep,
[`indexers.json`](../../crates/sych-adapters/src/tools/indexers.json) для easement и запускаемых им индексаторов.
Переменная `PATH` и установленные в системе серверы не используются. При первом обращении сервер скачивается по HTTPS,
сверяется с закрепленным SHA-256, распаковывается во временный каталог и атомарно переименовывается в `$SYCH_TOOLS_DIR`,
иначе в `$XDG_CACHE_HOME/sych/tools`, иначе в `~/.cache/sych/tools` (`<tool>/<version>/<arch>-<os>/`). При несовпадении
контрольной суммы ничего не устанавливается.
Еженедельный workflow ([`freshness.yml`](../../.github/workflows/freshness.yml)) спрашивает у каждого источника, не
заархивирован ли и не перенесён ли репозиторий закреплённого инструмента, не было ли в нём пуша 90 дней или релиза 365
дней и нет ли нового стабильного релиза. Dependabot эти манифесты не читает. Отметки попадают в сводку запуска и в один
issue `Pinned tool freshness report`, который закрывается сам, когда все инструменты снова актуальны.
`node .github/scripts/freshness.mjs --dry-run` печатает ту же таблицу локально. Завершённый инструмент, который и должен
молчать, получает в своей записи манифеста `"stable_exception": "<причина>"`. У файлов, закреплённых на коммите
репозитория (например, у схем Kubernetes), проверяется только состояние их репозитория.

| Язык | Сервер | Выбор версии | Платформы |
|---|---|---|---|
| Rust | rust-analyzer `2026-12-28` (релиз GitHub) | единственная закрепленная | linux, macos × x86_64, aarch64 |
| TS/JS/React | нативный TypeScript 7 `tsc --lsp --stdio` (npm `@typescript/typescript-<platform>`) | точная версия `typescript` из `pnpm-lock.yaml` (все импортеры, мультидокументный формат pnpm 11+) или `package-lock.json` | те же |
| Go | gopls `v0.25.0`, собранный закрепленным Go `1.27.5` (go.dev/dl, SHA-256) | единственная закрепленная | те же |
| Python | ty `1.5.0` `ty server` (релиз GitHub, musl на Linux) с `untrustedWorkspace: true`, плюс синтаксические факты ниже | единственная закрепленная | те же |

Линтеры закреплены по той же схеме (релиз GitHub, SHA-256 из дайджеста релиза): ruff `0.17.8`, oxlint `1.100.0`,
sqruff `0.45.0`, squawk `2.77.0` (готовый бинарник), vacuum `0.44.0`, oasdiff `1.46.0`, mago `1.73.0`, jarl `0.7.1`,
clj-kondo `2026.12.07`, arbitre `3.2.0`, zizmor `1.33.1`, hadolint `2.18.0` (готовый бинарник), shellcheck `0.12.0`
(`.tar.xz`), kubeconform `0.8.0`, agnix `0.68.0` (сборки для Intel macOS нет: там `UNSUPPORTED`), ast-grep `0.51.4`
(zip), easement `0.11.4` (`.tar.xz`); см. раздел [Закрепленные линтеры](#закрепленные-линтеры). kubeconform проверяет манифесты по
standalone-strict JSON-схемам Kubernetes `1.35.12` из `yannh/kubernetes-json-schema` на фиксированном коммите: по файлу на
вид ресурса, каждый закреплен в собственном [списке `sha256sum`](../../crates/sych-adapters/src/tools/kubernetes-schemas.sha256)
(`archive: file-list`; `sha256` относится к списку). Индексаторы easement: Node `26.15.1` (`.tar.xz`, SHA-256 из релизного
`SHASUMS256.txt`), scip-python `0.6.8` (архив npm с автономным бандлом), scip-typescript `0.6.2` (устанавливается
закрепленным pnpm `12.31.0` по поддерживаемому Sych
[lock-файлу](../../crates/sych-adapters/src/tools/npm/scip-typescript/pnpm-lock.yaml), содержащему контрольные суммы
каждого пакета, без запуска скриптов; `sha256` считается от lock-файла) и scip-go `0.2.10` (собирается закрепленным Go,
как и gopls).

Бинарные сборки gopls не публикуются, поэтому в манифесте задан `archive: go-module`: Sych скачивает закрепленный Go,
проверяет хеш `h1:` модуля `golang.org/x/tools/gopls@v0.25.0` (в манифесте `sha256` хранит его в hex) через
`go mod download -json`, а затем выполняет `go install -trimpath` с переменными `GOPROXY=proxy.golang.org`,
`GOSUMDB=sum.golang.org`, `GOTOOLCHAIN=local`, `GOENV=off`, `CGO_ENABLED=0`; зависимости gopls проверяются по его
собственному `go.sum`. Системный Go хоста, `GOFLAGS` и учетные данные не задействуются. Сборка занимает около минуты один
раз на версию.

Если версия TypeScript отсутствует в манифесте, разные импортеры указывают разные версии или используется TypeScript < 7
(где доступен только протокол tsserver), бэкенд возвращает `UNSUPPORTED` с причиной и не подставляет другую версию. Новая
версия добавляется записью в манифест с контрольной суммой, сверенной с источником (npm `integrity`, `digest` релиза
GitHub).

## Что делает бэкенд

1. Каждая сторона побайтово записывается во временный каталог напрямую из базы объектов Git
   (`ls-tree` + `cat-file --batch`): без checkout, фильтров, `export-subst` и хуков. Секретные пути, симлинки, сабмодули и блобы крупнее 4 MiB
   не записываются. Рабочие каталоги base и head полностью изолированы друг от друга.
2. Сервер запускается с очищенным окружением (`PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`, `TMPDIR`, `LANG`), поэтому
   ключи SCM и моделей до него никогда не доходят.
3. По `documentSymbol` измененных файлов выбираются самые внутренние именованные конструкции (функция, метод, конструктор,
   класс, интерфейс, структура, перечисление; `const`/`let` уровня модуля, то есть компоненты и хуки React), пересекающие
   измененные строки. Анонимные колбэки и привязки импорта пропускаются; изменение относится к ближайшей объемлющей
   именованной конструкции. Берется не более 60 символов на документ, остальные перечисляются в ограничениях.
4. Для каждого символа запрашиваются `references`, `implementation` и иерархия вызовов (`prepare` → `incomingCalls`: точки
   вызова из `fromRanges` и вся вызывающая конструкция из `from.range` в `calling_constructs`; `outgoingCalls`: полные
   вызываемые конструкции из `to.range` в `callees`, вызовы в зависимости в `external`; `definition` для первых 6 имен
   типов в тексте конструкции по заглавной букве, кроме `Self/Some/None/Ok/Err` и собственного имени символа, в
   `type_definitions` с полным определением из `targetRange`), но только если эта возможность объявлена
   сервером, иначе ставится `UNSUPPORTED`; вызывающие стороны для невызываемых символов помечаются `NOT_APPLICABLE`.
5. Pull-диагностики (`textDocument/diagnostic`) измененных файлов попадают в `diagnostics[]` с `CodeRef`, серьезностью,
   кодом и источником (не более 50 на файл). Они фиксируются как наблюдения языкового сервера, а не как факты CI.
6. Координаты преобразуются в `CodeRef` с `oid` блоба этой стороны и SHA-256 строк. Места за пределами снимка (реестр
   пакетов, тулчейн) попадают в `external` с заменой домашнего каталога на `~`, несопоставимые координаты уходят в
   `unresolved` с указанием причины. `CodeRef` опирается на номера строк, поэтому согласованная кодировка позиций
   (записанная в `position_encoding`) на него не влияет.

У каждого символа вычисляется `path_class` (`PRODUCTION | TEST | GENERATED | CONFIG | BUILD`) по пути файла и флагу
сгенерированности из манифеста диффа. Правила имен охватывают проверяемые Sych экосистемы: манифесты и lock-файлы Cargo,
npm/pnpm, Go, Python, Mix, Gleam, Bundler, Composer, Maven, deps.edn/Leiningen, Zig и renv получают `CONFIG`; Gradle, sbt,
`build.zig`, CMake, Make и Meson получают `BUILD`; основы имен `*_test`, `*_spec` и `test_*`, JVM-классы `*Test`/`*Spec` и
каталоги `spec/`, `testthat/` получают `TEST`. В Rust поле `build_configuration` перечисляет редакции и объявленные фичи
каждого пакета (`features:<package>`); анализируются только фичи по умолчанию и `cfg` хоста. В TS поле
`build_configuration` перечисляет каждый `tsconfig*.json` стороны (`tsconfig:<path>`: `extends`, проектные `references`,
алиасы из `paths`, `composite`; поддерживается JSONC с комментариями и висячими запятыми), пакеты (`package:<dir>` → имя из
`package.json`) и глобы `pnpm-workspace.yaml` (`workspace`). Наследование `extends` из npm-пакета без установленных
зависимостей и нечитаемые файлы записываются в ограничения.

Пример: [факты запуска](../examples/semantic/run-facts.json),
[семантические свидетельства](../examples/semantic/evidence-semantic-head.json) и
[манифест свидетельств](../examples/semantic/evidence-manifest.json) локального ревью двух коммитов TS-проекта. Поведение
на реальных снимках без настоящего языкового сервера проверяется сценарным LSP-сервером
([`tests/semantic.rs`](../../crates/sych-adapters/tests/semantic.rs)): раздельные рабочие каталоги base и head,
переименование файла с Unicode-именем, удаленная конструкция, пустой ответ со статусом `PARTIAL`, отсутствие возможностей
со статусом `UNSUPPORTED`.

## Конфигурация сборки Go

Бэкенд Go ищет `go.work` и все файлы `go.mod` стороны (исключая `vendor`, `testdata` и скрытые каталоги; глубина обхода до
6) и записывает в `build_configuration`: `toolchain` (закрепленный Go, `GOTOOLCHAIN=local`), `goos`/`goarch` (хост),
`build_tags: none`, `cgo: disabled`, `go.work` (`use`), `module:<path>` (модуль, версия `go`, число зависимостей,
`toolchain`), `replace:<file>:<module>` и `vendor`. В ограничениях фиксируются модуль с версией `go` новее закрепленной,
директива `replace`, указывающая за пределы снимка или в каталог без `go.mod`, а также тот факт, что ссылки и иерархия
вызовов покрывают только активную конфигурацию (GOOS/GOARCH без дополнительных тегов) и не проходят сквозь интерфейсную
диспетчеризацию, рефлексию и функциональные значения. `gopls` запускается с `GOPROXY=off` и собственными каталогами Sych
`GOMODCACHE`/`GOCACHE`/`GOPATH` внутри `~/.cache/sych`; без установки зависимостей пакеты внешних модулей не разрешаются
(ограничение `dependencies are not installed`). В поле производителя записывается версия gopls (`v0.25.0`), а не параметры
его сборки.

Поддерживается один профиль: GOOS/GOARCH хоста, без тегов сборки, cgo выключен. Код под другими ограничениями сборки
попадает в синтаксические факты (`cfg_gate` с `//go:build`), но отсутствует в семантических ответах.

## Зависимости и песочница

Без установленных зависимостей импорты пакетов npm и workspace не разрешаются, а офлайновый rust-analyzer не видит `std` и
крейты, которых нет в кеше. Настройка `tooling.dependency_install` в `sych.yaml` ([CONFIG.md](CONFIG.md)) включает установку
для каждой стороны по отдельности перед стартом сервера:

- TS: закрепленный pnpm (версия из `packageManager` в `package.json`, манифест
  [`pinned.json`](../../crates/sych-adapters/src/tools/pinned.json)) выполняет
  `install --frozen-lockfile --ignore-scripts --ignore-pnpmfile` из реестра `registry.npmjs.org` без пользовательского
  `.npmrc` и с хранилищем в `~/.cache/sych/pnpm-store`. Поддерживается только lock-файл pnpm.
- Go: `go mod download` закрепленным Go в каждом модуле (или в корне `go.work`) через `proxy.golang.org` и
  `sum.golang.org` в `~/.cache/sych/go-mod`; код репозитория не исполняется. Контейнер docker в стиле Rust здесь не
  применяется.
- Rust: `cargo fetch` для workspace и тулчейна `std` (`RUSTC_BOOTSTRAP=1` только для манифеста `std`) в
  `~/.cache/sych/cargo-home`; далее rust-analyzer работает офлайн с этим `CARGO_HOME`, а системный `~/.cargo` с учетными
  данными не затрагивается.
- bwrap: корень хоста монтируется только на чтение; `$HOME`, `/tmp`, `/root`, `/run/user`, `/run/secrets` заменяются пустыми
  tmpfs; обратно монтируются только рабочий каталог (rw), хранилище пакетов или `CARGO_HOME` (rw), бинарник инструмента и
  `RUSTUP_HOME` (ro); окружение очищается до `PATH`, `LANG`, `NIX_LD*`, `HOME=/tmp`. Сеть остается общей для доступа к
  реестру пакетов.
- docker: `--rm --cap-drop ALL --read-only --security-opt no-new-privileges`, тот же набор точек монтирования и `uid`
  владельца рабочего каталога. Для Rust зависимости через docker не ставятся (тулчейн хоста не работает внутри образа);
  применяется следующий бэкенд песочницы или заданная политика отказа.
- Поле `build_configuration.dependencies` отражает итог (`installed (bwrap, pnpm 12.31.0, scripts off)`,
  `fetched (bwrap, sych CARGO_HOME)` или `not installed`). Деградировавший результат в кеш не пишется.

Независимо от установки зависимостей файлы `.cargo/config*` и `rust-analyzer.toml` не записываются в рабочий каталог (они
способны задать произвольные команды для cargo и rust-analyzer), а `rust-toolchain` с полем `path` дает `UNSUPPORTED`:
иначе инструменты хоста исполнили бы код из проверяемого репозитория.

## Синтаксические факты

`sych review` всегда разбирает измененные файлы `.rs` (syn 2), `.ts/.tsx/.js/.jsx` (oxc 0.139, последняя версия с
MSRV ≤ 1.94), `.go` и `.py/.pyi` (tree-sitter) обеих сторон внутри собственного процесса без запуска кода и сохраняет
`SyntaxFacts` ([схема](../../schemas/run-facts.schema.json); вместе с семантическими фактами они составляют артефакт
`facts`) как производные статические свидетельства. Факт фиксирует синтаксическую форму кода с `CodeRef`, флагом
`in_change` и уточнением (`detail`), а не готовое замечание: макросы не раскрываются, типы не выводятся, и отсутствие факта
ничего не доказывает.

- Rust: `async_fn`, `guard_across_await` (гард от `lock/read/write/borrow(_mut)` остается жив через `.await` в том же
  блоке; `drop(g)` освобождает его; замыкания и блоки `async` отдельно не отслеживаются), `select_macro`, `detached_spawn`
  (отброшенный handle), `blocking_in_async` (`thread::sleep`, `std::fs::*`, `block_on`), `discarded_result` (`let _ =` от
  вызова, `.ok();`), `error_fallback` (`.ok()` в позиции выражения, `.unwrap_or*`/`.map_or*`/`.or_else` внутри функций
  с возвращаемым `Result` или на fallible-цепочках, не пробрасывающие ветки `match Err(..)`,
  `if let Err(..)`/`if let Ok(..)`, `let Ok(..) = ... else`, кроме `impl Drop`), `unwrap`, `drop_impl`, `public_item` (сигнатура), `cfg_gate`, `inactive_cfg` (элемент или инструкция
  под `#[cfg]`, не компилируемые в анализируемой сборке: не Linux хоста, не `test`/`debug_assertions`, не фича по умолчанию
  из ближайшего `Cargo.toml`; неизвестный предикат тоже считается неактивным), `serde_attribute`, `unexpanded_macro`
  (макросы логирования `tracing`/`log` считаются известными, так как их аргументы видны), `debug_formatted` (`?value`,
  `{value:?}` или `{:?}` в макросе логирования; тип берется из параметра функции, в `related` пишутся его определения в
  снимке, стандартные типы не помечаются), `test_module`, `lint_suppressed` (`#[allow]`/`#[expect]`), `test_skipped`
  (`#[ignore]`).
- React: `effect_with_cleanup` / `effect_without_cleanup`, `unpaired_listener`, `unpaired_timer`,
  `unpaired_subscription`, `async_effect_guarded` / `async_effect_unguarded` (`AbortController`, `signal` или флаг
  актуальности `ignore/cancelled/…`), `mutation_call`, `invalidation_call`, `controlled_input`, `uncontrolled_input`,
  `controlled_without_handler`, `form_submit`, `async_state_flag`, `custom_hook_call`, `swallowed_exception` (пустой,
  только логирующий или не возвращающий значение обработчик `catch`/`.catch`), `error_fallback` (`catch`/`.catch` с
  возвратом запасного значения без повторного выброса), `no_op_rethrow` (`catch`, который лишь заново выбрасывает
  перехваченную ошибку), `test_skipped` (`it/test/describe.skip|only|todo`). Для пользовательского хука буквальный поиск по закрепленному дереву находит его
  определение (`related`), чтобы проверялась текущая реализация обертки, а не ее имя.

В контекстном пакете рискованные конструкции на измененных строках помечаются как `REFUTING`; `select_macro`,
`serde_attribute`, `cfg_gate` и `unexpanded_macro` подписываются на своем фрагменте; определения проектных хуков и типов из
`debug_formatted` идут как `SUPPORTING`. Измененный код, поведение которого снимок не раскрывает, превращается в пробел
пакета: `CFG_INACTIVE` (`inactive_cfg`), `MACRO_UNEXPANDED` (`unexpanded_macro`) и `DEBUG_UNSEEN_TYPE` (`debug_formatted`
без определения типа). При таком пробеле обязательство не может стать `SUPPORTED`: `context_limited` переводит его в
`UNKNOWN/SEMANTIC_GAP`; туда же переводится `VIOLATED`, если все якоря HEAD его нарушенных критериев (`NOT_MET`) лежат в
таком коде, тогда как нарушение, показанное в обычном коде изменения, сохраняется. В поисковых пакетах этот пробел делает
покрытие `PARTIAL`. Макросы `anyhow` (`bail!`, `ensure!`, `anyhow!`, `format_err!`), `serde_json::json!` и
`tokio::join!`/`try_join!`/`pin!` считаются известными. Ссылки внутри модулей `#[cfg(test)]` засчитываются как тесты
(`tested_by`). Диагностики входят в пакет только как `SUPPORTING` (не более 5 на файл) с пометкой, что они могут быть
артефактами неполного окружения анализа.

- Go (tree-sitter-go 0.25): `import`, `cfg_gate` (`//go:build`), `context_param`, `returns_error`, `defer`,
  `detached_spawn` (инструкция `go`), `channel_op` (отправка, чтение, `close`, `select`), `tx_boundary`
  (`Begin/BeginTx/Commit/Rollback`), `db_call` (`Exec/Query/QueryRow/Prepare[Context]`, `NamedExec` из sqlx), `write_call`
  (`os.WriteFile/Create/Remove/…`), `network_call` (`http.Get/Post/…`, `*http.Client`), `discarded_result` (`_ = call()`),
  `dynamic_dispatch` (`reflect.*`), `interface_call` (вызов через объявленный в пакете интерфейс), `test_skipped`
  (`t.Skip*`), `registered_effect_call`. Тип получателя SQL-вызова (`subject`) выводится по параметрам, локальным
  присваиваниям `x := db.BeginTx(..)`/`sql.Open` и полям структур во всех файлах `.go` того же каталога на той же стороне,
  а не по тексту SQL: `tx.ExecContext` → `*sql.Tx`, `s.db.ExecContext` → `*sql.DB`; неизвестный получатель остается
  нетипизированным. В `guard` пишется условие ближайшего объемлющего `if` в функции.
- Python (tree-sitter-python 0.25), синтаксический уровень: `import` (в `related` пишется файл модуля внутри снимка:
  `a/b.py`, `a/b/__init__.py`, раскладка `src/`, относительный импорт, namespace-каталог; модуль вне снимка и вне stdlib
  получает `subject: unresolved`), `resource_scope` (`with`/`async with`, `try/finally`), `detached_spawn` / `async_task`
  (отброшенный или сохраненный `create_task`/`ensure_future`, `Thread(..).start()`), `write_call`
  (`open(.., "w"|"a"|"x"|"+")`, `.write`, `.unlink`, …), `db_call` (`execute*`, `session.add/delete/merge/flush`,
  `.objects.`, `save`), `tx_boundary` (`commit/rollback/begin/atomic`), `network_call` (`requests/httpx/aiohttp/urllib`,
  `*client`/`*session`), `swallowed_exception` (`except` только с `pass/continue/break/return`, `return None`,
  логированием без `raise` или `with contextlib.suppress(...)` / `with suppress(...)`), `error_fallback` (`except` с
  возвратом или присваиванием запасного значения отличного от `None` без повторного `raise`), `no_op_rethrow`
  (последний `except` в `try`, который лишь заново выбрасывает пойманное: `raise` или `raise e` при `except X as e`),
  `unsafe_model_load` (`torch.load(..)` без `weights_only=True`, Bandit B614), `unpinned_model_download`
  (`from_pretrained`, `hf_hub_download` или `snapshot_download` без `revision`, равного хешу коммита из 7 и более
  шестнадцатеричных цифр, Bandit B615; литеральный локальный путь вроде `./model` и `revision` из переменной не
  отмечаются), `dynamic_dispatch`
  (`getattr/setattr/eval/exec/import_module/__import__/globals`), `monkey_patch` (`module.attr = ..`,
  `setattr(module, ..)`), `runtime_registration` (декоратор не из списка оберток, например `@app.route`, и вызовы уровня
  модуля `register/connect/subscribe`), `test_skipped` (`pytest.skip`, `@skip*`, `xfail`), `registered_effect_call`.
  Получатели не типизированы: сопоставление идет по имени и отражает синтаксическую форму, а не разрешенную цель вызова.
- Вызовы оберток из каталога эффектов (`match.language` = `go|python|typescript`, имя берется по последнему сегменту
  `match.symbol`) порождают `registered_effect_call` с `detail`, равным символу из каталога, и определениями в снимке в
  `related`, чтобы читалась актуальная реализация. В Go обертка дополнительно сверяется с типом получателя, а в `subject`
  записывается тип переданной транзакции.

Измененные `dynamic_dispatch`, `monkey_patch` и `runtime_registration` дают пробел `DYNAMIC_UNRESOLVED`, измененный импорт
Python с `subject: unresolved` дает `IMPORT_UNRESOLVED`; оба пробела, как и `CFG_INACTIVE`, запрещают статус `SUPPORTED` у
обязательства. Пустой результат разбора AST или поиска не доказывает отсутствия динамических зависимостей.

### Факты контрактов обработки ошибок

Когда измененный рабочий код в `.rs`, `.ts/.tsx/.js/.jsx` или `.py/.pyi` добавляет в измененных строках `error_fallback`,
`swallowed_exception` или `discarded_result` (исключая новые файлы, тесты, модули `#[cfg(test)]` и `Drop::drop`),
`sych review` собирает ограниченный набор `ErrorContractFacts` исключительно по Git-объектам (сохраняется в
`RunFacts.error_contracts` и оформляется как свидетельство `EvidenceKind::Contract` с производителем `sych-error-contract`):

- Для каждой сработавшей функции (не более `error_contracts.max_functions`, по умолчанию 8) извлекаются охватывающие
  фрагменты `DIFF_BASE` и `HEAD` (до `max_function_lines`), предшествующие doc-комментарии или docstring (до
  `max_doc_lines`), признаки проброса ошибок на обеих сторонах и вызывающие места с тестами (до `max_callers_per_function`).
- Вызывающие места берутся из готовых LSP-фактов `SemanticFacts`. Если LSP недоступен, деградировал или выключен, Sych
  переходит к ограниченному буквальному поиску по закрепленным Git-объектам (без секретов и сгенерированных файлов) и
  записывает явное ограничение `LSP_UNAVAILABLE`, чтобы пустой список вызовов не считался доказательством их отсутствия.
- Статусы `lint_status` и `ci_status` прикладываются раздельно от контрактных свидетельств, чтобы чистый линтер или
  зеленый CI никогда не подменяли проверку контракта ошибок.

### Python: ty

Файлы Python получают описанные выше синтаксические факты и анализ языкового сервера ty: символы, ссылки, реализации,
иерархию вызовов, определения и pull-диагностики (ошибки типов) измененных файлов. Сервер ty запускается в режиме
недоверенной рабочей области (`untrustedWorkspace`), поэтому не вызывает внешних команд (в том числе автообнаружение
workspace через `uv`); настройки читаются из `pyproject.toml` (`[tool.ty]`) или `ty.toml`, иначе действуют значения ty по
умолчанию. Зависимости никогда не устанавливаются: `pip` и `uv` при сборке sdist запускают build-бэкенд проекта, что ведет
к исполнению кода репозитория. Из-за этого сторонние импорты остаются неразрешенными (ограничение
`dependencies are not installed`), а их типы, точки вызова и реализации считаются неизвестными, а не отсутствующими. Готовые
отчеты проверки типов, линтеров и тестов по-прежнему импортируются через общий контракт CI (JUnit, SARIF, Cobertura, LCOV).

## Реестр эффектов

Модуль `sych_core::effects` собирает один `EffectLedger` на запуск из синтаксических фактов всех языков и каталога эффектов
([схема](../../schemas/run-facts.schema.json), поле `ledger` артефакта `facts`; в отчете поле `effect_ledger`; производное
статическое свидетельство `sych-effect-ledger` с полнотой `PARTIAL`). Реестр строит ограниченную модель наблюдаемых
эффектов измененных файлов между base и head, а не сквозной межпроцедурный анализ всей программы.

- Эффекты: `db_call`/`tx_boundary` → `db_write`, `write_call` → `filesystem`, `network_call`/`mutation_call` → `network`,
  `invalidation_call` → `cache`, эффекты React и непарные слушатели, таймеры и подписки → `subscription`, асинхронные
  эффекты → `ui`, `registered_effect_call` → `effect_kind` из каталога. Ключ записи складывается из файла (по имени на
  head), конструкции, вида эффекта и цели (операция, хук или символ каталога).
- Вхождение на каждой стороне содержит `CodeRef`, `payload` (вызов в том виде, как его зафиксировали факты), условие
  `guard`, `transaction_scope` (`transaction (*sql.Tx)`, `none: *sql.DB outside any transaction`,
  `none (no transaction passed)`, `unknown (receiver type unresolved)`, а для Python объемлющий блок `atomic/begin` или
  последующий `commit`), `lifetime_scope` (`caller`, `detached: go …`, `task: …`, `with …`, `try/finally`, а для React
  очистка и защита от устаревшего ответа) и `failure_behavior` (возврат ошибки, отложенный откат, отсоединенный запуск,
  проглоченное исключение). Кратность равна числу таких вхождений на стороне.
- Сопоставление: ключ, присутствующий только на base, сначала ищется на head в других конструкциях (`moved`; сравниваются
  только области транзакции и времени жизни, тогда как `guard` и обработка ошибок остаются за старой конструкцией). Без
  семантического ребра вызова (вызывающих новую конструкцию на head из старого файла) перенос помечается `partial`. Иначе
  выставляется `removed` с примечанием, что альтернативный механизм за пределами измененных файлов не исключен. Ключ,
  присутствующий на обеих сторонах, получает `preserved` или `changed` с примечаниями об изменившихся параметрах: области
  транзакции, времени жизни, поведении при сбое, защитном условии, кратности, порядке относительно других эффектов
  конструкции. Совпадение текста SQL или имен само по себе ничего не доказывает: сравниваются получатель, область действия и
  контракт.
- Разрешенность: `resolved`; `partial` (перенос без ребра вызова, удаление или добавление, Python, запись каталога без
  гарантии); `dynamic_unknown` (неразрешенный тип получателя, `dynamic_dispatch`/`monkey_patch` в той же измененной
  конструкции), при котором `preserved` превращается в `unresolved`.
- Привязка к каталогу эффектов: каждая запись `effects.yaml` сверяется со своими `implementation_refs` в текущем диффе (по
  `oid` блобов base и head). Статус `CURRENT` переносит гарантию `durable_with_transaction` в записи реестра эффектов;
  `IMPLEMENTATION_CHANGED` или `UNBOUND` ее не переносит: запись получает пометку «not carried», а пакет получает пробел
  `REGISTRY_RECHECK`. Для гарантии `durable_with_transaction` вызов вне транзакции или в отдельной горутине вместо вызова
  внутри транзакции на base помечается `changed` с примечанием, что путь восстановления (relay, повтор, сверка) еще не
  установлен: потеря данных наперед не утверждается.
- Поле `dependencies` перечисляет тройки `(side, path, blob_oid)` всех вхождений и `implementation_refs`: реестр
  переиспользуется, пока они совпадают.

Реестр связан с обязательствами: `EFFECT-01` активируется при изменении `implementation_refs` или появлении записи со
статусом, отличным от `preserved`; `EFFECT-02` дополнительно активируется записью с изменившимся временем жизни или
обработкой сбоя. В пакете единицы ревью записи, отличные от `preserved`/`added`, идут как `REFUTING` с примечаниями в поле
причины, остальные как `SUPPORTING`; `dynamic_unknown` дает пробел `EFFECT_UNRESOLVED`. Оба пробела реестра, как и
`UNSEEN_GAPS`, переводят `SUPPORTED` в `UNKNOWN/SEMANTIC_GAP`, оставляя `VIOLATED` в силе. Посмотреть реестр можно через
`sych review --format json` (`effect_ledger`), `sych show RUN --format json` или свидетельство `sych-effect-ledger`. Пары
опасных и безопасных изменений (переход Tx→DB и вспомогательная функция с `*sql.Tx`, замена outbox на горутину и
сохраненный вызов, изменение реализации обертки, очистка и устаревшие ответы в React, удаление и перенос инвалидации кеша в
хук, запись в Python вне `with`, `getattr`) проверяются в
[`tests/effect_ledger.rs`](../../crates/sych-adapters/tests/effect_ledger.rs). Генерация динамических тестов и полный
анализ всей программы для этого не требуются.

## Закрепленные линтеры

При `--semantic on` Sych сам запускает закрепленные линтеры на измененных файлах head: отбираются только инструменты,
которые не исполняют код репозитория и работают без предварительной сборки проекта.

| Линтер | Файлы | Вызов | Конфигурация проекта |
|---|---|---|---|
| ruff | `.py`, `.pyi` | `check --output-format sarif --no-cache --exit-zero --force-exclude` | `pyproject.toml`, `ruff.toml`, `.ruff.toml`; при их отсутствии действуют правила ruff по умолчанию |
| oxlint | `.js/.jsx/.mjs/.cjs/.ts/.tsx/.mts/.cts` (в том числе в JS-проекте без бэкенда TypeScript) | `--format sarif` | `.oxlintrc.json`; если где-либо в дереве встречаются `jsPlugins` или `oxlint.config.*` (JS/TS), проектный конфиг не читается (`--disable-nested-config -c {}`) и фиксируется ограничение |
| sqruff | `.sql` | `lint --format sarif` (в релизных сборках нет шаблонизаторов Python, шаблоны jinja/dbt не раскрываются) | `.sqruff`, `.sqlfluff`, `pyproject.toml`; диалект берется из них, иначе ANSI |
| squawk | SQL-миграции PostgreSQL (`migrations/`, `migrate/`, `drizzle/`, `alembic/`, исключая пути SQLite/MySQL, маркеры чужих диалектов, сиды, тесты и фикстуры) | `--reporter json` (0-индексированные строки JSON переводятся в 1-индексированные `CodeRef` стороны `HEAD`; без подключения к БД) | `.squawk.toml` |
| vacuum | спецификации OpenAPI 2.0/3.x и AsyncAPI 3.x в `.y(a)ml`/`.json` (определяются по ключам верхнего уровня документа, а не по одному имени файла) | `lint --format sarif --no-update-check --no-banner --remote=false --fail-severity none --min-score 0` | `vacuum.conf.yaml` и указанные в нем локальные `ruleset`/`ignore-file`; при подключении пользовательских `functions`, удаленных наборов правил или HTTP-доступа включаются стандартные правила (`--config {}`) с записью ограничения |
| oasdiff | измененные, переименованные и скопированные спецификации OpenAPI 2.0/3.x в `.y(a)ml`/`.json` (`DIFF_BASE` против `HEAD`; новые спецификации без пары на `DIFF_BASE` пропускаются) | `breaking --allow-external-refs=false --open=false --fetch=false --composed=false --format json` | `.oasdiff.{yaml,yml,json,toml}` и указанные в нем внутрирепозиторные файлы игнорирования и уровней серьезности; пути с выходом за пределы репозитория переключают запуск на `--config {}` с ограничением |
| mago | `.php` | `--no-extensions --no-version-check lint --reporting-format sarif`; хосты расширений из конфига представляют собой неизолированные процессы и никогда не запускаются, `analyze` не вызывается (требует `vendor/`) | `mago.{toml,yaml,yml,json}`, `mago.dist.*` |
| clj-kondo | `.clj`, `.cljs`, `.cljc` | `--repro --cache false --config '{:output {:format :sarif}}' --config-dir <empty> --lint` (релиз в zip; статическая сборка на x86_64 Linux) | не читается: проектный каталог `.clj-kondo` игнорируется, так как его хуки и импортируемые конфиги исполняют код Clojure из репозитория; при наличии каталога в ограничения пишется переход на стандартные правила |
| jarl | `.r`, `.R` | `check --output-format sarif`; при пустом `PATH` бинарник не находит `Rscript`, поэтому привязанные к пакетам правила (запускающие R в проекте) пропускаются | `jarl.toml`, `.jarl.toml` |
| hadolint | `Dockerfile`, `Dockerfile.*`, `Containerfile`, `*.dockerfile` (кроме `*.dockerignore`) | `--no-color --no-fail --format sarif`; скрипты `RUN` проверяет встроенный в hadolint ShellCheck | `.hadolint.y(a)ml` |
| shellcheck | `*.sh`, `*.bash` и файлы без расширения, чей shebang называет sh, bash, dash или ksh | `--format=json1`; находки в файлах вне репозитория, куда ведет `source`, отбрасываются | `.shellcheckrc`, `shellcheckrc` (и вложенные рядом со скриптом) |
| kubeconform | `*.y(a)ml` с `apiVersion:` и `kind:` верхнего уровня и без `{{` (Helm и другие шаблоны нельзя проверить до рендеринга) | `-strict -output json -verbose -schema-location <закрепленные схемы>/{{ .ResourceKind }}{{ .KindSuffix }}.json`, ничего удаленного. Находка привязывается к ключу, которым кончается ее JSON-путь, внутри документа ресурса. Вид ресурса вне закрепленных схем (`Deployment`, `StatefulSet`, `DaemonSet`, `Job`, `CronJob`, `Service`, `Ingress`, `NetworkPolicy`, `ConfigMap`, `Secret`, `ServiceAccount`, `Role`, `RoleBinding`, `ClusterRole`, `ClusterRoleBinding`, `PersistentVolumeClaim`, `Namespace`, `HorizontalPodAutoscaler` v1/v2, `PodDisruptionBudget`) дает ограничение с его названием; прогон, не проверивший ни одного ресурса, получает `UNSUPPORTED` | нет |
| agnix | `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md`, `CLAUDE.local.md`, `GEMINI.md`, `SKILL.md`, `.mcp.json`, `.cursorrules`, `.windsurfrules`, `.github/copilot-instructions.md`, файлы в `.claude/`, `.claude-plugin/`, `.cursor/`, `.codex/`, `.gemini/`, `.clinerules/`, `.github/{instructions,agents,prompts}/` | `--format sarif` | `.agnix.toml`; если его `extend` называет файл вне репозитория, вместо него берется пустой конфиг (`-c`) с ограничением |
| arbitre | workflow-файлы, `action.y(a)ml`, `.github/dependabot.y(a)ml` | `--no-online --no-color --profile correctness --pyflakes= --format sarif --shellcheck=<закрепленный shellcheck>`: профиль correctness проверяет то же, что actionlint, плюс составные actions и Dependabot; безопасность покрывает zizmor | первый из `.github/arbitre.y(a)ml`, `.github/jactionlint.y(a)ml`, `.github/actionlint.y(a)ml`, передается через `-c` (в рабочем каталоге нет `.git`, и сам arbitre его не найдет); конфиг, чьи `extends` или `baseline` выходят за репозиторий, не используется, с ограничением |
| zizmor | workflow-файлы, `action.y(a)ml`, `.github/dependabot.yml` | `--offline --format sarif` | `zizmor.yml`, `.github/zizmor.yml` |
| ast-grep | файлы языков, которые ast-grep разбирает по расширению (Python, TS/JS, Rust, Go, Java, YAML, …), только если на target tip есть `sgconfig.yml` | `scan --format sarif --custom-languages ignore --config <scratch>/sgconfig.yml -- ./<file>…` (относительные пути, чтобы маски `files`/`ignores` правил сопоставлялись как от корня проекта) | `sgconfig.yml` target tip и YAML-файлы в его `ruleDirs` и `utilDirs`, никогда не head: см. ниже |
| easement | измененные файлы `.rs`, `.go`, TS/JS и `.py`, манифесты и файлы политики внутри каталога, содержащего на head `easement.yml` | `check --format json --no-cache` для каждого такого проекта в пределах лимитов `tooling.indexers` (по умолчанию 600 с и 4096 MiB резидентной памяти на проект) | `easement.yml`, наследуемые через `extends` файлы (один уровень), `baseline` (по умолчанию `easement.baseline.yml`) и `diagram` |

Сторона head материализуется из объектов Git (так же, как для языковых серверов), и линтер запускается в ней с очищенным
окружением: пустой `PATH` (oxlint не найдет node; arbitre получает закрепленный shellcheck по пути), пустой временный каталог в `HOME` (без
пользовательских настроек и ключей) и таймаут не более 120 с. Линтеры и языковые серверы выполняются под
`bwrap --unshare-net` (файловая система хоста как есть, сеть отключена) везде, где bwrap может создать сетевое пространство
имен; где не может (например, внутри контейнера без пользовательских пространств имен), они работают с сетью хоста, а их
факты помечаются `NOT_ISOLATED`. Абсолютные пути из вывода переводятся в пути репозитория; срабатывание получает `CodeRef`,
если указанная строка существует на head. Результат сохраняется как `LintFacts` в артефакте `facts` и в отчете
(`lint_facts`), образуя производное статическое свидетельство с полнотой `PARTIAL` и производителем `<linter> <version>`.
Если в этом же диффе менялся конфигурационный файл линтера, в ограничения добавляется запись о том, что набор правил выбран
автором изменения.

ast-grep запускает собственные правила проекта ([`sgconfig.yml`](https://ast-grep.github.io/reference/sgconfig.html)),
поэтому они считаются доверенной политикой, как `.sych/`: читаются только с target tip, записываются во временный каталог
вне рабочего каталога head и передаются через `--config`. Изменение, которое правит `sgconfig.yml` или файл в каталогах его
правил и утилит, не может ослабить или подменить правила, которыми проверяется: ограничение `this change edits the ast-grep
configuration or rules (…): those edits were ignored, the target branch's ran` называет эти файлы, а сами правки
вступают в силу после слияния. Без `sgconfig.yml` на target tip ast-grep не запускается, и пробела нет. Каталог правил
или утилит вне репозитория завершает запуск ошибкой (`LINT_UNAVAILABLE`). Нативные пользовательские языки
(`customLanguages`, загружающие библиотеку) никогда не загружаются, ничего не переписывается, а `languageGlobs` не
расширяет набор передаваемых файлов.

Инструмент easement проверяет архитектурные границы: компоненты и разрешенные между ними зависимости по импортам, которые
разрешили закрепленные SCIP-индексаторы. Каждый каталог с файлом `easement.yml` на head считается отдельным проектом, если
дифф затрагивает внутри него исходник, манифест или один из файлов политики. На каждый проект создается собственный
документ с производителем `easement` (для корня) или `easement:<dir>` и путями относительно репозитория.

- `PATH` указывает на каталог исключительно с закрепленными индексаторами: rust-analyzer (в паре с системными `cargo` и
  `rustc`), scip-go с закрепленным `go` (окружение gopls, `GOPROXY=off`), Node со scip-typescript и scip-python. Вызов
  scip-python идет через прослойку Sych, передающую пустой `--environment`, поэтому `pip` и `python` никогда не
  запускаются: старт интерпретатора в рабочем каталоге мог бы импортировать код репозитория. Скачиваются только индексаторы
  языков, присутствующих в проекте.
- Команда `rust-analyzer scip` всегда собирает build-скрипты и процедурные макросы независимо от настроек. Чтобы не
  допустить компиляции кода репозитория, cargo получает `RUSTC_WRAPPER` с несуществующим путем и завершается с ошибкой до
  запуска компилятора. Из-за этого импорты из сгенерированного кода и раскрытия макросов отсутствуют (фиксируется
  ограничение). Cargo работает офлайн без автоустановки тулчейна, а наличие `rust-toolchain` с `path` где-либо в дереве
  дает `UNSUPPORTED`.
- При включенном `tooling.dependency_install` каждый каталог с `Cargo.lock` и `pnpm-lock.yaml` внутри проекта, а также его
  Go-модули получают зависимости в песочнице по тем же правилам, что и языковые серверы. Без этой настройки сторонние
  импорты остаются неразрешенными, а `package.json` с объявленными зависимостями останавливает easement
  (`dependencies are not installed`), порождая пробел `LINT_UNAVAILABLE`. Пакеты Python никогда не устанавливаются.
- Нарушение оформляется диагностикой на собственной строке и на каждом породившем его импорте (`evidence`, например на
  каждом ребре цикла) с включением поля `because` правила в текст сообщения. Пробелы данных easement (неразрешенные
  импорты, непокрытые файлы) записываются в ограничения с перечнем затронутых измененных файлов.
- Нарушение, не попавшее ни на одну измененную строку, сверяется с базой диффа. Для этого easement запускается и на базовой
  версии проекта, кроме случая, когда на базе еще не было `easement.yml`. Нарушения, отсутствовавшие на базе (при сравнении
  по правилу, компонентам, спецификатору и файлу с учетом переименований), записываются в `introduced`: их привнесли правка
  политики, перенос файла или изменение в другом месте. Они попадают в пакет своего файла, если тот менялся
  (`lint easement … (new on head): …`), и в пакет измененного файла политики; в остальных случаях перечисляются в
  ограничениях.

`oasdiff` сравнивает каждую измененную, переименованную (`old_path` на `DIFF_BASE` против `path` на `HEAD`) или
скопированную спецификацию OpenAPI между материализованным блобом `DIFF_BASE` и рабочим каталогом `HEAD` с флагом
`--allow-external-refs=false`, исключая SSRF-запросы и чтение файлов вне спецификации. Несовместимые изменения, у которых
`revisionSource` попадает на измененную строку `HEAD`, идут в `diagnostics`; несовместимые изменения на неизмененных
строках (например, удаленный эндпоинт или обязательное поле ответа, привязанные к оставшейся операции или секции на `HEAD`,
либо расхождение, проявившееся из-за переименования спецификации или правки `.oasdiff.*`) идут в `introduced`, поэтому оба
вида попадают в пакет спецификации как `REFUTING`. Внешние `$ref`, синтаксически битые спецификации (включая дифф,
сломавший YAML/JSON существующей спецификации), некорректные файлы `.squawk.toml` / `vacuum.conf.yaml` / `.oasdiff.*` и
аварийные падения инструментов переводят производителя в `FAILED` и создают пробел
`LINT_UNAVAILABLE: <producer> for <path>: …` вместо молчаливого пропуска.

В пакете единицы ревью срабатывания на измененных строках head помечаются `REFUTING` (`lint <linter> <level> <rule>: …`);
срабатывания на неизмененных строках в пакет не включаются, если только они не записаны в `introduced` (`easement`,
`oasdiff`). Линтер, который не удалось скачать или запустить, дает пробел `LINT_UNAVAILABLE`: его молчание не трактуется
как чистый результат. Находки по workflow-файлам (arbitre, zizmor) добавляются в пакет любого языка и дополняют правило
`TEST-INTEGRITY`. Профиль correctness у arbitre делит несколько правил с zizmor (`template-injection`,
`hardcoded-container-credentials`): если оба сообщают одно правило на одной строке, остается только находка zizmor, если
сам zizmor не упал. Инструменты ESLint, clippy, golangci-lint и mypy/pyright напрямую не запускаются, так как они исполняют
проектные конфиги и плагины или требуют сборки; их отчеты принимаются из CI (SARIF, JSON от cargo и другие форматы).

Языки, чьи серверы и линтеры требуют собственной среды выполнения и сборки (Java, Kotlin и Scala на JVM, Elixir на BEAM,
Ruby), закрепленного бэкенда не получают и остаются с пробелом `NO_SEMANTIC_BACKEND`: запуск jdtls, Metals, ElixirLS или
RuboCop с плагинами равносилен запуску сборки проекта. Свидетельства по ним поступают из проектных отчетов CI (detekt,
ktlint, Credo, RuboCop и SpotBugs пишут SARIF; тестовые раннеры пишут JUnit), импортируемых на общих основаниях, либо из
профиля исполнения на образе с заранее установленными зависимостями, поскольку проверка идет без сети ([CONFIG.md](CONFIG.md)).

Еще четыре языка остаются без языкового сервера по той же причине или из-за отсутствия готовых сборок (проверено по их
релизам) и используют те же маршруты через CI и профили исполнения:

- Gleam: `gleam lsp` при старте скачивает зависимости из Hex и git по сети, отдает только push-диагностики, а `gleam check`
  компилирует зависимости через rebar3/mix.
- Zig: zls при обнаружении `zig` запускает `build.zig` через свой раннер сборки, а без `zig` проверяет только синтаксис.
- C/C++: у clangd нет релизов под linux-aarch64, и для работы ему нужен `compile_commands.json` из сборки проекта;
  clang-tidy поставляется только внутри полного архива LLVM (гигабайты, нет сборки под macOS x86_64).
- Clojure (сервер): clojure-lsp вызывает команду вычисления classpath проекта (`lein`, `clojure`, `bb`), а файл
  `.lsp/config.edn` из репозитория переопределяет клиентские настройки; для Clojure запускается только линтер clj-kondo.

## Семантический кеш

Факты по сторонам кешируются в `$SYCH_TOOLS_DIR/../semantic` (по умолчанию `~/.cache/sych/semantic`). Ключ кеша включает
версию Sych, ревизию алгоритма, идентификатор снимка (закрепляющий оба дерева, дифф и тем самым список запрошенных файлов),
сторону, язык, сервер с версией, аргументы запуска, параметры инициализации и конфигурацию сборки. Рядом с записью хранится
раздел доступа (идентификатор репозитория); при попадании в кеш он перепроверяется, поэтому другой репозиторий с тем же
ключом получит промах. Кешируются только ответы со статусом `READY`. Ошибка записи в кеш приводит лишь к повторному
вычислению.

Ревизия алгоритма отделена от версии крейта: результаты, посчитанные до канонизации корня рабочего каталога, вычисляются
заново, а старые файлы кеша не удаляются.

## ContextBroker

Модуль `sych_core::broker` собирает по одному поисковому пакету на единицу ревью и по одному проверочному пакету на
обязательство, разбивая последний на чанки, когда обязательные фрагменты не помещаются в один запрос вместе. Текста
исходников в самом пакете нет: хранятся только `CodeRef` с хешем, причины отбора, приоритет
(`REQUIRED → REFUTING → SUPPORTING`), полнота, связи (`called_by`, `calls`, `uses_type`, `implemented_by`, `tested_by`,
`read_by`, `written_by`, `referenced_by`), записи о семантических запросах, исключенные элементы с причинами и пробелы.
Текст дочитывается через `SnapshotReader` с проверкой хеша. Пакеты сохраняются в артефакт запуска `context_packets`. Пример
пакета с исключенными исходниками приведен в
[packets-with-exclusions.json](../examples/context/packets-with-exclusions.json): в Rust-крейте при
`initial_tokens_per_unit: 450` конструкция `save` обеих сторон обязательна и показана, а вызывающая ее функция `handle`
ушла в `excluded` с причиной `BUDGET`.

Порядок сборки: измененные строки обеих сторон и объемлющие их конструкции (обязательные) → контракты правил обязательства
из доверенной политики (вставляются текстом в промпт под обязательством с указанием пути и хеша) → диагностики CI на
измененных строках head (`REFUTING`) → ошибки и предупреждения rust-analyzer/tsserver (вспомогательные: без процедурных
макросов и зависимостей часть из них вызвана неполнотой окружения) → вызывающие и вызываемые функции (обертки и хелперы
целиком), определения используемых типов, реализации, тесты, ссылки глубины 1 и блоки импорта измененного файла из
синтаксических фактов (`use` в Rust, `import` в TS; вспомогательные). Пересекающиеся и смежные фрагменты одного файла и
одной стороны сливаются с сохранением всех причин отбора.

Если архитектурный анализ построил индекс проекта для HEAD, при первичном ревью Sych ищет
по нему связанный код вне диффа. Для каждого файла с правками он находит места использования и
определения символов. Приоритет получают ссылки и определения, которые пересекаются с правками.
Поиск работает и при недоступном языковом сервере. Дополнительный контекст не снимает ограничений
семантического анализа, не вытесняет обязательные строки диффа и не меняет список изменённых файлов.

Глубину поиска задаёт `context.graph_depth_initial` (по умолчанию 1, значение 0 отключает поиск).
За один поиск Sych обходит до 16 файлов и выбирает до двух неизменённых файлов, до 24 строк
из каждого. Действуют общие лимиты на файлы и байты. Поиск пропускает тесты, пути с секретами
и файлы, классифицированные как сгенерированные. Для ревью проекта и проверочных пакетов
сохраняются прежние правила отбора.

Лимиты: бюджет единицы ревью задается параметром `context.initial_tokens_per_unit` (16000), проверочный пакет получает
сумму по единицам, но не более `context.max_tokens_per_request` (48000); токены оцениваются числом байт текста (верхняя
граница). Число файлов на запуск ограничено `context.max_source_files` (80, не распространяется на обязательные фрагменты).
Действуют лимиты в 24 семантических запроса на единицу ревью и 160 на запуск, до 160 строк на фрагмент (слияние смежных
фрагментов никогда не превышает этот предел, а контекст ханка берет только три строки до и три строки после правки) и до
512 KiB на текстовый блоб (пока фиксированные константы). При равном приоритете код идет впереди документации (`.md`,
`.txt`, …), чтобы при тесном бюджете первыми отбрасывались заметки, а сторона head идет впереди заменяемой ею стороны
`diff-base`. Фрагменты поискового или проверочного пакета раскладываются алгоритмом first-fit максимум в четыре чанка
размером в бюджет запроса; каждый чанк оформляется отдельным пакетом (а при проверке получает и собственную оценку).
Обязательный фрагмент крупнее бюджета запроса или не вошедший в четыре чанка не обрезается: он попадает в `excluded` как
`REQUIRED_OVER_BUDGET` в отдельном пакете, и обязательство получает `UNKNOWN / CONTEXT_LIMIT`, если ни один поместившийся
чанк не выявил нарушение. Синтаксические формы риска и диагностики CI (`REFUTING`) берутся только на измененных строках и
сливаются с обязательным ханком. Записи в измененный символ за пределами диффа тоже получают приоритет `REFUTING`: если
такой фрагмент не укладывается в бюджет, он исключается с причиной `BUDGET`, оставляет пробел `REFUTING_OVER_BUDGET` и
переводит пакет в `PARTIAL`.

Разрешение пакета (`packet resolution`): `UNAVAILABLE`, если ничего не прочитано; `PARTIAL`, если есть пробелы (нет фактов
для файла Rust/TS, бэкенд вернул `UNSUPPORTED/FAILED`, остались неразрешенные координаты, сработал лимит запросов,
обязательный фрагмент превысил бюджет, встретились исходники на языках без семантического бэкенда с кодом
`NO_SEMANTIC_BACKEND` для Java, Kotlin, Scala, Clojure, Elixir, Gleam, Ruby, PHP, C/C++, Zig, R, SQL, C# и Swift, либо
изменились CSS/HTML без браузерных, визуальных и a11y-отчетов с кодом `NO_VISUAL_EVIDENCE`); в остальных случаях
`SATISFIED`. Этот статус отражает достаточность собранного контекста, а не выполнение самого обязательства.

Типизированные операции (`sych_core::broker::Operation`, закрытое перечисление без произвольных полей): `read_span`,
`read_symbol`, `find_definition`, `find_references`, `find_implementations`, `find_callers`, `find_callees`,
`search_source` (только фиксированная подстрока, одна строка длиной до 200 символов, `git grep -F` по закрепленному дереву,
не дольше 5 с, иначе `FAILED` с причиной) и `read_evidence`. Выполненные семантические запросы помечаются `PARTIAL`; символ
вне измененных конструкций получает `UNSUPPORTED` (живые запросы к языковому серверу пока не подключены). Секретные пути не
читаются и не попадают в выдачу поиска.

## Контекст развёртывания и наблюдаемости

Для ревью изменений в репозиториях с файлами развёртывания, прав доступа или наблюдаемости (либо с явным маппингом
`deploy_context.services` в `.sych/config.yaml`, либо с удалёнными/переименованными метриками в диффе) Sych собирает
ограниченный `DeployContextFacts` строго из закреплённых Git-объектов (`HEAD`, `DIFF_BASE`, `TARGET_TIP`) и
импортированных CI-артефактов (`kubernetes_rendered`, `terraform_plan`) без учётных данных кластера:

- **Трёхуровневый маппинг пакетов на сервисы** ([ADR 0003](../adr/0003-deployment-and-observability-context.md)): сначала
  явные глобы `deploy_context.services` с целевой ветки, затем манифесты пакетов (`Cargo.toml`, `package.json`, `go.mod`,
  `pyproject.toml`, `catalog-info.yaml`) с ограниченной пропагацией общих библиотек через зависимости workspace и индекс
  SCIP на `HEAD`, затем конвенции директорий (`services/<x>`, `apps/<x>`, `cmd/<x>`) с защитой от общих имён и лимитом
  `max_services` (`SERVICE_FANOUT_TRUNCATED` при обрезке).
- **Нарезка по документам и правилам:** многодокументные YAML-манифесты Kubernetes, блоки Terraform, панели Grafana и
  общие файлы алертов (`PrometheusRule`, Alertmanager YAML, OpenSLO) нарезаются строго до совпавшего документа или
  правила, не пропуская несвязанные сервисы в пакеты и промпты.
- **Переименованные метрики → неизменённые алерты:** удалённые и переименованные метрики из ханков `DIFF_BASE`/`HEAD`
  ищутся по границам идентификатора в классифицированных observability-файлах на `HEAD`; неизменённые правила алертов
  попадают в `ContextBroker` с приоритетом `REFUTING`, а манифесты, RBAC (`ServiceAccount` → `RoleBinding`/`ClusterRoleBinding`
  → `Role`/`ClusterRole`, `NetworkPolicy`), IAM и мониторы сервиса — с приоритетом `SUPPORTING`.
- **Гигиена секретов:** пути `is_secret_path`, `*.tfvars`, `*.sops.*`, `*.enc.*`, `*secret*.y(a)ml`, документы
  Kubernetes `Secret`/`SealedSecret`/`SopsSecret`, значения `ConfigMap` и литеральные блоки `env[].value` исключаются из
  фрагментов и сводок (сохраняются только имена и явные пометки пропуска); `Redactor` дополнительно редактирует
  многострочные YAML-пары `name: <secret_key>\nvalue: <secret>` при рендеринге промпта.
- **Ревизия, переиспользование анализаторов `#246` и явные пробелы:** `DeployContextFacts` фиксирует `head_oid`,
  `diff_base_oid`, `target_tip_oid` и `blob_oid` каждого артефакта и порождает свидетельство `EvidenceKind::Infrastructure`
  (`sych-deploy-context`). Изменённые файлы переиспользуют уже собранные `LintFacts` из `#246` (`kubeconform`, `hadolint`,
  `shellcheck`, `arbitre`, `zizmor`) без повторного запуска; для прикреплённых неизменённых манифестов, Dockerfiles и
  скриптов при `--semantic on` и `deploy_context.run_analyzers: true` запускаются офлайн-анализаторы `kubeconform`,
  `hadolint` и `shellcheck`. Отсутствующие манифесты, права, контракты алертов, нерендеренные шаблоны
  (`UNRENDERED_MANIFEST_TEMPLATES`), неразмеченные пакеты (`DEPLOY_CONTEXT_UNMAPPED`) и граница снимка
  (`REPOSITORY_SNAPSHOT_ONLY`) фиксируются явно.

## Ограничения

- Любой выполненный семантический запрос имеет полноту `PARTIAL`: пустой ответ не доказывает отсутствия вызовов.
- Rust: build-скрипты, процедурные макросы и `cargo check` отключены; cargo работает офлайн. Сгенерированные и порожденные
  макросами элементы отсутствуют; предупреждение о состоянии rust-analyzer (например, недоступность метаданных sysroot в
  офлайне) записывается в ограничения. Анализируются фичи по умолчанию и целевая платформа хоста.
- Без `tooling.dependency_install` зависимости не устанавливаются: импорты пакетов npm и workspace не разрешаются, а их
  вызывающие стороны отсутствуют. Установка по lock-файлам yarn и npm пока не поддерживается.
- Состояние `error` у rust-analyzer (например, отсутствие тулчейна для cargo) дает `FAILED`, а не пустые ответы.
- Точка вызова занимает одну строку; если вызывающая конструкция длиннее лимита фрагмента, в пакет попадает только строка
  вызова. Вызываемая конструкция длиннее лимита фрагмента в пакет не включается, о чем делается запись в пробелах.
- Имена типов отбираются по заглавной первой букве (в Rust и TS), а не по семантике: константы в верхнем регистре тоже
  попадают в запросы, а типы со строчной буквы пропускаются.
- Чтение и запись: для невызываемого символа запрос `documentHighlight` в позиции каждой из первых 12 ссылок возвращает вид
  доступа `Read`/`Write`; остальные ссылки и ответы без указания вида попадают в `unresolved` обоих множеств. Сервер без
  `documentHighlightProvider` дает `UNSUPPORTED`. Механизм отслеживает обращения по имени в коде и не заменяет реестр
  эффектов.
- Офлайновый режим Rust без предзагрузки зависимостей: стандартная библиотека sysroot разрешается только если ее
  зависимости уже лежат в кеше cargo; иначе rust-analyzer выдает предупреждение о состоянии, а в диагностиках появляются
  ложные ошибки типов.
- Go: поддерживается только GOOS/GOARCH хоста без тегов сборки и с выключенным cgo; без установки зависимостей gopls не
  видит внешние модули; диагностики запрашиваются в режиме pull (`pullDiagnostics: true`) и включают ошибки компилятора,
  `vet` и встроенное в gopls подмножество `staticcheck` (настройка `staticcheck: true` со стилевыми правилами `ST` не
  включена); при неустановленных зависимостях они сводятся к ошибкам импорта. Вызовы через интерфейс и рефлексию фиксируются
  как `interface_call` и `dynamic_dispatch`, иерархия вызовов сквозь них не проходит.
- Факты CI только импортируются (см. [LOCAL_REVIEW.md](LOCAL_REVIEW.md)); JSON-вывод `cargo test` (нестабильный формат
  libtest) не поддерживается, исходы тестов читаются из JUnit.
- `rustup` может скачать тулчейн, указанный в `rust-toolchain.toml` проверяемого репозитория.
