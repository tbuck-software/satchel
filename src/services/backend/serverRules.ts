import type { ServerRulesOverviewDto as WireServerRulesOverviewDto } from './generated/app/commands/server_rules/ServerRulesOverviewDto';
import type { ServerRulesAccountDto as WireServerRulesAccountDto } from './generated/app/commands/server_rules/ServerRulesAccountDto';
import type { RulePlacementDto as WireRulePlacementDto } from './generated/app/commands/server_rules/RulePlacementDto';
import type { ApiRulesAccountDto as WireApiRulesAccountDto } from './generated/app/commands/server_rules/ApiRulesAccountDto';
import type { ForeignRuleDto as WireForeignRuleDto } from './generated/app/commands/server_rules/ForeignRuleDto';
import type { RuleFactDto as WireRuleFactDto } from './generated/app/commands/server_rules/RuleFactDto';
import { invoke } from './core';

/** Server-side rules (ManageSieve) of every IMAP account, and where each rule runs. */
export type BackendServerRulesOverview = WireServerRulesOverviewDto;
export type BackendServerRulesAccount = WireServerRulesAccountDto;
export type BackendRulePlacement = WireRulePlacementDto;
/** A Gmail or Outlook account whose rules can run on the provider (ADR 0026). */
export type BackendApiRulesAccount = WireApiRulesAccountDto;
/** A rule the provider holds that Satchel did not create. */
export type BackendForeignRule = WireForeignRuleDto;
export type BackendRuleFact = WireRuleFactDto;

/**
 * What to do when another Sieve script is active on the server: `ask` never
 * takes it over, `wrapper` keeps it running beside Satchel's (needs the
 * `include` extension), `replace` makes Satchel's the active one instead.
 */
export type BackendServerRulesChoice = 'ask' | 'wrapper' | 'replace';

export async function backendGetServerRulesOverview(): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('get_server_rules_overview');
}

export async function backendDetectServerRules(accountId: string): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('detect_server_rules', { accountId });
}

export async function backendSetServerRulesEndpoint(input: {
  accountId: string;
  host: string | null;
  port: number | null;
  tls: 'starttls' | 'tls' | null;
}): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('set_server_rules_endpoint', {
    input: { account_id: input.accountId, host: input.host, port: input.port, tls: input.tls },
  });
}

/**
 * `expectedActive` is the script the person saw when choosing `wrapper` or
 * `replace`; if another one is active by now, the server rules ask again.
 */
export async function backendEnableServerRules(
  accountId: string,
  choice: BackendServerRulesChoice,
  expectedActive: string | null = null,
): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('enable_server_rules', {
    input: { account_id: accountId, choice, expected_active: expectedActive },
  });
}

/**
 * `force` skips the server (gone, or refusing the account): the record is
 * cleared, and whatever Satchel wrote stays on that server.
 */
export async function backendDisableServerRules(accountId: string, force = false): Promise<BackendServerRulesOverview> {
  return invoke<BackendServerRulesOverview>('disable_server_rules', { accountId, force });
}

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
