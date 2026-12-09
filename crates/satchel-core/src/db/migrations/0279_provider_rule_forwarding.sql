-- Forwarding in provider rules (ADR 0031).
--
-- `server_forward_ack` is the forward action (`forward:addr`) the person
-- confirmed may run at the provider; a different one has to be confirmed anew.
ALTER TABLE rules ADD COLUMN server_forward_ack TEXT;

-- Gmail: the verified forwarding addresses the last sync read (JSON list).
ALTER TABLE provider_rule_accounts ADD COLUMN forwarding_addresses TEXT;

-- When a forward of a rule could run at the provider, so Satchel does not send
-- the same mail again. `until` stays NULL while it may still run there.
CREATE TABLE IF NOT EXISTS provider_rule_forwards (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    rule_id TEXT NOT NULL,
    to_address TEXT NOT NULL,
    trigger_type TEXT NOT NULL,
    trigger_config TEXT NOT NULL,
    remote_id TEXT,
    -- The create this record was written for (`provider_rule_links.attempt_id`).
    attempt_id TEXT,
    since TEXT NOT NULL,
    until TEXT
);
CREATE INDEX IF NOT EXISTS idx_provider_rule_forwards_rule
    ON provider_rule_forwards(account_id, rule_id);

-- The forwarding rule the provider refused (its fingerprint); not sent again
-- until the rule changes or the person asks.
ALTER TABLE provider_rule_links ADD COLUMN forward_refused TEXT;

-- Which record of provider forwards kept Satchel from forwarding a message: a
-- definite refusal of that create lets the message go out from here after all.
ALTER TABLE rule_forwards ADD COLUMN provider_forward_id INTEGER;
