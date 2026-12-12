// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendArchiveSenderSweepBatch,
  backendDismissMobileNotifications,
  backendListSenderSweepTargets,
  backendTransitionThreads,
  backendTrashSenderSweepBatch,
  backendTrashThreads,
  backendUndoTrash,
} from '@/services/backend';
import type { Thread } from '@/types/mail';
import { useThreadsStore } from '@/stores/threads';
import { useToast } from '@/composables/useToast';
import { useThreadActions } from '@/composables/useThreadActions';
import { SENDER_SWEEP_BATCH } from '@/composables/senderSweepActions';

vi.mock('vue-router', () => ({ useRoute: () => undefined, useRouter: () => undefined }));

const { calls, targetCount, unreadIds, readUndoIds } = vi.hoisted(() => ({
  calls: [] as Array<{ command: string; size: number }>,
  targetCount: { value: 0 },
  unreadIds: new Set<string>(),
  readUndoIds: new Set<string>(),
}));

vi.mock('@/services/backend', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/backend')>();
  return {
    ...actual,
    backendCommandsAvailable: () => true,
    backendSupportsNativeCommands: vi.fn(() => true),
    backendListSenderSweepTargets: vi.fn(async (input: { keep_latest: boolean }) => {
      calls.push({ command: 'list_sender_sweep_targets', size: 0 });
      const ids = Array.from({ length: targetCount.value }, (_, index) => `s-${index}`)
        .slice(input.keep_latest ? 1 : 0);
      return ids.map((id) => ({
        thread_id: id,
        workflow_state: 'inbox',
        last_message_date: '2026-08-01T10:00:00+00:00',
        unread_count: unreadIds.has(id) ? 1 : 0,
      }));
    }),
    backendTransitionThreads: vi.fn(async (input: { threads: Array<{ thread_id: string }> }) => {
      calls.push({ command: 'transition_threads', size: input.threads.length });
      return { applied: input.threads.map((entry) => entry.thread_id), failed: [] };
    }),
    backendArchiveSenderSweepBatch: vi.fn(async (_input, threadIds: string[]) => {
      calls.push({ command: 'archive_sender_sweep_batch', size: threadIds.length });
      return {
        applied: threadIds,
        failed: [],
        read: threadIds.map((id) => ({
          thread_id: id,
          unread_count: 0,
          undo: readUndoIds.has(id) ? readUndo(id) : null,
        })),
      };
    }),
    backendTrashThreads: vi.fn(),
    backendTrashSenderSweepBatch: vi.fn(async (_input, threadIds: string[]) => {
      calls.push({ command: 'trash_sender_sweep_batch', size: threadIds.length });
      return { undo_token: `receipt-${calls.length}`, undo_thread_ids: threadIds, permanently_deleted: [] };
    }),
    backendUndoTrash: vi.fn(async () => {
      calls.push({ command: 'undo_trash', size: 0 });
    }),
    backendSetThreadsRead: vi.fn(async (threadIds: string[]) => {
      calls.push({ command: 'set_threads_read', size: threadIds.length });
    }),
    backendDismissMobileNotifications: vi.fn(async () => {}),
    backendListThreads: vi.fn(async () => ({ threads: [], next_cursor: null, has_more: false })),
    backendListCachedThreads: vi.fn(async () => null),
    backendListMailboxes: vi.fn(async () => []),
    backendListSmartInboxSummary: vi.fn(async () => null),
    backendRecordFrontendDiagnostic: vi.fn(async () => {}),
  };
});

function loadedThread(id: string): Thread {
  return {
    id,
    accountId: 'acc-1',
    subject: id,
    participants: [{ name: 'News', email: 'news@shop.example' }],
    snippet: '',
    lastMessageAt: '2026-08-24T15:08:00.000Z',
    lastMessageAtMs: Date.parse('2026-08-24T15:08:00.000Z'),
    messageCount: 1,
    unreadCount: 1,
    hasAttachments: false,
    workflowState: 'inbox',
    priority: 0,
    mailboxNames: ['INBOX'],
  };
}

function sizes(command: string): number[] {
  return calls.filter((call) => call.command === command).map((call) => call.size);
}

function readUndo(id: string) {
  return { thread_id: id, account_id: 'acc-1', token: `read-${id}`, is_read: true };
}

describe('sender sweep', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    calls.length = 0;
    targetCount.value = 0;
    unreadIds.clear();
    readUndoIds.clear();
    useToast().clear();
  });

  afterEach(() => useToast().clear());

  it('archives thousands of threads in bounded batches with one receipt', async () => {
    targetCount.value = 2 * SENDER_SWEEP_BATCH + 50;
    const threads = useThreadsStore();
    // Only the first rows are loaded; the sweep reaches the rest by id.
    threads.threads = [loadedThread('s-0'), loadedThread('s-1')];
    // The fixture's list is empty; this test is about the transition, not the refresh that follows.
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();

    const filed = await useThreadActions().sweepSender({
      accountId: 'acc-1', email: 'news@shop.example', action: 'archive',
    });

    expect(filed).toBe(targetCount.value);
    expect(sizes('archive_sender_sweep_batch')).toEqual([SENDER_SWEEP_BATCH, SENDER_SWEEP_BATCH, 50]);
    expect(backendTransitionThreads).not.toHaveBeenCalled();
    expect(threads.find('s-0')?.workflowState).toBe('done');
    const toasts = useToast().state.toasts.filter((toast) => toast.tone === 'success');
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ count: targetCount.value, groupKey: 'sweep:done' });
  });

  it('says "X of Y" when part of a sweep was refused', async () => {
    targetCount.value = 5;
    vi.mocked(backendArchiveSenderSweepBatch).mockImplementationOnce(async (_input, ids) => ({
      applied: ids.slice(1),
      failed: [{ thread_id: ids[0]!, code: 'other', found: null, error: 'database is locked' }],
    }));
    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });
    const receipt = useToast().state.toasts.find((toast) => toast.tone === 'success')!;
    expect(receipt.message).toBe('4 of 5 conversations done');
  });

  it('leaves a thread another device already archived out of the Undo receipt', async () => {
    targetCount.value = 3;
    vi.mocked(backendArchiveSenderSweepBatch).mockImplementationOnce(async (_input, ids) => ({
      applied: ids.slice(1),
      failed: [],
    }));
    const threads = useThreadsStore();
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();

    const filed = await useThreadActions().sweepSender({
      accountId: 'acc-1', email: 'news@shop.example', action: 'archive',
    });

    expect(filed).toBe(2);
    const receipt = useToast().state.toasts.find((toast) => toast.tone === 'success')!;
    const items = receipt.action?.batch?.items as Array<{ threadId: string }>;
    expect(items.map((item) => item.threadId)).toEqual(['s-1', 's-2']);
  });

  it('leaves a loaded target alone that moved on since the sweep listed it', async () => {
    targetCount.value = 3;
    const threads = useThreadsStore();
    // Done cannot go back to Waiting, and a snoozed thread would lose its wake time.
    threads.threads = [
      { ...loadedThread('s-0'), workflowState: 'waiting' },
      { ...loadedThread('s-1'), workflowState: 'snoozed', snoozeUntil: '2026-09-01T08:00:00.000Z' },
      loadedThread('s-2'),
    ];
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();

    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });

    const sent = vi.mocked(backendArchiveSenderSweepBatch).mock.calls[0]![1];
    expect(sent).toEqual(['s-2']);
    const undo = useToast().state.toasts.find((toast) => toast.tone === 'success')!.action!;
    await undo.handler();
    const restore = vi.mocked(backendTransitionThreads).mock.calls.at(-1)![0];
    expect(restore).toMatchObject({ to: 'inbox' });
    expect(restore.threads.map((entry) => entry.thread_id)).toEqual(['s-2']);
  });

  it('checks each batch against the row as it is when the batch starts', async () => {
    targetCount.value = SENDER_SWEEP_BATCH + 1;
    const threads = useThreadsStore();
    const last = `s-${SENDER_SWEEP_BATCH}`;
    threads.threads = [loadedThread(last)];
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();
    let release!: () => void;
    vi.mocked(backendArchiveSenderSweepBatch).mockImplementationOnce(async (_input, ids) => {
      await new Promise<void>((resolve) => { release = resolve; });
      return { applied: ids, failed: [] };
    });

    const sweeping = useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });
    await vi.waitFor(() => expect(release).toBeTypeOf('function'));
    // The last target is snoozed while the first batch files.
    threads.threads = [{ ...loadedThread(last), workflowState: 'snoozed', snoozeUntil: '2026-09-01T08:00:00.000Z' }];
    release();
    await sweeping;

    const sent = vi.mocked(backendArchiveSenderSweepBatch).mock.calls.flatMap(([, ids]) => ids);
    expect(sent).toHaveLength(SENDER_SWEEP_BATCH);
    expect(sent).not.toContain(last);
  });

  it('deselects and moves on only for the threads that were filed', async () => {
    targetCount.value = 2;
    const threads = useThreadsStore();
    const deselect = vi.spyOn(threads, 'deselectThreads');
    vi.mocked(backendArchiveSenderSweepBatch).mockImplementationOnce(async () => ({
      applied: ['s-0'],
      failed: [{ thread_id: 's-1', code: 'state_changed', found: 'snoozed', error: 'backend.errors.workflowStateChanged' }],
    }));

    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });

    expect(deselect).toHaveBeenCalledWith(['s-0']);
  });

  it('gives unread back only for a thread that was unread when the sweep filed it', async () => {
    targetCount.value = 2;
    unreadIds.add('s-0');
    unreadIds.add('s-1');
    readUndoIds.add('s-1');
    const threads = useThreadsStore();
    // The listing called both unread; s-0 was read meanwhile.
    threads.threads = [{ ...loadedThread('s-0'), unreadCount: 0 }, loadedThread('s-1')];
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();

    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });
    calls.length = 0;
    await useToast().state.toasts.find((toast) => toast.tone === 'success')!.action!.handler();

    expect(vi.mocked(backendTransitionThreads).mock.calls.at(-1)?.[1]).toEqual([readUndo('s-1')]);
    expect(sizes('set_threads_read')).toEqual([]);
  });

  it('keeps the latest thread when asked', async () => {
    targetCount.value = 4;
    await useThreadActions().sweepSender({
      accountId: 'acc-1', email: 'news@shop.example', action: 'archive', keepLatest: true,
    });
    const input = vi.mocked(backendListSenderSweepTargets).mock.calls[0]![0];
    expect(input).toMatchObject({ account_id: 'acc-1', sender_email: 'news@shop.example', keep_latest: true });
    expect(backendArchiveSenderSweepBatch).toHaveBeenCalledExactlyOnceWith(input, ['s-1', 's-2', 's-3']);
  });

  it('undoes a sweep without loading each restored thread, and gives unread back', async () => {
    targetCount.value = 3;
    unreadIds.add('s-2');
    readUndoIds.add('s-2');
    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'archive' });
    calls.length = 0;

    const undo = useToast().state.toasts.find((toast) => toast.tone === 'success')!.action!;
    await undo.handler();

    const [restore, receipts] = vi.mocked(backendTransitionThreads).mock.calls.at(-1)!;
    expect(restore).toMatchObject({ to: 'inbox' });
    expect(restore.threads.map((entry) => entry.thread_id)).toEqual(['s-0', 's-1', 's-2']);
    expect(receipts).toEqual([readUndo('s-2')]);
    // No per-thread `get_threads` to put the cursor back on a row far below.
    expect(calls.map((call) => call.command)).toEqual(['transition_threads']);
  });

  it('moves to Trash in batches and undoes every receipt', async () => {
    targetCount.value = SENDER_SWEEP_BATCH + 1;
    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'trash' });

    expect(sizes('trash_sender_sweep_batch')).toEqual([SENDER_SWEEP_BATCH, 1]);
    expect(backendTrashThreads).not.toHaveBeenCalled();
    const toast = useToast().state.toasts.find((entry) => entry.tone === 'success')!;
    expect(toast.message).toContain(String(SENDER_SWEEP_BATCH + 1));
    await toast.action!.handler();
    expect(vi.mocked(backendUndoTrash).mock.calls.map(([token]) => token)).toHaveLength(2);
  });

  it('still undoes later Trash receipts when an earlier receipt fails', async () => {
    targetCount.value = SENDER_SWEEP_BATCH + 1;
    await useThreadActions().sweepSender({ accountId: 'acc-1', email: 'news@shop.example', action: 'trash' });
    vi.mocked(backendUndoTrash).mockRejectedValueOnce(new Error('Receipt expired'));

    const undo = useToast().state.toasts.find((toast) => toast.tone === 'success')!.action!;
    expect(await undo.handler()).toBe(false);
    expect(backendUndoTrash).toHaveBeenCalledTimes(2);
    expect(useToast().state.toasts.some((toast) => toast.tone === 'error')).toBe(true);
  });

  it('leaves a refused trash batch untouched and undoes only the threads that moved', async () => {
    targetCount.value = SENDER_SWEEP_BATCH + 1;
    const last = `s-${SENDER_SWEEP_BATCH}`;
    const threads = useThreadsStore();
    threads.threads = [loadedThread('s-0'), loadedThread(last)];
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();
    const focus = vi.spyOn(threads, 'focusNeighborThread');
    const deselect = vi.spyOn(threads, 'deselectThreads');
    vi.mocked(backendTrashSenderSweepBatch)
      .mockImplementationOnce(async (_input, ids) => ({
        undo_token: 'moved', undo_thread_ids: ids, permanently_deleted: [],
      }))
      .mockResolvedValueOnce({ undo_token: null, undo_thread_ids: [], permanently_deleted: [] });

    const filed = await useThreadActions().sweepSender({
      accountId: 'acc-1', email: 'news@shop.example', action: 'trash',
    });

    const input = vi.mocked(backendListSenderSweepTargets).mock.calls[0]![0];
    expect(backendTrashSenderSweepBatch).toHaveBeenLastCalledWith(input, [last]);
    expect(filed).toBe(SENDER_SWEEP_BATCH);
    expect(threads.find(last)?.workflowState).toBe('inbox');
    const moved = Array.from({ length: SENDER_SWEEP_BATCH }, (_, index) => `s-${index}`);
    expect(focus).toHaveBeenCalledExactlyOnceWith(moved);
    expect(deselect).toHaveBeenCalledExactlyOnceWith(moved);
    expect(backendDismissMobileNotifications).toHaveBeenCalledExactlyOnceWith(moved);
    const toast = useToast().state.toasts.find((entry) => entry.tone === 'success')!;
    expect(toast.message).toBe('200 of 201 conversations moved to Trash');
    await toast.action!.handler();
    expect(backendUndoTrash).toHaveBeenCalledExactlyOnceWith('moved');
  });

  it('says so when there is nothing to sweep', async () => {
    targetCount.value = 0;
    const filed = await useThreadActions().sweepSender({
      accountId: 'acc-1', email: 'news@shop.example', action: 'trash',
    });
    expect(filed).toBe(0);
    expect(backendTrashSenderSweepBatch).not.toHaveBeenCalled();
    expect(useToast().state.toasts[0]?.tone).toBe('info');
  });
});
