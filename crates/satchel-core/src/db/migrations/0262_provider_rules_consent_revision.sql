-- Server rules on API accounts, part two.
--
-- `revision` counts the writes to a link: a sync writes a row only if the
-- revision it read is still current, so a decision the person made while it
-- ran is never overwritten. `destinations` are the folders the confirmed
-- provider copy files mail into (JSON list of folder ids); `attempt_destinations`
-- the same for a create that may have landed. Mail arriving
-- is matched against these, not against the rule as it reads now.
ALTER TABLE provider_rule_links ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE provider_rule_links ADD COLUMN destinations TEXT;
ALTER TABLE provider_rule_links ADD COLUMN attempt_destinations TEXT;

-- When the person confirmed that Gmail matches `from` on its own terms for
-- this account. Nothing is uploaded to a Gmail account before.
ALTER TABLE provider_rule_accounts ADD COLUMN gmail_matching_ack_at TEXT;
