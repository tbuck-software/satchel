-- Only sends, rule forwards and Sent copies have an individual restore
-- review flow. Park everything else outside the live queue, including failed
-- actions that Retry All or startup would otherwise put back in circulation.
CREATE TEMP TABLE copied_sync_action_ids (id TEXT PRIMARY KEY);
INSERT INTO copied_sync_action_ids
SELECT id FROM sync_queue
WHERE status IN ('pending', 'scheduled', 'sending', 'failed')
  AND (action_type <> 'blocked_sender_diagnostic' OR status <> 'failed')
  AND action_type NOT IN ('send_message', 'rule_forward')
  AND NOT (action_type = 'remote_mutation'
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END IS 'append_sent');

INSERT INTO restored_sync_actions
    (queue_id, account_id, action_type, payload, status, retry_count, last_error,
     created_at, updated_at, archived_at)
SELECT id, account_id, action_type, payload, status, retry_count, last_error,
       created_at, updated_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM sync_queue WHERE id IN (SELECT id FROM copied_sync_action_ids);

DELETE FROM sync_queue WHERE id IN (SELECT id FROM copied_sync_action_ids);
DROP TABLE copied_sync_action_ids;
