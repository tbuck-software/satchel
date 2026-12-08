-- Schema only. A claimed reminder is marked delivered once the notification
-- went out, so a crash in between is retried instead of lost; the partial
-- indexes let the due query look at the reminder window only.
ALTER TABLE calendar_reminder_log ADD COLUMN delivered_at TEXT;
CREATE INDEX idx_calendar_events_reminder_start ON calendar_events(starts_at, id)
    WHERE reminders_json IS NOT NULL AND reminders_json NOT IN ('[]', '');
CREATE INDEX idx_calendar_invites_start ON calendar_invites(starts_at, id)
    WHERE rsvp_status IN ('accepted', 'tentative');
