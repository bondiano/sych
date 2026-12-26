-- Persistent kept regression scenarios (#362) and immutable summary item numbering.

ALTER TABLE publication_operations ADD COLUMN summary_items TEXT;

CREATE TABLE kept_checks (
    id INTEGER PRIMARY KEY,
    check_id TEXT NOT NULL UNIQUE,
    tenant_id TEXT NOT NULL,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    access_scope TEXT NOT NULL,
    dedup_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('ACTIVE', 'RETIRED')),
    title TEXT NOT NULL,
    profile_name TEXT NOT NULL,
    profile_image_digest TEXT NOT NULL,
    scenario_json TEXT NOT NULL,
    scope_paths_json TEXT NOT NULL,
    source_change_id INTEGER REFERENCES changes (id),
    source_change_number INTEGER,
    source_head_oid TEXT NOT NULL,
    source_base_oid TEXT NOT NULL,
    source_run_id TEXT NOT NULL REFERENCES runs (id),
    source_result_id TEXT NOT NULL,
    source_finding_id TEXT NOT NULL,
    source_fingerprint TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    retired_by TEXT,
    retired_reason TEXT,
    retired_at INTEGER
);

CREATE UNIQUE INDEX kept_checks_active_dedup
    ON kept_checks (tenant_id, repository_id, dedup_key)
    WHERE state = 'ACTIVE';

CREATE INDEX kept_checks_by_repository ON kept_checks (tenant_id, repository_id, state);
CREATE INDEX kept_checks_by_repo_fk ON kept_checks (repository_id);
CREATE INDEX kept_checks_by_source_change ON kept_checks (source_change_id);
CREATE INDEX kept_checks_by_source_run ON kept_checks (source_run_id);
