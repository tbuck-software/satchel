import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@/types/mail';
import type { BackendDraft } from '@/services/backend';

const harness = vi.hoisted(() => ({
  messages: [] as Message[],
  drafts: [] as Array<Partial<BackendDraft>>,
  discarding: new Set<string>(),
  openDraft: vi.fn(),
  openReply: vi.fn(),
}));

vi.mock('@/stores/composer', () => ({
  useComposerStore: () => ({ openDraft: harness.openDraft, openReply: harness.openReply }),
}));
vi.mock('@/stores/messages', () => ({
  useMessagesStore: () => ({ getByThread: () => harness.messages }),
}));
vi.mock('@/stores/drafts', () => ({
  useDraftsStore: () => ({
    get items() { return harness.drafts; },
    get sorted() { return harness.drafts; },
    isDiscarding: (id: string) => harness.discarding.has(id),
  }),
}));

import { useThreadReply } from './useThreadReply';

function message(id: string, isDraft = false): Message {
  return {
    id,
    threadId: 'thread-1',
    from: { name: 'Sarah Kim', email: 'sarah@example.com' },
    to: [],
    subject: 'Staging',
    bodyText: id,
    timestamp: '2026-10-27T08:00:00Z',
    isRead: true,
    isDraft,
    attachments: [],
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  harness.messages = [message('first')];
  harness.drafts = [];
  harness.discarding.clear();
});

describe('useThreadReply', () => {
  it('starts a reply when the thread has no draft', () => {
    useThreadReply().reply('thread-1');
    expect(harness.openReply).toHaveBeenCalledWith('thread-1', false);
    expect(harness.openDraft).not.toHaveBeenCalled();
  });

  it('goes back into the newest unsent draft instead of starting a second reply', () => {
    harness.messages = [message('first'), message('draft-old', true), message('draft-new', true)];
    useThreadReply().reply('thread-1');
    expect(harness.openDraft).toHaveBeenCalledWith('draft-new');
    expect(harness.openReply).not.toHaveBeenCalled();
  });

  it('does not reopen the discarded draft while its preview is still cached', () => {
    harness.messages.push(message('surviving', true), message('discarding', true));
    harness.discarding.add('discarding');
    useThreadReply().reply('thread-1');
    expect(harness.openDraft).toHaveBeenCalledWith('surviving');
  });

  it('finds the draft in the drafts list when the thread is not loaded', () => {
    harness.messages = [];
    harness.drafts = [{ id: 'listed', thread_id: 'thread-1', scheduled_for: null }];
    useThreadReply().reply('thread-1');
    expect(harness.openDraft).toHaveBeenCalledWith('listed');
  });

  it('leaves a scheduled draft to its send', () => {
    harness.messages = [message('first'), message('queued', true)];
    harness.drafts = [{ id: 'queued', thread_id: 'thread-1', scheduled_for: '2026-10-28T08:00:00Z' }];
    useThreadReply().reply('thread-1');
    expect(harness.openReply).toHaveBeenCalledWith('thread-1', false);
    expect(harness.openDraft).not.toHaveBeenCalled();
  });

  it.each(['thread', 'list', 'thread-with-stale-list', 'list-with-stale-thread'])(
    'starts a usable reply when the unavailable draft comes from %s', (source) => {
      const error = JSON.stringify({ key: 'backend.errors.imapUidValidityChanged', params: { folder: 'Drafts' } });
      if (source !== 'list') harness.messages.push({ ...message('blocked', true),
        contentError: source.startsWith('thread') ? error : null });
      if (source !== 'thread') harness.drafts.push({ id: 'blocked', thread_id: 'thread-1',
        content_error: source.startsWith('list') ? error : null });
      useThreadReply().reply('thread-1');
      expect(harness.openDraft).not.toHaveBeenCalled();
      expect(harness.openReply).toHaveBeenCalledWith('thread-1', false);
    },
  );

  it('still resumes an available draft when a newer one is unavailable', () => {
    harness.messages.push(message('available', true), { ...message('blocked', true),
      contentError: 'backend.errors.imapUidValidityMissing' });
    useThreadReply().reply('thread-1');
    expect(harness.openDraft).toHaveBeenCalledWith('available');
    expect(harness.openReply).not.toHaveBeenCalled();
  });

  it('starts its own composer for reply all', () => {
    harness.messages = [message('first'), message('draft-1', true)];
    useThreadReply().reply('thread-1', true);
    expect(harness.openReply).toHaveBeenCalledWith('thread-1', true);
    expect(harness.openDraft).not.toHaveBeenCalled();
  });
});
