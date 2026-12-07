-- Reminders already shown, so a restart or an overlapping pass never shows
-- one twice. `occurrence_at` is the start of the occurrence the reminder
-- belongs to; rows older than a day are pruned by the reminder worker.
CREATE TABLE calendar_reminder_log (
    event_id TEXT NOT NULL,
    occurrence_at TEXT NOT NULL,
    minutes INTEGER NOT NULL,
    shown_at TEXT NOT NULL,
    PRIMARY KEY (event_id, occurrence_at, minutes)
);
CREATE INDEX idx_calendar_reminder_log_shown ON calendar_reminder_log(shown_at);
