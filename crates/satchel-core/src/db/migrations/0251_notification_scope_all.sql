-- Scope "all" now reaches mail delivered outside the Inbox. Trigger only;
-- 0197 stays as shipped.
DROP TRIGGER IF EXISTS messages_notification_outbox_ai;

CREATE TRIGGER messages_notification_outbox_ai
AFTER INSERT ON messages
BEGIN
    INSERT OR IGNORE INTO notification_outbox (message_id, state, created_at, last_error)
    SELECT
        new.id,
        CASE WHEN reason IS NULL THEN 'pending' ELSE 'dismissed' END,
        datetime('now'),
        reason
    FROM (
        SELECT CASE
            WHEN julianday(COALESCE(new.received_at, new.date)) IS NOT NULL
                 AND julianday(COALESCE(new.received_at, new.date)) < julianday(watermark, '-1 day')
                THEN '__skip__'
            WHEN COALESCE(new.is_sent, 0) <> 0
                THEN 'filter_own_sent: is_sent'
            WHEN COALESCE(new.is_draft, 0) <> 0
                THEN 'filter_own_sent: is_draft'
            WHEN NOT EXISTS (
                    SELECT 1 FROM accounts a
                    WHERE a.id = new.account_id
                      AND a.kind = 'email'
                      AND a.is_active = 1)
                THEN 'filter_account_inactive: ' || new.account_id
            WHEN NOT EXISTS (
                    SELECT 1 FROM folders f
                    WHERE f.id = new.folder_id
                      AND f.account_id = new.account_id
                      AND LOWER(COALESCE(f.folder_type, '')) = 'inbox')
                 AND NOT (
                    -- Scope "all": mail filed straight into another folder
                    -- (a server rule) also notifies. Gmail labels are copies
                    -- of one message, not delivery targets, and a copy of a
                    -- message that already has a notification is not a second
                    -- arrival.
                    COALESCE((SELECT scope FROM notification_overrides WHERE subject_id = new.account_id),
                             (SELECT LOWER(TRIM(value)) FROM app_settings WHERE key = 'notifications.scope'),
                             'inbox') = 'all'
                    AND EXISTS (
                        SELECT 1 FROM folders f
                        JOIN accounts a ON a.id = f.account_id
                        WHERE f.id = new.folder_id
                          AND f.account_id = new.account_id
                          AND a.provider <> 'gmail'
                          AND LOWER(COALESCE(f.folder_type, '')) NOT IN
                              ('trash', 'spam', 'junk', 'drafts', 'sent', 'archive', 'outbox')
                          AND LOWER(f.name) NOT LIKE '%trash%' AND LOWER(f.name) NOT LIKE '%deleted%'
                          AND LOWER(f.name) NOT LIKE '%spam%' AND LOWER(f.name) NOT LIKE '%junk%'
                          AND LOWER(f.name) NOT LIKE '%sent%' AND LOWER(f.name) NOT LIKE '%draft%'
                          AND LOWER(f.name) NOT LIKE '%archiv%')
                    AND NOT EXISTS (
                        SELECT 1 FROM messages sibling
                        JOIN notification_outbox o ON o.message_id = sibling.id
                        WHERE sibling.account_id = new.account_id
                          AND sibling.id <> new.id
                          AND COALESCE(new.message_id_header, '') <> ''
                          AND sibling.message_id_header = new.message_id_header))
                THEN 'filter_not_inbox: ' || COALESCE(
                        (SELECT COALESCE(NULLIF(f.folder_type, ''), f.full_path)
                         FROM folders f WHERE f.id = new.folder_id),
                        new.folder_id)
            WHEN EXISTS (
                    SELECT 1 FROM accounts a
                    WHERE a.id = new.account_id
                      AND LOWER(TRIM(new.from_address)) = LOWER(TRIM(a.email)))
                THEN 'filter_own_sent: ' || new.from_address
            WHEN COALESCE((
                    SELECT LOWER(TRIM(value)) FROM app_settings
                    WHERE key = 'notifications.enabled'), 'true')
                 NOT IN ('1', 'true', 'yes')
                THEN 'setting_disabled: notifications.enabled'
            WHEN COALESCE((
                    SELECT LOWER(TRIM(value)) FROM app_settings
                    WHERE key = 'notifications.scope'), 'inbox') = 'off'
                THEN 'setting_disabled: notifications.scope=off'
            WHEN julianday(COALESCE(new.received_at, new.date)) IS NULL
                THEN 'filter_no_date: ' || COALESCE(new.received_at, new.date, '(missing)')
            WHEN julianday(COALESCE(new.received_at, new.date)) < julianday(watermark)
                THEN 'filter_too_old: ' || COALESCE(new.received_at, new.date, '') || ' < ' || watermark
            ELSE NULL
        END AS reason
        FROM (
            SELECT COALESCE(
                NULLIF((SELECT COALESCE(a.incoming_effects_cutoff, a.last_sync_at)
                        FROM accounts a WHERE a.id = new.account_id), ''),
                datetime('now', '-15 minutes')
            ) AS watermark
        )
    )
    WHERE reason IS NULL OR reason <> '__skip__';
END;
