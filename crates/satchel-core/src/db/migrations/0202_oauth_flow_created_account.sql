-- Whether the setup wizard created the flow's account. Cleanup after a failed
-- or refused sign-in may only deactivate an account the flow created.
ALTER TABLE oauth_flow_sessions ADD COLUMN created_account INTEGER NOT NULL DEFAULT 0;
ALTER TABLE oauth_flow_outcomes ADD COLUMN created_account INTEGER NOT NULL DEFAULT 0;
