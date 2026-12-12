-- An old undo ticket must neither lock the thread nor synthesize a reversal.
UPDATE mail_action_receipts SET state = 'conflicted' WHERE state IN ('available', 'requested');
