-- Names the create in flight, unique per attempt. The record of its forward
-- carries the same id, so a proof that the create landed claims that record
-- and no other.
ALTER TABLE provider_rule_links ADD COLUMN attempt_id TEXT;
