import { createPinia, setActivePinia } from 'pinia';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { backendBlockSender, backendListCachedThreads, backendListThreads } from '@/services/backend';
import { useThreadsStore } from './threads';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendSupportsNativeCommands: vi.fn(() => true),
  backendListCachedThreads: vi.fn(),
  backendListThreads: vi.fn(),
  backendListSmartInboxSummary: vi.fn(),
  backendGetThread: vi.fn(),
  backendGetThreads: vi.fn().mockResolvedValue([]),
  backendBlockSender: vi.fn(),
}));

const listThreads = vi.mocked(backendListThreads);
const block = vi.mocked(backendBlockSender);

function row(id: string, sender: string, date: string, account = 'acc') {
  return {
    id,
    account_id: account,
    subject: `Subject ${id}`,
    snippet: '',
    participants: JSON.stringify([{ name: sender, email: sender }]),
    last_message_date: date,
    message_count: 1,
    unread_count: 1,
    is_starred: false,
    is_muted: false,
    workflow_state: 'inbox',
    mailbox_names: JSON.stringify(['INBOX']),
    folder_type: 'inbox',
  };
}

const ids = (threads: ReturnType<typeof useThreadsStore>) => threads.threads.map((thread) => thread.id);

async function loaded() {
  const threads = useThreadsStore();
  listThreads.mockResolvedValueOnce({
    threads: [
      row('a', 'spam@bad.test', '2026-12-21T10:00:00Z'),
      row('b', 'friend@good.test', '2026-12-21T09:00:00Z'),
      row('c', 'other@bad.test', '2026-12-21T08:00:00Z'),
      row('d', 'spam@bad.test', '2026-12-21T07:00:00Z', 'acc-2'),
    ],
    next_cursor: null,
    has_more: false,
  } as never);
  await threads.load();
  listThreads.mockResolvedValue({ threads: [], next_cursor: null, has_more: false } as never);
  return threads;
}

describe('blocking a sender', () => {
  beforeAll(() => import('@/stores/threads/mutations'));
  beforeEach(() => {
    setActivePinia(createPinia());
    listThreads.mockReset();
    vi.mocked(backendListCachedThreads).mockReset().mockResolvedValue(null);
    block.mockReset();
  });

  it('takes the sender\'s threads in that account out of the list before the backend answers', async () => {
    const threads = await loaded();
    let settle!: () => void;
    block.mockReturnValueOnce(new Promise((resolve) => { settle = () => resolve({} as never); }));

    const blocking = threads.blockSender({ pattern: 'Spam@bad.test', accountId: 'acc' });
    await vi.waitFor(() => expect(ids(threads)).toEqual(['b', 'c', 'd']));

    settle();
    await blocking;
    expect(block).toHaveBeenCalledWith({ pattern: 'Spam@bad.test', accountId: 'acc' });
  });

  it('takes a whole domain out for a domain block, plus the ids the caller names', async () => {
    const threads = await loaded();
    block.mockResolvedValueOnce({} as never);

    await threads.blockSender({ pattern: '*@bad.test', accountId: null, threadIds: ['b'] });

    expect(ids(threads)).toEqual([]);
  });

  it('puts the rows back when the block is refused', async () => {
    const threads = await loaded();
    block.mockRejectedValueOnce(new Error('offline'));

    await expect(threads.blockSender({ pattern: 'spam@bad.test', accountId: 'acc' })).rejects.toThrow('offline');

    expect(ids(threads)).toEqual(['a', 'b', 'c', 'd']);
  });
});
