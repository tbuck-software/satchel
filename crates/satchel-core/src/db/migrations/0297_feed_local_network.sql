-- The one local-network host a feed may be read from; NULL keeps it public only.
ALTER TABLE accounts ADD COLUMN feed_local_host TEXT;
