-- Reminders a phone's alarm service accepted ahead of time. `installation`
-- keeps a restored backup from speaking for another phone's alarms.
CREATE TABLE calendar_reminder_schedule (
    installation TEXT NOT NULL,
    id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    occurrence_at TEXT NOT NULL,
    minutes INTEGER NOT NULL,
    fire_at TEXT NOT NULL,
    PRIMARY KEY (installation, id)
);
CREATE INDEX idx_calendar_reminder_schedule_fire ON calendar_reminder_schedule(fire_at);
