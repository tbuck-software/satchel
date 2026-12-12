-- Keep the local edits and any recorded create request. Fresh edits can queue
-- a new revision, while the copied write stays out of the Retry flow.
UPDATE contact_cards SET sync_state = 'restore_held'
WHERE account_id IS NOT NULL AND sync_state IN ('pending', 'failed');
