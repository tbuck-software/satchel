-- Server-side rules on API accounts: Gmail filters and Outlook inbox rules.
--
-- `enabled` is the person's wish; a sync (a queued `server_rules_sync` row)
-- brings the server to it. `generation` counts the changes asked for, so a
-- change made while a sync runs is not lost; `synced_generation` is the
-- newest one a finished sync started from. `foreign_rules` is what the last
-- sync found that Satchel does not own. `confirmed_order` is the order of
-- Satchel's copies (and of stopping rules ahead of them) the last sync left.
CREATE TABLE IF NOT EXISTS provider_rule_accounts (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0,
    synced_generation INTEGER NOT NULL DEFAULT 0,
    last_sync_at TEXT,
    last_error TEXT,
    foreign_rules TEXT NOT NULL DEFAULT '[]',
    confirmed_order TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL
);

-- One row per rule and account that has, or is about to get, a server copy.
-- The row outlives the local rule until the copy is confirmed gone.
-- `remote_id` is set only for a copy Satchel created and saw confirmed, or
-- adopted from a create whose answer was lost. `attempt_*` records a create
-- that may have landed: the ids the provider held before it and what was
-- sent, so only a new, matching rule is ever taken for it. `conflict` is
-- `drifted` (the copy changed on the provider), `restore` (the person asked
-- for Satchel's version back) or `unresolved` (more than one new rule matches
-- the attempt) or `released` (the person stopped managing it here: no copy,
-- and none until the rule is chosen anew).
CREATE TABLE IF NOT EXISTS provider_rule_links (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    rule_id TEXT NOT NULL,
    remote_id TEXT,
    fingerprint TEXT NOT NULL DEFAULT '',
    last_error TEXT,
    attempt_before TEXT,
    attempt_canonical TEXT,
    conflict TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (account_id, rule_id)
) WITHOUT ROWID;
