-- Keep pending task edits as local work. Reset the remote mirror's version
-- so the next pull reads the current server copy even if its ETag is unchanged.
INSERT INTO restored_sync_actions
    (queue_id, account_id, action_type, payload, status, retry_count, created_at, updated_at, archived_at)
SELECT tasks.id, task_lists.account_id, 'task_' || tasks.pending_op,
    json_object('list_id', tasks.list_id, 'uid', tasks.uid, 'remote_id', tasks.remote_id,
                'remote_version', tasks.remote_version, 'retry_at', tasks.push_retry_at),
    'pending', tasks.push_failures, tasks.created_at, tasks.updated_at,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM tasks JOIN task_lists ON task_lists.id = tasks.list_id
WHERE tasks.pending_op IS NOT NULL AND delete_confirmed_at IS NULL
  AND task_lists.account_id IS NOT NULL;

INSERT OR IGNORE INTO task_lists (id, provider, created_at, updated_at)
SELECT 'tasks-local-default', 'local', datetime('now'), datetime('now')
WHERE EXISTS (SELECT 1 FROM tasks WHERE pending_op IN ('create', 'update')
    OR (pending_op = 'delete' AND remote_id IS NULL AND delete_confirmed_at IS NULL));

INSERT INTO tasks (id, list_id, uid, title, notes, due_at, due_tz, start_at, rrule,
    recurrence, reminder_at, reminded_at, priority, completed_at, thread_id,
    message_id, advanced_from, created_at, updated_at)
SELECT 'task-restore-' || lower(hex(randomblob(16))), 'tasks-local-default',
    uid, title, notes, due_at, due_tz, start_at, rrule, recurrence, reminder_at,
    reminded_at, priority, completed_at, thread_id, message_id, advanced_from, created_at, updated_at
FROM tasks WHERE pending_op IN ('create', 'update') AND remote_id IS NOT NULL;

UPDATE tasks SET list_id = 'tasks-local-default', remote_version = NULL, remote_payload = NULL,
    pending_op = NULL, push_failures = 0, push_retry_at = NULL
WHERE pending_op IS NOT NULL AND remote_id IS NULL AND delete_confirmed_at IS NULL;

UPDATE tasks SET pending_op = NULL, push_failures = 0, push_retry_at = NULL, remote_version = NULL
WHERE pending_op IS NOT NULL AND delete_confirmed_at IS NULL;
