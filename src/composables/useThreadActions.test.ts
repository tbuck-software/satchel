import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useAccountsStore } from '@/stores/accounts';

const trashMock = vi.fn();
const spamMock = vi.fn();
const notSpamMock = vi.fn();
const undoNotSpamMock = vi.fn();
const readMock = vi.fn();
const undoReadMock = vi.fn();
const moveMock = vi.fn();
const undoTrashMock = vi.fn();
const blockMock = vi.fn();
const starMock = vi.fn((threadIds: string[], starred: boolean) => {
  for (const thread of threadState.threads) {
    if (threadIds.includes(thread.id as string)) thread.isStarred = starred;
  }
});
const transitionMock = vi.fn();
const priorityMock = vi.fn();
const transitionManyMock = vi.fn();
const loadThreadsMock = vi.fn();
const refreshHeadMock = vi.fn();
const refreshThreadsMock = vi.fn();
const loadMailboxesMock = vi.fn();
const setWorkflowStateMock = vi.fn((threadId: string, state: string, snoozeUntil?: string) => {
  const thread = threadState.threads.find((entry) => entry.id === threadId);
  if (!thread) return;
  thread.workflowState = state;
  thread.snoozeUntil = snoozeUntil;
});
const applyWorkflowStatesMock = vi.fn((mutations: Array<Record<string, unknown>>) => {
  for (const mutation of mutations) {
    const thread = threadState.threads.find((entry) => entry.id === mutation.threadId);
    if (!thread) continue;
    thread.workflowState = mutation.state;
    thread.snoozeUntil = mutation.snoozeUntil;
    if (mutation.unreadCount !== undefined) thread.unreadCount = mutation.unreadCount;
  }
});

const threadState = {
  activeThreadId: 'thread-1',
  selectedThreadIds: [] as string[],
  selectThread: vi.fn((id: string) => { threadState.activeThreadId = id; }),
  threads: [] as Array<Record<string, unknown>>,
  find: (threadId: string) => threadState.threads.find((entry) => entry.id === threadId),
  ensureThreadLoaded: vi.fn(),
  ensureThreadsLoaded: vi.fn(),
  whenListWritesQuiet: vi.fn(async () => {}),
  removalGuard: () => ({ removed: () => false, release: () => {} }),
  trackListWrite: <T>(write: () => Promise<T>) => write(),
  clearSelection: vi.fn(),
  deselectThreads: vi.fn(),
  focusNeighborThread: vi.fn(),
  setWorkflowState: setWorkflowStateMock,
  applyWorkflowStates: applyWorkflowStatesMock,
  load: loadThreadsMock,
  // Post-action refreshes merge (refreshHead) instead of reloading page one.
  refreshHead: refreshHeadMock,
  refreshThreads: refreshThreadsMock,
  // Owns the optimistic removal and its rollback.
  trashThreads: (...args: unknown[]) => trashMock(...args),
  blockSender: (...args: unknown[]) => blockMock(...args),
  markThreadsSpam: (...args: unknown[]) => spamMock(...args),
  markThreadsNotSpam: (...args: unknown[]) => notSpamMock(...args),
  setThreadsRead: (...args: unknown[]) => readMock(...args),
  undoThreadsRead: (...args: unknown[]) => undoReadMock(...args),
  // Owns the optimistic star and its rollback.
  setThreadsStarred: (...args: [string[], boolean]) => starMock(...args),
  setPriority: (...args: unknown[]) => priorityMock(...args),
};

const mailboxState = {
  mailboxes: [] as Array<Record<string, unknown>>,
  load: loadMailboxesMock,
};

const dismissToastMock = vi.hoisted(() => vi.fn());
const toasts: Array<{
  message: string;
  tone: string;
  count?: number;
  groupKey?: string;
  action?: {
    label: string;
    handler: () => unknown | Promise<unknown>;
    batch?: {
      key: string;
      items: unknown[];
      handler: (items: unknown[]) => unknown | Promise<unknown>;
    };
  };
}> = [];

vi.mock('@/services/backend', () => ({
  backendMoveThreadsToFolder: (...args: unknown[]) => moveMock(...args),
  backendUndoTrash: (...args: unknown[]) => undoTrashMock(...args),
  backendUndoNotSpam: (...args: unknown[]) => undoNotSpamMock(...args),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
}));

// useThreadActions pulls in the topics store for addToTopic/removeFromTopic;
// stub it out so the backend mock above stays minimal.
const topicAddMock = vi.hoisted(() => vi.fn());
const topicRemoveMock = vi.hoisted(() => vi.fn());
const topicMembershipsMock = vi.hoisted(() => vi.fn());
const topicUndoMock = vi.hoisted(() => vi.fn());
vi.mock('@/stores/topics', () => ({
  useTopicsStore: () => ({
    byId: () => undefined,
    hasMembershipsFor: () => true,
    loadMembershipsFor: topicMembershipsMock,
    addItemsToTopic: topicAddMock,
    removeItemFromTopic: topicRemoveMock,
    undoMemberships: topicUndoMock,
  }),
}));

vi.mock('@/stores/threads', () => ({ useThreadsStore: () => threadState }));
vi.mock('@/stores/mailboxes', () => ({ useMailboxesStore: () => mailboxState }));
vi.mock('@/composables/useWorkflow', () => ({
  useWorkflow: () => ({
    transition: (...args: unknown[]) => transitionMock(...args),
    // Like the real one, report the state each changed thread left.
    transitionMany: async (...args: unknown[]) => {
      const applied = await transitionManyMock(...args) as string[];
      const left = (args[4] as { leftStates?: Record<string, unknown> } | undefined)?.leftStates;
      for (const id of applied ?? []) if (left) left[id] = threadState.find(id)?.workflowState;
      return applied;
    },
  }),
}));
vi.mock('@/composables/useToast', () => ({
  useToast: () => ({
    success: (message: string, opts?: Record<string, unknown>) => {
      toasts.push({
        message,
        tone: 'success',
        count: opts?.count as number | undefined,
        groupKey: opts?.groupKey as string | undefined,
        action: opts?.action as never,
      });
    },
    info: (message: string, opts?: Record<string, unknown>) => {
      toasts.push({ message, tone: 'info', action: opts?.action as never });
    },
    warning: (message: string, opts?: Record<string, unknown>) => {
      toasts.push({ message, tone: 'warning', action: opts?.action as never });
      return `toast-${toasts.length}`;
    },
    dismiss: dismissToastMock,
    error: (message: string) => {
      toasts.push({ message, tone: 'error' });
    },
  }),
}));

import { useThreadActions } from './useThreadActions';
import { useUiStore } from '@/stores/ui';
import { registerListKeyboardNavigation } from './useListKeyboardNavigation';


function seedThread(overrides: Record<string, unknown> = {}) {
  return {
    id: 'thread-1',
    accountId: 'acc-1',
    workflowState: 'inbox',
    isStarred: false,
    unreadCount: 0,
    ...overrides,
  };
}

async function runGroupedUndo() {
  const actions = toasts.flatMap((entry) => entry.action ? [entry.action] : []);
  const batch = actions[0]?.batch;
  if (batch && actions.every((action) => action.batch?.key === batch.key)) {
    await batch.handler(actions.flatMap((action) => action.batch?.items ?? []));
    return;
  }
  for (const action of actions) await action.handler();
}

describe('useThreadActions', () => {
  beforeEach(() => {
    undoTrashMock.mockReset();
    setActivePinia(createPinia());
    toasts.length = 0;
    for (const mock of [trashMock, spamMock, moveMock, blockMock, transitionMock, transitionManyMock, loadThreadsMock, refreshHeadMock, refreshThreadsMock, loadMailboxesMock]) {
      mock.mockReset();
      mock.mockResolvedValue(undefined);
    }
    trashMock.mockResolvedValue({ undo_token: 'receipt-1', undo_thread_ids: ['thread-1'], permanently_deleted: [] });
    spamMock.mockResolvedValue({ undo_token: 'spam-receipt', undo_thread_ids: ['thread-1'], permanently_deleted: [] });
    // `transition` reports whether the backend accepted the change;
    // `transitionMany` reports the ids it actually changed.
    moveMock.mockResolvedValue({ undo_token: null, undo_thread_ids: [], permanently_deleted: [] });
    transitionMock.mockResolvedValue(true);
    transitionManyMock.mockImplementation(async (threadIds: string[]) => [...threadIds]);
    threadState.ensureThreadLoaded.mockReset();
    threadState.ensureThreadsLoaded.mockReset();
    threadState.clearSelection.mockReset();
    threadState.deselectThreads.mockReset();
    threadState.focusNeighborThread.mockReset();
    // Keeps its store-like implementation; mockReset would drop it.
    starMock.mockClear();
    setWorkflowStateMock.mockClear();
    applyWorkflowStatesMock.mockClear();
    threadState.activeThreadId = 'thread-1';
    threadState.selectedThreadIds = [];
    threadState.threads = [seedThread()];
    mailboxState.mailboxes = [{ id: 'folder-inbox', account_id: 'acc-1', mailbox_type: 'inbox' }];
  });

  it.each([{ ids: ['thread-1'] }, { ids: ['thread-1', 'thread-2'] }])('restores the reader and selection after navigation: $ids', async ({ ids }) => {
    threadState.threads = ids.map(id => seedThread({ id }));
    threadState.selectedThreadIds = [...ids];
    await useThreadActions().archive(ids);
    threadState.activeThreadId = 'next-thread';
    threadState.selectedThreadIds = ['next-thread'];

    await toasts[0]?.action?.handler();

    await vi.waitFor(() => {
      expect(threadState.activeThreadId).toBe(ids[0]);
      expect(threadState.selectedThreadIds).toEqual(ids.length > 1 ? ids : []);
    });
  });

  it('hands focus to the list after refresh and reselects after revealing a folder', async () => {
    const focusThread = vi.fn(() => {
      threadState.selectedThreadIds = [];
      return true;
    });
    const unregister = registerListKeyboardNavigation({
      move: () => false, open: () => false, back: () => false, focusThread,
    });
    try {
      threadState.threads = [seedThread(), seedThread({ id: 'thread-2' })];
      await useThreadActions().archive(['thread-1', 'thread-2']);
      await toasts[0]?.action?.handler();
      await vi.waitFor(() => {
        expect(focusThread).toHaveBeenCalledWith('thread-1');
        expect(focusThread.mock.invocationCallOrder[0]).toBeGreaterThan(refreshHeadMock.mock.invocationCallOrder.at(-1)!);
        expect(threadState.selectedThreadIds).toEqual(['thread-1', 'thread-2']);
      });
    } finally { unregister(); }
  });

  it('restores the reader and selection after trash undo', async () => {
    threadState.threads = [seedThread(), seedThread({ id: 'thread-2' })];
    trashMock.mockResolvedValueOnce({ undo_token: 'receipt', undo_thread_ids: ['thread-1', 'thread-2'], permanently_deleted: [] });
    await useThreadActions().trash(['thread-1', 'thread-2']);
    threadState.activeThreadId = 'next-thread';
    await toasts[0]?.action?.handler();
    await vi.waitFor(() => {
      expect(threadState.activeThreadId).toBe('thread-1');
      expect(threadState.selectedThreadIds).toEqual(['thread-1', 'thread-2']);
    });
  });

  it('selects only threads whose workflow restore succeeded', async () => {
    threadState.threads = [seedThread(), seedThread({ id: 'thread-2' })];
    await useThreadActions().archive(['thread-1', 'thread-2']);
    transitionManyMock.mockResolvedValueOnce(['thread-2']);
    await toasts[0]?.action?.handler();
    await vi.waitFor(() => {
      expect(threadState.activeThreadId).toBe('thread-2');
      expect(threadState.selectedThreadIds).toEqual([]);
    });
  });

  it.each([true, false])('uses the committed receipt for mark read=%s', async (isRead) => {
    threadState.threads = [seedThread({ unreadCount: 1 }), seedThread({ id: 'thread-2' })];
    const receipt = { thread_id: 'thread-2', account_id: 'acc-1', token: 'read-2', is_read: isRead };
    readMock.mockResolvedValueOnce([receipt]);
    undoReadMock.mockClear();
    await useThreadActions().setRead(['thread-1', 'thread-2'], isRead, { undo: true });
    await toasts[0]!.action!.handler();
    expect(undoReadMock).toHaveBeenCalledExactlyOnceWith([receipt]);
    expect(readMock).not.toHaveBeenCalledWith(['thread-2'], !isRead);
  });

  it('offers no read undo when the backend returned no changes', async () => {
    threadState.threads = [seedThread({ unreadCount: 1 })];
    readMock.mockResolvedValueOnce([]);
    await useThreadActions().setRead(['thread-1'], true, { undo: true });
    expect(toasts).toHaveLength(0);
  });

  it('serializes one thread across action instances and snapshots its latest state', async () => {
    let finish!: (ids: string[]) => void;
    transitionManyMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const first = useThreadActions().archive(['thread-1']);
    const second = useThreadActions().setAside(['thread-1']);
    expect(transitionManyMock).toHaveBeenCalledTimes(1);
    finish(['thread-1']);
    await Promise.all([first, second]);
    expect(transitionManyMock).toHaveBeenCalledTimes(2);
    expect(toasts.at(-1)?.action?.batch?.items).toEqual([
      { threadId: 'thread-1', previousState: 'done', expectedState: 'aside' },
    ]);
  });

  it.each(['setAside', 'trash'] as const)('rehydrates a queued %s after the preceding action evicts its row', async (action) => {
    let finish!: (ids: string[]) => void;
    transitionManyMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    refreshHeadMock.mockImplementationOnce(async () => { threadState.threads = []; });
    threadState.ensureThreadsLoaded.mockImplementation(async () => {
      if (threadState.threads.length === 0) threadState.threads = [seedThread({ workflowState: 'done' })];
    });
    const actions = useThreadActions();
    const first = actions.archive(['thread-1']);
    const second = actions[action](['thread-1']);
    finish(['thread-1']);
    await Promise.all([first, second]);
    expect(threadState.ensureThreadsLoaded).toHaveBeenLastCalledWith(['thread-1']);
    if (action === 'trash') expect(trashMock).toHaveBeenCalledExactlyOnceWith(['thread-1']);
    else expect(transitionManyMock).toHaveBeenLastCalledWith(['thread-1'], 'aside', 'manual', undefined, expect.objectContaining({ refresh: false }));
    expect(toasts.at(-1)?.action).toBeDefined();
  });

  it('offers undo after archiving and restores the previous state', async () => {
    threadState.threads = [seedThread({ workflowState: 'inbox' })];
    const actions = useThreadActions();

    await actions.archive(['thread-1']);

    // The batch defers the (expensive) list refresh to a single call at the end.
    expect(transitionManyMock).toHaveBeenCalledWith(['thread-1'], 'done', 'manual', undefined, expect.objectContaining({ refresh: false }));
    expect(refreshHeadMock).toHaveBeenCalledTimes(1);
    const toast = toasts.at(-1);
    expect(toast?.action?.label).toBe('Undo');

    transitionManyMock.mockClear();
    toast!.action!.handler();
    await vi.waitFor(() =>
      expect(transitionManyMock).toHaveBeenCalledWith(['thread-1'], 'inbox', 'manual', undefined, expect.objectContaining({ refresh: false })),
    );
  });

  // Owner report: in Done, every surface offered Done again.
  it('sends done mail back to the inbox where it would otherwise check it off again', async () => {
    threadState.threads = [
      seedThread({ id: 'done-1', workflowState: 'done' }),
      seedThread({ id: 'done-2', workflowState: 'done' }),
      seedThread({ id: 'open-1', workflowState: 'inbox' }),
    ];
    const actions = useThreadActions();

    expect(actions.allDone(['done-1', 'done-2'])).toBe(true);
    expect(actions.allDone(['done-1', 'open-1'])).toBe(false);
    expect(actions.allDone([])).toBe(false);

    await actions.toggleDone(['done-1', 'done-2']);
    expect(transitionManyMock).toHaveBeenLastCalledWith(['done-1', 'done-2'], 'inbox', 'manual', undefined, expect.objectContaining({ refresh: false }));

    // A mixed set still has something to check off.
    await actions.toggleDone(['done-1', 'open-1']);
    expect(transitionManyMock).toHaveBeenLastCalledWith(['done-1', 'open-1'], 'done', 'manual', undefined, expect.objectContaining({ refresh: false }));
  });

  it('restores Done and its committed message changes in the same request', async () => {
    threadState.threads = [seedThread({ workflowState: 'inbox', unreadCount: 0 }), seedThread({ id: 'thread-2', unreadCount: 2 })];
    readMock.mockReset();
    const receipt = { thread_id: 'thread-1', account_id: 'acc-1', token: 'done-1', is_read: true };
    transitionManyMock.mockImplementationOnce(async (ids, _state, _reason, _snooze, { readResults }) => {
      readResults.push({ thread_id: 'thread-1', unread_count: 0, undo: receipt });
      return ids;
    });
    const actions = useThreadActions();

    await actions.archive(['thread-1', 'thread-2']);
    await runGroupedUndo();

    expect(transitionManyMock).toHaveBeenLastCalledWith(
      ['thread-1', 'thread-2'], 'inbox', 'manual', undefined, expect.objectContaining({ readUndo: [receipt] }),
    );
    expect(readMock).not.toHaveBeenCalled();
  });

  it('leaves the phone list unselected after a tapped Undo', async () => {
    useUiStore().isMobile = true;
    threadState.threads = [seedThread({ workflowState: 'inbox' })];
    threadState.selectThread.mockClear();
    const actions = useThreadActions();

    await actions.archive(['thread-1']);
    await runGroupedUndo();

    await vi.waitFor(() => expect(transitionManyMock).toHaveBeenLastCalledWith(['thread-1'], 'inbox', 'manual', undefined, expect.anything()));
    expect(threadState.selectThread).not.toHaveBeenCalled();
  });

  it.each(['archive', 'snooze'] as const)('commits %s and executes visible Undo while list refresh is pending', async (action) => {
    let finishRefresh!: () => void;
    const refresh = new Promise<void>((resolve) => { finishRefresh = resolve; });
    refreshHeadMock.mockReturnValue(refresh);
    const actions = useThreadActions();

    try {
      const filing = actions[action](['thread-1']);
      await vi.waitFor(() => expect(toasts.at(-1)?.action?.label).toBe('Undo'));
      expect(refreshHeadMock).toHaveBeenCalledTimes(1);

      const undo = runGroupedUndo();
      await vi.waitFor(() => expect(transitionManyMock).toHaveBeenCalledTimes(2));
      expect(transitionManyMock).toHaveBeenLastCalledWith(
        ['thread-1'], 'inbox', 'manual', undefined, expect.anything(),
      );
      await Promise.all([filing, undo]);
    } finally {
      finishRefresh();
    }
  });

  it('does not let a stale Inbox projection resurface completed smart-folder mail', async () => {
    threadState.threads = [seedThread({ unreadCount: 2 })];
    transitionManyMock.mockImplementationOnce(async (threadIds: string[]) => {
      // Closing the emptied folder can publish a list page that was read just
      // before the durable transition committed.
      threadState.threads[0] = seedThread({ unreadCount: 2, workflowState: 'inbox' });
      return [...threadIds];
    });
    const actions = useThreadActions();

    await actions.archive(['thread-1']);

    expect(threadState.threads[0]).toMatchObject({
      id: 'thread-1',
      workflowState: 'done',
      unreadCount: 0,
    });
    expect(applyWorkflowStatesMock).toHaveBeenCalledTimes(1);
  });

  it('files a large bulk archive as one batch, one receipt and one refresh', async () => {
    threadState.threads = Array.from({ length: 300 }, (_, index) =>
      seedThread({ id: `thread-${index}` }),
    );
    const actions = useThreadActions();

    await actions.archive(threadState.threads.map((thread) => thread.id as string));

    // Was one transition, one toast and one store write per thread.
    expect(transitionManyMock).toHaveBeenCalledOnce();
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ groupKey: 'workflow:done', count: 300 });
    expect(applyWorkflowStatesMock).toHaveBeenCalledOnce();
    expect(refreshHeadMock).toHaveBeenCalledOnce();
  });

  it('offers undo only for the threads the backend actually changed', async () => {
    threadState.threads = [seedThread({ id: 'a' }), seedThread({ id: 'b' })];
    transitionManyMock.mockResolvedValueOnce(['a']);
    const actions = useThreadActions();

    await actions.archive(['a', 'b']);

    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ count: 1 });
    expect(toasts[0]?.action?.batch?.items).toEqual([{ threadId: 'a', previousState: 'inbox', expectedState: 'done' }]);
  });

  it('stays quiet when the backend rejected every thread', async () => {
    transitionManyMock.mockResolvedValue([]);
    const actions = useThreadActions();

    await actions.archive(['thread-1']);

    // The failure reports itself; a success toast with a dead undo would not.
    expect(toasts).toEqual([]);
  });

  it('restores the state each thread actually had, not a fixed default', async () => {
    threadState.threads = [
      seedThread({ id: 'a', workflowState: 'inbox' }),
      seedThread({ id: 'b', workflowState: 'snoozed' }),
    ];
    const actions = useThreadActions();

    await actions.archive(['a', 'b']);
    transitionManyMock.mockClear();
    await runGroupedUndo();

    // One round trip per distinct previous state, not one per thread.
    await vi.waitFor(() => {
      expect(transitionManyMock).toHaveBeenCalledWith(['a'], 'inbox', 'manual', undefined, expect.objectContaining({ refresh: false }));
      expect(transitionManyMock).toHaveBeenCalledWith(['b'], 'snoozed', 'manual', undefined, expect.objectContaining({ refresh: false }));
    });
  });

  it('restores each snoozed thread to its original wake time', async () => {
    const early = '2026-10-01T09:00:00Z';
    const late = '2026-10-08T09:00:00Z';
    threadState.threads = [
      seedThread({ id: 'a', workflowState: 'snoozed', snoozeUntil: early }),
      seedThread({ id: 'b', workflowState: 'snoozed', snoozeUntil: late }),
      seedThread({ id: 'c', workflowState: 'snoozed', snoozeUntil: early }),
    ];
    const actions = useThreadActions();
    await actions.archive(['a', 'b', 'c']);
    transitionManyMock.mockClear();
    await runGroupedUndo();
    expect(transitionManyMock).toHaveBeenCalledWith(['a', 'c'], 'snoozed', 'manual', early, expect.objectContaining({ refresh: false }));
    expect(transitionManyMock).toHaveBeenCalledWith(['b'], 'snoozed', 'manual', late, expect.objectContaining({ refresh: false }));
  });

  it('sets a thread aside without a wake time and offers undo', async () => {
    const actions = useThreadActions();

    await actions.setAside(['thread-1']);

    expect(transitionManyMock).toHaveBeenCalledWith(
      ['thread-1'],
      'aside',
      'manual',
      undefined,
      expect.objectContaining({ refresh: false }),
    );
    expect(toasts.at(-1)?.message).toContain('set aside');
    expect(toasts.at(-1)?.action?.label).toBe('Undo');
  });

  it('keeps waiting-for-reply distinct from a dated reminder', async () => {
    const actions = useThreadActions();

    await actions.waitForReply(['thread-1']);

    expect(transitionManyMock).toHaveBeenCalledWith(
      ['thread-1'],
      'waiting',
      'manual',
      undefined,
      expect.objectContaining({ refresh: false }),
    );
    expect(toasts.at(-2)?.message).toContain('waiting for a reply');
    // The mail left the list: the last toast says where it went and goes there.
    expect(toasts.at(-1)?.message).toBe('Waiting in Later');
    expect(toasts.at(-1)?.action?.label).toBe('Show');
  });

  it('offers undo using the backend receipt after trashing', async () => {
    const actions = useThreadActions();

    await actions.trash(['thread-1']);

    expect(threadState.focusNeighborThread).toHaveBeenCalledWith(['thread-1']);
    expect(trashMock).toHaveBeenCalledWith(['thread-1']);
    const toast = toasts.at(-1);
    expect(toast?.action?.label).toBe('Undo');

    toast!.action!.handler();
    await vi.waitFor(() =>
      expect(undoTrashMock).toHaveBeenCalledWith('receipt-1'),
    );
  });

  it('leaves workflow restoration to the backend receipt', async () => {
    const wake = '2026-10-10T07:30:00Z';
    threadState.threads = [seedThread({ workflowState: 'snoozed', snoozeUntil: wake })];
    const actions = useThreadActions();
    await actions.trash(['thread-1']);
    await toasts.at(-1)!.action!.handler();
    expect(undoTrashMock).toHaveBeenCalledWith('receipt-1');
    expect(moveMock).not.toHaveBeenCalled();
    expect(transitionMock).not.toHaveBeenCalled();
  });

  it('offers no undo for permanent deletion', async () => {
    trashMock.mockResolvedValueOnce({ undo_token: null, undo_thread_ids: [], permanently_deleted: ['thread-1'] });
    await useThreadActions().trash(['thread-1']);
    expect(toasts.at(-1)?.action).toBeUndefined();
  });

  it('keeps a mixed selection when Gmail cannot permanently delete one of its threads', async () => {
    useAccountsStore().accounts = [{ id: 'acc-1', provider: 'gmail' } as never];
    mailboxState.mailboxes = [{ account_id: 'acc-1', name: 'Trash', mailbox_type: 'trash' }];
    threadState.threads = [
      seedThread({ id: 'inbox', accountId: 'acc-1', mailboxNames: ['INBOX'] }),
      seedThread({ id: 'trashed', accountId: 'acc-1', mailboxNames: ['Trash'] }),
    ];
    const actions = useThreadActions();
    expect(actions.canTrash(['inbox'])).toBe(true);
    expect(actions.canTrash(['inbox', 'trashed'])).toBe(false);
    await actions.trash(['inbox', 'trashed']);
    expect(trashMock).not.toHaveBeenCalled();
    expect(toasts.at(-1)).toMatchObject({ tone: 'error' });
  });

  it('separates permanent deletion from the undoable part of a mixed batch', async () => {
    threadState.threads.push(seedThread({ id: 'permanent' }));
    trashMock.mockResolvedValueOnce({ undo_token: 'receipt-1', undo_thread_ids: ['thread-1'], permanently_deleted: ['permanent'] });
    await useThreadActions().trash(['thread-1', 'permanent']);
    expect(toasts).toHaveLength(2);
    expect(toasts[0]?.message).toContain('permanently deleted');
    expect(toasts[0]?.action).toBeUndefined();
    expect(toasts[1]?.action?.label).toBe('Undo');
    await toasts[1]!.action!.handler();
    expect(undoTrashMock).toHaveBeenCalledWith('receipt-1');
  });

  it('reports the committed folder move before targeted refresh, without resetting the list', async () => {
    let finishRefresh!: () => void;
    refreshThreadsMock.mockReturnValueOnce(new Promise<void>((resolve) => { finishRefresh = resolve; }));
    const actions = useThreadActions();

    try {
      await actions.moveToFolder(['thread-1', 'thread-1'], 'folder-work', 'Work');

      expect(moveMock).toHaveBeenCalledWith({
        threadIds: ['thread-1'],
        targetFolderId: 'folder-work',
      });
      expect(moveMock.mock.invocationCallOrder[0]).toBeLessThan(refreshThreadsMock.mock.invocationCallOrder[0]!);
      expect(refreshThreadsMock).toHaveBeenCalledWith(['thread-1']);
      expect(loadThreadsMock).not.toHaveBeenCalled();
      expect(loadMailboxesMock).toHaveBeenCalledOnce();
      expect(toasts.at(-1)).toMatchObject({ tone: 'success', message: 'Moved to “Work”.' });
    } finally {
      finishRefresh();
    }
    await vi.waitFor(() => expect(refreshHeadMock).toHaveBeenCalledOnce());
  });

  it('reports a move a later batch stopped with its counts and reason', async () => {
    threadState.threads = [seedThread(), seedThread({ id: 'thread-2' }), seedThread({ id: 'thread-3' })];
    moveMock.mockResolvedValueOnce({
      undo_token: null,
      undo_thread_ids: ['thread-1'],
      permanently_deleted: [],
      stopped_early: {
        applied: ['thread-1'],
        remaining: ['thread-2', 'thread-3'],
        reason_key: 'backend.errors.mailMoveInterrupted',
      },
    });

    await useThreadActions().moveToFolder(['thread-1', 'thread-2', 'thread-3'], 'folder-work', 'Work');

    expect(loadThreadsMock).not.toHaveBeenCalled();
    expect(refreshThreadsMock).toHaveBeenCalledWith(['thread-1']);
    expect(threadState.deselectThreads).toHaveBeenCalledWith(['thread-1']);
    expect(toasts.at(-1)).toMatchObject({
      tone: 'warning',
      message: 'Moved 1 of 3 to “Work”; the rest could not be moved. The move was interrupted before it finished. Try again.',
    });
  });

  it('offers Undo for a folder move and hands the receipt back', async () => {
    moveMock.mockResolvedValueOnce({ undo_token: 'move-receipt', undo_thread_ids: ['thread-1'], permanently_deleted: [] });

    await useThreadActions().moveToFolder(['thread-1'], 'folder-work', 'Work');

    expect(toasts.at(-1)?.action?.label).toBe('Undo');
    await toasts.at(-1)!.action!.handler();
    expect(undoTrashMock).toHaveBeenCalledWith('move-receipt');
    // A row still loaded (a second page, say) carries the destination folder: re-read it with the missing ones.
    await vi.waitFor(() => expect(threadState.ensureThreadsLoaded)
      .toHaveBeenCalledWith(['thread-1'], { refreshLoaded: true }));
  });

  it('selects nothing for a restored row that is still not in the list', async () => {
    moveMock.mockResolvedValueOnce({ undo_token: 'move-receipt', undo_thread_ids: ['thread-1'], permanently_deleted: [] });
    await useThreadActions().moveToFolder(['thread-1'], 'folder-work', 'Work');
    // The restore read was overtaken by a write and brought nothing back.
    threadState.threads = [];
    threadState.selectThread.mockClear();

    await toasts.at(-1)!.action!.handler();
    await vi.waitFor(() => expect(threadState.ensureThreadsLoaded).toHaveBeenCalled());
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(threadState.selectThread).not.toHaveBeenCalled();
  });

  it('offers a retry when the restored rows cannot be read, and retries once writes go quiet', async () => {
    moveMock.mockResolvedValueOnce({ undo_token: 'move-receipt', undo_thread_ids: ['thread-1'], permanently_deleted: [] });
    await useThreadActions().moveToFolder(['thread-1'], 'folder-work', 'Work');
    threadState.threads = [];
    let quiet!: () => void;
    threadState.whenListWritesQuiet.mockReturnValueOnce(new Promise<void>((resolve) => { quiet = resolve; }));
    threadState.ensureThreadsLoaded.mockResolvedValue(false);
    dismissToastMock.mockClear();
    threadState.selectThread.mockClear();

    await toasts.at(-1)!.action!.handler();
    await vi.waitFor(() => expect(toasts.at(-1)?.action?.label).toBe('Try again'));
    const offer = toasts.at(-1)!;
    // Still failing: the offer stays.
    await expect(offer.action!.handler()).resolves.toBe(false);

    threadState.ensureThreadsLoaded.mockImplementation(async () => {
      threadState.threads = [seedThread()];
      return true;
    });
    quiet();
    await vi.waitFor(() => expect(dismissToastMock).toHaveBeenCalledWith(`toast-${toasts.length}`));
    // The retry made on its own leaves the cursor where the reader is.
    expect(threadState.selectThread).not.toHaveBeenCalled();

    await expect(offer.action!.handler()).resolves.toBe(true);
    expect(threadState.selectThread).toHaveBeenCalledWith('thread-1');
  });

  it('reports a refused folder move without modifying the list', async () => {
    moveMock.mockRejectedValueOnce(new Error('offline'));

    await useThreadActions().moveToFolder(['thread-1'], 'folder-work', 'Work');

    expect(loadThreadsMock).not.toHaveBeenCalled();
    expect(refreshThreadsMock).not.toHaveBeenCalled();
    expect(loadMailboxesMock).not.toHaveBeenCalled();
    expect(threadState.deselectThreads).not.toHaveBeenCalled();
    expect(toasts.at(-1)?.tone).toBe('error');
  });

  it('files only what a stopped trash moved, and its Undo covers exactly that', async () => {
    threadState.threads = [seedThread(), seedThread({ id: 'thread-2' }), seedThread({ id: 'thread-3' })];
    trashMock.mockResolvedValueOnce({
      undo_token: 'partial-receipt',
      undo_thread_ids: ['thread-1'],
      permanently_deleted: [],
      stopped_early: {
        applied: ['thread-1'],
        remaining: ['thread-2', 'thread-3'],
        reason_key: 'backend.errors.mailMovePending',
      },
    });

    await useThreadActions().trash(['thread-1', 'thread-2', 'thread-3']);

    expect(threadState.deselectThreads).toHaveBeenCalledWith(['thread-1']);
    const toast = toasts.at(-1);
    expect(toast?.tone).toBe('warning');
    expect(toast?.message).toBe(
      'Moved 1 of 3; the rest could not be moved. Server move pending or failed. Check the Outbox.',
    );
    expect(toast?.action?.label).toBe('Undo');
    await toast!.action!.handler();
    expect(undoTrashMock).toHaveBeenCalledWith('partial-receipt');
  });

  it('moves focus off the sender\'s threads, hands them to the store\'s optimistic block and refreshes', async () => {
    const events: string[] = [];
    blockMock.mockImplementationOnce(async (input: unknown) => {
      events.push('block');
      expect(input).toEqual({ pattern: 'sender@example.com', accountId: 'acc-1', threadIds: ['thread-1'] });
    });
    threadState.focusNeighborThread.mockImplementation((threadIds: string[]) => {
      events.push(`focus:${threadIds.join(',')}`);
    });
    const actions = useThreadActions();

    await actions.blockSender({
      pattern: 'sender@example.com',
      accountId: 'acc-1',
      threadIds: ['thread-1', 'thread-1'],
    });
    await vi.waitFor(() => expect(refreshHeadMock).toHaveBeenCalledOnce());

    expect(events).toEqual(['focus:thread-1', 'block']);
    expect(loadMailboxesMock).toHaveBeenCalledOnce();
  });

  it('propagates a failed sender block', async () => {
    blockMock.mockRejectedValueOnce(new Error('offline'));
    const actions = useThreadActions();

    await expect(actions.blockSender({
      pattern: 'sender@example.com',
      accountId: 'acc-1',
      threadIds: ['thread-1'],
    })).rejects.toThrow('offline');

    expect(refreshHeadMock).not.toHaveBeenCalled();
  });

  it('uses the backend receipt even when no inbox folder is loaded', async () => {
    mailboxState.mailboxes = [];
    const actions = useThreadActions();

    await actions.trash(['thread-1']);

    const toast = toasts.at(-1);
    expect(toast?.message).toContain('deleted');
    expect(toast?.action?.label).toBe('Undo');
  });

  it('surfaces a failed trash instead of claiming success', async () => {
    trashMock.mockRejectedValueOnce(new Error('offline'));
    const actions = useThreadActions();

    await actions.trash(['thread-1']);

    expect(toasts.at(-1)).toMatchObject({ tone: 'error', message: 'offline' });
    // The lists show again what the backend holds.
    expect(refreshHeadMock).toHaveBeenCalledOnce();
    expect(loadMailboxesMock).toHaveBeenCalledOnce();
  });

  it('delegates pinning to the store instead of calling the backend itself', async () => {
    const actions = useThreadActions();

    await actions.togglePinned('thread-1');

    expect(starMock).toHaveBeenCalledTimes(1);
    expect(starMock).toHaveBeenCalledWith(['thread-1'], true);
    expect(threadState.threads[0]!.isStarred).toBe(true);
    expect(refreshHeadMock).toHaveBeenCalled();
  });

  it('restores the entire mixed selection while undoing only changed pins', async () => {
    threadState.threads = [seedThread(), seedThread({ id: 'thread-2', isStarred: true })];
    await useThreadActions().setPinned(['thread-1', 'thread-2'], true);
    await toasts[0]?.action?.handler();
    expect(starMock).toHaveBeenLastCalledWith(['thread-1'], false);
    expect(threadState.selectedThreadIds).toEqual(['thread-1', 'thread-2']);
  });

  it('skips threads that already carry the requested star', async () => {
    threadState.threads[0]!.isStarred = true;
    const actions = useThreadActions();

    await actions.setPinned(['thread-1'], true);

    expect(starMock).not.toHaveBeenCalled();
  });

  it('reports a refused star and leaves the store to roll it back', async () => {
    starMock.mockRejectedValueOnce(new Error('nope'));
    const actions = useThreadActions();

    await actions.togglePinned('thread-1');

    expect(threadState.threads[0]!.isStarred).toBe(false);
    expect(toasts.at(-1)?.tone).toBe('error');
    expect(refreshHeadMock).not.toHaveBeenCalled();
  });

  it('files spam like trash: neighbour focus, receipt Undo, acted-on ids deselected', async () => {
    const actions = useThreadActions();

    await actions.markSpam(['thread-1']);

    expect(threadState.focusNeighborThread).toHaveBeenCalledWith(['thread-1']);
    expect(spamMock).toHaveBeenCalledWith(['thread-1']);
    expect(threadState.deselectThreads).toHaveBeenCalledWith(['thread-1']);
    expect(threadState.clearSelection).not.toHaveBeenCalled();
    const toast = toasts.at(-1);
    expect(toast).toMatchObject({ tone: 'success', message: 'Thread marked as spam' });
    await toast!.action!.handler();
    expect(undoTrashMock).toHaveBeenCalledWith('spam-receipt');
    expect(refreshHeadMock).toHaveBeenCalled();
  });

  it('answers Not spam with a toast whose Undo hands the receipt back', async () => {
    const receipt = {
      thread_ids: ['thread-1'],
      moved_thread_ids: ['thread-1'],
      undo_token: 'not-spam:1',
      move_receipts: ['move-1'],
      restored_thread_ids: [],
    };
    notSpamMock.mockResolvedValueOnce(receipt);
    undoNotSpamMock.mockResolvedValueOnce(undefined);

    await useThreadActions().markNotSpam(['thread-1', 'thread-1']);

    expect(notSpamMock).toHaveBeenCalledWith(['thread-1']);
    const toast = toasts.at(-1);
    expect(toast).toMatchObject({ tone: 'success', message: 'Thread moved back to the Inbox' });
    expect(toast!.action).toBeDefined();
    await toast!.action!.handler();
    expect(undoNotSpamMock).toHaveBeenCalledWith(receipt);
    expect(refreshHeadMock).toHaveBeenCalled();
  });

  it('reports a refused spam move without a receipt', async () => {
    spamMock.mockRejectedValueOnce(new Error('offline'));

    await useThreadActions().markSpam(['thread-1']);

    expect(toasts).toEqual([{ message: 'offline', tone: 'error' }]);
    expect(threadState.deselectThreads).not.toHaveBeenCalled();
  });

  it('deselects only the archived ids, keeping a selection made meanwhile', async () => {
    await useThreadActions().archive(['thread-1']);

    expect(threadState.deselectThreads).toHaveBeenCalledWith(['thread-1']);
    expect(threadState.clearSelection).not.toHaveBeenCalled();
  });

  it('ignores actions on an empty selection', async () => {
    const actions = useThreadActions();

    await actions.archive([]);
    await actions.trash([]);

    expect(transitionManyMock).not.toHaveBeenCalled();
    expect(trashMock).not.toHaveBeenCalled();
    expect(toasts).toHaveLength(0);
  });
});


describe('mail action failure feedback', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    readMock.mockReset();
  });
  it('reports a failed read action without a success result or toast', async () => {
    readMock.mockRejectedValueOnce(new Error('database is locked'));
    toasts.length = 0;
    const actions = useThreadActions();
    await expect(actions.setRead(['thread-1'], true)).resolves.toBe(false);
    expect(toasts).toEqual([{ message: 'database is locked', tone: 'error' }]);
  });

  it('returns success only after persistence completes', async () => {
    readMock.mockResolvedValueOnce([]);
    toasts.length = 0;
    const actions = useThreadActions();
    await expect(actions.setRead(['thread-1'], true)).resolves.toBe(true);
    expect(toasts).toHaveLength(0);
  });
});

describe('silent failures (#119)', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    toasts.length = 0;
    topicAddMock.mockReset();
    topicRemoveMock.mockReset();
    topicUndoMock.mockReset();
    priorityMock.mockReset();
    threadState.threads = [seedThread({ priority: 1 })];
  });

  it('undoes only the topic links the add actually created', async () => {
    topicAddMock.mockResolvedValue([{ item_id: 'thread-2', revision: 'second' }]);
    topicRemoveMock.mockResolvedValue({ item_id: 'thread-1', revision: 'removed' });
    await useThreadActions().addToTopic(['thread-1', 'thread-2'], 'topic-1');

    await toasts[0]?.action?.handler();

    expect(topicUndoMock).toHaveBeenCalledExactlyOnceWith('topic-1', 'thread', [{ item_id: 'thread-2', revision: 'second' }], false);
  });

  it('offers no undo when every thread already belonged to the topic', async () => {
    topicAddMock.mockResolvedValue([]);
    await useThreadActions().addToTopic(['thread-1'], 'topic-1');

    expect(toasts[0]?.tone).toBe('success');
    expect(toasts[0]?.action).toBeUndefined();
  });

  it('re-adds only threads the removal actually unlinked', async () => {
    topicRemoveMock.mockImplementation(async (_topic: string, _type: string, id: string) => id === 'thread-1' ? { item_id: id, revision: 'removed' } : null);
    topicAddMock.mockResolvedValue([{ item_id: 'thread-1', revision: 'added' }]);
    await useThreadActions().removeFromTopic(['thread-1', 'thread-2'], 'topic-1');

    await toasts[0]?.action?.handler();

    expect(topicUndoMock).toHaveBeenCalledExactlyOnceWith('topic-1', 'thread', [{ item_id: 'thread-1', revision: 'removed' }], true);
  });

  it('reports a failed topic undo and keeps the receipt', async () => {
    topicAddMock.mockResolvedValue([{ item_id: 'thread-1', revision: 'added' }]);
    topicUndoMock.mockRejectedValue(new Error('topic store offline'));
    const actions = useThreadActions();
    await actions.addToTopic(['thread-1'], 'topic-1');

    const undo = toasts[0]?.action;
    await expect(undo?.handler()).resolves.toBe(false);
    expect(toasts.at(-1)).toEqual({ message: 'topic store offline', tone: 'error' });
  });

  it('reports a failed re-add when undoing a topic removal', async () => {
    topicRemoveMock.mockResolvedValue({ item_id: 'thread-1', revision: 'removed' });
    topicUndoMock.mockRejectedValue(new Error('re-add refused'));
    const actions = useThreadActions();
    await actions.removeFromTopic(['thread-1'], 'topic-1');

    await expect(toasts[0]?.action?.handler()).resolves.toBe(false);
    expect(toasts.at(-1)).toEqual({ message: 're-add refused', tone: 'error' });
  });

  it('toggles priority through the store and reports a refusal', async () => {
    priorityMock.mockRejectedValueOnce(new Error('priority refused'));
    const actions = useThreadActions();

    await actions.togglePriority('thread-1');

    expect(priorityMock).toHaveBeenCalledWith('thread-1', 2);
    expect(toasts).toEqual([{ message: 'priority refused', tone: 'error' }]);
  });
});
