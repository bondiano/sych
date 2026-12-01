-- Per-rule model spend of completed review runs, kept after retention prunes results so high-cost
-- prompt rules in `.sych/rules.yaml` can be surfaced for graduation to deterministic `check:`.
CREATE TABLE run_rule_usage (
    run_id TEXT NOT NULL REFERENCES runs (id),
    rule_id TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cost_known_micro_usd INTEGER NOT NULL,
    reference_micro_usd INTEGER NOT NULL,
    unknown_cost_attempts INTEGER NOT NULL,
    PRIMARY KEY (run_id, rule_id)
);
