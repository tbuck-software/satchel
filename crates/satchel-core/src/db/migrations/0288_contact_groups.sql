-- Google contact groups as last listed, and the groups each card is in (by
-- resource name). Cards pulled before this get theirs with the next pull.
CREATE TABLE IF NOT EXISTS contact_groups (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    resource_name TEXT NOT NULL,
    name TEXT NOT NULL,
    is_system INTEGER NOT NULL DEFAULT 0,
    etag TEXT,
    PRIMARY KEY (account_id, resource_name)
);

ALTER TABLE contact_cards ADD COLUMN contact_groups TEXT NOT NULL DEFAULT '[]';
