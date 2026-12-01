# Модель развертывания

Файл `.sych/deploy.yaml` (путь задается в `policy.deployment_file`) описывает выкатку одного окружения по декларации его
владельца. Sych никогда не выводит эти сведения из Git: `diff_base` и `target_tip` не отражают развернутую версию. Каждое утверждение записывается как
`{value, source}`; утверждение с пустым `source` считается необъявленным. Неизвестные поля отклоняются. Схемы:
[deployment-model](../../schemas/deployment-model.schema.json), [transition-matrix](../../schemas/transition-matrix.schema.json).

```yaml
schema_version: 1
environment: staging
owner: payments
initial_versions:
  value:
    app_image: ghcr.io/acme/orders@sha256:…      # что реально запущено
    source_commit: "<40-hex commit it was built from>"
    schema_phase: expanded
    supported_clients: ["web >= 2026.10.01", "billing-consumer v3"]
  source: argocd app orders-staging, 2026-10-20
order: {value: [schema, app, frontend, jobs], source: deploy/README.md}
mixed_versions: {value: true, source: "rolling update, maxSurge 1"}
downtime: {value: false, source: SLO doc}
compatibility_window: {value: 14d, source: frontend release policy}
backfill: {value: "batched, checkpointed by id", source: jobs/backfill.go}
contract: {value: "drop after backfill gate + 14d", source: RFC-31}
recovery: {value: roll_forward_repair, source: runbook RB-12}   # compatible_rollback | roll_forward_repair | restore_replay | other
excluded_states:
  - {value: old_frontend_new_backend, source: "server-rendered, no long-lived tabs"}
observed: {value: "backfill done up to id 120000", source: "staging job log, 2026-10-20"}   # необязательно
```

## Матрица переходов

Строится по модели ([`deploy::matrix`](../../crates/sych-core/src/deploy.rs)); каждое состояние ниже считается
достижимым, если его не исключает ограничение с указанным источником. Отсутствие описания никогда не переводит состояние в `NOT_APPLICABLE`.

| Состояние | Что должно выполняться |
|---|---|
| `old_app_expanded_schema` | старые читатели и писатели продолжают работать |
| `mixed_apps` | данные, API и события остаются совместимыми между версиями (исключается при `mixed_versions: false` с источником) |
| `old_frontend_new_backend` | заявленный контракт старого клиента поддерживается |
| `partial_backfill_concurrent_writes` | свежие данные не теряются и обрабатываются оба представления |
| `backfill_retry` | фоновое дозаполнение (`backfill`) идемпотентно или корректно возобновляется |
| `contract_phase` | старый путь больше не нужен в пределах окна совместимости |
| `recovery_after_new_writes` | восстановленная версия обрабатывает фактическое состояние данных |

## Что указывает владелец окружения

Необъявленные поля попадают в `missing_inputs`; зависящие от них обязательства остаются со статусом `UNKNOWN`, а не связанное с ними
статическое ревью не блокируется.

| Пробел | Входные данные владельца |
|---|---|
| `ENVIRONMENT_OWNER` | `environment`, `owner` |
| `INITIAL_VERSION_UNKNOWN` | `initial_versions` с источником |
| `BUILD_SOURCE_UNKNOWN` | `app_image` вместе с его `source_commit` |
| `ORDER_UNKNOWN` | порядок `order` для `schema/app/frontend/jobs` |
| `COMPATIBILITY_WINDOW_UNKNOWN` | `compatibility_window` |
| `RECOVERY_UNKNOWN` | способ восстановления `recovery` |
| `EXTERNAL_CONSUMERS_UNKNOWN` | `supported_clients`: поиск по текущему репозиторию не доказывает безопасность удаления поля |

СУБД, фреймворк миграций и семантика контроллера (блокировки, транзакции, порядок применения) относятся к предпосылкам, которые
выбирает владелец; Sych их не подбирает и оставляет вне подтвержденной области проверки до появления профиля для конкретной СУБД.

## Правила миграций

Общие правила `MIG-*` активируются на путях `**/migrations/**`, `**/migrate/**` и `**/*.sql` и привязываются к
матрице переходов. У каждого из них установлен `evaluation_mode: PLAN_REVIEW`: оцениваются предложенный порядок шагов и механизмы, гарантирующие его
предусловия (например, гейт завершения `backfill`); статус `SUPPORTED` означает условную корректность плана,
а не то, что дозаполнение или дренаж уже выполнены. Режим `OBSERVED_TRANSITION` требует свидетельства фактического
состояния окружения: обязательства переключает в него только запись `observed` с источником в `deploy.yaml` (то, о чем сообщает само окружение, например до какого идентификатора дошел `backfill`),
и тогда критерий требует оценивать изменение относительно этого зафиксированного состояния. План никогда не
заменяет наблюдение.

**Контекст.** Для каждой измененной миграции Sych сканирует DDL, затрагивающий существующий код (`DROP`/`RENAME`/`ALTER`/
`ADD COLUMN`, `DROP TABLE`, `RENAME TO`), и ищет имя таблицы или столбца в обеих ревизиях репозитория (не более
20 совпадений на сторону вне путей миграций): на стороне базы находятся читатели и писатели старого приложения, на стороне `head` находятся читатели и писатели
нового. Найденные позиции добавляются в ссылки на код у обязательства, чтобы ревьюер их видел, а в `limitations` указываются число совпадений
и оговорка о том, что внешние потребители вне репозитория не искались. Более ранние миграции тоже учитываются (они задают изменяемую схему); выражение `ADD [CONSTRAINT …] CHECK (col …)` читается как
изменение столбца `col`. Каждое совпадение приводится с контекстом до 12 строк вокруг него в границах файла, чтобы оценщик видел
функцию целиком, а не одну совпавшую строку. Все сведения от владельца (порядок выкатки, смешанные версии, окно совместимости, `backfill`,
фаза сжатия схемы, способ восстановления вместе с источниками) входят в критерии приемки каждого миграционного обязательства: оценщик проверяет
изменение по ним, а не запрашивает их заново. Сама матрица передается как производное свидетельство
(`sych-transition-matrix`, вид `contract`), на которое ссылается каждое миграционное обязательство.

| Правило | Покрываемые состояния выкатки | Обязательные входные данные владельца |
|---|---|---|
| `MIG-COMPAT` | `old_app_expanded_schema`, `mixed_apps`, `old_frontend_new_backend` | нет |
| `MIG-RESTART` | `partial_backfill_concurrent_writes`, `backfill_retry` | нет |
| `MIG-CONTRACT` | `contract_phase` | окно совместимости, поддерживаемые клиенты и потребители |
| `MIG-RECOVERY` | `recovery_after_new_writes` | способ восстановления |

Достижимые состояния становятся критериями приемки обязательства. Если все состояния правила исключены ограничениями с
источниками, обязательство получает статус `NOT_APPLICABLE` с этими источниками в качестве основания. Отсутствие обязательных для правила входных данных
переводит его в `UNKNOWN` с кодом `DEPLOYMENT_INPUT_MISSING` и именем пробела; остальные недостающие поля перечисляются в
`limitations`. Обратная миграция или старый образ не считаются доказательством восстановления: критерий восстановления проверяет,
справляется ли выбранный способ с данными, записанными уже после изменения.
