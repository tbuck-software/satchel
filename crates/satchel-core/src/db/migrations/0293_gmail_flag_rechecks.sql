-- Messages whose remote read/star state a concurrent local change kept from
-- applying. They are looked up again on their own, so the Gmail history cursor
-- does not wait for them.
CREATE TABLE IF NOT EXISTS gmail_flag_rechecks (
    account_id TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_attempt_at TEXT,
    PRIMARY KEY (account_id, remote_id)
);
