-- Address-book cards: the person behind one or more rows of `contacts`
-- (which stays one row per address, for ranking and autocomplete).
-- Provider-backed cards keep the remote id and etag they were read with so
-- an edit can be written back; `base_json` is the last state both sides
-- agreed on, for the three-way merge after a precondition failure.
CREATE TABLE IF NOT EXISTS contact_cards (
    id TEXT PRIMARY KEY,
    account_id TEXT REFERENCES accounts(id) ON DELETE CASCADE,
    provider TEXT NOT NULL DEFAULT 'local',
    remote_id TEXT,
    etag TEXT,
    display_name TEXT,
    given_name TEXT,
    family_name TEXT,
    organization TEXT,
    job_title TEXT,
    birthday TEXT,
    notes TEXT,
    categories TEXT NOT NULL DEFAULT '[]',
    -- local | synced | pending | conflict | failed
    sync_state TEXT NOT NULL DEFAULT 'local',
    revision INTEGER NOT NULL DEFAULT 0,
    base_json TEXT,
    conflict_json TEXT,
    sync_error TEXT,
    vcard_extra TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_contact_cards_remote
    ON contact_cards(account_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_contact_cards_account ON contact_cards(account_id);

CREATE TABLE IF NOT EXISTS contact_card_emails (
    card_id TEXT NOT NULL REFERENCES contact_cards(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    email TEXT NOT NULL,
    kind TEXT,
    is_primary INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (card_id, position)
);
CREATE INDEX IF NOT EXISTS idx_contact_card_emails_email ON contact_card_emails(email);

CREATE TABLE IF NOT EXISTS contact_card_phones (
    card_id TEXT NOT NULL REFERENCES contact_cards(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    phone TEXT NOT NULL,
    kind TEXT,
    PRIMARY KEY (card_id, position)
);

CREATE TABLE IF NOT EXISTS contact_card_addresses (
    card_id TEXT NOT NULL REFERENCES contact_cards(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    kind TEXT,
    street TEXT,
    city TEXT,
    region TEXT,
    postal_code TEXT,
    country TEXT,
    PRIMARY KEY (card_id, position)
);

-- A card deleted here whose server copy is not gone yet; a pull skips it so
-- it does not come back before the delete has been sent.
CREATE TABLE IF NOT EXISTS contact_card_tombstones (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (account_id, remote_id)
);

ALTER TABLE contacts ADD COLUMN card_id TEXT REFERENCES contact_cards(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_contacts_card ON contacts(card_id) WHERE card_id IS NOT NULL;
