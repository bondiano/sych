-- Reproducible runtime environment templates, isolated workers, and fenced check assignments (#372).
-- `sqlx::migrate!` sends each migration file in one multi-statement PostgreSQL simple-query
-- transaction where `CREATE INDEX CONCURRENTLY` is rejected by PostgreSQL; these indexes are
-- created on the brand-new empty tables under bounded lock and statement timeouts.
-- squawk-ignore-file require-concurrent-index-creation
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';

CREATE TABLE IF NOT EXISTS execution_workers (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    profiles_json TEXT NOT NULL,
    platforms_json TEXT NOT NULL,
    capacity BIGINT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('ACTIVE', 'DRAINING', 'REVOKED')),
    last_heartbeat_at BIGINT NOT NULL,
    created_by TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    revoked_at BIGINT,
    revoked_by TEXT,
    revoked_reason TEXT
);

CREATE INDEX IF NOT EXISTS execution_workers_by_tenant ON execution_workers (tenant_id, state);

CREATE TABLE IF NOT EXISTS runtime_environment_templates (
    tenant_id TEXT NOT NULL,
    access_scope TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    recipe_name TEXT NOT NULL,
    platform TEXT NOT NULL,
    image TEXT NOT NULL,
    seed TEXT,
    state TEXT NOT NULL CHECK (state IN ('READY', 'INVALIDATED', 'EXPIRED')),
    reuse_count BIGINT NOT NULL,
    prep_duration_ms BIGINT NOT NULL,
    created_at BIGINT NOT NULL,
    last_used_at BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, access_scope, environment_id)
);

CREATE INDEX IF NOT EXISTS runtime_env_templates_by_expiry ON runtime_environment_templates (state, expires_at);

CREATE TABLE IF NOT EXISTS check_assignments (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    access_scope TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES runs (id),
    change_id BIGINT REFERENCES changes (id),
    generation BIGINT NOT NULL,
    parent_job_id BIGINT REFERENCES jobs (id),
    parent_lease_epoch BIGINT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('DIFF_BASE', 'HEAD', 'TARGET_TIP')),
    commit_oid TEXT NOT NULL,
    scenario_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    platform TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    input_digest TEXT NOT NULL,
    seed TEXT,
    payload_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('QUEUED', 'CLAIMED', 'ACCEPTED', 'FAILED', 'CANCELLED', 'EXPIRED')),
    worker_id TEXT REFERENCES execution_workers (id),
    lease_epoch BIGINT NOT NULL,
    lease_until BIGINT,
    deadline BIGINT NOT NULL,
    attempts BIGINT NOT NULL,
    max_attempts BIGINT NOT NULL,
    result_json TEXT,
    error TEXT,
    created_at BIGINT NOT NULL,
    finished_at BIGINT
);

CREATE INDEX IF NOT EXISTS check_assignments_by_run ON check_assignments (run_id, state);
CREATE INDEX IF NOT EXISTS check_assignments_by_change ON check_assignments (change_id);
CREATE INDEX IF NOT EXISTS check_assignments_by_parent_job ON check_assignments (parent_job_id);
CREATE INDEX IF NOT EXISTS check_assignments_by_worker ON check_assignments (worker_id, state);
CREATE INDEX IF NOT EXISTS check_assignments_claimable ON check_assignments (tenant_id, state, deadline, created_at);
CREATE INDEX IF NOT EXISTS check_assignments_expiry ON check_assignments (state, lease_until, deadline);
