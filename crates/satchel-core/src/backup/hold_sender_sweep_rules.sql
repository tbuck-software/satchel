INSERT OR IGNORE INTO restored_sweep_rules (rule_id)
SELECT id FROM sender_sweep_rules;
