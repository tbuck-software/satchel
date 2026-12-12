/**
 * The one-shot sender sweep behind `useThreadActions().sweepSender`, loaded on
 * first use so the startup bundle does not carry it.
 *
 * The backend rechecks the previewed threads in bounded batches. Only
 * committed changes are displayed and offered as one Undo.
 */
import {
  backendArchiveSenderSweepBatch,
  backendDismissMobileNotifications,
  backendListSenderSweepTargets,
  backendTrashSenderSweepBatch,
  backendUndoTrash,
  type BackendSweepTarget,
  type BackendTrashReceipt,
} from '@/services/backend';
import type { useThreadsStore } from '@/stores/threads';
import type { useToast } from '@/composables/useToast';
import type { createThreadActionQueue } from './threadActionQueue';
import type { StateSnapshot } from './useThreadActions';
import type { WorkflowState } from '@/types/workflow';
import { t, tc } from '@/i18n/runtime';
import { backendErrorLabel } from '@/utils/backendErrorLabels';

/**
 * Threads per request, the backend's `SWEEP_BATCH`. A sweep of thousands of
 * threads is a few dozen bounded requests the list stays responsive between,
 * not one request that holds the database for seconds.
 */
export const SENDER_SWEEP_BATCH = 200;

export type SenderSweepAction = 'archive' | 'trash';

export interface SenderSweepInput {
  accountId: string;
  email: string;
  action: SenderSweepAction;
  keepLatest?: boolean;
}

/** What `useThreadActions` lends the sweep: its queue, receipts and refresh. */
export interface SenderSweepContext {
  queue: ReturnType<typeof createThreadActionQueue>;
  threads: ReturnType<typeof useThreadsStore>;
  toast: ReturnType<typeof useToast>;
  undoTimeoutMs: number;
  showWorkflowUndo: (
    snapshot: StateSnapshot[],
    nextState: WorkflowState,
    label: string,
    options?: { reveal?: boolean; message?: (count: number) => string },
  ) => void;
  workflowResultMessage: (count: number, state: WorkflowState, fallback: string) => string;
  continueTriageAfterFiling: (threadIds: string[]) => void;
  refreshLists: () => Promise<unknown>;
}

function batches<T>(items: readonly T[], size = SENDER_SWEEP_BATCH): T[][] {
  const out: T[][] = [];
  for (let start = 0; start < items.length; start += size) out.push(items.slice(start, start + size));
  return out;
}

export async function runSenderSweep(ctx: SenderSweepContext, input: SenderSweepInput): Promise<number> {
  const selection = {
    account_id: input.accountId,
    sender_email: input.email,
    keep_latest: input.keepLatest ?? false,
    older_than_days: null,
  };
  let targets: BackendSweepTarget[];
  try {
    targets = await backendListSenderSweepTargets(selection);
  } catch (error) {
    ctx.toast.error(backendErrorLabel(error, t('sweep.result.failed')));
    return 0;
  }
  if (targets.length === 0) {
    ctx.toast.info(t('sweep.result.nothing', { sender: input.email }));
    return 0;
  }
  return input.action === 'archive'
    ? archiveSweep(ctx, targets, selection)
    : trashSweep(ctx, targets, selection);
}

type SweepSelection = Parameters<typeof backendListSenderSweepTargets>[0];

function archiveSweep(
  ctx: SenderSweepContext,
  targets: BackendSweepTarget[],
  selection: SweepSelection,
): Promise<number> {
  const ids = targets.map((target) => target.thread_id);
  return ctx.queue.run(ids, async () => {
    const snapshot: StateSnapshot[] = [];
    const unreadById = new Map<string, number>();
    for (const batch of batches(targets)) {
      // Loaded state is checked as each batch starts: earlier batches take time. A
      // loaded row that moved on is not ours to file (Undo could not put it back); a row not
      // loaded is held to its listed state by the backend's compare-and-swap.
      const mine = batch.filter((target) => {
        const row = ctx.threads.find(target.thread_id);
        return !row || row.workflowState === target.workflow_state;
      });
      if (mine.length === 0) continue;
      const batchIds = mine.map((target) => target.thread_id);
      try {
        const result = await ctx.threads.trackListWrite(
          () => backendArchiveSenderSweepBatch(selection, batchIds), batchIds,
        );
        const applied = new Set(result.applied);
        const readById = new Map((result.read ?? []).map((read) => [read.thread_id, read]));
        for (const target of mine) {
          if (!applied.has(target.thread_id)) continue;
          const read = readById.get(target.thread_id);
          unreadById.set(target.thread_id, read?.unread_count ?? 0);
          snapshot.push({
            threadId: target.thread_id,
            previousState: target.workflow_state,
            ...(read?.undo ? { readUndo: read.undo } : {}),
          });
        }
      } catch (error) {
        ctx.toast.error(backendErrorLabel(error, t('sweep.result.failed')));
        break;
      }
    }
    const applied = snapshot.map((entry) => entry.threadId);
    const total = targets.length;
    if (applied.length > 0) {
      ctx.threads.focusNeighborThread(applied);
      ctx.threads.applyWorkflowStates(applied.map((threadId) => ({
        threadId, state: 'done', unreadCount: unreadById.get(threadId),
      })));
      const label = t('thread.state.done');
      ctx.showWorkflowUndo(snapshot, 'done', label, {
        reveal: false,
        message: (count) => count === total
          ? ctx.workflowResultMessage(count, 'done', label)
          : t('sweep.result.archivedOf', { count, total }),
      });
      ctx.threads.deselectThreads(applied);
      ctx.continueTriageAfterFiling(applied);
      void backendDismissMobileNotifications(applied).catch(() => {});
    } else {
      ctx.toast.info(t('sweep.result.archivedOf', { count: 0, total }));
    }
    await ctx.refreshLists();
    return applied.length;
  });
}

function trashSweep(
  ctx: SenderSweepContext,
  targets: BackendSweepTarget[],
  selection: SweepSelection,
): Promise<number> {
  const ids = targets.map((target) => target.thread_id);
  return ctx.queue.run(ids, async () => {
    const receipts: BackendTrashReceipt[] = [];
    for (const batch of batches(ids)) {
      try {
        receipts.push(await ctx.threads.trackListWrite(
          () => backendTrashSenderSweepBatch(selection, batch), batch,
        ));
      } catch (error) {
        // The batches before this one stand; their Undo follows below.
        ctx.toast.error(backendErrorLabel(error, t('thread.result.trashFailed')));
        break;
      }
    }
    const undoIds = receipts.flatMap((receipt) => receipt.undo_thread_ids);
    const tokens = receipts.flatMap((receipt) => receipt.undo_token ? [receipt.undo_token] : []);
    if (undoIds.length > 0) {
      ctx.threads.focusNeighborThread(undoIds);
      ctx.threads.applyWorkflowStates(undoIds.map((threadId) => ({ threadId, state: 'done' })));
      ctx.threads.deselectThreads(undoIds);
      ctx.continueTriageAfterFiling(undoIds);
      void backendDismissMobileNotifications(undoIds).catch(() => {});
    }
    await ctx.refreshLists();
    const message = undoIds.length === ids.length
      ? tc('sweep.result.trashed', undoIds.length)
      : t('sweep.result.trashedOf', { count: undoIds.length, total: ids.length });
    if (tokens.length === 0) {
      ctx.toast.info(message, { timeout: ctx.undoTimeoutMs });
      return undoIds.length;
    }
    ctx.toast.success(message, {
      timeout: ctx.undoTimeoutMs,
      action: {
        label: t('thread.actions.undo'),
        present: 'fab',
        handler: () => ctx.queue.run(undoIds, async () => {
          let restored = true;
          for (const token of tokens) {
            try {
              await backendUndoTrash(token);
            } catch (err) {
              ctx.toast.error(backendErrorLabel(err, t('thread.result.restoreFailed')));
              restored = false;
            }
          }
          await ctx.refreshLists();
          return restored;
        }),
      },
    });
    return undoIds.length;
  });
}
