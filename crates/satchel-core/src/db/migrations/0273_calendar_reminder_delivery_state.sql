-- How a delivered reminder reached the user: 'os' (handed to the system's
-- notification service) or 'in_app' (the system refused it, the window showed
-- it). NULL on rows from before this column.
ALTER TABLE calendar_reminder_log ADD COLUMN delivery_state TEXT;
