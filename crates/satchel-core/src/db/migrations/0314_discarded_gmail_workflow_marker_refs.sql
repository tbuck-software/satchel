-- A discarded Gmail action can have applied to some messages. Keep its
-- message IDs for a later explicit workflow action on the same thread.
CREATE TABLE discarded_gmail_workflow_marker_refs (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    PRIMARY KEY (thread_id, account_id, remote_id)
) WITHOUT ROWID;

CREATE INDEX idx_discarded_gmail_workflow_marker_refs_account
    ON discarded_gmail_workflow_marker_refs(account_id);
