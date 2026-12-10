# Линтер схемы базы данных и моделей приложения

В Sych встроен детерминированный линтер схемы базы данных и моделей приложения для **PostgreSQL**, **MySQL** и **SQLite**.
Он проверяет структурную гигиену базы данных (ключи, индексы внешних ключей, дублирующиеся и префиксно-избыточные индексы, `NULL`
у булевых столбцов, узкие целочисленные ключи, обязательные столбцы вроде `tenant_id`) и сверяет схему БД с ORM-моделями приложения
(неотображенные объекты, обязательные поля поверх допускающих `NULL` столбцов, уникальные поля без уникальных индексов, связи
без внешних ключей, неподкрепленные ограничения `max_length` и значения перечислений).

Линтер запускается тремя способами:

1. **Автономный CLI** (`sych schema …`): локально или в CI, с выводом в текст, JSON, Markdown и SARIF 2.1.0, а также с формированием базового среза (`baseline`), сохраняющим комментарии.
2. **Подключаемая проверка внутри ревью** (`sych review` и сервер GitHub App): выключена по умолчанию (`schema_lint.enabled: false`), создает детерминированные замечания `DB-*`, наблюдения `ContextBroker`, блокирующие гейты `block_on` и поддерживает освобождения (`waivers`) даже при `--models fake`.
3. **HTTP API без сохранения состояния** (`GET /v1/schema/rules`, `POST /v1/schema/check`): проверяет снимок схемы и необязательный манифест моделей без обращения к живым базам данных и хранилищу.

## Автономный CLI

```sh
sych schema check --dsn postgres://readonly@localhost:5432/app
sych schema check --sql "migrations/postgres/*.sql" --dialect postgres --format sarif
sych schema check --snapshot db-snapshot.json --model-manifest models.json --format json
sych schema baseline --dsn sqlite://./app.db --config .sych/schema-lint.yaml
sych schema snapshot --dsn postgres://readonly@localhost:5432/app --output db-snapshot.json
sych schema extract --repo . --output models.json
sych schema rules [--dialect postgres|mysql|sqlite] [--format text|json]
sych schema explain fk-without-index
sych schema manifest-schema
```

| Подкоманда | Назначение |
|---|---|
| `sych schema check` | Проверить живую базу данных (`--dsn`), сохраненный снимок (`--snapshot`) или статические SQL-файлы (`--sql` либо автопоиск) по правилам и моделям приложения. |
| `sych schema baseline` | Дописать текущие замечания как точные исключения в `.sych/schema-lint.yaml` (`--config`), сохраняя комментарии и форматирование; повторные запуски идемпотентны (`--dry-run` печатает результат в stdout). |
| `sych schema snapshot` | Экспортировать нормализованный JSON-документ `DbSchemaSnapshot` из `--dsn` или статического SQL для артефактов CI либо `/v1/schema/check`. |
| `sych schema extract` | Экспортировать нормализованный JSON-документ `DbModelManifest` встроенными статическими ORM-экстракторами или локальным адаптером `--adapter`. |
| `sych schema rules` | Вывести все 18 встроенных правил с необязательной фильтрацией по `--dialect`. |
| `sych schema explain <RULE>` | Показать обоснование правила, способ исправления, допустимые исключения, параметры и диалекты (принимает `fk-without-index` или `DB-FK-WITHOUT-INDEX`). |
| `sych schema manifest-schema` | Вывести JSON Schema для `DbModelManifest`. |

### Коды выхода (`sych schema`)

| Код | Условие |
|---:|---|
| 0 | Проверка прошла без замечаний и без устаревших или истекших исключений (либо успешно завершилась команда, отличная от `check`) |
| 1 | `sych schema check` обнаружил хотя бы одно замечание, устаревшее или истекшее исключение |
| 2 | Некорректные флаги CLI, конфигурация, DSN, параметры разбора SQL или неизвестное правило |
| 3 | Сбой чтения живой базы данных, сбой внешнего адаптера или ошибка ввода-вывода |

## Источники схемы и моделей

### Источники схемы базы данных

- **Чтение живой БД в режиме только чтения (`--dsn`)**: подключается в режиме только чтения к PostgreSQL (`default_transaction_read_only=on`,
  `statement_timeout`), MySQL (`SET SESSION TRANSACTION READ ONLY`, `max_execution_time`) и SQLite
  (`read_only(true)`, `create_if_missing(false)`). Учетные данные всегда маскируются в текстах ошибок и логах.
- **Статическая реконструкция SQL DDL (`--sql` / автопоиск)**: офлайн разбирает файлы схемы и миграций SQL,
  запоминая файл и номер строки для каждой таблицы, столбца, индекса и внешнего ключа. Неразобранные или процедурные конструкции
  (например, блоки `DO $$ … $$`) никогда не игнорируются молча: они фиксируются в `limitations`.
- **Сохраненные и CI-снимки (`--snapshot`, `db_schema_snapshot`)**: переносимый JSON `DbSchemaSnapshot`, собранный командой
  `sych schema snapshot` в CI и импортированный через `--ci-facts` + `--ci-manifest` или `ci.expected_reports`.

### Источники моделей приложения

- **Встроенные статические ORM-экстракторы** (без выполнения кода; одинаково работают в локальном CLI и в серверном ревью поверх закрепленных
  Git-объектов):
  - Go: `gorm`, `bun`, `ent`
  - Prisma: `prisma` (`**/*.prisma`)
  - TypeScript: `drizzle`
  - Python: `sqlalchemy`, `django`
  - Rust: `diesel`, `seaorm`
- **Явный JSON-манифест (`--model-manifest` / `db_model_manifest`)**: версионированный `DbModelManifest`
  (`schema_version: 1`; на входе также принимается псевдоним `version: 1`). Точный контракт можно посмотреть командой
  `sych schema manifest-schema` или в файле [schemas/db-model-manifest.schema.json](../../schemas/db-model-manifest.schema.json).
- **Внешний CLI-адаптер (`--adapter <name>`, только в автономном локальном CLI)**: запускает `sych-schema-adapter-<name>` из
  `PATH` (с повторяемым флагом `--adapter-arg`) и читает JSON-документ `DbModelManifest` из stdout. Внешние адаптеры
  **никогда** не запускаются во время `sych review` и в серверном режиме.

## Встроенные правила

| Rule ID | Review ID | Категория | Диалекты | По умолчанию | Важность | Что проверяет |
|---|---|---|---|---|---|---|
| `table-without-primary-key` | `DB-TABLE-WITHOUT-PRIMARY-KEY` | database | pg, mysql, sqlite | on | high | У таблицы нет первичного ключа |
| `fk-without-index` | `DB-FK-WITHOUT-INDEX` | database | pg, mysql, sqlite | on | high | У столбцов внешнего ключа нет покрывающего нечастичного и непрефиксного индекса |
| `duplicate-index` | `DB-DUPLICATE-INDEX` | database | pg, mysql, sqlite | on | medium | Два индекса совпадают по определению |
| `prefix-redundant-index` | `DB-PREFIX-REDUNDANT-INDEX` | database | pg, mysql, sqlite | on | medium | Неуникальный индекс образует строгий левый префикс другого индекса с теми же порядком, методом и предикатом |
| `nullable-boolean` | `DB-NULLABLE-BOOLEAN` | database | pg, mysql, sqlite | on | low | Булев столбец допускает `NULL` |
| `narrow-key` | `DB-NARROW-KEY` | database | pg, mysql, sqlite | on | medium | Первичный ключ или целевой целочисленный ключ внешнего ключа уже 64 бит (`smallint`/`integer`) |
| `plain-tables` | `DB-PLAIN-TABLES` | model | pg, mysql, sqlite | on | medium | Таблица, столбец или внешний ключ БД отсутствует в модели приложения (поддерживается `options.ignore_tables`) |
| `required-column` | `DB-REQUIRED-COLUMN` | database | pg, mysql, sqlite | off | high | Требует обязательный столбец (например, `tenant_id`) через пять дочерних правил ниже (`options: {name, reference_table, reference_column, types, exclude_tables}`) |
| `required-column-missing` | `DB-REQUIRED-COLUMN-MISSING` | database | pg, mysql, sqlite | child | high | В таблице отсутствует настроенный обязательный столбец |
| `required-column-nullable` | `DB-REQUIRED-COLUMN-NULLABLE` | database | pg, mysql, sqlite | child | high | Настроенный обязательный столбец допускает `NULL` |
| `required-column-no-foreign-key` | `DB-REQUIRED-COLUMN-NO-FOREIGN-KEY` | database | pg, mysql, sqlite | child | high | У настроенного обязательного столбца нет внешнего ключа на `reference_table(reference_column)` |
| `required-column-no-leading-index` | `DB-REQUIRED-COLUMN-NO-LEADING-INDEX` | database | pg, mysql, sqlite | child | high | В таблице нет индекса, начинающегося с обязательного столбца |
| `required-column-unique-index` | `DB-REQUIRED-COLUMN-UNIQUE-INDEX` | database | pg, mysql, sqlite | child | high | Уникальный индекс не включает обязательный столбец или не начинается с него |
| `required-field-nullable-column` | `DB-REQUIRED-FIELD-NULLABLE-COLUMN` | model | pg, mysql, sqlite | on | high | Обязательное поле модели приложения сопоставлено со столбцом БД, допускающим `NULL` |
| `unique-field-without-unique-index` | `DB-UNIQUE-FIELD-WITHOUT-UNIQUE-INDEX` | model | pg, mysql, sqlite | on | high | У уникального поля модели приложения нет подходящего уникального индекса или первичного ключа |
| `relation-without-foreign-key` | `DB-RELATION-WITHOUT-FOREIGN-KEY` | model | pg, mysql, sqlite | on | high | У связи модели приложения нет подходящего внешнего ключа в БД |
| `max-length-not-enforced` | `DB-MAX-LENGTH-NOT-ENFORCED` | model | pg, mysql, sqlite | on | medium | Ограничение `max_length` из модели не подкреплено длиной типа столбца или ограничением `CHECK` |
| `enum-not-enforced` | `DB-ENUM-NOT-ENFORCED` | model | pg, mysql, sqlite | on | medium | Значения перечисления из модели не подкреплены типом `enum` в БД или ограничением `CHECK` |

Устаревшее исключение, которое больше не совпадает ни с одним активным замечанием, завершает автономную проверку с ошибкой, а в
режиме ревью порождает `DB-STALE-EXCLUSION`, чтобы закрытый технический долг удалялся из конфига и не маскировал будущие регрессии.
Исключение, у которого наступила дата пересмотра `expires_at`, перестает действовать: скрытое им замечание возвращается, автономная
проверка завершается с ошибкой, а в режиме ревью появляется `DB-EXPIRED-EXCLUSION` с правилом, объектом, причиной и датой.

## Конфигурация и исключения

Автономная команда `sych schema check` по умолчанию читает `.sych/schema-lint.yaml` (путь переопределяется флагом `--config PATH`):

```yaml
rules:
  nullable-boolean:
    enabled: false
  fk-without-index:
    severity: critical
  plain-tables:
    options:
      ignore_tables: ["schema_migrations", "_prisma_migrations"]
  required-column:
    enabled: true
    options:
      name: tenant_id
      reference_table: tenants
      reference_column: id
      exclude_tables: ["tenants", "schema_migrations"]

models:
  extractors: [auto]          # или явный список: [gorm, prisma, drizzle, ...], либо [none]

exclusions:
  - rule: fk-without-index
    object: public.events.fk_events_user_id
    reason: "Legacy backfill table; index scheduled in #412"
    expires_at: 2027-03-01T00:00:00Z   # необязательная дата пересмотра (RFC 3339)
```

Каждое исключение задает точную пару `(rule, object)` и непустую причину `reason`. Необязательное поле `expires_at` задает дату
пересмотра: с этого момента исключение перестает действовать и выводится как истекшее (`DB-EXPIRED-EXCLUSION`), пока его не удалят
или не назначат новую дату; исключение без этого поля не истекает. При подключении линтера к уже существующей базе данных
используйте `sych schema baseline`, чтобы зафиксировать текущие замечания; команда добавляет исключения без даты и не добавляет
повторно объект, для которого исключение уже есть, даже истекшее.

## Интеграция в конвейер ревью

Линтер схемы в `sych review` включается явно (`schema_lint.enabled: false` по умолчанию) и подчиняется модели доверенной
политики Sych: `.sych/config.yaml` и необязательный `.sych/schema-lint.yaml` (`policy.schema_lint_file`) читаются строго
из **вершины целевой ветки**, поэтому PR не может ослабить правила или скрыть нарушения новыми исключениями.

```yaml
# .sych/config.yaml (в целевой ветке)
schema_version: 1
policy:
  schema_lint_file: .sych/schema-lint.yaml   # необязательно; объединяется с правилами и исключениями внутри schema_lint
review:
  block_on:
    - DB-FK-WITHOUT-INDEX
    - DB-TABLE-WITHOUT-PRIMARY-KEY
schema_lint:
  enabled: true
  dialect: postgres                          # необязательная подсказка диалекта для статического SQL
  sql_paths: ["migrations/postgres/*.sql"]   # необязательные шаблоны; если не заданы, ищутся автоматически
  # ci_report: db-schema                     # необязательный ci.expected_reports[].id (format: db_schema_snapshot)
  # model_ci_report: db-models               # необязательный ci.expected_reports[].id (format: db_model_manifest)
  # connection: staging                      # необязательное подключение только для чтения из серверного sych.yaml
```

Порядок выбора источника схемы БД во время ревью:

1. Локальный флаг CLI `--db-dsn` (только в личном локальном режиме; автоматически включает линтер схемы на этот запуск, если не передан
   `--schema-lint off`) либо доверенное серверное подключение `schema_lint.connections.<name>`, на которое ссылается
   `schema_lint.connection`. Когда настроен живой источник БД, ошибка подключения или чтения не приводит к тихому откату на снимки CI или
   статический SQL, а фиксирует сбой цели и пробел `DB_SCHEMA_UNAVAILABLE`.
2. Привязанный артефакт CI `db_schema_snapshot` (`--ci-facts` + `--ci-manifest` локально либо `ci.expected_reports` с
   `format: db_schema_snapshot` на сервере).
3. Статическая реконструкция SQL DDL по закрепленным Git-объектам на **обеих** ревизиях (`diff_base` и `head`): в замечания `RuleViolation` превращаются только
   новые срабатывания (`NEW`), привнесенные изменением, тогда как существующий долг (`SAME`) и устраненные проблемы (`fixed`) остаются
   видны в `db_schema_facts` и в разделе Markdown `## Database schema`.

### Блокировка и освобождения

Каждое замечание несет `rule_id: DB-<UPPER_KEBAB>` (или `DB-STALE-EXCLUSION`, `DB-EXPIRED-EXCLUSION`), поэтому `review.block_on` работает с ними напрямую
(включая шаблоны вроде `DB-*`). Активные исключения для этого `rule_id` в `.sych/rules.yaml` или серверные освобождения, записанные
через `POST /v1/waivers`, понижают замечание до `IMPROVEMENT` с уровнем `LOW` и снимают блокировку, оставляя на виду само замечание и
причину освобождения.

### Серверные подключения только для чтения

Оператор может настроить именованные подключения к БД в режиме только чтения в доверенном `sych.yaml`:

```yaml
schema_lint:
  connections:
    staging:
      dsn_env: SYCH_STAGING_SCHEMA_DSN
      repositories: ["your-org/your-repo"]   # обязательно на сервере; пустой список запрещает доступ всем репозиториям
      timeout_seconds: 30
```

Репозиторий вне списка `repositories`, неизвестное имя подключения или отсутствующая переменная окружения фиксируют неуспешную
цель в `DbSchemaFacts` и пробел задачи `DB_SCHEMA_UNAVAILABLE` (покрытие `PARTIAL`) без раскрытия учетных данных из DSN.

## HTTP API без сохранения состояния

| Эндпоинт | Роль | Описание |
|---|---|---|
| `GET /v1/schema/rules` | `reader` | Возвращает список всех 18 встроенных правил (`SchemaRulesResponse`). |
| `POST /v1/schema/check` | `reader` | Проверяет `{schema_version, snapshot, manifest?, config?}` (`SchemaCheckRequest`) и возвращает `DbSchemaReport`. Состояние не сохраняет; отклоняет некорректные конфиги и манифесты с `400 INVALID_REQUEST` и никогда не подключается к живой базе данных. |
