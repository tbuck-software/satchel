-- Webhook editor: a display name, an optional filter and a per-webhook switch
-- for the message preview. Existing webhooks keep sending the preview they
-- were already sending; new ones default to metadata only (set by the app).
ALTER TABLE local_webhooks ADD COLUMN name TEXT NOT NULL DEFAULT '';
ALTER TABLE local_webhooks ADD COLUMN filter_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE local_webhooks ADD COLUMN include_preview INTEGER NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_webhook
    ON webhook_deliveries(webhook_id, created_at);
