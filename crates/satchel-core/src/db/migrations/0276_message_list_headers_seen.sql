-- 1 when the full header block of a message was seen, so a NULL `list_id` means
-- it carries no List-Id. Providers that report no size (Outlook) need it.
ALTER TABLE messages ADD COLUMN list_headers_seen INTEGER;
