-- The version of the rule that produced a finding, from its run's policy: rule suggestions count
-- only the findings of a rule's current version. NULL for findings recorded before.
ALTER TABLE findings ADD COLUMN rule_version INTEGER;
