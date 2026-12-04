-- Keep the draft and all of its local attachments available for rollback,
-- but hide it from readers while a durable discard intent owns this revision.
-- The existing IMAP action key also covers upgrades with a nonempty outbox.
CREATE VIEW pending_draft_discards AS
SELECT m.id AS draft_id
FROM messages m
JOIN sync_queue q ON q.account_id = m.account_id
 AND q.id = 'imap-draft-discard:' || m.id || ':' || (m.draft_revision + m.provider_draft_revision)
WHERE m.is_draft = 1
  AND q.action_type = 'remote_mutation'
  AND q.status IN ('pending', 'scheduled', 'sending');
