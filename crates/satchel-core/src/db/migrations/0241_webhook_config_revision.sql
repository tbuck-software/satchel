-- A delivery is built for one configuration of its webhook (address, secret,
-- filter, events, preview choice). The webhook's revision moves with every
-- change to those; a delivery claimed or retried under another revision is
-- marked superseded instead of being sent.
ALTER TABLE local_webhooks ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE webhook_deliveries ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 0;
