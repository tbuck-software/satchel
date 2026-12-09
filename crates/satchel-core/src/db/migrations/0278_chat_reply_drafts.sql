-- Quick replies to a chat that could not be sent. Local only.
CREATE TABLE chat_reply_drafts (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL,
    peer TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_chat_reply_drafts_account ON chat_reply_drafts(account_id, thread_id);
