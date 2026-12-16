import { getActivePinia, type Pinia } from 'pinia';
import { useRoute, useRouter, type RouteLocationNormalizedLoaded, type Router } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useShellSignalsStore } from '@/stores/shellSignals';
import { useThreadsStore } from '@/stores/threads';
import { createLazyLoader } from '@/utils/lazyOnce';
import type { WorkflowState } from '@/types/workflow';
import type { ReadUndoReceipt as BackendReadUndoReceipt } from '@/services/backend/generated/core/mail_actions/ReadUndoReceipt';

export interface StateSnapshot {
  threadId: string;
  previousState: WorkflowState;
  snoozeUntil?: string;
  /** State confirmed by the action; used for undo even after row eviction. */
  expectedState?: WorkflowState;
  readUndo?: BackendReadUndoReceipt;
}

export type SenderSweepAction = 'archive' | 'trash';

export interface SenderSweepInput {
  accountId: string;
  email: string;
  action: SenderSweepAction;
  keepLatest?: boolean;
}

/**
 * Thread actions with optimistic updates and a consistent undo affordance.
 *
 * Only the two synchronous predicates (`allDone`, `canTrash`) stay in the
 * startup bundle; every async action loads `./threadActionsRuntime` (together
 * with `useWorkflow`, `senderSweepActions`, and their localized receipts) on
 * first user interaction.
 */
type ThreadActionsRuntimeFactory = typeof import('./threadActionsRuntime')['createThreadActionsRuntime'];
const runtimeFactory = createLazyLoader<ThreadActionsRuntimeFactory>(() =>
  import('./threadActionsRuntime').then((mod) => mod.createThreadActionsRuntime),
);

/** Pre-warm the lazy actions runtime after first paint so the first action runs synchronously. */
export function preloadThreadActionsRuntime(): Promise<unknown> {
  return runtimeFactory.load();
}

export function useThreadActions(context?: {
  route?: RouteLocationNormalizedLoaded;
  router?: Router;
  pinia?: Pinia;
}) {
  const router = context?.router ?? useRouter();
  const route = context?.route ?? (context?.router ? undefined : useRoute());
  const pinia = context?.pinia ?? getActivePinia();
  const threads = useThreadsStore(pinia);
  const accounts = useAccountsStore(pinia);
  const mailboxes = useMailboxesStore(pinia);
  const signals = useShellSignalsStore(pinia);

  let runtimeInstance: ReturnType<ThreadActionsRuntimeFactory> | null = null;
  function withRuntime<T>(call: (r: ReturnType<ThreadActionsRuntimeFactory>) => Promise<T>): Promise<T> {
    if (runtimeInstance) return call(runtimeInstance);
    if (runtimeFactory.value) {
      runtimeInstance = runtimeFactory.value({ route, router, pinia });
      return call(runtimeInstance);
    }
    return runtimeFactory.load().then((factory) => {
      runtimeInstance ??= factory({ route, router, pinia });
      return call(runtimeInstance);
    });
  }

  function allDone(threadIds: readonly string[]): boolean {
    return threadIds.length > 0
      && threadIds.every((threadId) => threads.find(threadId)?.workflowState === 'done');
  }

  function canTrash(threadIds: readonly string[]): boolean {
    return threadIds.every((id) => {
      const thread = threads.find(id);
      if (!thread?.mailboxNames?.length
        || accounts.accounts.find((account) => account.id === thread.accountId)?.provider !== 'gmail') {
        return true;
      }
      return !thread.mailboxNames.every((name) => mailboxes.mailboxes.some((mailbox) =>
        mailbox.account_id === thread.accountId && mailbox.name === name && mailbox.mailbox_type === 'trash'));
    });
  }

  return {
    allDone,
    canTrash,
    attempt: async (operation: () => Promise<unknown>, fallbackMessage?: string) => {
      try {
        await operation();
        return true;
      } catch (error) {
        return withRuntime((r) => r.attempt(() => Promise.reject(error), fallbackMessage));
      }
    },
    setRead: (ids: string[], read: boolean, options?: { undo?: boolean }) =>
      withRuntime((r) => r.setRead(ids, read, options)),
    setMuted: (target: string | string[], muted: boolean) =>
      withRuntime((r) => r.setMuted(target, muted)),
    markSpam: (threadIds: string[]) => withRuntime((r) => r.markSpam(threadIds)),
    markNotSpam: (threadIds: string[]) => withRuntime((r) => r.markNotSpam(threadIds)),
    archive: (threadIds: string[]) => withRuntime((r) => r.archive(threadIds)),
    snooze: (threadIds: string[]) => withRuntime((r) => r.snooze(threadIds)),
    snoozeAt: (threadIds: string[], snoozeUntil: string) => withRuntime((r) => r.snoozeAt(threadIds, snoozeUntil)),
    waitForReply: (threadIds: string[]) => withRuntime((r) => r.waitForReply(threadIds)),
    setAside: (threadIds: string[]) => withRuntime((r) => r.setAside(threadIds)),
    moveToInbox: (threadIds: string[]) => withRuntime((r) => r.moveToInbox(threadIds)),
    toggleDone: (threadIds: string[]) => withRuntime((r) => r.toggleDone(threadIds)),
    blockSender: (input: { pattern: string; accountId?: string | null; threadIds?: string[] }) =>
      withRuntime((r) => r.blockSender(input)),
    sweepSender: (input: SenderSweepInput) => withRuntime((r) => r.sweepSender(input)),
    moveToFolder: (threadIds: string[], targetFolderId: string, targetLabel?: string) =>
      withRuntime((r) => r.moveToFolder(threadIds, targetFolderId, targetLabel)),
    trash: (threadIds: string[]) => withRuntime((r) => r.trash(threadIds)),
    setPinned: (threadIds: string[], pinned: boolean) => withRuntime((r) => r.setPinned(threadIds, pinned)),
    togglePinned: (threadId: string) => withRuntime((r) => r.togglePinned(threadId)),
    togglePriority: (threadId: string) => withRuntime((r) => r.togglePriority(threadId)),
    transitionThreads: (threadIds: string[], nextState: WorkflowState, label: string, snoozeUntil?: string) =>
      withRuntime((r) => r.transitionThreads(threadIds, nextState, label, snoozeUntil)),
    addToTopic: async (threadIds: string[], topicId: string) => {
      const unique = Array.from(new Set(threadIds));
      const started = unique.length > 0 ? signals.getTopicsAddItems()?.(topicId, unique) : undefined;
      // Attach an immediate rejection observer so a quick DB failure while the
      // runtime chunk loads never surfaces as an unhandled rejection.
      started?.catch(() => {});
      try {
        return await withRuntime((r) => r.addToTopic(unique, topicId, started));
      } catch (runtimeError) {
        if (started) await started;
        throw runtimeError;
      }
    },
    removeFromTopic: (threadIds: string[], topicId: string) =>
      withRuntime((r) => r.removeFromTopic(threadIds, topicId)),
  };
}
