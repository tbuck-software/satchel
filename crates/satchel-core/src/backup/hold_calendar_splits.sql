-- The two halves may have changed since the snapshot. Leave the journal for
-- review and use the existing attention flow to explicitly release the lock.
UPDATE calendar_series_splits SET halted = 'attention'
WHERE state <> 'reverted' AND halted IS NULL;
