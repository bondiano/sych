-- Reproducible runtime environment templates, isolated workers, and fenced check assignments (#372).

CREATE TABLE execution_workers (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    profiles_json TEXT NOT NULL,
    platforms_json TEXT NOT NULL,
    capacity INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('ACTIVE', 'DRAINING', 'REVOKED')),
    last_heartbeat_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER,
    revoked_by TEXT,
    revoked_reason TEXT
);

CREATE INDEX execution_workers_by_tenant ON execution_workers (tenant_id, state);

CREATE TABLE runtime_environment_templates (
    tenant_id TEXT NOT NULL,
    access_scope TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    recipe_name TEXT NOT NULL,
    platform TEXT NOT NULL,
    image TEXT NOT NULL,
    seed TEXT,
    state TEXT NOT NULL CHECK (state IN ('READY', 'INVALIDATED', 'EXPIRED')),
    reuse_count INTEGER NOT NULL,
    prep_duration_ms INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, access_scope, environment_id)
);

CREATE INDEX runtime_env_templates_by_expiry ON runtime_environment_templates (state, expires_at);

CREATE TABLE check_assignments (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    access_scope TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES runs (id),
    change_id INTEGER REFERENCES changes (id),
    generation INTEGER NOT NULL,
    parent_job_id INTEGER REFERENCES jobs (id),
    parent_lease_epoch INTEGER NOT NULL,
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
    lease_epoch INTEGER NOT NULL,
    lease_until INTEGER,
    deadline INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    max_attempts INTEGER NOT NULL,
    result_json TEXT,
    error TEXT,
    created_at INTEGER NOT NULL,
    finished_at INTEGER
);

CREATE INDEX check_assignments_by_run ON check_assignments (run_id, state);
CREATE INDEX check_assignments_by_change ON check_assignments (change_id);
CREATE INDEX check_assignments_by_parent_job ON check_assignments (parent_job_id);
CREATE INDEX check_assignments_by_worker ON check_assignments (worker_id, state);
CREATE INDEX check_assignments_claimable ON check_assignments (tenant_id, state, deadline, created_at);
CREATE INDEX check_assignments_expiry ON check_assignments (state, lease_until, deadline);
