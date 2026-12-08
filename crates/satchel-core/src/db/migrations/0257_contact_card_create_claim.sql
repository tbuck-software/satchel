-- What a create actually sent, and where. A lost answer is reconciled against
-- this payload (a different remote card is a conflict, not a merge), and a
-- CardDAV repeat looks in the collection the first request chose.
ALTER TABLE contact_cards ADD COLUMN create_payload TEXT;
ALTER TABLE contact_cards ADD COLUMN create_href TEXT;
CREATE INDEX idx_contact_cards_create_key ON contact_cards(account_id, create_key)
    WHERE remote_id IS NULL AND create_key IS NOT NULL;
