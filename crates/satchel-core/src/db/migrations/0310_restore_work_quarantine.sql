-- Historical provider writes from copied profiles. The live queue has no
-- path back to these rows, and can reuse an action id for a fresh operation.
CREATE TABLE IF NOT EXISTS restored_sync_actions (
    archive_id INTEGER PRIMARY KEY,
    queue_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    action_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    status TEXT NOT NULL,
    retry_count INTEGER,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_restored_sync_actions_queue_id ON restored_sync_actions(queue_id);
CREATE INDEX IF NOT EXISTS idx_restored_sync_actions_account ON restored_sync_actions(account_id);
-- The original queue permits a missing account id. Preserve those historical
-- rows too, while making account deletion erase all copies for that account.
CREATE TRIGGER IF NOT EXISTS restored_sync_actions_purge_account
AFTER DELETE ON accounts
BEGIN
    DELETE FROM restored_sync_actions WHERE account_id = OLD.id;
END;

-- Both server-rule services can derive new pushes from restored settings.
-- Keep those settings and history intact until the person reviews them.
CREATE TABLE IF NOT EXISTS restored_rule_accounts (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE
);

-- A recurring sweep can re-create an archived move when its pending folder
-- is cleared. Keep copied rules on hold until they are explicitly saved.
CREATE TABLE IF NOT EXISTS restored_sweep_rules (
    rule_id TEXT PRIMARY KEY NOT NULL REFERENCES sender_sweep_rules(id) ON DELETE CASCADE
);
