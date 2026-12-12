-- Crash recovery only reclaims sending rows. A request may have made it
-- through already, so keep its body, attempt count and idempotency key.
UPDATE webhook_deliveries
SET status = 'held_after_restore', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE status IN ('pending', 'sending');
