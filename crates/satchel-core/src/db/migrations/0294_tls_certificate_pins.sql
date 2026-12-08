-- Certificates a person pinned for a mail server on this machine (Proton Mail
-- Bridge, DavMail): only exactly this certificate is accepted for that account,
-- host and port. `login` scopes the pin to the account's own connections.
CREATE TABLE IF NOT EXISTS tls_certificate_pins (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    login TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (account_id, host, port)
);
