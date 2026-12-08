-- UIDs whose flags a queued write may have left unconfirmed (the server refused
-- or the write failed). An incremental flag read fetches them explicitly.
CREATE TABLE IF NOT EXISTS imap_flag_reads_owed (
    account_id       TEXT NOT NULL,
    folder_remote_id TEXT NOT NULL,
    uid              TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    PRIMARY KEY (account_id, folder_remote_id, uid)
);
