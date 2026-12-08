-- Fill `from_mailbox_count` (and the list headers) of mail stored before 0251
-- from its stored source, so a notification's inline Reply can be offered.
INSERT OR IGNORE INTO app_settings (key, value, updated_at)
VALUES ('data_repair.reply_headers', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
