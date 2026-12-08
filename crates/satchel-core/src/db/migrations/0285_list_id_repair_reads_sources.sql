-- The `list_id` data repair now reads stored sources too and fills
-- `provider_size`. Run it from the start again, also where it is half done.
INSERT INTO app_settings (key, value, updated_at)
VALUES ('data_repair.list_id', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
ON CONFLICT(key) DO UPDATE SET value = '', updated_at = excluded.updated_at;
