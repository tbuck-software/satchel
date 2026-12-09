-- What an optional consent offered and what was ticked, so the decision and the
-- wizard step survive a process death.
ALTER TABLE oauth_flow_sessions ADD COLUMN permission_step TEXT;
ALTER TABLE oauth_flow_outcomes ADD COLUMN permission_step TEXT;
