import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendDismissMobileNotifications,
  backendListMailboxes,
  backendListSmartInboxSummary,
  backendListThreads,
  backendSetThreadsRead,
  backendUndoThreadsRead,
  type BackendThreadReadResult,
} from '@/services/backend';
import type { Thread } from '@/types/mail';
import { useMailboxesStore } from './mailboxes';
import { useThreadsStore } from './threads';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => true),
  backendListCachedThreads: vi.fn(async () => null),
  backendListThreads: vi.fn(async () => ({ threads: [], next_cursor: null, has_more: false })),
  backendListSmartInboxSummary: vi.fn(async () => null),
  backendGetThread: vi.fn(),
  backendGetThreads: vi.fn(async () => []),
  backendListMailboxes: vi.fn(async () => []),
  backendSetThreadsRead: vi.fn(async (ids: string[], isRead: boolean) => ids.map(thread_id => ({
    thread_id, unread_count: isRead ? 0 : 2, undo: null,
  }))),
  backendUndoThreadsRead: vi.fn(async () => []),
  backendDismissMobileNotifications: vi.fn(async () => {}),
}));

function thread(id: string, overrides: Partial<Thread> = {}): Thread {
  return {
    id,
    accountId: 'acc',
    subject: id,
    participants: [],
    snippet: '',
    lastMessageAt: '2026-10-01T10:00:00Z',
    lastMessageAtMs: Date.parse('2026-10-01T10:00:00Z'),
    messageCount: 2,
    unreadCount: 2,
    hasAttachments: false,
    workflowState: 'inbox',
    priority: 0,
    mailboxNames: ['INBOX'],
    ...overrides,
  };
}

function mailbox(id: string, name: string, type: string, unread: number) {
  return { id, account_id: 'acc', account_email: 'me@example.com', name, mailbox_type: type, thread_count: 10, unread_count: unread };
}

describe('marking threads read', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('updates rows and badges at once and reconciles once the reader pauses', async () => {
    const threads = useThreadsStore();
    const mailboxes = useMailboxesStore();
    threads.threads = [
      thread('t1'),
      thread('t2', { mailboxNames: ['INBOX', 'Projects'] }),
      thread('t3', { workflowState: 'done' }),
    ];
    mailboxes.mailboxes = [mailbox('f-inbox', 'INBOX', 'inbox', 2), mailbox('f-projects', 'Projects', 'custom', 1)];

    for (const id of ['t1', 't2', 't3']) {
      await threads.setThreadsRead([id], true);
      await vi.advanceTimersByTimeAsync(900);
    }

    expect(threads.threads.map((item) => item.unreadCount)).toEqual([0, 0, 0]);
    // A done thread does not count in the Inbox badge, so it does not move it.
    expect(mailboxes.mailboxes.map((item) => item.unread_count)).toEqual([0, 0]);
    expect(backendSetThreadsRead).toHaveBeenCalledTimes(3);
    expect(backendListThreads).not.toHaveBeenCalled();
    expect(backendListMailboxes).not.toHaveBeenCalled();
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1_500);
    expect(backendListThreads).toHaveBeenCalledTimes(1);
    expect(backendListMailboxes).toHaveBeenCalledTimes(1);
    expect(backendDismissMobileNotifications).toHaveBeenCalledTimes(1);
    expect(backendDismissMobileNotifications).toHaveBeenCalledWith(['t1', 't2', 't3']);
    expect(backendListSmartInboxSummary).toHaveBeenCalledTimes(1);
  });

  it('keeps only threads still read in the pending notification dismissal', async () => {
    const threads = useThreadsStore();
    threads.threads = [thread('t1'), thread('t2')];
    await threads.setThreadsRead(['t1', 't2'], true);
    await vi.advanceTimersByTimeAsync(500);

    let commitUnread!: () => void;
    vi.mocked(backendSetThreadsRead).mockReturnValueOnce(new Promise((resolve) => {
      commitUnread = () => resolve([{ thread_id: 't1', unread_count: 2, undo: null }]);
    }));
    const unread = threads.setThreadsRead(['t1'], false);
    await vi.advanceTimersByTimeAsync(500);
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
    commitUnread();
    await unread;

    await vi.advanceTimersByTimeAsync(1_500);
    expect(backendDismissMobileNotifications).toHaveBeenCalledExactlyOnceWith(['t2']);
  });

  it('does not drop a pending notification dismissal when unread fails', async () => {
    const threads = useThreadsStore();
    threads.threads = [thread('t1'), thread('t2')];
    await threads.setThreadsRead(['t1', 't2'], true);
    vi.mocked(backendSetThreadsRead).mockRejectedValueOnce(new Error('offline'));
    await expect(threads.setThreadsRead(['t1'], false)).rejects.toThrow('offline');

    await vi.advanceTimersByTimeAsync(1_500);
    expect(backendDismissMobileNotifications).toHaveBeenCalledExactlyOnceWith(['t1', 't2']);
  });

  it('puts rows and badges back when the write fails', async () => {
    const threads = useThreadsStore();
    const mailboxes = useMailboxesStore();
    threads.threads = [thread('t1')];
    mailboxes.mailboxes = [mailbox('f-inbox', 'INBOX', 'inbox', 4)];
    vi.mocked(backendSetThreadsRead).mockRejectedValueOnce(new Error('offline'));

    await expect(threads.setThreadsRead(['t1'], true)).rejects.toThrow('offline');

    expect(threads.threads[0]?.unreadCount).toBe(2);
    expect(mailboxes.mailboxes[0]?.unread_count).toBe(4);
  });

  it('uses the committed counts for read and undo, including an intervening reply', async () => {
    const threads = useThreadsStore();
    const mailboxes = useMailboxesStore();
    threads.threads = [thread('t1', { messageCount: 5, unreadCount: 1 })];
    mailboxes.mailboxes = [mailbox('f-inbox', 'INBOX', 'inbox', 1)];
    const receipt = { thread_id: 't1', account_id: 'acc', token: 't1-read', is_read: true };
    vi.mocked(backendSetThreadsRead).mockResolvedValueOnce([{ thread_id: 't1', unread_count: 0, undo: receipt }]);

    await expect(threads.setThreadsRead(['t1'], true)).resolves.toEqual([receipt]);
    expect(threads.find('t1')?.unreadCount).toBe(0);
    expect(mailboxes.mailboxes[0]?.unread_count).toBe(0);

    const undo: BackendThreadReadResult[] = [{ thread_id: 't1', unread_count: 2, undo: null }];
    vi.mocked(backendUndoThreadsRead).mockResolvedValueOnce(undo);
    await threads.undoThreadsRead([receipt]);
    expect(backendUndoThreadsRead).toHaveBeenCalledExactlyOnceWith([receipt]);
    expect(threads.find('t1')?.unreadCount).toBe(2);
    expect(mailboxes.mailboxes[0]?.unread_count).toBe(1);

    await vi.advanceTimersByTimeAsync(1_500);
    expect(backendDismissMobileNotifications).not.toHaveBeenCalled();
  });
});
