-- Granted OAuth scopes in the clear, written on sign-in and token refresh.
ALTER TABLE accounts ADD COLUMN oauth_granted_scopes TEXT;
