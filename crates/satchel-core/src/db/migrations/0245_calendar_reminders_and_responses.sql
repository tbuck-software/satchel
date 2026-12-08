-- Reminders of an event as a JSON array of minutes before its start (0 = at
-- the start). NULL means the provider said nothing yet, `[]` no reminder.
ALTER TABLE calendar_events ADD COLUMN reminders_json TEXT;

-- The account's own answer to an event it attends, as the provider reports
-- it (accepted, declined, tentative, needsAction). NULL: nothing to answer.
ALTER TABLE calendar_events ADD COLUMN response_status TEXT;

-- Outlook calendars resume from a delta link, so rows mirrored before these
-- columns keep NULL until their calendar is listed again. The
-- `calendar_resync_reminders` repair forgets the cursors once; Google and
-- CalDAV mirrors are rewritten on every sync already.
INSERT OR IGNORE INTO app_settings (key, value, updated_at)
VALUES ('data_repair.calendar_resync_reminders', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
