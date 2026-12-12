-- A read action tags only the messages it changed. Changes from any other
-- writer, including a sync or a repair, invalidate a previously issued Undo.
ALTER TABLE messages ADD COLUMN read_undo_token TEXT;

CREATE TRIGGER messages_invalidate_read_undo
AFTER UPDATE OF is_read ON messages
WHEN NEW.is_read IS NOT OLD.is_read
 AND NEW.read_undo_token IS NOT NULL
 AND NEW.read_undo_token IS OLD.read_undo_token
BEGIN
    UPDATE messages SET read_undo_token = NULL WHERE id = NEW.id;
END;
