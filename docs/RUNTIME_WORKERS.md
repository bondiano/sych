# Reproducible Runtime Environments and Isolated Workers

Remote execution offloads targeted runtime checks from the review control plane onto a separate pool of isolated
workers while preserving the exact authorization, redaction, and comparison boundaries of the local Docker path
(Issue `#372`). Remote dispatch is **off by default**: the local execution path continues to run unchanged without
a worker pool.

## Architecture and trust boundary

1. **Approved target-branch recipes only.** Environment recipes live under `.sych/environments/<name>.yaml` on the
   trusted target branch (`TARGET_TIP`). Neither pull-request text nor a recipe added or edited on a PR branch is
   ever read or trusted. Each recipe must target an enabled, operator-approved profile in trusted `sych.yaml`.
2. **Immutable `EnvironmentId`.** Each environment is identified by a canonical SHA-256 digest (`EnvironmentId`)
   computed from the approved recipe, digest-pinned container image (`image@sha256:...`), resolved dependency input
   digests (such as lockfiles), platform, fixture seed, and isolation resource limits (`memory_mb`, `cpu_millis`,
   `pids`, `timeout_seconds`). Changing any of those inputs produces a new `EnvironmentId` and invalidates cached
   templates.
3. **Clean scoped templates and disposable trials.** Templates are cached by `(tenant_id, access_scope, environment_id)`
   after clean preparation and service readiness checks. Each trial materializes its revision (`DIFF_BASE` or `HEAD`)
   alongside a fresh writable copy of the template and discards all mutable state on completion.
4. **No incompatible comparisons.** If `DIFF_BASE` and `HEAD` resolve to different `EnvironmentId`s, Sych refuses to
   compare them and records an explicit `ENVIRONMENT_INCOMPATIBLE` coverage gap.
5. **Control-plane credential isolation.** GitHub App keys, installation tokens, webhook secrets, model API keys,
   and review decisions stay on the control-plane server. Workers authenticate strictly with per-worker bearer tokens
   stored only as SHA-256 hashes, receive secret-free `AssignmentPayload` documents, and submit bounded, redacted
   `AssignmentResultEnvelope` documents validated against the active lease epoch, current generation, commit, side,
   scenario, input digest, and `EnvironmentId`.
6. **Fork refusal first.** Pull requests from forks are refused with `EXECUTION_REFUSED` before any environment
   preparation or assignment dispatch occurs.

## Configuration

### Trusted server configuration (`sych.yaml`)

```yaml
execution:
  enabled: true
  allowed_profiles: [orders-check]
  profiles:
    orders-check:
      image: alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc
      executable: /usr/local/bin/orders-check
      args: ["--mode=verify"]
      timeout_seconds: 60
      report: runtime_observation
      compare_base: true
      structured_observations: true
      seed: orders-seed-v1
      environment_recipe: orders-db
      platform: linux/amd64
  remote_dispatch:
    enabled: true
    lease_seconds: 60
    assignment_timeout_seconds: 300
    max_attempts: 2
    max_concurrent_per_tenant: 8
    max_dispatches_per_run: 16
    max_result_bytes: 1048576
    template_ttl_seconds: 3600
    worker_heartbeat_timeout_seconds: 90
    fallback_to_local: false
```

When `remote_dispatch` is omitted (the default), serialized `Execution` policy snapshots are byte-for-byte identical
to prior versions and checks run locally via `DockerRunner`.

### Approved target-branch recipe (`.sych/environments/orders-db.yaml`)

```yaml
schema_version: 1
name: orders-db
profile_name: orders-check
platform: linux/amd64
dependency_inputs:
  - deps.lock
prepare_steps:
  - kind: seed_fixture
    target: fixtures/orders.sqlite
    schema_path: fixtures/schema.sql
    seed_path: fixtures/seed.sql
services:
  - name: orders-sqlite
    kind: sqlite
    readiness_probe: fixtures/orders.sqlite
    readiness_timeout_seconds: 15
seed: orders-seed-v1
template_ttl_seconds: 3600
```

## Operator guide

All worker administration endpoints require a maintainer API client with access to every repository in the tenant
(`operator`) and an `Idempotency-Key` header on mutations. Every lifecycle action is recorded in `audit_events`.

### Registering a worker

```sh
curl -X POST https://sych.example/v1/admin/workers \
  -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" \
  -H "Idempotency-Key: register-worker-1" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "worker-alpha",
    "profiles": ["orders-check"],
    "platforms": ["linux/amd64"],
    "capacity": 2
  }'
```

The `201 Created` response returns a one-time worker bearer token (`sychw_...`). Store it in the worker host's
secret store. The control plane persists only its SHA-256 digest and never displays the token again.

Inspect pool state, active assignments, and cached templates:

```sh
curl -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" https://sych.example/v1/admin/workers
curl -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" https://sych.example/v1/admin/assignments
curl -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" https://sych.example/v1/admin/environments
```

### Worker protocol endpoints

Workers authenticate only with `Authorization: Bearer <worker-token>` and are strictly confined to their own tenant:

- `POST /v1/worker/heartbeat` — refreshes liveness and advertised profiles, platforms, and capacity.
- `POST /v1/worker/assignments/claim` — claims one queued assignment matching tenant, active run/generation, profile,
  platform, and worker capacity.
- `POST /v1/worker/assignments/{assignment_id}/renew` — extends a held lease fenced by `lease_epoch`.
- `POST /v1/worker/assignments/{assignment_id}/result` — submits redacted evidence validated against the exact
  assignment, lease epoch, and generation. At most one result is accepted per assignment.
- `POST /v1/worker/assignments/{assignment_id}/fail` — reports setup or execution failure; retryable failures requeue
  until `max_attempts` or `deadline`.

### Draining a worker

Drain a worker before host maintenance or image rotation so it finishes claimed checks without taking new ones:

```sh
curl -X POST "https://sych.example/v1/admin/workers/$WORKER_ID/drain" \
  -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" \
  -H "Idempotency-Key: drain-worker-alpha" \
  -H "Content-Type: application/json" \
  -d '{"reason": "planned host upgrade"}'
```

Wait until `GET /v1/admin/assignments` shows no `CLAIMED` rows owned by `$WORKER_ID`, then stop the worker process.

### Revoking a worker

Revoke a compromised or unresponsive worker immediately:

```sh
curl -X POST "https://sych.example/v1/admin/workers/$WORKER_ID/revoke" \
  -H "Authorization: Bearer $SYCH_OPERATOR_TOKEN" \
  -H "Idempotency-Key: revoke-worker-alpha" \
  -H "Content-Type: application/json" \
  -d '{"reason": "host decommissioned"}'
```

Revocation atomically marks the worker `REVOKED`, bumps `lease_epoch` on all its `CLAIMED` assignments, requeues
eligible assignments (or marks expired ones `EXPIRED`), and rejects every subsequent call from that token with
`403 WORKER_REVOKED`.

### Cleanup and reclamation

- **Lease and template reaping:** `Engine::reap_once` runs every 15 seconds, requeuing assignments whose leases
  expired while attempts and deadline allow, expiring exhausted assignments, and marking stale
  `runtime_environment_templates` as `EXPIRED`.
- **Worker disk cache:** Workers reclaim expired on-disk template directories via `TemplateCache::reclaim_expired`
  and discard every trial workspace automatically when the trial completes or aborts.
- **Database retention:** Daily `Storage::prune_records` deletes terminal `check_assignments` older than 30 days
  and `EXPIRED`/`INVALIDATED` `runtime_environment_templates` past `expires_at`.

### Failure diagnosis

Every infrastructure or authorization failure surfaces as an explicit coverage gap rather than a false pass:

| Gap code | Meaning | Operator action |
| --- | --- | --- |
| `REMOTE_CAPACITY_UNAVAILABLE` | No active worker with fresh heartbeat matches the profile/platform, or tenant/run quota was reached. | Check `GET /v1/admin/workers` heartbeats/states and `max_concurrent_per_tenant` / `max_dispatches_per_run`. |
| `ENVIRONMENT_SETUP_FAILED` | Approved target-branch recipe is missing/invalid, a dependency input is missing, or fixture/service readiness failed. | Verify `.sych/environments/<name>.yaml` on the target branch and inspect the assignment `error` field. |
| `ENVIRONMENT_INCOMPATIBLE` | `DIFF_BASE` and `HEAD` resolved to different `EnvironmentId`s (for example, changed dependencies or platform). | Expected when dependencies diverge across base and head; Sych refuses to compare mismatched environments. |
| `ASSIGNMENT_TIMED_OUT` | Assignment exceeded `assignment_timeout_seconds` or `max_attempts` after worker loss. | Check worker host health, lease renewal logs, and `timeout_seconds` / `assignment_timeout_seconds`. |
| `ASSIGNMENT_CANCELLED` | Parent run was cancelled or superseded by a newer push. | Normal under rapid pushes; late workers receive `409 STALE_ASSIGNMENT`. |
| `ASSIGNMENT_EVIDENCE_REJECTED` | Worker returned mismatched identity, stale epoch, oversized payload (`413`), or control-plane secret. | Inspect worker build version, `max_result_bytes`, and audit logs. |
| `EXECUTION_REFUSED` | Fork PR, disabled execution, or unapproved/revoked profile. | Expected policy boundary; forks never run. |

### Disabling remote execution

To return immediately to local execution without deleting worker registrations or historical assignments:

1. Set `execution.remote_dispatch.enabled: false` (or remove the `remote_dispatch` block) in `sych.yaml`.
2. Restart `sych serve`.
3. Optionally drain or revoke idle workers via `/v1/admin/workers/{id}/drain` or `/revoke`.

## Two-worker pilot report

The two-worker pilot is implemented as a reproducible integration benchmark in
`crates/sych-app/tests/runtime_workers/ac5_pilot.rs` (`ac5_two_worker_pilot_benchmark`).

### Workload and setup

- **Representative service:** `orders-check` structured runtime observation profile comparing `DIFF_BASE` and `HEAD`
  pricing logic against a disposable SQLite fixture database (`orders` table created from `fixtures/schema.sql`,
  seeded from `fixtures/seed.sql`, verified with `PRAGMA quick_check`).
- **Topology:** Control-plane HTTP server (`axum` + SQLite storage) with two independent workers (`pilot-worker-1`,
  `pilot-worker-2`, capacity 1 each) polling `/v1/worker/assignments/claim` every 5 ms and submitting redacted
  `AssignmentResultEnvelope`s over loopback HTTP, compared against local single-host execution using the same
  `TemplateCache` and fixture preparer.
- **Reproduce locally:**

```sh
cargo test --locked --all-features -p sych-app --test runtime_workers \
  ac5_two_worker_pilot_benchmark -- --nocapture
```

### Measured results

| Mode | Cold end-to-end (2 sides) | Warm end-to-end (2 sides) | Warm speedup | Notes |
| --- | --- | --- | --- | --- |
| Local execution (`remote_dispatch` off) | 69 ms | 29 ms | -58% (2.38x faster) | Zero queue/HTTP overhead; single-host resource footprint. |
| Two-worker remote pool (`pilot-worker-1` + `pilot-worker-2`) | 79 ms | 56 ms | -29% (1.41x faster) | ~10 ms cold / ~27 ms warm dispatch, polling (5 ms tick), and HTTP validation overhead over local; base and head executed on isolated disposable DB copies with unmutated template reuse. |

### Findings and readiness recommendation

1. **Template caching dominates lightweight setup cost:** Warm template reuse cut local execution time by 58%
   (69 ms to 29 ms) and remote two-worker execution time by 29% (79 ms to 56 ms) while keeping the cached SQLite
   template verified clean (`2` seeded rows untouched across trials).
2. **Dispatch overhead is small and bounded:** HTTP claiming, lease fencing, redaction, and envelope validation
   added ~10-27 ms on loopback, which is negligible for real multi-second test and service workloads while isolating
   CPU, memory, and disk pressure off the review control plane.
3. **Failure and authorization invariants hold:** Lease loss reaping, duplicate submission rejection, cancellation,
   superseding push fencing, cross-tenant isolation, worker revocation, fork refusal, and target-branch recipe pinning
   all passed automated verification in `crates/sych-app/tests/runtime_workers.rs`.
4. **Rollout guidance:** Keep `remote_dispatch` disabled by default for single-host deployments; enable it per
   high-concurrency tenant starting with two workers per profile/platform before expanding pool size.
