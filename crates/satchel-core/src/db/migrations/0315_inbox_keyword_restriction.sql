-- PERMANENTFLAGS can change during a temporary STORE refusal. Remember
-- any ongoing restriction independently of the refusal's retry clock.
ALTER TABLE account_workflow_sync ADD COLUMN inbox_restriction TEXT;
