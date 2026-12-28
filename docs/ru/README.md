<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../brand/lockup-transparent-light.png" />
    <img src="../brand/lockup-transparent-dark.png" alt="Sych" width="420" />
  </picture>
</p>

# Документация

## Работа с Sych

- [LOCAL_REVIEW.md](LOCAL_REVIEW.md): локальные команды `review`, `show` и `explain`, форматы вывода и коды возврата.
- [CONFIG.md](CONFIG.md): `sych.yaml` и `.sych/*`, наборы правил по профилям, освобождения (waivers), пути к секретам и маскирование.
- [DEPLOYMENT.md](DEPLOYMENT.md): модель развёртывания `.sych/deploy.yaml`, матрица переходов и правила `MIG-*`.

## Как это устроено

- [ANALYSIS.md](ANALYSIS.md): модельные проходы ревью (оценка обязательств, поиск дефектов, аудит рисков, верификатор) и замеры качества.
- [MODELS.md](MODELS.md): провайдеры моделей и подписки, маршрутизация по ролям, бюджеты и журнал расходов.
- [SEMANTIC.md](SEMANTIC.md): закреплённые языковые серверы и линтеры, семантические факты и их кэш.
- [ARCHITECTURE.md](ARCHITECTURE.md): ревью архитектуры: шесть проверок структуры, модель на базе SCIP для каждого языка,
  полнота и сравнение изменений с базой диффа.
- [DB_SCHEMA.md](DB_SCHEMA.md): встроенный линтер схем БД и приложения (`sych schema`, включаемые проверки при ревью,
  PostgreSQL/MySQL/SQLite, статический SQL, экстракторы ORM и API `/v1/schema`).
- [STORAGE.md](STORAGE.md): PostgreSQL и SQLite, контентно-адресуемые артефакты, сроки хранения, сборка мусора и резервное копирование.

## Запуск сервера

- [SERVER.md](SERVER.md): GitHub App, допуск запусков, планировщик, свидетельства из CI, публикация, API `/v1`, эксплуатация и
  [саморевью этого репозитория](SERVER.md#саморевью-bondianosych).
- [RUNTIME_WORKERS.md](RUNTIME_WORKERS.md): воспроизводимые шаблоны сред выполнения, пулы изолированных воркеров,
  руководство оператора (регистрация, дренирование, отзыв, очистка, отключение) и отчёт о пилотном прогоне на двух воркерах.

## Справочник

- [adr/](adr/): архитектурные решения (ADR).
- [examples/](../examples/): сохранённые примеры вывода (локальное ревью, контекстные пакеты, семантические факты) и конфигурация сервера.
- [brand/](brand/README.md): логотип, иконки, аватары и цвета.
- [../../schemas/](../../schemas/): схемы JSON Schema и OpenAPI, сгенерированные из Rust DTO.
