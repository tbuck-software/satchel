import { nextTick } from 'vue';
import { focusListThread } from './useListKeyboardNavigation';
import { useRoute, useRouter } from 'vue-router';
import type { WorkflowState } from '@/types/workflow';
import {
  backendBlockSender,
  backendMoveThreadsToFolder,
  backendUndoNotSpam,
  backendUndoTrash,
  type BackendStoppedEarly,
  type BackendTrashReceipt,
} from '@/services/backend';
import { translateBackendError } from '@/utils/backendErrors';
import { useAccountsStore } from '@/stores/accounts';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useThreadsStore } from '@/stores/threads';
import { useTopicsStore } from '@/stores/topics';
import { useUiStore } from '@/stores/ui';
import { useToast } from '@/composables/useToast';
import { useWorkflow } from '@/composables/useWorkflow';
import { createThreadActionQueue } from './threadActionQueue';
import { t, tc } from '@/i18n/runtime';
import { openView } from '@/router/mailViews';

export interface StateSnapshot {
  threadId: string;
  previousState: WorkflowState;
  snoozeUntil?: string;
  /** State confirmed by the action; used for undo even after row eviction. */
  expectedState?: WorkflowState;
  /** Done includes Read; Undo has to give the unread mark back. */
  wasUnread?: boolean;
}

const actionQueues = new WeakMap<ReturnType<typeof useThreadsStore>, ReturnType<typeof createThreadActionQueue>>();

const UNDO_TIMEOUT_MS = 9000;

export type { SenderSweepAction, SenderSweepInput } from './senderSweepActions';
import type { SenderSweepInput } from './senderSweepActions';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

function workflowResultMessage(count: number, state: WorkflowState, fallback: string): string {
  switch (state) {
    case 'done':
      return tc('thread.result.done', count);
    case 'snoozed':
      return tc('thread.result.snoozed', count);
    case 'aside':
      return tc('thread.result.aside', count);
    case 'waiting':
      return tc('thread.result.waiting', count);
    case 'inbox':
      return tc('thread.result.inbox', count);
    default:
      return tc('thread.result.fallback', count, { label: fallback });
  }
}

/**
 * Thread actions with optimistic updates and a consistent undo affordance.
 *
 * This exists because archive/trash used to behave differently depending on how
 * they were triggered: the mouse path in InboxView captured a snapshot and
 * offered undo, while the keyboard path called the backend directly and then
 * reloaded the whole list — unrecoverable, and the slowest possible refresh on
 * the very flow that is meant to be the fast one. Both paths now go through
 * here.
 */
export function useThreadActions() {
  const route = useRoute();
  const router = useRouter();
  const threads = useThreadsStore();
  const accounts = useAccountsStore();
  const mailboxes = useMailboxesStore();
  const topics = useTopicsStore();
  const ui = useUiStore();
  const workflow = useWorkflow();
  const toast = useToast();

  const queue = actionQueues.get(threads) ?? createThreadActionQueue();
  actionQueues.set(threads, queue);

  function snapshotStates(threadIds: string[]): StateSnapshot[] {
    return threadIds.flatMap((threadId) => {
      const thread = threads.find(threadId);
      return thread ? [{
        threadId,
        previousState: thread.workflowState,
        snoozeUntil: thread.snoozeUntil,
        ...((thread.unreadCount ?? 0) > 0 ? { wasUnread: true } : {}),
      }] : [];
    });
  }

  async function restorePlace(threadIds: string[], refreshLoaded = false) {
    let ids = [...new Set(threadIds)];
    const removed = threads.removalGuard();
    if ((refreshLoaded || ids.some((id) => !threads.find(id)))
      && await threads.ensureThreadsLoaded(ids, { refreshLoaded }) === false) {
      offerRestoreRetry(ids.map((id) => ({ id, removed })));
    }
    // A read a write overtook may not have brought every row back: only select what exists.
    ids = ids.filter((id) => threads.find(id));
    const [first] = ids;
    if (!first) return;
    // Flush projection watchers before restoring selection. Revealing a bucket
    // can clear selection too, so the list gets its turn before we reselect.
    await nextTick();
    // A tap on the phone's Undo in the list has no keyboard to hand focus to:
    // a focus ring and a selection on the restored row only left the list
    // looking unlike it did before. The row back in place is the receipt.
    if (ui.isMobile && route?.name !== 'thread') return;
    await focusListThread(first);
    threads.selectThread(first);
    threads.selectedThreadIds = ids.length > 1 ? ids : [];
    if (route?.name === 'thread') {
      await router?.replace({ name: 'thread', params: { id: first } });
    }
  }

  /** A row still to be shown, and whether it has been taken out again since its restore. */
  type UnshownRow = { id: string; removed: (id: string) => boolean };

  /**
   * The restore itself stands; only the list could not be read. Offers a retry
   * and makes one of its own once writes go quiet, without moving the cursor:
   * by then the reader may be somewhere else.
   */
  function offerRestoreRetry(rows: UnshownRow[]) {
    const stillWanted = (all: UnshownRow[]) => all.filter((row) => !row.removed(row.id)).map((row) => row.id);
    const reload = async (all: UnshownRow[]) => {
      const wanted = stillWanted(all);
      return wanted.length === 0 || await threads.ensureThreadsLoaded(wanted, { refreshLoaded: true }) !== false;
    };
    const retry = async (items: unknown[]) => {
      const all = items as UnshownRow[];
      if (!await reload(all)) return false;
      await restorePlace(stillWanted(all));
      return true;
    };
    const toastId = toast.warning(t('thread.result.restoreNotShown'), {
      timeout: 30_000,
      action: {
        label: t('common.retry'),
        handler: () => retry(rows),
        batch: { key: 'restore:reload', items: rows, handler: retry },
      },
    });
    void threads.whenListWritesQuiet()
      .then(() => reload(rows))
      .then((loaded) => { if (loaded) toast.dismiss(toastId); });
  }

  async function restoreStatesNow(snapshot: StateSnapshot[], reveal = true) {
    if (snapshot.length === 0) return false;
    // Batch only threads whose previous state and wake time both match.
    const groups = new Map<string, { snapshot: StateSnapshot; threadIds: string[]; restoreFrom: Record<string, WorkflowState> }>();
    for (const entry of snapshot) {
      const key = JSON.stringify([entry.previousState, entry.snoozeUntil]);
      const group = groups.get(key);
      if (group) {
        group.threadIds.push(entry.threadId);
        group.restoreFrom[entry.threadId] = entry.expectedState ?? entry.previousState;
      } else groups.set(key, {
        snapshot: entry,
        threadIds: [entry.threadId],
        restoreFrom: { [entry.threadId]: entry.expectedState ?? entry.previousState },
      });
    }
    const restored = await Promise.all(
      [...groups.values()].map(({ snapshot: entry, threadIds, restoreFrom }) =>
        workflow.transitionMany(threadIds, entry.previousState, 'manual', entry.snoozeUntil, {
          refresh: false,
          restoreFrom,
        }),
      ),
    );
    if (restored.flat().length === 0) {
      toast.error(t('thread.result.restoreEmpty'));
      return false;
    }
    const restoredIds = new Set(restored.flat());
    // The backend commits Read with Done; the threads that were unread before
    // must come back unread, or Undo leaves the list different from before.
    const unreadAgain = snapshot
      .filter((entry) => entry.wasUnread && entry.expectedState === 'done' && restoredIds.has(entry.threadId))
      .map((entry) => entry.threadId);
    if (unreadAgain.length > 0) {
      try {
        await threads.setThreadsRead(unreadAgain, false);
      } catch (error) {
        // The workflow restore stands; the read mark is a lesser loss.
        console.warn('restoring unread after undo failed', error);
      }
    }
    refreshListsInBackground();
    // A sweep restores threads far below the loaded page; loading each one to
    // put the cursor on it would be one request per thread.
    if (reveal) {
      revealInBackground(snapshot.filter(entry => restoredIds.has(entry.threadId)).map(entry => entry.threadId));
    }
    return true;
  }

  function restoreStates(snapshot: StateSnapshot[], reveal = true) {
    return queue.run(snapshot.map((entry) => entry.threadId), () => restoreStatesNow(snapshot, reveal));
  }

  function showWorkflowUndo(
    snapshot: StateSnapshot[],
    nextState: WorkflowState,
    label: string,
    options: { reveal?: boolean; message?: (count: number) => string } = {},
  ) {
    const reveal = options.reveal ?? true;
    const message = options.message ?? ((count: number) => workflowResultMessage(count, nextState, label));
    snapshot = snapshot.map((entry) => ({ ...entry, expectedState: nextState }));
    toast.success(message(snapshot.length), {
      timeout: UNDO_TIMEOUT_MS,
      groupKey: reveal ? `workflow:${nextState}` : `sweep:${nextState}`,
      count: snapshot.length,
      groupMessage: message,
      action: {
        label: t('thread.actions.undo'),
        present: 'fab',
        handler: () => restoreStates(snapshot, reveal),
        batch: {
          key: reveal ? 'workflow:restore' : 'sweep:restore',
          items: snapshot,
          handler: (items) => restoreStates(items as StateSnapshot[], reveal),
        },
      },
    });
  }

  /**
   * One refresh for the whole batch. Every thread used to pull the full list
   * on its own, so archiving a smart folder of 20 mails ran 20 list queries —
   * the expensive one — back to back.
   *
   * refreshHead, not load: the optimistic updates have already changed the
   * list, and load() replaces the array with page one — dropping paged-in
   * tails and yanking the scroll right after every action.
   */
  async function refreshLists() {
    await Promise.all([threads.refreshHead(), mailboxes.load()]);
  }

  function refreshListsInBackground() {
    void refreshLists().catch(error => console.warn('refreshing mail after a thread action failed', error));
  }

  function revealInBackground(threadIds: string[], refreshLoaded = false) {
    void restorePlace(threadIds, refreshLoaded).catch(error => console.warn('revealing restored mail failed', error));
  }

  /** The counts and reason a stopped move's message names. */
  function stoppedCounts(stopped: BackendStoppedEarly) {
    return {
      applied: stopped.applied.length,
      total: stopped.applied.length + stopped.remaining.length,
      reason: translateBackendError(stopped.reason_key) ?? '',
    };
  }

  /** Move threads to a workflow state with undo. */
  /**
   * Single pane: a thread you just filed is no longer a place to stand.
   *
   * With three columns the reader simply shows the next thread and the list
   * stays put beside it. On a phone the thread *is* the screen, so filing it
   * leaves the user looking at something they have already dealt with, with no
   * indication that anything happened beyond a toast.
   */
  function continueTriageAfterFiling(threadIds: string[]) {
    if (route?.name !== 'thread') return;
    const open = route.params.id;
    if (typeof open !== 'string' || !threadIds.includes(open)) return;

    const nextThreadId = threads.activeThreadId;
    if (nextThreadId && !threadIds.includes(nextThreadId)) {
      void router?.replace({ name: 'thread', params: { id: nextThreadId } });
      return;
    }
    void router?.push({ name: 'inbox' });
  }

  /**
   * Resolves `true` once every thread is in `nextState`, whether this call
   * moved it or it already was there; `false` when any was refused, rolled
   * back or not found.
   */
  async function transitionThreads(
    threadIds: string[],
    nextState: WorkflowState,
    label: string,
    snoozeUntil?: string,
  ): Promise<boolean> {
    if (threadIds.length === 0) return true;

    const normalizedThreadIds = Array.from(new Set(threadIds));
    const knownIds = snapshotStates(normalizedThreadIds).map((entry) => entry.threadId);
    return queue.run(normalizedThreadIds, async () => {
      // A preceding move may evict this row while this action waits in its lane.
      if (knownIds.some((id) => !threads.find(id))) await threads.ensureThreadsLoaded(knownIds);
      const requested = snapshotStates(normalizedThreadIds);
      if (requested.length === 0) return false;
      const leftStates: Record<string, WorkflowState> = {};
      const applied = await workflow.transitionMany(
        normalizedThreadIds, nextState, 'manual', snoozeUntil, { refresh: false, leftStates },
      );

      // Offering undo for a thread the backend refused would be a lie — and the
      // failure already announced itself with its own toast.
      const appliedIds = new Set(applied);
      // Another device's change is not ours to undo.
      const snapshot = requested.filter((entry) => leftStates[entry.threadId]);
      const complete = requested.length === normalizedThreadIds.length && requested.every(
        (entry) => appliedIds.has(entry.threadId) || entry.previousState === nextState,
      );
      if (applied.length === 0) return complete;

      // A batch that only converged has nothing to undo, but the reader still
      // has to leave the filed thread.
      if (snapshot.length > 0) {
        // One receipt with one deadline for the whole batch, and one Undo payload.
        showWorkflowUndo(snapshot, nextState, label);
        if (nextState === 'waiting') showWhereWaitingWent();

        // A smart-folder close can publish an older Inbox page during persistence.
        // Reassert confirmed states before refreshing that projection.
        threads.applyWorkflowStates(snapshot.map((entry) => ({
          threadId: entry.threadId,
          state: nextState,
          snoozeUntil,
          unreadCount: nextState === 'done' ? 0 : undefined,
        })));
      }

      // The user may have selected other threads while this one was in flight.
      threads.deselectThreads(normalizedThreadIds);
      continueTriageAfterFiling(threadIds);

      // Neither Undo nor the next action on this thread should have to wait
      // for a read-only refresh once the workflow receipt is committed.
      refreshListsInBackground();
      return complete;
    });
  }

  /** Waiting mail leaves the list; say where it went, unless that is on screen. */
  function showWhereWaitingWent() {
    if (threads.workflowFilter === 'later') return;
    toast.info(t('thread.result.inLater'), {
      groupKey: 'later:show',
      action: { label: t('common.show'), handler: () => openView(router, 'later') },
    });
  }

  /**
   * Archive = the "done" workflow state; fully reversible. Resolves `false`
   * when a thread did not reach it; the failure has its own toast.
   */
  async function archive(threadIds: string[]): Promise<boolean> {
    return transitionThreads(threadIds, 'done', t('thread.state.done'));
  }

  async function snooze(threadIds: string[]): Promise<void> {
    await transitionThreads(threadIds, 'snoozed', t('thread.state.snoozed'));
  }

  async function snoozeAt(threadIds: string[], snoozeUntil: string): Promise<void> {
    await transitionThreads(threadIds, 'snoozed', t('thread.state.snoozed'), snoozeUntil);
  }

  async function waitForReply(threadIds: string[]): Promise<void> {
    await transitionThreads(threadIds, 'waiting', t('thread.state.waiting'));
  }

  async function setAside(threadIds: string[]): Promise<void> {
    await transitionThreads(threadIds, 'aside', t('thread.state.aside'));
  }

  async function moveToInbox(threadIds: string[]): Promise<void> {
    await transitionThreads(threadIds, 'inbox', t('thread.state.inbox'));
  }

  /**
   * Whether every given thread is Done already. Done on such a set would do
   * nothing, so each surface that offers Done offers the way back instead.
   */
  function allDone(threadIds: readonly string[]): boolean {
    return threadIds.length > 0
      && threadIds.every((threadId) => threads.find(threadId)?.workflowState === 'done');
  }

  /**
   * The primary action of a row, the reader, a selection or a section: Done,
   * or — for mail that is done already — back to the Inbox. A mixed set is
   * checked off, since that is the part that still changes anything.
   */
  async function toggleDone(threadIds: string[]): Promise<boolean> {
    if (allDone(threadIds)) return transitionThreads(threadIds, 'inbox', t('thread.state.inbox'));
    return archive(threadIds);
  }

  /** Block a sender; the backend atomically files matching threads remotely and locally. */
  async function blockSender(input: {
    pattern: string;
    accountId?: string | null;
    threadIds?: string[];
  }): Promise<void> {
    await backendBlockSender({ pattern: input.pattern, accountId: input.accountId });

    const threadIds = Array.from(
      new Set((input.threadIds ?? []).map((id) => id.trim()).filter(Boolean)),
    );
    if (threadIds.length === 0) return;

    // Blocking is remote-first: do not move the local focus until the backend
    // has durably queued the provider move and committed its local projection.
    threads.focusNeighborThread(threadIds);
    await refreshLists();
  }

  /** The Undo of any receipt-backed move: trash, spam or a move to a folder. */
  function receiptUndoAction(receipt: BackendTrashReceipt) {
    const undoToken = receipt.undo_token!;
    return {
      label: t('thread.actions.undo'),
      present: 'fab' as const,
      handler: () => queue.run(receipt.undo_thread_ids, async () => {
        try {
          await backendUndoTrash(undoToken);
          refreshListsInBackground();
          // Rows still loaded may predate the action (a folder move keeps them), so refresh those too.
          revealInBackground(receipt.undo_thread_ids, true);
          return true;
        } catch (err) {
          toast.error(backendErrorLabel(err, t('thread.result.restoreFailed')));
          return false;
        }
      }),
    };
  }

  /** Move a batch to a provider folder, then reload the changed projection. */
  async function moveToFolder(
    threadIds: string[],
    targetFolderId: string,
    targetLabel?: string,
  ): Promise<void> {
    const normalizedThreadIds = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    if (normalizedThreadIds.length === 0 || !targetFolderId) return;

    return queue.run(normalizedThreadIds, async () => {
      try {
        // The command durably queues the provider intent and changes the
        // local projection before returning. Do not treat it as provider delivery.
        const receipt = await threads.trackListWrite(() => backendMoveThreadsToFolder({
          threadIds: normalizedThreadIds,
          targetFolderId,
        }), normalizedThreadIds);
        const stopped = receipt.stopped_early;
        const folder = targetLabel || t('thread.move.fallbackFolder');
        const message = stopped
          ? t('thread.move.partlyMoved', { ...stoppedCounts(stopped), folder })
          : t('thread.move.moved', { folder });
        (stopped ? toast.warning : toast.success)(message, receipt.undo_token
          ? { timeout: UNDO_TIMEOUT_MS, action: receiptUndoAction(receipt) }
          : undefined);
        // Some messages in a conversation can stay in their original folder.
        // Re-read exactly the committed rows and let the current list filter
        // decide what stays visible. Never discard an unaffected, loaded tail.
        const applied = stopped ? stopped.applied : normalizedThreadIds;
        threads.deselectThreads(applied);
        void Promise.allSettled([
          threads.refreshThreads(applied).then(() => threads.refreshHead()),
          mailboxes.load(),
        ]);
      } catch (error) {
        // No optimistic row change to roll back on command failure.
        toast.error(t('thread.move.failed', {
          error: backendErrorLabel(error),
        }));
      }
    });
  }

  /**
   * Trash and spam share one shape: the store removes the rows optimistically,
   * the backend returns a receipt, and Undo hands that receipt back. The
   * receipt owns exact source folders and provider delivery state.
   */
  async function fileWithReceipt(
    threadIds: string[],
    file: (threadIds: string[]) => Promise<BackendTrashReceipt>,
    messages: { failed: string; result: (count: number) => string },
  ): Promise<void> {
    if (threadIds.length === 0) return;

    const knownIds = snapshotStates(threadIds).map((entry) => entry.threadId);
    return queue.run(threadIds, async () => {
      if (knownIds.some((id) => !threads.find(id))) await threads.ensureThreadsLoaded(knownIds);
      const snapshot = snapshotStates(threadIds);
      if (snapshot.length === 0) return;

      threads.focusNeighborThread(threadIds);

      let receipt: BackendTrashReceipt;
      try {
        // The store drops the threads from the list first and puts them back if
        // the backend refuses, so they are gone from the view immediately
        // instead of after a full reload of a large mailbox.
        receipt = await file(threadIds);
      } catch (err) {
        // Nothing was filed; the store already put the rows back.
        toast.error(backendErrorLabel(err, messages.failed));
        refreshListsInBackground();
        return;
      }

      // A move a later batch stopped filed only its first batches; the rest
      // stays listed and selected, and Undo covers exactly what moved.
      const stopped = receipt.stopped_early;
      const filed = stopped ? stopped.applied : threadIds;
      threads.deselectThreads(filed);
      continueTriageAfterFiling(filed);

      const queuedDeletions = receipt.queued_deletions?.length ?? 0;
      if (queuedDeletions > 0) toast.info(tc('thread.result.deletionQueued', queuedDeletions));
      if (receipt.permanently_deleted.length > 0) {
        toast.info(tc('thread.result.permanentlyDeleted', receipt.permanently_deleted.length));
      }
      const message = stopped
        ? t('thread.result.partlyFiled', stoppedCounts(stopped))
        : messages.result(receipt.undo_thread_ids.length);
      if (receipt.undo_thread_ids.length === 0) {
        if (stopped) toast.warning(message);
        return;
      }
      if (!receipt.undo_token) {
        (stopped ? toast.warning : toast.info)(message, { timeout: UNDO_TIMEOUT_MS });
        return;
      }

      (stopped ? toast.warning : toast.success)(message, {
        timeout: UNDO_TIMEOUT_MS,
        action: receiptUndoAction(receipt),
      });
    });
  }

  function canTrash(threadIds: readonly string[]): boolean {
    return threadIds.every((id) => {
      const thread = threads.find(id);
      if (!thread?.mailboxNames?.length
        || accounts.accounts.find(account => account.id === thread.accountId)?.provider !== 'gmail') {
        return true;
      }
      return !thread.mailboxNames.every(name => mailboxes.mailboxes.some(mailbox =>
        mailbox.account_id === thread.accountId && mailbox.name === name && mailbox.mailbox_type === 'trash'));
    });
  }

  async function trash(threadIds: string[]): Promise<void> {
    if (!canTrash(threadIds)) {
      toast.error(t('backend.errors.gmailPermanentDeleteUnavailable'));
      return;
    }
    await fileWithReceipt(threadIds, (ids) => threads.trashThreads(ids), {
      failed: t('thread.result.trashFailed'),
      result: (count) => tc('thread.result.trashed', count),
    });
  }

  /** Spam moves like trash, so it answers like trash: next thread, toast, Undo. */
  async function markSpam(threadIds: string[]): Promise<void> {
    await fileWithReceipt(threadIds, (ids) => threads.markThreadsSpam(ids), {
      failed: t('thread.result.spamFailed'),
      result: (count) => tc('thread.result.spammed', count),
    });
  }

  /**
   * Not spam teaches the local filter and clears the mark at once. Threads
   * that sit in Spam go back to the Inbox — one the filter moved itself
   * through its own move receipt, so it lands exactly where it was.
   */
  async function markNotSpam(threadIds: string[]): Promise<void> {
    const ids = Array.from(new Set(threadIds.map((id) => id.trim()).filter(Boolean)));
    if (ids.length === 0) return;
    return queue.run(ids, async () => {
      let receipt: Awaited<ReturnType<typeof threads.markThreadsNotSpam>>;
      try {
        receipt = await threads.markThreadsNotSpam(ids);
      } catch (err) {
        toast.error(backendErrorLabel(err, t('thread.result.notSpamFailed')));
        return;
      }
      const moved = receipt.moved_thread_ids.length;
      const message = moved > 0
        ? tc('thread.result.notSpamMoved', moved)
        : tc('thread.result.notSpam', ids.length);
      if (!receipt.undo_token) {
        toast.success(message);
        return;
      }
      // Undo unlearns the example and puts what moved back in Spam.
      toast.success(message, {
        timeout: UNDO_TIMEOUT_MS,
        action: {
          label: t('thread.actions.undo'),
          present: 'fab',
          handler: () => queue.run(ids, async () => {
            try {
              await backendUndoNotSpam(receipt);
              refreshListsInBackground();
              return true;
            } catch (err) {
              toast.error(backendErrorLabel(err, t('thread.result.notSpamUndoFailed')));
              return false;
            }
          }),
        },
      });
    });
  }

  /**
   * File a sender's Inbox mail: all of it, or everything but the newest
   * thread. Resolves to how many threads were filed. The sweep itself loads
   * on first use; it is not part of the startup bundle.
   */
  async function sweepSender(input: SenderSweepInput): Promise<number> {
    const { runSenderSweep } = await import('./senderSweepActions');
    return runSenderSweep({
      queue,
      threads,
      workflow,
      toast,
      undoTimeoutMs: UNDO_TIMEOUT_MS,
      showWorkflowUndo,
      workflowResultMessage,
      continueTriageAfterFiling,
      // Sweeps share the same receipt boundary, including their Undo.
      refreshLists: async () => refreshListsInBackground(),
    }, input);
  }

  /** Link threads to a topic; only the database receipt authorizes Undo. */
  async function addToTopic(threadIds: string[], topicId: string): Promise<void> {
    threadIds = Array.from(new Set(threadIds));
    if (threadIds.length === 0) return;
    const topicName = topics.byId(topicId)?.name ?? '';
    let added: Awaited<ReturnType<typeof topics.addItemsToTopic>>;
    try {
      added = await topics.addItemsToTopic(topicId, 'thread', threadIds);
    } catch (err) {
      toast.error(backendErrorLabel(err, t('thread.result.addToTopicFailed')));
      return;
    }
    // Undo unlinks only what this action linked; earlier members stay.
    toast.success(
      tc('thread.result.addedToTopic', threadIds.length, { topic: topicName }),
      {
        timeout: UNDO_TIMEOUT_MS,
        ...(added.length > 0 ? {
          action: {
            label: t('thread.actions.undo'),
            handler: () => attempt(
              () => topics.undoMemberships(topicId, 'thread', added, false),
              t('thread.result.removeFromTopicFailed'),
            ),
          },
        } : {}),
      },
    );
  }

  async function removeFromTopic(threadIds: string[], topicId: string): Promise<void> {
    threadIds = Array.from(new Set(threadIds));
    if (threadIds.length === 0) return;
    const topicName = topics.byId(topicId)?.name ?? '';
    const results = await Promise.allSettled(
      threadIds.map((threadId) => topics.removeItemFromTopic(topicId, 'thread', threadId)),
    );
    const removed = results.flatMap((result) =>
      result.status === 'fulfilled' && result.value !== null ? [result.value] : []);
    const failures = results.filter((result) => result.status === 'rejected');
    if (failures.length > 0 && removed.length === 0) {
      const error = failures[0]!.reason;
      toast.error(backendErrorLabel(error, t('thread.result.removeFromTopicFailed')));
      return;
    }
    const notify = failures.length > 0 ? toast.warning : toast.success;
    const message = failures.length > 0
      ? t('thread.result.removedFromTopicPartially', { topic: topicName, count: removed.length, failed: failures.length })
      : t('thread.result.removedFromTopic', { topic: topicName });
    notify(message, {
      timeout: UNDO_TIMEOUT_MS,
      ...(removed.length > 0 ? {
        action: {
          label: t('thread.actions.undo'),
          undo: true,
          // Partial failures need visible text on touch screens as well.
          present: failures.length === 0 ? 'fab' : undefined,
          handler: () => attempt(
            () => topics.undoMemberships(topicId, 'thread', removed, true),
            t('thread.result.addToTopicFailed'),
          ),
        },
      } : {}),
    });
  }

  /**
   * Pinning maps to the provider's star/flag and remains independent of
   * priority. The optimistic write and its rollback belong to the store; this
   * only decides which rows change and reports a refusal.
   */
  async function setPinned(threadIds: string[], pinned: boolean): Promise<void> {
    const targets = threadIds.filter((threadId) =>
      threads.threads.some((entry) => entry.id === threadId && entry.isStarred !== pinned));
    if (targets.length === 0) return;

    const applied = await attempt(
      () => threads.setThreadsStarred(targets, pinned),
      t('thread.result.pinFailed'),
    );
    if (!applied) return;

    toast.success(t('thread.result.pinChanged'), {
      timeout: UNDO_TIMEOUT_MS,
      action: {
        label: t('thread.actions.undo'),
        present: 'fab',
        handler: () => attempt(async () => {
          await threads.setThreadsStarred(targets, !pinned);
          await threads.refreshHead();
          await restorePlace(threadIds);
        }),
      },
    });
    threads.deselectThreads(threadIds);
    await threads.refreshHead();
  }

  async function togglePinned(threadId: string): Promise<void> {
    const thread = threads.find(threadId);
    if (!thread) return;
    await setPinned([threadId], !thread.isStarred);
  }

  async function attempt(
    operation: () => Promise<unknown>,
    fallbackMessage?: string,
  ): Promise<boolean> {
    try {
      await operation();
      return true;
    } catch (error) {
      toast.error(backendErrorLabel(error, fallbackMessage ?? t('backend.errors.mailActionFailed')));
      return false;
    }
  }

  /** Toggles between normal (1) and high (2); the store rolls back a refusal. */
  async function togglePriority(threadId: string): Promise<void> {
    const thread = threads.find(threadId);
    if (!thread) return;
    await attempt(
      () => threads.setPriority(threadId, thread.priority >= 2 ? 1 : 2),
      t('thread.result.priorityFailed'),
    );
  }

  async function setRead(ids: string[], read: boolean, options: { undo?: boolean } = {}) {
    const changed = ids.filter(id => {
      const thread = threads.find(id);
      return thread && (thread.unreadCount > 0) === read;
    });
    const applied = await attempt(() => threads.setThreadsRead(ids, read));
    if (applied && options.undo && changed.length > 0) {
      toast.success(t('thread.result.readChanged'), {
        timeout: UNDO_TIMEOUT_MS,
        action: {
          label: t('thread.actions.undo'),
          present: 'fab',
          handler: () => attempt(async () => {
            await threads.setThreadsRead(changed, !read);
            await threads.refreshHead();
            await restorePlace(ids);
          }),
        },
      });
    }
    return applied;
  }
  async function setMuted(target: string | string[], muted: boolean) {
    const ids = typeof target === 'string' ? [target] : target;
    const changed = ids.filter(id => {
      const thread = threads.find(id);
      return thread && Boolean(thread.isMuted) !== muted;
    });
    const applied = await attempt(() => threads.setThreadsMuted(changed, muted));
    if (applied && changed.length > 0) {
      toast.success(t('thread.result.muteChanged'), {
        timeout: UNDO_TIMEOUT_MS,
        action: {
          label: t('thread.actions.undo'),
          present: 'fab',
          handler: () => attempt(async () => {
            await threads.setThreadsMuted(changed, !muted);
            await threads.refreshHead();
            await restorePlace(ids);
          }),
        },
      });
    }
    return applied;
  }

  return {
    attempt,
    setRead,
    setMuted,
    markSpam,
    markNotSpam,
    archive,
    snooze,
    snoozeAt,
    waitForReply,
    setAside,
    moveToInbox,
    allDone,
    toggleDone,
    blockSender,
    sweepSender,
    moveToFolder,
    trash,
    canTrash,
    setPinned,
    togglePinned,
    togglePriority,
    transitionThreads,
    addToTopic,
    removeFromTopic,
  };
}
