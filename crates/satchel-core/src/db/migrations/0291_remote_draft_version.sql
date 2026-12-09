-- The version of a server draft Satchel last saw or wrote (Gmail message id,
-- IMAP `uidvalidity:uid`, Outlook etag). Deletes are guarded by it. NULL until
-- the draft is synced or uploaded again, or when an upload did not report it.
ALTER TABLE messages ADD COLUMN remote_draft_version TEXT;
