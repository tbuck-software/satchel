-- `list:` search and size filters.
--
-- `list_id` holds the List-Id of mailing-list mail, taken from the header at
-- ingest (lowercased, inside the angle brackets). `provider_size` is the size
-- a provider reports without an extra request (Gmail sizeEstimate, IMAP
-- RFC822.SIZE, POP3 message length); search uses it when no source size is
-- stored. Both are NULL until a message is synced again; the list ids of rows
-- whose headers are already stored are filled by the `list_id` data repair.
ALTER TABLE messages ADD COLUMN list_id TEXT;
ALTER TABLE messages ADD COLUMN provider_size INTEGER;

INSERT OR IGNORE INTO app_settings (key, value, updated_at)
VALUES ('data_repair.list_id', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
