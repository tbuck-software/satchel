import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendGetSenderPreference,
  backendListThreads,
  backendMarkThreadsSpam,
  backendMarkThreadsNotSpam,
  backendSetSenderPreference,
  backendTrashThreads,
  backendDismissMobileNotifications,
  backendUpdateThreadOrganization,
} from '@/services/backend';
import { useThreadsStore } from './threads';
import { useMailboxesStore } from './mailboxes';
import { useSettingsStore } from './settings';

vi.mock('@/services/backend', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/backend')>();
  return {
    ...actual,
    backendGetSenderPreference: vi.fn(),
    backendListThreads: vi.fn(),
    backendMarkThreadsSpam: vi.fn(),
    backendMarkThreadsNotSpam: vi.fn(),
    backendSetSenderPreference: vi.fn(),
    backendTrashThreads: vi.fn(),
    backendDismissMobileNotifications: vi.fn(),
    backendUpdateThreadOrganization: vi.fn(),
  };
});

const listThreadsMock = vi.mocked(backendListThreads);
const getSenderPreferenceMock = vi.mocked(backendGetSenderPreference);
const updateOrganizationMock = vi.mocked(backendUpdateThreadOrganization);

function backendThread(overrides: Record<string, unknown> = {}) {
  return {
    id: 'thread-persisted',
    account_id: 'acc-work',
    subject: 'Persisted',
    normalized_subject: 'Persisted',
    snippet: 'Metadata',
    last_message_date: '2026-07-16T10:00:00Z',
    message_count: 1,
    workflow_state: 'inbox' as const,
    unread_count: 0,
    has_attachments: false,
    priority: 1,
    board_position: 12.5,
    assignee: 'Alex',
    shared_with: ['a@example.com'],
    participants: '[{"name":"Alice","email":"alice@example.com"}]',
    mailbox_names: '["INBOX"]',
    ...overrides,
  };
}

describe('thread organization persistence', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    listThreadsMock.mockReset().mockResolvedValue({
      threads: [backendThread()],
      next_cursor: null,
      has_more: false,
    });
    getSenderPreferenceMock.mockReset();
    updateOrganizationMock.mockReset().mockResolvedValue();
  });

  it('preserves the committed trash receipt when refreshing mailboxes fails', async () => {
    const receipt = { undo_token: 'receipt', undo_thread_ids: ['thread-persisted'], permanently_deleted: [] };
    vi.mocked(backendTrashThreads).mockResolvedValueOnce(receipt);
    vi.mocked(backendDismissMobileNotifications).mockResolvedValueOnce();
    const store = useThreadsStore();
    await store.load();
    listThreadsMock.mockResolvedValueOnce({ threads: [], next_cursor: null, has_more: false });
    vi.spyOn(useMailboxesStore(), 'load').mockRejectedValueOnce(new Error('mailboxes unavailable'));
    await expect(store.trashThreads(['thread-persisted'])).resolves.toEqual(receipt);
    expect(store.find('thread-persisted')).toBeUndefined();
  });

  it.each(['trashThreads', 'markThreadsSpam', 'markThreadsNotSpam'] as const)(
    'returns the %s receipt before list, mailbox and notification reads settle',
    async (action) => {
      const receipt = { undo_token: 'receipt', undo_thread_ids: ['thread-persisted'], permanently_deleted: [] };
      const notSpamReceipt = {
        undo_token: 'receipt', thread_ids: ['thread-persisted'], moved_thread_ids: ['thread-persisted'],
        move_receipts: [], restored_thread_ids: [],
      };
      if (action === 'trashThreads') vi.mocked(backendTrashThreads).mockResolvedValueOnce(receipt);
      else if (action === 'markThreadsSpam') vi.mocked(backendMarkThreadsSpam).mockResolvedValueOnce(receipt);
      else vi.mocked(backendMarkThreadsNotSpam).mockResolvedValueOnce(notSpamReceipt);

      const store = useThreadsStore();
      await store.load();
      let finishList!: (value: Awaited<ReturnType<typeof backendListThreads>>) => void;
      const list = new Promise<Awaited<ReturnType<typeof backendListThreads>>>((resolve) => { finishList = resolve; });
      listThreadsMock.mockReturnValueOnce(list);
      let finishOther!: () => void;
      const other = new Promise<void>((resolve) => { finishOther = resolve; });
      vi.spyOn(useMailboxesStore(), 'load').mockReturnValueOnce(other);
      if (action === 'trashThreads') vi.mocked(backendDismissMobileNotifications).mockReturnValueOnce(other);

      try {
        let settled = false;
        const result = store[action](['thread-persisted']).then((value) => { settled = true; return value; });
        await vi.waitFor(() => expect(settled).toBe(true));
        expect(await result).toEqual(action === 'markThreadsNotSpam' ? notSpamReceipt : receipt);
        expect(listThreadsMock).toHaveBeenCalledTimes(2);
      } finally {
        finishList({ threads: [], next_cursor: null, has_more: false });
        finishOther();
      }
    },
  );

  it('hydrates persisted metadata from the backend DTO', async () => {
    const store = useThreadsStore();
    await store.load();
    expect(store.threads[0]).toMatchObject({
      id: 'thread-persisted',
      boardPosition: 12.5,
      assignee: 'Alex',
      sharedWith: ['a@example.com'],
    });
  });

  it('normalizes sender addresses before reading their shared preference', async () => {
    getSenderPreferenceMock.mockResolvedValue({
      sender_email: 'mike@example.com',
      category: 'updates',
      is_priority: true,
    });
    const store = useThreadsStore();

    await expect(store.getSenderPreference('  Mike@Example.COM ')).resolves.toEqual({
      sender_email: 'mike@example.com',
      category: 'updates',
      is_priority: true,
    });
    expect(getSenderPreferenceMock).toHaveBeenCalledWith('mike@example.com');
  });

  it('rolls an optimistic organization change back when persistence fails', async () => {
    const store = useThreadsStore();
    await store.load();
    updateOrganizationMock.mockRejectedValueOnce(new Error('offline'));
    await expect(store.setAssignee('thread-persisted', 'Neu')).rejects.toThrow('offline');
    expect(store.threads[0]!.assignee).toBe('Alex');
  });

  it('serializes organization writes so a refusal restores only its own field', async () => {
    const store = useThreadsStore();
    await store.load();
    let rejectFirst!: (error: Error) => void;
    updateOrganizationMock.mockImplementationOnce(() => new Promise((_, reject) => { rejectFirst = reject; }));

    const assignee = store.setAssignee('thread-persisted', 'Neu');
    const shared = store.setSharedWith('thread-persisted', ['b@example.com']);
    await vi.waitFor(() => expect(updateOrganizationMock).toHaveBeenCalledTimes(1));
    // The second write waits: it must read the row after the first settles.
    await Promise.resolve();
    expect(updateOrganizationMock).toHaveBeenCalledTimes(1);

    rejectFirst(new Error('offline'));
    await expect(assignee).rejects.toThrow('offline');
    await shared;

    expect(updateOrganizationMock).toHaveBeenLastCalledWith({
      threadId: 'thread-persisted',
      boardPosition: 12.5,
      assignee: 'Alex',
      sharedWith: ['b@example.com'],
    });
    expect(store.threads[0]).toMatchObject({ assignee: 'Alex', sharedWith: ['b@example.com'] });
  });

  it('returns the spam receipt and drops the row before the backend answers', async () => {
    const receipt = { undo_token: 'spam', undo_thread_ids: ['thread-persisted'], permanently_deleted: [] };
    let resolveSpam!: (value: typeof receipt) => void;
    vi.mocked(backendMarkThreadsSpam).mockReturnValueOnce(new Promise((resolve) => { resolveSpam = resolve; }));
    const store = useThreadsStore();
    await store.load();
    listThreadsMock.mockResolvedValue({ threads: [], next_cursor: null, has_more: false });

    const spam = store.markThreadsSpam(['thread-persisted']);
    await vi.waitFor(() => expect(backendMarkThreadsSpam).toHaveBeenCalled());
    expect(store.find('thread-persisted')).toBeUndefined();
    resolveSpam(receipt);

    await expect(spam).resolves.toEqual(receipt);
  });

  it('does not reinsert a refused trash into a list whose scope changed meanwhile', async () => {
    let rejectTrash!: (error: Error) => void;
    vi.mocked(backendTrashThreads).mockReturnValueOnce(new Promise((_, reject) => { rejectTrash = reject; }));
    const store = useThreadsStore();
    await store.load();
    listThreadsMock.mockResolvedValue({ threads: [], next_cursor: null, has_more: false });

    const trash = store.trashThreads(['thread-persisted']);
    // Trash runs in the serialized mutation lane, one tick after the call.
    await vi.waitFor(() => expect(store.find('thread-persisted')).toBeUndefined());
    store.setMailboxFilter({ kind: 'all', value: null });
    rejectTrash(new Error('offline'));

    await expect(trash).rejects.toThrow('offline');
    expect(store.find('thread-persisted')).toBeUndefined();
  });

  it('puts a refused trash back in list order', async () => {
    listThreadsMock.mockResolvedValue({
      threads: [
        backendThread({ id: 'newer', last_message_date: '2026-07-17T10:00:00Z' }),
        backendThread({ id: 'older', last_message_date: '2026-07-15T10:00:00Z' }),
      ],
      next_cursor: null,
      has_more: false,
    });
    vi.mocked(backendTrashThreads).mockRejectedValueOnce(new Error('offline'));
    const store = useThreadsStore();
    await store.load();

    await expect(store.trashThreads(['newer'])).rejects.toThrow('offline');

    expect(store.threads.map((thread) => thread.id)).toEqual(['newer', 'older']);
  });

  it('keeps a sender none of whose mail a stopped trash moved in the new-sender stack', async () => {
    listThreadsMock.mockResolvedValueOnce({
      threads: [
        backendThread({
          id: 'moved',
          participants: '[{"name":"Mara","email":"mara@example.test"}]',
          last_message_date: '2026-07-16T10:00:00Z',
        }),
        backendThread({
          id: 'stayed',
          participants: '[{"name":"Jonas","email":"jonas@example.test"}]',
          last_message_date: '2026-07-15T10:00:00Z',
        }),
      ],
      next_cursor: null,
      has_more: false,
    });
    vi.mocked(backendTrashThreads).mockResolvedValueOnce({
      undo_token: 'receipt',
      undo_thread_ids: ['moved'],
      permanently_deleted: [],
      stopped_early: { applied: ['moved'], remaining: ['stayed'], reason_key: 'backend.errors.mailMoveInterrupted' },
    });
    vi.mocked(backendDismissMobileNotifications).mockResolvedValueOnce();
    const store = useThreadsStore();
    await store.load();
    expect(store.newSenderStack?.senders.map((sender) => sender.senderEmail))
      .toEqual(['mara@example.test', 'jonas@example.test']);
    listThreadsMock.mockRejectedValueOnce(new Error('offline'));

    await store.trashThreads(['moved', 'stayed']);

    const dismissed = useSettingsStore().dismissedNewSenders;
    expect(dismissed['mara@example.test']).toBeDefined();
    expect(dismissed['jonas@example.test']).toBeUndefined();
    expect(store.newSenderStack?.senders.map((sender) => sender.senderEmail)).toEqual(['jonas@example.test']);
  });

  it('keeps an IMAP deletion in Trash while it waits for server confirmation', async () => {
    listThreadsMock.mockResolvedValueOnce({
      threads: [backendThread({ id: 'queued' }), backendThread({ id: 'deleted' })],
      next_cursor: null,
      has_more: false,
    });
    vi.mocked(backendTrashThreads).mockResolvedValueOnce({
      undo_token: null,
      undo_thread_ids: [],
      permanently_deleted: ['deleted'],
      queued_deletions: ['queued'],
    });
    const store = useThreadsStore();
    await store.load();
    listThreadsMock.mockRejectedValueOnce(new Error('offline'));

    await store.trashThreads(['queued', 'deleted']);
    expect(store.threads.map((thread) => thread.id)).toEqual(['queued']);
  });

  it.each(['trash', 'spam'] as const)('puts back what a stopped %s left where it was', async (action) => {
    listThreadsMock.mockResolvedValueOnce({
      threads: [
        backendThread({ id: 'newer', last_message_date: '2026-07-16T10:00:00Z' }),
        backendThread({ id: 'older', last_message_date: '2026-07-15T10:00:00Z' }),
      ],
      next_cursor: null,
      has_more: false,
    });
    const receipt = {
      undo_token: 'receipt',
      undo_thread_ids: ['newer'],
      permanently_deleted: [],
      stopped_early: { applied: ['newer'], remaining: ['older'], reason_key: 'backend.errors.mailMoveInterrupted' },
    };
    vi.mocked(action === 'trash' ? backendTrashThreads : backendMarkThreadsSpam).mockResolvedValueOnce(receipt);
    vi.mocked(backendDismissMobileNotifications).mockResolvedValueOnce();
    const store = useThreadsStore();
    await store.load();
    // The refresh fails, so the list shows the store's own rollback.
    listThreadsMock.mockRejectedValueOnce(new Error('offline'));

    const filed = action === 'trash'
      ? store.trashThreads(['newer', 'older'])
      : store.markThreadsSpam(['newer', 'older']);
    await expect(filed).resolves.toEqual(receipt);

    expect(store.threads.map((thread) => thread.id)).toEqual(['older']);
  });

  it('completes setSenderCategory on a cold persistence chunk without waiting on trackListWrite', async () => {
    // Reset the module graph so the lazy persistence-actions loader starts truly cold.
    vi.resetModules();
    const { createPinia: createFreshPinia, setActivePinia: setFreshPinia } = await import('pinia');
    const { useThreadsStore: useFreshThreadsStore } = await import('./threads');
    setFreshPinia(createFreshPinia());

    listThreadsMock
      .mockResolvedValueOnce({ threads: [backendThread({ id: 't-sender' })], next_cursor: null, has_more: false })
      .mockResolvedValueOnce({ threads: [backendThread({ id: 't-sender', category: 'promotions' })], next_cursor: null, has_more: false });
    vi.mocked(backendSetSenderPreference).mockResolvedValueOnce();
    const store = useFreshThreadsStore();
    await store.load();

    const startedAt = Date.now();
    await store.setSenderCategory('t-sender', 'promotions', 'newsletter');
    const elapsedMs = Date.now() - startedAt;

    expect(backendSetSenderPreference).toHaveBeenCalledWith({
      accountId: 'acc-work',
      senderEmail: 'alice@example.com',
      category: 'promotions',
    });
    expect(store.threads[0]?.category).toBe('promotions');
    expect(elapsedMs).toBeLessThan(1_000);
  });
});

describe('thread pagination', () => {
  function page(ids: string[], nextCursor: { last_message_date: string; id: string } | null) {
    return {
      threads: ids.map((id) => backendThread({ id })),
      next_cursor: nextCursor,
      has_more: nextCursor !== null,
    };
  }

  beforeEach(() => {
    setActivePinia(createPinia());
    listThreadsMock.mockReset();
  });

  it('appends the next page instead of replacing the list', async () => {
    listThreadsMock.mockResolvedValueOnce(page(['a', 'b'], { last_message_date: 'd', id: 'b' }));
    const store = useThreadsStore();
    await store.load();
    expect(store.threads.map((t) => t.id)).toEqual(['a', 'b']);
    expect(store.hasMoreThreads).toBe(true);

    listThreadsMock.mockResolvedValueOnce(page(['c'], null));
    await store.loadMore();

    expect(store.threads.map((t) => t.id)).toEqual(['a', 'b', 'c']);
    expect(store.hasMoreThreads).toBe(false);
  });

  it('passes the cursor from the previous page', async () => {
    const cursor = { last_message_date: '2026-01-01T00:00:00Z', id: 'b' };
    listThreadsMock.mockResolvedValueOnce(page(['a', 'b'], cursor));
    const store = useThreadsStore();
    await store.load();

    listThreadsMock.mockResolvedValueOnce(page(['c'], null));
    await store.loadMore();

    expect(listThreadsMock).toHaveBeenLastCalledWith(expect.objectContaining({ cursor }));
  });

  it('does nothing when there is no further page', async () => {
    listThreadsMock.mockResolvedValueOnce(page(['a'], null));
    const store = useThreadsStore();
    await store.load();
    listThreadsMock.mockClear();

    await store.loadMore();

    expect(listThreadsMock).not.toHaveBeenCalled();
  });

  it('keeps the cursor after a failed page and pages again only on retry', async () => {
    const cursor = { last_message_date: 'd', id: 'b' };
    listThreadsMock.mockResolvedValueOnce(page(['a', 'b'], cursor));
    const store = useThreadsStore();
    await store.load();
    vi.spyOn(console, 'error').mockImplementation(() => {});

    listThreadsMock.mockRejectedValueOnce(new Error('database locked'));
    await store.loadMore();

    expect(store.loadMoreFailed).toBe(true);
    expect(store.hasMoreThreads).toBe(true);
    // Scrolling on does not hammer the failing cursor.
    listThreadsMock.mockClear();
    await store.loadMore();
    expect(listThreadsMock).not.toHaveBeenCalled();

    listThreadsMock.mockResolvedValueOnce(page(['c'], null));
    await store.retryLoadMore();

    expect(listThreadsMock).toHaveBeenLastCalledWith(expect.objectContaining({ cursor }));
    expect(store.loadMoreFailed).toBe(false);
    expect(store.threads.map((t) => t.id)).toEqual(['a', 'b', 'c']);
  });

  it('drops duplicates when a sync shifts rows between pages', async () => {
    listThreadsMock.mockResolvedValueOnce(page(['a', 'b'], { last_message_date: 'd', id: 'b' }));
    const store = useThreadsStore();
    await store.load();

    // 'b' reappears because a concurrent sync moved it.
    listThreadsMock.mockResolvedValueOnce(page(['b', 'c'], null));
    await store.loadMore();

    expect(store.threads.map((t) => t.id)).toEqual(['a', 'b', 'c']);
  });

  it('resets paging state on a fresh load', async () => {
    listThreadsMock.mockResolvedValueOnce(page(['a'], { last_message_date: 'd', id: 'a' }));
    const store = useThreadsStore();
    await store.load();
    expect(store.hasMoreThreads).toBe(true);

    listThreadsMock.mockResolvedValueOnce(page(['z'], null));
    await store.load();

    expect(store.threads.map((t) => t.id)).toEqual(['z']);
    expect(store.hasMoreThreads).toBe(false);
  });
});
