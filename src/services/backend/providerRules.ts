import { invoke } from './core';
import type { BackendServerRulesOverview } from './serverRules';

// Gmail and Outlook rules (ADR 0026, 0031). Not in the backend barrel (see
// sourcesAdmin.ts): only the rule settings import it, by path.

/**
 * Run the rules of a Gmail or Outlook account on the provider. The account
 * needs the extra permission first (`startReauth(id, 'rules')`); the change
 * is queued, and a sync that finds the permission missing says so in
 * `last_error`.
 */
export async function backendEnableApiServerRules(accountId: string): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('enable_api_server_rules', { accountId });
}

/** Remove Satchel's copies from the provider; rules it holds otherwise stay. */
export async function backendDisableApiServerRules(accountId: string): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('disable_api_server_rules', { accountId });
}

/** Sync again now, after a failure or to read the provider's rules anew. */
export async function backendSyncApiServerRules(accountId: string): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('sync_api_server_rules', { accountId });
}

/**
 * Confirm that Gmail matches `from` on its own terms for this account.
 * Nothing is uploaded to the account before.
 */
export async function backendAcknowledgeGmailMatching(accountId: string): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('acknowledge_gmail_matching', { accountId });
}

/**
 * Decide about a copy at the provider that needs the person: `restore` puts
 * Satchel's version back, `release` stops managing it and leaves the rule as
 * it is there, `retry` forgets a create whose answer was lost and makes the
 * copy anew.
 */
export async function backendResolveApiServerRule(
  accountId: string,
  ruleId: string,
  resolution: 'restore' | 'release' | 'retry',
): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('resolve_api_server_rule', { accountId, ruleId, resolution });
}

/**
 * Confirm that `forward` (the rule's forward action as stored) may run at the
 * provider. Until then such a rule forwards only in Satchel.
 */
export async function backendConfirmServerForward(
  ruleId: string,
  forward: string,
): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('confirm_server_forward', { ruleId, forward });
}
