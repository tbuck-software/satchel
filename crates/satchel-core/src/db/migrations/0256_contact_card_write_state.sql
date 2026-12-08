-- Write-back state of a card: what the server last sent (to patch it rather
-- than rebuild it), a delete that is waiting for the server, and the identity
-- a create carries before its first request so an uncertain outcome can be
-- found again instead of repeated.
ALTER TABLE contact_cards ADD COLUMN remote_raw TEXT;
-- upsert | delete
ALTER TABLE contact_cards ADD COLUMN pending_op TEXT NOT NULL DEFAULT 'upsert';
-- changed | deleted: what the server did while this device had a change queued
ALTER TABLE contact_cards ADD COLUMN conflict_kind TEXT;
ALTER TABLE contact_cards ADD COLUMN create_key TEXT;
ALTER TABLE contact_cards ADD COLUMN create_sent_at TEXT;
ALTER TABLE contact_cards ADD COLUMN synced_at TEXT;
