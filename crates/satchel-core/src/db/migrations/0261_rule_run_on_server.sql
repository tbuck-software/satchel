-- The person's choice to run a rule at the Gmail or Outlook provider
-- (ADR 0026). Off until chosen: turning an account's server rules on uploads
-- nothing by itself. Sieve accounts do not read it.
ALTER TABLE rules ADD COLUMN run_on_server INTEGER NOT NULL DEFAULT 0;
