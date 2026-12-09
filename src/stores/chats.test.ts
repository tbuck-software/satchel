import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  backendCommandsAvailable,
  backendDiscardChatReplyDrafts,
  backendGetChatMeta,
  backendListThreads,
  backendSendChatMessage,
} from '@/services/backend';
import { useChatsStore } from './chats';

vi.mock('@/services/backend', () => ({
  backendCommandsAvailable: vi.fn(() => true),
  backendDiscardChatReplyDrafts: vi.fn(),
  backendGetChatMeta: vi.fn(),
  backendListThreads: vi.fn(),
  backendSendChatMessage: vi.fn(),
  backendUnlockChatKey: vi.fn(),
}));
vi.mock('@/utils/threadList', () => ({
  toThreadModel: (row: { id: string; unread_count?: number }) => ({ id: row.id, unreadCount: row.unread_count ?? 0 }),
}));

const choices = {
  expectedRecipients: ['a@example.com'],
  confirmRecipients: true,
  allowPlaintext: false,
  allowUnsigned: true,
};

describe('chats store', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.resetAllMocks();
    vi.mocked(backendCommandsAvailable).mockReturnValue(true);
    vi.mocked(backendListThreads).mockResolvedValue({ threads: [] } as never);
  });

  it('loads only chat threads in one page', async () => {
    vi.mocked(backendListThreads).mockResolvedValue({ threads: [{ id: 'c1', unread_count: 2 }] } as never);
    const store = useChatsStore();
    await store.load();

    expect(backendListThreads).toHaveBeenCalledWith({ mailbox_kind: 'chat', limit: 200 });
    expect(store.items.map((chat) => chat.id)).toEqual(['c1']);
    expect(store.loaded).toBe(true);
  });

  it('marks itself loaded without asking when no backend can take commands', async () => {
    vi.mocked(backendCommandsAvailable).mockReturnValue(false);
    const store = useChatsStore();
    await store.load();
    expect(store.loaded).toBe(true);
    expect(backendListThreads).not.toHaveBeenCalled();
  });

  it('passes exactly what the sender confirmed and reloads afterwards', async () => {
    vi.mocked(backendSendChatMessage).mockResolvedValue({ id: 'm1' } as never);
    const store = useChatsStore();
    const result = await store.send('c1', 'hi', choices);

    expect(result).toEqual({ id: 'm1' });
    expect(backendSendChatMessage).toHaveBeenCalledWith('c1', 'hi', {
      expected_recipients: ['a@example.com'],
      confirm_recipients: true,
      allow_plaintext: false,
      allow_unsigned: true,
    });
    await vi.waitFor(() => expect(backendListThreads).toHaveBeenCalled());
  });

  it('does not reload after a failed send', async () => {
    vi.mocked(backendSendChatMessage).mockRejectedValue(new Error('refused'));
    const store = useChatsStore();
    await expect(store.send('c1', 'hi', choices)).rejects.toThrow('refused');
    expect(backendListThreads).not.toHaveBeenCalled();
  });

  it('takes an unsent notification reply into the composer once, until it is cleared', async () => {
    vi.mocked(backendGetChatMeta).mockResolvedValue({ reply_drafts: [{ id: 'r1', text: 'on my way' }] } as never);
    vi.mocked(backendDiscardChatReplyDrafts).mockResolvedValue(undefined);
    const store = useChatsStore();
    store.setDraft('c1', 'typed here');
    await store.meta('c1');
    await store.meta('c1');
    expect(store.drafts.get('c1')).toBe('typed here\non my way');
    expect(backendDiscardChatReplyDrafts).not.toHaveBeenCalled();

    store.setDraft('c1', '');
    expect(backendDiscardChatReplyDrafts).toHaveBeenCalledWith(['r1']);
    await store.meta('c1');
    expect(store.drafts.get('c1')).toBeUndefined();
  });

  it('discards exactly the replies that were sent, keeping one that arrived meanwhile', async () => {
    vi.mocked(backendGetChatMeta).mockResolvedValue({ reply_drafts: [{ id: 'r1', text: 'first' }] } as never);
    vi.mocked(backendDiscardChatReplyDrafts).mockResolvedValue(undefined);
    const store = useChatsStore();
    await store.meta('c2');
    const submitted = store.drafts.get('c2')!;
    const sentIds = store.takenIds('c2');
    vi.mocked(backendGetChatMeta).mockResolvedValue({
      reply_drafts: [{ id: 'r1', text: 'first' }, { id: 'r2', text: 'second' }],
    } as never);
    await store.meta('c2');
    store.settleSent('c2', submitted, sentIds);
    expect(backendDiscardChatReplyDrafts).toHaveBeenCalledExactlyOnceWith(['r1']);
    expect(store.drafts.get('c2')).toBe('second');
  });

  it('clears the unread count of a chat as soon as it is read', async () => {
    vi.mocked(backendListThreads).mockResolvedValue({ threads: [{ id: 'c1', unread_count: 3 }] } as never);
    const store = useChatsStore();
    await store.load();
    store.markRead('c1');
    store.markRead('unknown');
    expect(store.items[0]?.unreadCount).toBe(0);
  });
});
