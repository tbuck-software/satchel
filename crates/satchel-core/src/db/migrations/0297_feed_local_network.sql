-- The one local-network origin a feed may be read from; NULL keeps it public only.
ALTER TABLE accounts ADD COLUMN feed_local_origin TEXT;
