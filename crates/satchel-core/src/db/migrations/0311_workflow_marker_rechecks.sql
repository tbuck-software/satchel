-- A confirmed marker write needs a fresh observation of its message copies.
ALTER TABLE messages ADD COLUMN workflow_marker_recheck INTEGER NOT NULL DEFAULT 0;
