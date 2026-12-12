-- Pending destinations describe moves that no longer belong to the live queue.
UPDATE messages SET pending_folder_id = NULL WHERE pending_folder_id IS NOT NULL;
