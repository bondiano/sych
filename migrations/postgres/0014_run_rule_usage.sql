-- Per-rule model spend of completed review runs, kept after retention prunes results so high-cost
-- prompt rules in `.sych/rules.yaml` can be surfaced for graduation to deterministic `check:`.
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';

CREATE TABLE IF NOT EXISTS run_rule_usage (
    run_id TEXT NOT NULL REFERENCES runs (id),
    rule_id TEXT NOT NULL,
    attempts BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL,
    cost_known_micro_usd BIGINT NOT NULL,
    reference_micro_usd BIGINT NOT NULL,
    unknown_cost_attempts BIGINT NOT NULL,
    PRIMARY KEY (run_id, rule_id)
);
