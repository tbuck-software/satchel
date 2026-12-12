-- A fresh marker observation survives the commit that updates its cached copy.
CREATE TABLE workflow_marker_observations (
    message_id TEXT PRIMARY KEY NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE
);
CREATE INDEX idx_workflow_marker_observations_account ON workflow_marker_observations(account_id);
