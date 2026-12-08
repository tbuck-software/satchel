-- Reminders handed to a phone's alarm service ahead of time. A row whose
-- `fire_at` has passed tells the in-process worker not to post it again.
CREATE TABLE calendar_reminder_schedule (
    event_id TEXT NOT NULL,
    occurrence_at TEXT NOT NULL,
    minutes INTEGER NOT NULL,
    fire_at TEXT NOT NULL,
    PRIMARY KEY (event_id, occurrence_at, minutes)
);
CREATE INDEX idx_calendar_reminder_schedule_fire ON calendar_reminder_schedule(fire_at);
