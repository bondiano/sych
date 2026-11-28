-- Supporting indexes for foreign keys in the storage schema (`fk-without-index`).
-- `sqlx::migrate!` sends each migration file in one multi-statement PostgreSQL simple-query
-- transaction where `CREATE INDEX CONCURRENTLY` is rejected by PostgreSQL; `lock_timeout`
-- and `statement_timeout` bound any lock wait instead.
-- squawk-ignore-file require-concurrent-index-creation
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';

CREATE INDEX IF NOT EXISTS audit_events_by_repository ON audit_events (repository_id, id);
CREATE INDEX IF NOT EXISTS change_intents_by_change ON change_intents (change_id);
CREATE INDEX IF NOT EXISTS change_intents_by_first_inbox ON change_intents (first_inbox_id);
CREATE INDEX IF NOT EXISTS change_intents_by_last_inbox ON change_intents (last_inbox_id);
CREATE INDEX IF NOT EXISTS changes_by_repository ON changes (repository_id);
CREATE INDEX IF NOT EXISTS feedback_by_change ON feedback (change_id, id);
CREATE INDEX IF NOT EXISTS feedback_by_finding ON feedback (finding_id, id);
CREATE INDEX IF NOT EXISTS findings_by_predecessor ON findings (predecessor_id);
CREATE INDEX IF NOT EXISTS publication_operations_by_run ON publication_operations (run_id);
CREATE INDEX IF NOT EXISTS suggestion_decisions_by_repository ON suggestion_decisions (repository_id);
CREATE INDEX IF NOT EXISTS waivers_by_repository ON waivers (repository_id);
