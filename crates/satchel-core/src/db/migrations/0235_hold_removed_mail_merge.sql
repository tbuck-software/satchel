-- Mail merge was removed (ADR 0024); its tables stay. A job that was still
-- running would let the outbox send its remaining copies unpaced, so hold
-- them: `paused_merge_actions` keeps paused jobs' copies out of the queue.
UPDATE mail_merge_jobs
SET status = 'paused', pause_reason = 'restart'
WHERE status = 'running';
