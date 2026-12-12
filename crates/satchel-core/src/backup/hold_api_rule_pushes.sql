-- A disabled account can still have a removal or an unconfirmed create.
INSERT OR IGNORE INTO restored_rule_accounts (account_id)
SELECT account_id FROM provider_rule_accounts;
