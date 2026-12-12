-- Older provider settings were saved before the remote request succeeded.
ALTER TABLE vacation_settings ADD COLUMN remote_confirmed INTEGER NOT NULL DEFAULT 0;
