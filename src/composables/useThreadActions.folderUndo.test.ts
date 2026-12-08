// @vitest-environment jsdom
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendGetThreads,
  backendMoveThreadsToFolder,
  backendUndoTrash,
} from '@/services/backend';
import { useThreadsStore } from '@/stores/threads';
import { useToast } from '@/composables/useToast';
import { useThreadActions } from '@/composables/useThreadActions';
import type { Thread } from '@/types/mail';

vi.mock('vue-router', () => ({ useRoute: () => undefined, useRouter: () => undefined }));

vi.mock('@/services/backend', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/services/backend')>(),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
  backendMoveThreadsToFolder: vi.fn(),
  backendUndoTrash: vi.fn(async () => {}),
  backendGetThreads: vi.fn(),
  backendListThreads: vi.fn(async () => ({ threads: [], next_cursor: null, has_more: false })),
  backendListCachedThreads: vi.fn(async () => null),
  backendListMailboxes: vi.fn(async () => []),
  backendListSmartInboxSummary: vi.fn(async () => null),
  backendRecordFrontendDiagnostic: vi.fn(async () => {}),
}));

function thread(folder: string): Thread {
  return {
    id: 't-1', accountId: 'acc-1', subject: 'Betreff', participants: [{ name: 'S', email: 's@example.com' }],
    snippet: '', lastMessageAt: '2026-08-24T15:08:00.000Z', lastMessageAtMs: Date.parse('2026-08-24T15:08:00.000Z'),
    messageCount: 1, unreadCount: 0, hasAttachments: false, workflowState: 'inbox', priority: 0,
    mailboxNames: [folder], tags: [],
  };
}

function wireRow(folder: string) {
  return {
    id: 't-1', account_id: 'acc-1', subject: 'Betreff', snippet: '', participants: '[]',
    last_message_date: '2026-08-24T15:08:00.000Z', message_count: 1, unread_count: 0, is_starred: false,
    is_muted: false, workflow_state: 'inbox', tags: [], mailbox_names: JSON.stringify([folder]), has_attachments: false, priority: 0,
  };
}

describe('Undo of a folder move beside a newer folder move', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    useToast().clear();
  });

  it('does not let the delayed Undo read overwrite the newer folder', async () => {
    const threads = useThreadsStore();
    threads.threads = [thread('INBOX')];
    vi.spyOn(threads, 'refreshHead').mockResolvedValue();
    vi.mocked(backendMoveThreadsToFolder)
      .mockResolvedValueOnce({ undo_token: 'r1', undo_thread_ids: ['t-1'], permanently_deleted: [] } as never)
      .mockResolvedValueOnce({ undo_token: 'r2', undo_thread_ids: ['t-1'], permanently_deleted: [] } as never);
    const actions = useThreadActions();
    await actions.moveToFolder(['t-1'], 'acc-1:Work', 'Work');
    const undo = useToast().state.toasts.at(-1)!.action!;

    // Undo's read is slow and still describes the folder from before the next move.
    let releaseStale!: (rows: unknown) => void;
    vi.mocked(backendGetThreads).mockReset()
      .mockReturnValueOnce(new Promise((resolve) => { releaseStale = resolve; }) as never)
      .mockResolvedValue([wireRow('Other')] as never);
    await undo.handler();
    await Promise.resolve();
    await actions.moveToFolder(['t-1'], 'acc-1:Other', 'Other');
    releaseStale([wireRow('INBOX')]);
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(threads.find('t-1')?.mailboxNames).toEqual(['Other']);
    expect(backendUndoTrash).toHaveBeenCalledWith('r1');
  });
});
