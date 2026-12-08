-- How many mailboxes the From header named, counted at ingest. Providers keep
-- only the first address, so a notification's inline Reply must know that
-- there was exactly one. NULL means unknown; older mail is not backfilled.
ALTER TABLE messages ADD COLUMN from_mailbox_count INTEGER;
