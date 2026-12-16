import { invoke, type BackendRuntimeCapabilities } from './core';
import type { BackendAccount, BackendAccountVisibilityStatus } from './accounts';
import type { BackendCredentialsStatus } from './backup';
import type { BackendSenderPreference, BackendSmartInboxSummary } from './misc';
import type { SourceCapabilities } from './sources';
import type { BackendConnectionState } from './system';
import type { BackendListThreadsInput, BackendThread, BackendThreadPage } from './threads';
import type { BackendTopic } from '@/types/topics';

/**
 * Startup-path IPC wrappers kept together so the main window's initial bundle
 * does not pull in write, OAuth, backup, or settings command tables from the
 * larger domain modules. Each domain module re-exports these bindings.
 */

export async function backendListAccounts(): Promise<BackendAccount[]> {
  return invoke<BackendAccount[]>('list_accounts');
}

export function backendGetAccountVisibility(): Promise<BackendAccountVisibilityStatus[]> {
  return invoke('get_account_visibility');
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

export async function backendCredentialsStatus(): Promise<BackendCredentialsStatus> {
  return invoke<BackendCredentialsStatus>('credentials_status');
}

export async function backendListSmartInboxSummary(
  accountId?: string | null,
): Promise<BackendSmartInboxSummary> {
  return invoke<BackendSmartInboxSummary>('list_smart_inbox_summary', {
    accountId: accountId ?? null,
  });
}

export async function backendRuntimeCapabilities(): Promise<BackendRuntimeCapabilities> {
  return invoke<BackendRuntimeCapabilities>('runtime_capabilities');
}

export async function backendGetSourceCapabilities(): Promise<Record<string, SourceCapabilities>> {
  return invoke('get_source_capabilities');
}

export async function backendOpenComposeWindow(draftId?: string | null): Promise<void> {
  return invoke<void>('open_compose_window', { draftId: draftId ?? null });
}

export async function backendCurrentConnectionState(): Promise<BackendConnectionState> {
  return invoke<BackendConnectionState>('current_connection_state');
}

export async function backendListThreads(
  input?: BackendListThreadsInput,
): Promise<BackendThreadPage> {
  return invoke<BackendThreadPage>('list_threads', input ? { input } : {});
}

export async function backendListCachedThreads(
  input?: BackendListThreadsInput,
): Promise<BackendThreadPage | null> {
  return invoke<BackendThreadPage | null>('list_cached_threads', input ? { input } : {});
}

/** One thread in list shape — for hits outside the loaded list (search). */
export async function backendGetThread(threadId: string): Promise<BackendThread> {
  return invoke<BackendThread>('get_thread', { threadId });
}

/** Cached row revalidation; missing IDs are omitted. */
export async function backendGetThreads(threadIds: string[]): Promise<BackendThread[]> {
  return invoke<BackendThread[]>('get_threads', { threadIds });
}

/** Current filing of a sender, across all accounts. */
export async function backendGetSenderPreference(
  senderEmail: string,
): Promise<BackendSenderPreference> {
  return invoke<BackendSenderPreference>('get_sender_preference', { senderEmail });
}

export async function backendListTopics(): Promise<BackendTopic[]> {
  return invoke<BackendTopic[]>('list_topics');
}
