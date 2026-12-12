-- Old clients copied the source generation to the destination before RENAME.
-- Release that proof in the same transaction that removes the live action.
-- ?1 selects one failed action for discard. Restore leaves it NULL to cover
-- every action about to be archived.
WITH legacy_renames AS MATERIALIZED (
    SELECT q.account_id, json_extract(q.payload, '$.to_path') AS destination
    FROM sync_queue q JOIN accounts a ON a.id = q.account_id
    WHERE lower(a.provider) = 'imap'
      AND q.action_type = 'remote_mutation'
      AND q.status IN ('pending', 'scheduled', 'sending', 'failed')
      AND (?1 IS NULL OR (q.id = ?1 AND q.status = 'failed'))
      AND (CASE WHEN json_valid(q.payload) THEN json_extract(q.payload, '$.kind') END) = 'rename_folder'
      AND CASE WHEN json_valid(q.payload) THEN
            json_type(q.payload, '$.to_path') = 'text'
            AND json_extract(q.payload, '$.to_path') <> ''
            AND json_extract(q.payload, '$.imap_rename') IS NULL
          END
)
UPDATE folders AS f SET uidvalidity = NULL
WHERE f.account_id IN (SELECT account_id FROM legacy_renames)
  AND f.uidvalidity IS NOT NULL AND EXISTS (
    SELECT 1 FROM legacy_renames r
    WHERE r.account_id = f.account_id
      AND (r.destination IN (f.full_path, f.remote_id)
           OR instr(f.full_path, r.destination || '/') = 1
           OR instr(f.full_path, r.destination || '.') = 1
           OR instr(f.remote_id, r.destination || '/') = 1
           OR instr(f.remote_id, r.destination || '.') = 1)
);
