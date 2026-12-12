-- A permanent delete already removed the local message. After holding the
-- write, Graph's saved delta cursor would skip the unchanged server copy.
-- Enumerate only those folders again, keeping all other sync history.
WITH affected AS MATERIALIZED (
    SELECT DISTINCT q.account_id, json_extract(r.value, '$.source_folder') AS folder
    FROM sync_queue q
    JOIN accounts a ON a.id = q.account_id AND a.provider = 'outlook'
    CROSS JOIN json_each(CASE WHEN json_valid(q.payload) THEN q.payload END, '$.refs') r
    WHERE q.action_type = 'remote_mutation'
      AND q.status IN ('pending', 'scheduled', 'sending', 'failed')
      AND CASE WHEN json_valid(q.payload) THEN json_extract(q.payload, '$.kind') END = 'delete'
      AND r.type = 'object'
)
UPDATE accounts
SET sync_state = json_set(sync_state, '$.cursors', (
    SELECT json_group_object(c.key, c.value) FROM json_each(accounts.sync_state, '$.cursors') c
    WHERE NOT EXISTS (
        SELECT 1 FROM affected d
        WHERE d.account_id = accounts.id AND (d.folder IS NULL OR d.folder = c.key)
    )
))
WHERE id IN (SELECT account_id FROM affected)
  AND CASE WHEN json_valid(sync_state) THEN json_type(sync_state, '$.cursors') END = 'object';
