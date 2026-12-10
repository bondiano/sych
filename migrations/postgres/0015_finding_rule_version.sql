-- The version of the rule that produced a finding, from its run's policy: rule suggestions count
-- only the findings of a rule's current version. NULL for findings recorded before.
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';

ALTER TABLE findings ADD COLUMN IF NOT EXISTS rule_version BIGINT;
