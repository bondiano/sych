-- Repository-level tracked findings across merged pull requests and later verification (#365).

ALTER TABLE changes ADD COLUMN merge_commit_sha TEXT;
ALTER TABLE changes ADD COLUMN merged_at INTEGER;

CREATE TABLE tracked_findings (
    id INTEGER PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    access_scope TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('OPEN', 'RESOLVED', 'OBSOLETE', 'ACCEPTED_RISK')),
    category TEXT NOT NULL,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    rule_id TEXT,
    rule_version INTEGER,
    path TEXT,
    start_line INTEGER,
    end_line INTEGER,
    first_change_id INTEGER NOT NULL REFERENCES changes (id),
    first_change_number INTEGER,
    first_run_id TEXT NOT NULL REFERENCES runs (id),
    first_finding_id TEXT NOT NULL,
    first_finding_row_id INTEGER REFERENCES findings (id),
    first_head_sha TEXT NOT NULL,
    first_merge_commit_sha TEXT,
    first_evidence_json TEXT NOT NULL,
    first_seen_at INTEGER NOT NULL,
    last_checked_at INTEGER NOT NULL,
    last_checked_run_id TEXT REFERENCES runs (id),
    last_checked_change_id INTEGER REFERENCES changes (id),
    last_checked_change_number INTEGER,
    last_check_outcome TEXT NOT NULL,
    last_check_reason TEXT,
    proposed_fix_change_id INTEGER REFERENCES changes (id),
    proposed_fix_change_number INTEGER,
    proposed_fix_run_id TEXT REFERENCES runs (id),
    proposed_fix_basis TEXT,
    proposed_fix_at INTEGER,
    resolved_change_id INTEGER REFERENCES changes (id),
    resolved_change_number INTEGER,
    resolved_run_id TEXT REFERENCES runs (id),
    resolved_head_sha TEXT,
    resolved_merge_commit_sha TEXT,
    resolved_basis TEXT,
    resolved_evidence_json TEXT NOT NULL,
    resolved_at INTEGER,
    accepted_by TEXT,
    accepted_reason TEXT,
    accepted_at INTEGER,
    updated_at INTEGER NOT NULL,
    UNIQUE (tenant_id, repository_id, access_scope, target_branch, fingerprint)
);

CREATE INDEX tracked_findings_by_scope_state
    ON tracked_findings (tenant_id, repository_id, target_branch, state, id);
CREATE INDEX tracked_findings_by_repo_fk ON tracked_findings (repository_id);
CREATE INDEX tracked_findings_by_first_change_fk ON tracked_findings (first_change_id);
CREATE INDEX tracked_findings_by_first_run_fk ON tracked_findings (first_run_id);
CREATE INDEX tracked_findings_by_first_finding_fk ON tracked_findings (first_finding_row_id);
CREATE INDEX tracked_findings_by_last_checked_run_fk ON tracked_findings (last_checked_run_id);
CREATE INDEX tracked_findings_by_last_checked_change_fk ON tracked_findings (last_checked_change_id);
CREATE INDEX tracked_findings_by_proposed_fix_change_fk ON tracked_findings (proposed_fix_change_id);
CREATE INDEX tracked_findings_by_proposed_fix_run_fk ON tracked_findings (proposed_fix_run_id);
CREATE INDEX tracked_findings_by_resolved_change_fk ON tracked_findings (resolved_change_id);
CREATE INDEX tracked_findings_by_resolved_run_fk ON tracked_findings (resolved_run_id);

CREATE TABLE tracked_finding_observations (
    id INTEGER PRIMARY KEY,
    tracked_finding_id INTEGER NOT NULL REFERENCES tracked_findings (id),
    kind TEXT NOT NULL CHECK (
        kind IN (
            'MERGED_OPEN',
            'REOBSERVED_MERGED',
            'CHECKED_OPEN',
            'PROPOSED_FIX',
            'RESOLVED',
            'OBSOLETE',
            'ACCEPTED_RISK'
        )
    ),
    source_kind TEXT NOT NULL CHECK (
        source_kind IN ('MERGED_PR', 'OPEN_PR', 'PROJECT_REVIEW', 'RISK_ACCEPTANCE')
    ),
    dedup_key TEXT NOT NULL,
    change_id INTEGER REFERENCES changes (id),
    change_number INTEGER,
    run_id TEXT REFERENCES runs (id),
    finding_id TEXT,
    finding_row_id INTEGER REFERENCES findings (id),
    head_sha TEXT,
    merge_commit_sha TEXT,
    rule_version INTEGER,
    outcome TEXT NOT NULL,
    reason TEXT NOT NULL,
    actor TEXT,
    evidence_json TEXT NOT NULL,
    at INTEGER NOT NULL,
    UNIQUE (tracked_finding_id, dedup_key)
);

CREATE INDEX tracked_finding_obs_by_change_fk ON tracked_finding_observations (change_id);
CREATE INDEX tracked_finding_obs_by_run_fk ON tracked_finding_observations (run_id);
CREATE INDEX tracked_finding_obs_by_finding_fk ON tracked_finding_observations (finding_row_id);
