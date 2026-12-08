-- A folder move leaves the workflow state alone, so its receipt records the
-- stamp the thread already had and Undo restores only the folders.
ALTER TABLE mail_action_threads ADD COLUMN workflow_untouched INTEGER NOT NULL DEFAULT 0;
ALTER TABLE mail_action_threads ADD COLUMN changed_at_before TEXT;
