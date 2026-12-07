-- The paperclip treated `cid:part1` as shown when the body only referenced
-- `cid:part10`. The `attachment_cid_boundary_flags` repair recomputes it.
INSERT OR IGNORE INTO app_settings(key, value, updated_at)
VALUES ('data_repair.attachment_cid_boundary_flags', '', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
