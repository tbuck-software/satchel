-- Journal of "this and following" changes on server calendars (ADR 0028).
-- A row exists from before the first write until both halves are proven
-- settled. `halted` stops the automatic retries: 'attention' keeps the series
-- locked, 'stopped' and 'dismissed' (by the user) release it; dismissed rows
-- stay retrievable. A 'reverted' row only waits to be reported.
CREATE TABLE calendar_series_splits (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    calendar_ref TEXT NOT NULL,
    series_uid TEXT NOT NULL,
    next_uid TEXT,
    master_ref TEXT NOT NULL,
    next_ref TEXT,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    halted TEXT,
    original_seen TEXT NOT NULL DEFAULT 'unknown',
    next_seen TEXT NOT NULL DEFAULT 'unknown',
    -- When each half was last read from the server; NULL while it is not known.
    original_seen_at TEXT,
    next_seen_at TEXT,
    -- The first date of the new series, as an instant.
    split_at TEXT,
    plan_json TEXT NOT NULL,
    error_key TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_calendar_series_splits_locking
    ON calendar_series_splits(account_id, provider, calendar_ref, master_ref)
    WHERE state <> 'reverted' AND (halted IS NULL OR halted = 'attention');
