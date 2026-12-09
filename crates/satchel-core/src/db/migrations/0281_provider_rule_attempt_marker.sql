-- The display name, unique per attempt, that a create sent to Outlook. A new
-- rule carrying it proves that a lost create landed. NULL where the provider
-- has no field for it (Gmail).
ALTER TABLE provider_rule_links ADD COLUMN attempt_marker TEXT;
