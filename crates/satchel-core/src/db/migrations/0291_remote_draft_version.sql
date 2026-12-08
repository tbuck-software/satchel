-- The version of a server draft Satchel last saw or wrote, for providers that
-- cannot derive it from the stored ids (Outlook's etag). Deletes are guarded
-- by it. NULL until the draft is synced or uploaded again.
ALTER TABLE messages ADD COLUMN remote_draft_version TEXT;
