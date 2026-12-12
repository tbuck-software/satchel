INSERT OR IGNORE INTO restored_rule_accounts (account_id)
SELECT account_id FROM managesieve_accounts WHERE enabled = 1;
