import type { TransferAction } from './generated/app/commands/account_transfer/TransferAction';
import type { TransferStatus } from './generated/app/commands/account_transfer/TransferStatus';
import type { ProjectedWireFields, RefinedWireFields } from './wireTypes';
import type { OAuthStatus as WireOAuthStatus } from './generated/app/commands/oauth/OAuthStatus';
import type { StartOAuthResponse as WireStartOAuthResponse } from './generated/app/commands/oauth/StartOAuthResponse';
import type { OAuthFlowPollResponse as WireOAuthFlowPollResponse } from './generated/app/commands/oauth/OAuthFlowPollResponse';
import type { OpenOAuthFlow as WireOpenOAuthFlow } from './generated/app/commands/oauth/OpenOAuthFlow';
import type { OptionalWireFields } from './wireTypes';
import type { AccountDto as WireAccountDto } from './generated/app/commands/accounts/AccountDto';
import type { AccountConnectionSecurityDto } from './generated/app/commands/accounts/AccountConnectionSecurityDto';
import type { MailSecurity } from './generated/core/providers/security/MailSecurity';
import type { DiscoveredService as WireDiscoveredService } from './generated/app/commands/onboarding/DiscoveredService';
import type { AccountDiscoveryDto as WireAccountDiscoveryDto } from './generated/app/commands/onboarding/AccountDiscoveryDto';
import type { GroupwareSyncSummary as WireGroupwareSyncSummary } from './generated/core/providers/dav/GroupwareSyncSummary';
import type { OAuthPurpose } from '@/utils/oauthGrants';
// Auto-split from services/backend.ts — domain module.
import { invoke } from './core';

export type BackendAccount = RefinedWireFields<OptionalWireFields<WireAccountDto, 'label' | 'color' | 'last_oauth_error' | 'last_oauth_error_at' | 'last_sync_at' | 'sync_status' | 'last_sync_error' | 'last_sync_error_at' | 'sync_progress_json' | 'avatar' | 'oauth_scopes' | 'dismissed_permissions'>, { kind: 'email' | 'webhook' | 'script' | 'rss' }>;


export type BackendDiscoveredService = OptionalWireFields<WireDiscoveredService, 'host' | 'port' | 'collections'>;


export type BackendAccountDiscovery = ProjectedWireFields<WireAccountDiscoveryDto, { config: Record<string, unknown> }>;


export type BackendOauthStatus = OptionalWireFields<WireOAuthStatus, 'expires_at' | 'granted_scopes'>;


export type BackendOauthStartResult = OptionalWireFields<WireStartOAuthResponse, 'browser_error'>;


export type BackendOauthPollResult = OptionalWireFields<WireOAuthFlowPollResponse, 'result' | 'error'>;


export type BackendPendingPermissionStep = import('./generated/app/commands/oauth/PendingPermissionStep').PendingPermissionStep;


/** An authorization the backend could still finish after a restart. */
export type BackendOpenOauthFlow = WireOpenOAuthFlow;


export async function backendListAccounts(): Promise<BackendAccount[]> {
  return invoke<BackendAccount[]>('list_accounts');
}


export async function backendAddAccount(payload: {
  /** The sender name on outgoing mail. */
  displayName: string;
  /** Satchel's own name for the account; blank shows the sender name. */
  label?: string;
  email: string;
  provider: 'imap' | 'pop3' | 'gmail' | 'outlook';
  config?: Record<string, unknown>;
  /** The setup whose pinned certificates move to the new account. */
  setupId?: string;
}): Promise<BackendAccount> {
  return invoke<BackendAccount>('add_account', {
    input: {
      display_name: payload.displayName,
      label: payload.label?.trim() || null,
      email: payload.email,
      provider: payload.provider,
      config: payload.config ?? {},
      setup_id: payload.setupId ?? null,
    },
  });
}


/** Stop syncing an account. The mail and the credentials stay in the file. */
export async function backendDeactivateAccount(accountId: string): Promise<void> {
  return invoke<void>('deactivate_account', { accountId });
}

/** Remove an account and everything belonging to it. Not reversible. */
export async function backendDeleteAccount(accountId: string): Promise<void> {
  return invoke<void>('delete_account', { accountId });
}


/** "Not now" for the hint that offers these purposes. */
export function backendDismissPermissionHint(accountId: string, purposes: OAuthPurpose[]): Promise<void> {
  return invoke<void>('dismiss_permission_hint', { accountId, purposes });
}

export async function backendClearAccountOauthError(accountId: string): Promise<void> {
  return invoke<void>('clear_account_oauth_error', { accountId });
}


/** Recolour an account; `color` is `#rrggbb`. */
export async function backendSetAccountColor(accountId: string, color: string): Promise<void> {
  return invoke<void>('set_account_color', { accountId, color });
}

/**
 * Rename the account (`label`, blank shows the sender name) and set the name
 * on its outgoing mail.
 */
export async function backendSetAccountNames(accountId: string, label: string | null, senderName: string): Promise<void> {
  return invoke<void>('set_account_names', { accountId, label, senderName });
}

/** Set the account's picture as a small data URL, or clear it with `null`. */
export async function backendSetAccountAvatar(accountId: string, avatar: string | null): Promise<void> {
  return invoke<void>('set_account_avatar', { accountId, avatar });
}


export async function backendTestImapAccountConnection(accountId: string): Promise<{
  account_id: string;
  ok: boolean;
  folders: number;
  folder_sample: string[];
}> {
  return invoke('test_imap_account_connection', { accountId });
}


/** Check the new password against the server, then store it in place of the old one. */
export async function backendUpdateAccountPassword(accountId: string, password: string): Promise<void> {
  return invoke<void>('update_account_password', { accountId, password });
}


/** What an IMAP or POP3 account states about connection security; `null` follows the port. */

export async function backendGetAccountConnectionSecurity(accountId: string): Promise<AccountConnectionSecurityDto> {
  return invoke<AccountConnectionSecurityDto>('get_account_connection_security', { accountId });
}

/** Check the settings against both servers, then store them. */
export async function backendUpdateAccountConnectionSecurity(
  accountId: string,
  incoming: MailSecurity | null,
  smtp: MailSecurity | null,
): Promise<void> {
  return invoke<void>('update_account_connection_security', { accountId, incoming, smtp });
}


/** The OAuth provider behind a domain's MX records, `null` when none or the lookup failed. */
export async function backendDetectMailProvider(domain: string): Promise<'gmail' | 'outlook' | null> {
  return invoke<'gmail' | 'outlook' | null>('detect_mail_provider', { domain });
}


export async function backendDiscoverAccount(input: {
  email: string;
  password: string;
  username?: string | null;
  protocol?: 'imap' | 'pop3' | null;
  imap?: { host: string; port: number; security?: 'implicit' | 'starttls' | null } | null;
  pop3?: { host: string; port: number; security?: 'implicit' | 'starttls' | null } | null;
  smtp?: { host: string; port: number; security?: 'implicit' | 'starttls' | null } | null;
  setupId?: string;
}): Promise<BackendAccountDiscovery> {
  return invoke<BackendAccountDiscovery>('discover_account', {
    input: {
      email: input.email,
      password: input.password,
      username: input.username ?? null,
      protocol: input.protocol ?? null,
      imap: input.imap ?? null,
      pop3: input.pop3 ?? null,
      smtp: input.smtp ?? null,
      setup_id: input.setupId ?? null,
    },
  });
}


export async function backendAutoconfigureGroupware(accountId: string): Promise<{
  caldav_server?: string | null;
  carddav_server?: string | null;
  summary: BackendGroupwareSyncSummary;
}> {
  return invoke('autoconfigure_groupware', { accountId });
}


export type BackendGroupwareSyncSummary = WireGroupwareSyncSummary;


export async function backendConfigureGroupware(input: {
  accountId: string;
  username: string;
  password: string;
  caldavServer?: string | null;
  carddavServer?: string | null;
}): Promise<BackendGroupwareSyncSummary> {
  return invoke<BackendGroupwareSyncSummary>('configure_groupware', {
    input: {
      account_id: input.accountId,
      username: input.username,
      password: input.password,
      caldav_server: input.caldavServer ?? null,
      carddav_server: input.carddavServer ?? null,
    },
  });
}


export async function backendSyncGroupware(
  accountId?: string | null,
): Promise<BackendGroupwareSyncSummary> {
  return invoke<BackendGroupwareSyncSummary>('sync_groupware', {
    accountId: accountId ?? null,
  });
}


/** `manual`: a person asked. Timers and resume leave it out, and an account whose server rejected its credentials is then not tried again. */
export async function backendRunImapSync(options?: { manual?: boolean }): Promise<{
  accounts_synced: number;
  accounts_failed: number;
  folders_synced: number;
  messages_synced: number;
  backfill_pending_accounts: number;
  backfill_remaining_messages: number;
  backfill_total_messages: number;
  failures: string[];
}> {
  return invoke('run_imap_sync', { manual: options?.manual ?? false });
}


export async function backendTestImapConnection(payload: {
  email: string;
  config: Record<string, unknown>;
  setupId?: string;
}): Promise<{
  ok: boolean;
  folders: number;
  folder_sample: string[];
}> {
  return invoke('test_imap_connection', {
    input: {
      email: payload.email,
      config: payload.config,
      setup_id: payload.setupId ?? null,
    },
  });
}


/** Probe exactly the manually entered incoming server, without SMTP or saving an account. */
export function backendTestPop3Connection(payload: {
  email: string;
  config: { host: string; port: number; username: string; password: string; security?: 'implicit' | 'starttls' };
  setupId?: string;
}): Promise<{ ok: boolean }> {
  // The wire command name predates protocol selection via nested config.
  return backendTestImapConnection({
    email: payload.email,
    config: { pop3: payload.config },
    setupId: payload.setupId,
  });
}

export async function backendStartOauthFlow(payload: {
  accountId: string;
  provider: 'gmail' | 'outlook';
  purpose?: 'mail' | OAuthPurpose;
  /** Several optional permissions in one consent. */
  purposes?: OAuthPurpose[];
  /** The setup wizard created this account just for the sign-in. */
  createdAccount?: boolean;
  /** Everything that was put to the user, ticked or not. */
  offered?: OAuthPurpose[];
  /** The setup wizard asks, and wants the outcome back after a restart. */
  wizardStep?: boolean;
}): Promise<BackendOauthStartResult> {
  return invoke('start_oauth_flow', {
    input: {
      account_id: payload.accountId,
      provider: payload.provider,
      purpose: payload.purpose ?? null,
      purposes: payload.purposes ?? null,
      created_account: payload.createdAccount ?? null,
      offered: payload.offered ?? null,
      wizard_step: payload.wizardStep ?? null,
    },
  });
}


export async function backendPollOauthFlow(state: string): Promise<BackendOauthPollResult> {
  return invoke('poll_oauth_flow', {
    input: {
      state,
    },
  });
}


export async function backendCompleteOauthFlow(payload: {
  state: string;
  code: string;
}): Promise<BackendOauthPollResult> {
  return invoke('complete_oauth_flow', {
    input: {
      state: payload.state,
      code: payload.code,
    },
  });
}


/**
 * End a flow the provider refused.
 *
 * A cancelled deep link carries no code to spend, so without this the flow
 * would stay pending until it times out.
 */
export async function backendAbortOauthFlow(state: string, error?: string): Promise<void> {
  return invoke('abort_oauth_flow', {
    input: {
      state,
      error: error ?? null,
    },
  });
}


/** The setup wizard's optional consent whose outcome it has not shown yet. */
export async function backendPendingPermissionStep(): Promise<BackendPendingPermissionStep | null> {
  return invoke('pending_permission_step');
}


/** Acknowledge exactly this flow's step; a newer attempt's step stays. */
export async function backendFinishPermissionStep(accountId: string, state: string): Promise<void> {
  return invoke('finish_permission_step', { accountId, state });
}


export async function backendListOpenOauthFlows(): Promise<BackendOpenOauthFlow[]> {
  return invoke('list_open_oauth_flows');
}


export async function backendOauthStatus(accountId: string): Promise<BackendOauthStatus> {
  return invoke('oauth_status', { accountId });
}


export type BackendAccountVisibilityPolicy = import('./generated/core/db/account_visibility/AccountVisibilityPolicy').AccountVisibilityPolicy;
export type BackendAccountVisibilityStatus = import('./generated/app/commands/accounts/AccountVisibilityStatus').AccountVisibilityStatus;

export function backendGetAccountVisibility(): Promise<BackendAccountVisibilityStatus[]> {
  return invoke('get_account_visibility');
}

export function backendSetAccountVisibility(accountId: string, policy: BackendAccountVisibilityPolicy): Promise<void> {
  return invoke('set_account_visibility', { accountId, policy });
}

export type BackendSentCopyMode = import('./generated/core/providers/SentCopyMode').SentCopyMode;

/** Who files the Sent copy of mail an IMAP account submits over SMTP. */
export function backendGetAccountSentCopyMode(accountId: string): Promise<BackendSentCopyMode> {
  return invoke('get_account_sent_copy_mode', { accountId });
}

export function backendSetAccountSentCopyMode(accountId: string, mode: BackendSentCopyMode): Promise<void> {
  return invoke('set_account_sent_copy_mode', { accountId, mode });
}

export type BackendAccountQuota = import('./generated/app/commands/accounts/AccountQuotaDto').AccountQuotaDto;

/** The last quota each account's server reported; only accounts with a limit. */
export function backendListAccountQuotas(): Promise<BackendAccountQuota[]> {
  return invoke('list_account_quotas');
}

export type BackendLocalOnlyWorkflowAccount = import('./generated/app/commands/accounts/LocalOnlyWorkflowAccountDto').LocalOnlyWorkflowAccountDto;

/**
 * Accounts whose mail server does not hold Done and Snooze right now, so
 * those states stay on this device, with the reason.
 */
export function backendListLocalOnlyWorkflowAccounts(): Promise<BackendLocalOnlyWorkflowAccount[]> {
  return invoke('list_local_only_workflow_accounts');
}

export async function backendAccountTransfer(
  action: TransferAction,
  session: string,
  selection?: { address: string; code: string; accounts: string[] },
): Promise<TransferStatus> {
  return invoke('account_transfer', { action, session, ...selection });
}
