-- Server-side rules on API accounts: Gmail filters and Outlook inbox rules.
--
-- `enabled` is the person's wish; a sync (a queued `server_rules_sync` row)
-- brings the server to it. `generation` counts the changes asked for, so a
-- change made while a sync runs is not lost; `synced_generation` is the
-- newest one a finished sync started from. `forward_addresses` (Gmail: the
-- verified forwarding addresses) and `foreign_rules` (rules the server holds
-- that Satchel did not create) are what the last sync read.
CREATE TABLE IF NOT EXISTS provider_rule_accounts (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0,
    synced_generation INTEGER NOT NULL DEFAULT 0,
    last_sync_at TEXT,
    last_error TEXT,
    forward_addresses TEXT NOT NULL DEFAULT '[]',
    foreign_rules TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL
);

-- One row per rule and account that has, or is about to get, a server copy.
-- The row outlives the local rule until the server copy is confirmed gone.
-- `forward_*` records a forward the server may run, from the first attempt to
-- create it until its removal is confirmed: the local engine leaves such a
-- forward to the server (ADR 0025, like ADR 0019 for Sieve).
CREATE TABLE IF NOT EXISTS provider_rule_links (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    rule_id TEXT NOT NULL,
    remote_id TEXT,
    fingerprint TEXT NOT NULL DEFAULT '',
    last_error TEXT,
    forward_to TEXT,
    forward_trigger_type TEXT,
    forward_trigger_config TEXT,
    forward_since TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, rule_id)
) WITHOUT ROWID;
