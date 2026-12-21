// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@/types/mail';

const harness = vi.hoisted(() => ({
  messages: [] as Message[],
  openDraft: vi.fn(),
  openReply: vi.fn(),
  discard: vi.fn().mockResolvedValue(false),
  isMobile: false,
  refreshToastClearance: vi.fn(),
  composerRequest: null as { threadId: string; mode: string } | null,
}));

vi.mock('@/stores/connection', () => ({
  useConnectionStore: () => ({ backendErrorFor: () => null }),
}));
vi.mock('@/stores/accounts', () => ({
  useAccountsStore: () => ({
    accounts: [{ id: 'account-1', email: 'me@example.com', displayName: 'Work', color: null }],
    capabilitiesFor: () => ({ can_reply: true }),
  }),
}));
vi.mock('@/stores/messages', () => ({
  useMessagesStore: () => ({
    getByThread: () => harness.messages,
    isLoading: () => false,
    isBodyLoading: () => false,
    loadByThread: vi.fn().mockResolvedValue(undefined),
    openThread: vi.fn().mockResolvedValue(undefined),
    hasThread: () => true,
    retainThread: () => () => {},
    needsDetails: () => false,
    loadAttachmentsForMessages: vi.fn().mockResolvedValue(undefined),
  }),
}));
vi.mock('@/stores/drafts', () => ({
  useDraftsStore: () => ({ items: [], sorted: [] }),
}));
vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({ readerZoom: 100, setReaderZoom: vi.fn(), keybindings: {}, singleKeyShortcuts: true }),
}));
vi.mock('@/stores/mailboxes', () => ({
  useMailboxesStore: () => ({ mailboxes: [], load: vi.fn() }),
}));
vi.mock('@/stores/threads', () => ({
  useThreadsStore: () => ({
    showInReader: vi.fn(),
    closeReader: vi.fn(),
    threads: [{
      id: 'thread-1', accountId: 'account-1', subject: 'Staging', mailboxNames: ['Inbox'],
      unreadCount: 0, isStarred: false, isMuted: false, workflowState: 'inbox',
    }],
    find(this: { threads: Array<{ id: string }> }, id: string) {
      return this.threads.find((thread) => thread.id === id);
    },
    scopedVisibleThreads: [],
    listedThreadOrder: [],
    focusNeighborThread: vi.fn(),
    load: vi.fn(),
  }),
}));
vi.mock('@/stores/topics', () => ({
  useTopicsStore: () => ({
    membershipsKnownFor: () => true, membershipsFailedFor: () => false, membershipsLoadingFor: () => false, topicIdsFor: () => [],
    hasMembershipsFor: () => true, byId: vi.fn(), loadMembershipsFor: vi.fn(), openPicker: vi.fn(),
  }),
}));
vi.mock('@/stores/ui', () => ({
  useUiStore: () => ({ isMobile: harness.isMobile, openOmni: vi.fn(), registerBackNavigation: () => () => {} }),
}));
vi.mock('@/stores/composer', () => ({
  useComposerStore: () => ({
    openReply: harness.openReply, openForward: vi.fn(), openResend: vi.fn(), openDraft: harness.openDraft,
    get request() { return harness.composerRequest; },
  }),
}));
vi.mock('@/composables/useDraftActions', () => ({
  useDraftActions: () => ({ discard: harness.discard, isBusy: () => false }),
}));
vi.mock('@/composables/useThreadActions', () => ({
  useThreadActions: () => ({ canTrash: () => true, setRead: vi.fn().mockResolvedValue(true) }),
}));
vi.mock('@/composables/useToast', () => ({
  useToast: () => ({ success: vi.fn(), info: vi.fn(), error: vi.fn() }),
}));
vi.mock('@/composables/useToastClearance', () => ({
  useToastClearance: vi.fn(),
  refreshToastClearance: harness.refreshToastClearance,
}));
vi.mock('@/utils/perf', () => ({ perfStart: () => undefined }));
vi.mock('vue-router', () => ({ useRouter: () => ({ push: vi.fn() }) }));

import ThreadView from './ThreadView.vue';

function message(id: string, overrides: Partial<Message> = {}): Message {
  return {
    id,
    threadId: 'thread-1',
    from: { name: 'Sarah Kim', email: 'sarah@example.com' },
    to: [{ name: 'Work', email: 'me@example.com' }],
    subject: 'Staging',
    bodyText: id,
    timestamp: '2026-08-13T00:00:00Z',
    isRead: true,
    attachments: [],
    ...overrides,
  };
}

const draft = message('draft-1', {
  isDraft: true,
  from: { name: 'Work', email: 'me@example.com' },
  // Saved drafts often carry the address as the name.
  to: [{ name: 'sarah@example.com', email: 'sarah@example.com' }],
});

function render() {
  return mount(ThreadView, {
    props: { threadId: 'thread-1' },
    global: {
      stubs: {
        MessageBubble: true,
        EmailRenderer: true,
        ThreadToolbar: true,
        ThreadPaneSkeleton: true,
        ThreadMobileActions: true,
        PluginSlotHost: true,
        SnoozePicker: true,
        TopicChip: true,
      },
    },
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  harness.isMobile = false;
  harness.composerRequest = null;
  harness.messages = [message('first')];
});

afterEach(() => {
  document.body.innerHTML = '';
});

describe('thread reply foot', () => {
  it('replies, and takes the toolbar reply in its place', async () => {
    const wrapper = render();
    await flushPromises();

    // One target: the field is the button, there is no second Reply pill.
    const buttons = wrapper.get('.reply-bar').findAll('button');
    expect(buttons).toHaveLength(1);
    const button = buttons[0]!;
    expect(button.text()).toContain('Reply to Sarah Kim');
    expect(wrapper.findComponent({ name: 'ThreadToolbar' }).props('replyInReader')).toBe(true);

    await button.trigger('click');
    expect(harness.openReply).toHaveBeenCalledWith('thread-1', false);
    expect(harness.openDraft).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it('keeps Reply out of the toolbar while the composer answers this thread', async () => {
    harness.composerRequest = { threadId: 'thread-1', mode: 'reply' };
    const wrapper = render();
    await flushPromises();

    // The composer is the reply: no foot under it, and no button appearing up top.
    expect(wrapper.find('.reply-bar').exists()).toBe(false);
    expect(wrapper.findComponent({ name: 'ThreadToolbar' }).props('replyInReader')).toBe(true);
    wrapper.unmount();
  });

  it('offers Send again only once we have sent something in the thread', async () => {
    const received = render();
    await flushPromises();
    expect(received.findComponent({ name: 'ThreadToolbar' }).props('canResend')).toBe(false);
    received.unmount();

    harness.messages = [message('first'), message('sent', { from: { name: 'Work', email: 'me@example.com' } })];
    const sent = render();
    await flushPromises();
    expect(sent.findComponent({ name: 'ThreadToolbar' }).props('canResend')).toBe(true);
    sent.unmount();
  });

  /*
   * One draft object: the card, with the whole draft in it. A reply bar under
   * it would offer the same draft a second time.
   */
  it('gives way to the draft card, which resumes the draft', async () => {
    harness.messages = [message('first'), { ...draft, bodyText: 'Hi Sarah,\nthe fix is live.' }];
    const wrapper = render();
    await flushPromises();

    expect(wrapper.find('.reply-bar').exists()).toBe(false);
    expect(wrapper.find('.thread-reply-foot').exists()).toBe(false);
    const card = wrapper.get('.draft-card');
    // The thread knows the addressee by name even when the draft does not.
    expect(card.get('.draft-card__recipients').text()).toBe('Sarah Kim');
    expect(card.get('.draft-card__envelope').attributes('aria-label')).toBe('Continue your draft to Sarah Kim');
    expect(wrapper.findComponent({ name: 'ThreadToolbar' }).props('replyInReader')).toBe(true);

    await card.get('.draft-card__envelope').trigger('click');
    expect(harness.openDraft).toHaveBeenCalledWith('draft-1');
    expect(harness.openReply).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it('discards the draft through the shared undo path', async () => {
    harness.messages = [message('first'), draft];
    const wrapper = render();
    await flushPromises();

    await wrapper.get('.draft-card button[title="Discard this draft"]').trigger('click');
    expect(harness.discard).toHaveBeenCalledWith('draft-1');
    wrapper.unmount();
  });

  it('shows every draft as a card', async () => {
    harness.messages = [message('first'), { ...draft, id: 'draft-0' }, draft];
    const wrapper = render();
    await flushPromises();

    expect(wrapper.findAll('.draft-card').map((card) => card.attributes('data-thread-message-id')))
      .toEqual(['draft-0', 'draft-1']);
    wrapper.unmount();
  });

  it('shows a new mail\'s draft, the whole thread, as its card alone', async () => {
    harness.messages = [{ ...draft, subject: 'Offer', bodyText: 'First line\nSecond line\nThird line\nFourth line' }];
    const wrapper = render();
    await flushPromises();

    expect(wrapper.find('.reply-bar').exists()).toBe(false);
    const card = wrapper.get('.draft-card');
    expect(card.get('.draft-card__subject').text()).toBe('Offer');
    const body = card.findComponent({ name: 'EmailRenderer' });
    expect(body.props('text')).toBe('First line\nSecond line\nThird line\nFourth line');
    wrapper.unmount();
  });

  it('keeps the draft card on the phone, which has no foot', async () => {
    harness.isMobile = true;
    harness.messages = [message('first'), draft];
    const wrapper = render();
    await flushPromises();

    expect(wrapper.find('.reply-bar').exists()).toBe(false);
    const card = wrapper.get('.draft-card');
    expect(card.get('.draft-card__recipients').text()).toBe('Sarah Kim');
    await card.get('.draft-card__envelope').trigger('click');
    expect(harness.openDraft).toHaveBeenCalledWith('draft-1');
    wrapper.unmount();
  });

  /*
   * In a short thread the foot sits right under the last message, so a body
   * arriving or a message folding moves it. The toast stack measures where
   * the bar is only when told; without this it stayed where the bar was.
   */
  it('tells the toast stack when the thread above the foot changes height', async () => {
    const observers: Array<{ callback: ResizeObserverCallback; targets: Element[] }> = [];
    vi.stubGlobal('ResizeObserver', class {
      private entry: { callback: ResizeObserverCallback; targets: Element[] };
      constructor(callback: ResizeObserverCallback) {
        this.entry = { callback, targets: [] };
        observers.push(this.entry);
      }
      observe(target: Element) { this.entry.targets.push(target); }
      unobserve() {}
      disconnect() { this.entry.targets = []; }
    });
    try {
      const wrapper = render();
      await flushPromises();

      const column = wrapper.get('.thread-reading-column').element;
      const footObserver = observers.find((entry) => entry.targets.includes(column));
      expect(footObserver?.targets).toContain(wrapper.get('.thread-reply-foot').element);

      harness.refreshToastClearance.mockClear();
      footObserver!.callback([], {} as ResizeObserver);
      expect(harness.refreshToastClearance).toHaveBeenCalledTimes(1);
      wrapper.unmount();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  /*
   * The draft card mounts before the messages above it have their bodies, and
   * they push it down into the stack's corner. Without a refresh the stack
   * kept to where the card first was and lay on Continue editing.
   */
  it('tells the toast stack when the thread above the draft card changes height', async () => {
    harness.isMobile = true;
    harness.messages = [message('first'), draft];
    const observers: Array<{ callback: ResizeObserverCallback; targets: Element[] }> = [];
    vi.stubGlobal('ResizeObserver', class {
      private entry: { callback: ResizeObserverCallback; targets: Element[] };
      constructor(callback: ResizeObserverCallback) {
        this.entry = { callback, targets: [] };
        observers.push(this.entry);
      }
      observe(target: Element) { this.entry.targets.push(target); }
      unobserve() {}
      disconnect() { this.entry.targets = []; }
    });
    try {
      const wrapper = render();
      await flushPromises();

      expect(wrapper.find('.thread-reply-foot').exists()).toBe(false);
      // The phone's column carries no class; it is the card's parent's parent.
      const column = wrapper.get('.draft-card').element.parentElement!.parentElement!;
      const columnObserver = observers.find((entry) => entry.targets.includes(column));
      expect(columnObserver).toBeDefined();

      harness.refreshToastClearance.mockClear();
      columnObserver!.callback([], {} as ResizeObserver);
      expect(harness.refreshToastClearance).toHaveBeenCalledTimes(1);
      wrapper.unmount();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('leaves the phone to its action bar', async () => {
    harness.isMobile = true;
    const wrapper = render();
    await flushPromises();

    expect(wrapper.find('.reply-bar').exists()).toBe(false);
    wrapper.unmount();
  });
});
