-- Subject-fallback threading runs inside the ingest write transaction and
-- filters by account and a date window. Without this index it searched
-- idx_messages_account_msgid (account_id=?) and sorted the account's matches.
CREATE INDEX IF NOT EXISTS idx_messages_account_date
ON messages(account_id, date, id);
