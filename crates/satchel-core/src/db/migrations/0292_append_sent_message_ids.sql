-- Sent-copy jobs queued before they carried a Message-ID cannot be settled by
-- seeing the copy in Sent. The `append_sent_message_ids` data repair reads it
-- from each job's stored message.
INSERT OR IGNORE INTO app_settings (key, value, updated_at)
VALUES ('data_repair.append_sent_message_ids', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
