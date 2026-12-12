-- IMAP carries only one of two reusable generation keywords. The wake
-- timestamp in the recorded marker proves ownership only in the original
-- profile. Preserve the local timer and remember the observed generation.
UPDATE threads SET remote_workflow_marker = substr(remote_workflow_marker, 1, length('snoozed:1:'))
WHERE remote_workflow_marker GLOB 'snoozed:[12]:?*'
  AND account_id IN (SELECT id FROM accounts WHERE lower(trim(provider)) = 'imap');
