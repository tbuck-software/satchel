-- Journal of "this and following" changes on server calendars (ADR 0028).
-- A row exists from before the first write until both halves are settled; a
-- 'reverted' row only waits to be reported.
CREATE TABLE calendar_series_splits (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    series_uid TEXT NOT NULL,
    next_uid TEXT,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    plan_json TEXT NOT NULL,
    error_key TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_calendar_series_splits_open
    ON calendar_series_splits(account_id, provider, series_uid)
    WHERE state <> 'reverted';
