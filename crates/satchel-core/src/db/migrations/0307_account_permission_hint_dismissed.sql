-- Optional permissions whose "grant more" hint was dismissed, space-separated.
ALTER TABLE accounts ADD COLUMN permission_hint_dismissed TEXT NOT NULL DEFAULT '';
