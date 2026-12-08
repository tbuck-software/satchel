-- Per-subject notification overrides (an account today, a feed later) and the
-- global VIP sender list. NULL columns inherit the global setting.
CREATE TABLE notification_overrides (
    subject_id TEXT PRIMARY KEY,
    enabled INTEGER,
    scope TEXT CHECK (scope IS NULL OR scope IN ('all', 'inbox', 'vip', 'off')),
    sound INTEGER,
    updated_at TEXT NOT NULL
);

CREATE TRIGGER notification_overrides_account_ad
AFTER DELETE ON accounts
BEGIN
    DELETE FROM notification_overrides WHERE subject_id = old.id;
END;

CREATE TABLE vip_senders (
    sender_email TEXT PRIMARY KEY,
    created_at TEXT NOT NULL
);
