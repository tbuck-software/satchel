// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { backendGetThreads, backendSetThreadsMuted, backendTrashThreads } from '@/services/backend';
import { useThreadsStore } from '@/stores/threads';
import { useThreadActions } from './useThreadActions';
import { useToast } from './useToast';

const row = vi.hoisted(() => (id: string, date: string) => ({
  id, account_id: 'acc', subject: id, snippet: '', participants: [], last_message_date: date,
  message_count: 1, unread_count: 0, is_starred: false, is_muted: false, workflow_state: 'todo',
  mailbox_names: JSON.stringify(['INBOX']), folder_type: 'inbox',
}));

vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => false,
  backendListCachedThreads: vi.fn(async () => null),
  backendListThreads: vi.fn(async () => ({ threads: [row('a', '2026-08-10T00:00:00Z')], next_cursor: { id: 'a' }, has_more: true })),
  backendListSmartInboxSummary: vi.fn(async () => []),
  backendListMailboxes: vi.fn(async () => []),
  backendGetThreads: vi.fn(),
  backendTrashThreads: vi.fn(),
  backendUndoTrash: vi.fn(async () => undefined),
  backendSetThreadsMuted: vi.fn(),
  backendDismissMobileNotifications: vi.fn(async () => undefined),
}));

const B = '2026-08-09T00:00:00Z';

describe('a restore that could not be shown, followed by a second trash', () => {
  afterEach(() => { useToast().clear(); vi.useRealTimers(); });

  it('keeps the trashed row out of the delayed reload and of Retry', async () => {
    setActivePinia(createPinia());
    vi.useFakeTimers();
    const threads = useThreadsStore();
    const getThreads = vi.mocked(backendGetThreads);
    getThreads.mockResolvedValue([row('p', B)] as never);
    vi.mocked(backendTrashThreads).mockResolvedValue({ undo_token: 'token', undo_thread_ids: ['p'], permanently_deleted: [] } as never);
    await threads.load();
    await threads.ensureThreadsLoaded(['p']);
    const actions = useThreadActions();
    await actions.trash(['p']);
    const undo = useToast().state.toasts.at(-1)!.action!;

    // Another write stays pending past both deadlines, so the restore cannot be read.
    let settle!: () => void;
    vi.mocked(backendSetThreadsMuted).mockReturnValueOnce(new Promise<void>((resolve) => { settle = resolve; }));
    const muting = threads.setThreadsMuted(['a'], true);
    await undo.handler();
    await vi.advanceTimersByTimeAsync(11_000);
    await vi.dynamicImportSettled();
    const offer = useToast().state.toasts.find((toast) => toast.action?.batch?.key === 'restore:reload')!;
    expect(offer).toBeDefined();

    // The row comes back some other way and is trashed again before the retry runs.
    settle();
    await muting;
    await threads.ensureThreadsLoaded(['p']);
    expect(threads.find('p')).toBeDefined();
    await actions.trash(['p']);
    getThreads.mockClear();
    await vi.advanceTimersByTimeAsync(3_000);

    expect(threads.find('p')).toBeUndefined();
    expect(getThreads.mock.calls.flatMap(([ids]) => ids)).not.toContain('p');
    await offer.action!.handler();
    expect(threads.find('p')).toBeUndefined();
  });
});
