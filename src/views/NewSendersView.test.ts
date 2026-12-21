// @vitest-environment jsdom

import { flushPromises, mount } from '@vue/test-utils';
import { reactive } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { NewSenderGroup, NewSenderStack } from '@/stores/threads';
import type { ConfirmRequest } from '@/composables/useConfirm';
import { answerConfirms, type DialogStub } from '@/test/dialogs';

const harness = vi.hoisted(() => ({
  push: vi.fn(),
  acceptSender: vi.fn(),
  acceptSenders: vi.fn(),
  acceptDomain: vi.fn(),
  completeSenderReviewSetup: vi.fn(),
  setDismissedNewSender: vi.fn(),
  blockSender: vi.fn(),
  toastError: vi.fn(),
  load: vi.fn(),
  refreshHead: vi.fn(),
  selectThread: vi.fn(),
  settings: {
    senderReviewStartedAt: null as string | null,
  },
  setMailboxFilter: vi.fn(),
  threads: {
    newSenderStack: null as NewSenderStack | null,
    workflowFilter: 'all' as string,
    mailboxFilter: { kind: 'section', value: 'inbox' } as { kind: string; value: string | null },
  },
}));

const route = reactive({ fullPath: '/new-senders' });
vi.mock('vue-router', () => ({
  useRouter: () => ({ push: harness.push }),
  useRoute: () => route,
}));

vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({
    get senderReviewStartedAt() {
      return harness.settings.senderReviewStartedAt;
    },
    acceptSender: harness.acceptSender,
    acceptSenders: harness.acceptSenders,
    acceptDomain: harness.acceptDomain,
    completeSenderReviewSetup: harness.completeSenderReviewSetup,
    setDismissedNewSender: harness.setDismissedNewSender,
  }),
}));

vi.mock('@/stores/threads', () => ({
  useThreadsStore: () => ({
    get newSenderStack() {
      return harness.threads.newSenderStack;
    },
    get workflowFilter() {
      return harness.threads.workflowFilter;
    },
    set workflowFilter(value: string) {
      harness.threads.workflowFilter = value;
    },
    get mailboxFilter() {
      return harness.threads.mailboxFilter;
    },
    activeContactEmail: '',
    setMailboxFilter: harness.setMailboxFilter,
    load: harness.load,
    refreshHead: harness.refreshHead,
    selectThread: harness.selectThread,
  }),
}));

vi.mock('@/composables/useThreadActions', () => ({
  useThreadActions: () => ({
    blockSender: harness.blockSender,
  }),
}));

vi.mock('@/composables/useToast', () => ({
  useToast: () => ({ error: harness.toastError, success: vi.fn() }),
}));

import NewSendersView from './NewSendersView.vue';

function makeSender(overrides: Partial<NewSenderGroup> = {}): NewSenderGroup {
  return {
    id: 'sender-1',
    senderName: 'Ada Lovelace',
    senderEmail: 'ada@example.org',
    accountId: 'account-1',
    subject: 'A message',
    previewText: 'Preview',
    count: 1,
    unreadCount: 1,
    lastMessageAt: '2026-08-31T10:00:00.000Z',
    lastMessageAtMs: Date.parse('2026-08-31T10:00:00.000Z'),
    threadIds: ['thread-1'],
    topThreadId: 'thread-1',
    displayName: 'Ada Lovelace',
    ...overrides,
  };
}

function makeStack(senders: NewSenderGroup[]): NewSenderStack {
  return {
    id: 'new-senders',
    label: 'New senders',
    count: senders.reduce((total, sender) => total + sender.count, 0),
    unreadCount: senders.reduce((total, sender) => total + sender.unreadCount, 0),
    threadIds: senders.flatMap((sender) => sender.threadIds),
    senders,
    domainSuggestion: null,
  };
}

function render() {
  return mount(NewSendersView, {
    global: {
      stubs: {
        Avatar: true,
      },
    },
  });
}

describe('NewSendersView', () => {
  let confirms: DialogStub<ConfirmRequest, boolean>;

  afterEach(() => confirms.stop());

  beforeEach(() => {
    harness.push.mockReset();
    confirms = answerConfirms(false);
    harness.acceptSender.mockReset();
    harness.acceptSenders.mockReset();
    harness.acceptDomain.mockReset();
    harness.completeSenderReviewSetup.mockReset();
    harness.setDismissedNewSender.mockReset();
    harness.blockSender.mockReset().mockResolvedValue(undefined);
    harness.toastError.mockReset();
    harness.load.mockReset().mockResolvedValue(undefined);
    harness.refreshHead.mockReset().mockResolvedValue(undefined);
    route.fullPath = '/new-senders';
    harness.selectThread.mockReset();
    harness.settings.senderReviewStartedAt = null;
    harness.threads.newSenderStack = null;
    harness.threads.workflowFilter = 'all';
    harness.threads.mailboxFilter = { kind: 'section', value: 'inbox' };
    harness.setMailboxFilter.mockReset();
  });

  it('reviews the Inbox senders even when opened from Spam', () => {
    harness.threads.mailboxFilter = { kind: 'section', value: 'spam' };

    render();

    expect(harness.threads.workflowFilter).toBe('all');
    expect(harness.setMailboxFilter).toHaveBeenCalledWith({ kind: 'section', value: 'inbox' });
  });

  it('leaves the Inbox scope alone', () => {
    render();

    expect(harness.setMailboxFilter).not.toHaveBeenCalled();
  });

  it('offers sender allow for personal mailboxes without offering domain allow', async () => {
    harness.threads.newSenderStack = makeStack([
      makeSender({ senderEmail: 'person@gmail.com' }),
    ]);

    const wrapper = render();
    const article = wrapper.get('article');
    const accept = article.get('button[title="Allow this sender from now on"]');

    expect(article.find('button[title^="Allow all past and future mail"]').exists()).toBe(false);
    await accept.trigger('click');

    expect(harness.acceptSender).toHaveBeenCalledWith('person@gmail.com');
    expect(harness.acceptDomain).not.toHaveBeenCalled();
  });

  it('offers organization domain allow and passes the normalized domain', async () => {
    harness.threads.newSenderStack = makeStack([
      makeSender({ senderEmail: 'person@Example.ORG' }),
    ]);

    const wrapper = render();
    const domainButton = wrapper.get('article button[title^="Allow all past and future mail"]');

    expect(domainButton.attributes('title')).toContain('example.org');
    await domainButton.trigger('click');

    expect(harness.acceptDomain).toHaveBeenCalledWith('example.org');
  });

  it('allows all senders after review has started', async () => {
    const first = makeSender({ senderEmail: 'first@example.org' });
    const second = makeSender({
      id: 'sender-2',
      senderEmail: 'second@company.test',
      threadIds: ['thread-2'],
      topThreadId: 'thread-2',
    });
    harness.settings.senderReviewStartedAt = '2026-08-30T10:00:00.000Z';
    harness.threads.newSenderStack = makeStack([first, second]);

    const wrapper = render();
    await wrapper.get('.banner__actions button').trigger('click');

    expect(harness.acceptSenders).toHaveBeenCalledWith([
      'first@example.org',
      'second@company.test',
    ]);
    expect(harness.completeSenderReviewSetup).not.toHaveBeenCalled();
  });

  it('completes the initial sender review with all existing sender addresses', async () => {
    const first = makeSender({ senderEmail: 'first@example.org' });
    const second = makeSender({
      id: 'sender-2',
      senderEmail: 'second@company.test',
      threadIds: ['thread-2'],
      topThreadId: 'thread-2',
    });
    harness.threads.newSenderStack = makeStack([first, second]);

    const wrapper = render();
    await wrapper.get('.banner__actions button').trigger('click');

    expect(harness.completeSenderReviewSetup).toHaveBeenCalledWith([
      'first@example.org',
      'second@company.test',
    ]);
    expect(harness.acceptSenders).not.toHaveBeenCalled();
  });

  it('blocks only after confirmation, then dismisses from the receipt and refreshes the head', async () => {
    const sender = makeSender({
      senderEmail: 'blocked@example.org',
      accountId: 'account-9',
      lastMessageAt: '2026-08-31T11:00:00.000Z',
      lastMessageAtMs: Date.parse('2026-08-31T11:00:00.000Z'),
    });
    harness.threads.newSenderStack = makeStack([sender]);

    const wrapper = render();
    const blockButton = wrapper.get('article .sender-row__actions button:last-child');
    await blockButton.trigger('click');

    await flushPromises();
    expect(confirms.asked).toHaveBeenCalledTimes(1);
    expect(confirms.asked.mock.calls[0]![0]).toMatchObject({
      body: expect.stringContaining('blocked@example.org'),
      tone: 'danger',
    });
    expect(harness.setDismissedNewSender).not.toHaveBeenCalled();
    expect(harness.blockSender).not.toHaveBeenCalled();
    expect(harness.load).not.toHaveBeenCalled();

    confirms.reply(true);
    await blockButton.trigger('click');
    await flushPromises();

    expect(harness.setDismissedNewSender).toHaveBeenCalledWith(
      'blocked@example.org',
      '2026-08-31T11:00:00.000Z',
    );
    expect(harness.blockSender).toHaveBeenCalledWith({
      pattern: 'blocked@example.org',
      accountId: 'account-9',
      threadIds: ['thread-1'],
    });
    // The block has to be durable before the sender leaves the review list.
    expect(harness.blockSender.mock.invocationCallOrder[0]).toBeLessThan(
      harness.setDismissedNewSender.mock.invocationCallOrder[0]!,
    );
    expect(harness.load).not.toHaveBeenCalled();
    expect(harness.refreshHead).toHaveBeenCalledWith({ revalidateCachedRows: true });
    expect(harness.toastError).not.toHaveBeenCalled();
  });

  it('keeps the sender in the review list when the block fails', async () => {
    const sender = makeSender({ senderEmail: 'blocked@example.org', accountId: 'account-9' });
    harness.threads.newSenderStack = makeStack([sender]);
    confirms.reply(true);
    harness.blockSender.mockRejectedValue(new Error('rules table locked'));

    const wrapper = render();
    await wrapper.get('article .sender-row__actions button:last-child').trigger('click');
    await flushPromises();

    expect(harness.setDismissedNewSender).not.toHaveBeenCalled();
    expect(harness.load).not.toHaveBeenCalled();
    expect(harness.refreshHead).not.toHaveBeenCalled();
    expect(harness.selectThread).not.toHaveBeenCalled();
    expect(harness.toastError).toHaveBeenCalledWith(
      'Could not block blocked@example.org. The sender is still in the review list.',
    );
  });

  it('selects the next sender while projection refresh is still pending', async () => {
    const next = makeSender({ id: 'next', senderEmail: 'next@example.org', topThreadId: 'thread-2' });
    harness.threads.newSenderStack = makeStack([makeSender(), next]);
    confirms.reply(true);
    let finishRefresh!: () => void;
    harness.refreshHead.mockReturnValueOnce(new Promise<void>((resolve) => { finishRefresh = resolve; }));

    const wrapper = render();
    try {
      await wrapper.get('article .sender-row__actions button:last-child').trigger('click');
      await flushPromises();

      expect(harness.selectThread).toHaveBeenCalledExactlyOnceWith('thread-2');
      expect(harness.refreshHead).toHaveBeenCalledExactlyOnceWith({ revalidateCachedRows: true });
      expect(harness.load).not.toHaveBeenCalled();
    } finally {
      finishRefresh();
      wrapper.unmount();
    }
  });

  it.each([false, true])('does not steal focus after route navigation during the block, returned=%s', async (returned) => {
    const sender = makeSender();
    const next = makeSender({ id: 'next', senderEmail: 'next@example.org', topThreadId: 'thread-2' });
    harness.threads.newSenderStack = makeStack([sender, next]);
    confirms.reply(true);
    let commitBlock!: () => void;
    harness.blockSender.mockReturnValueOnce(new Promise<void>((resolve) => { commitBlock = resolve; }));

    const wrapper = render();
    try {
      await wrapper.get('article .sender-row__actions button:last-child').trigger('click');
      await flushPromises();
      expect(harness.blockSender).toHaveBeenCalledOnce();
      expect(harness.setDismissedNewSender).not.toHaveBeenCalled();

      route.fullPath = '/thread/other';
      if (returned) route.fullPath = '/new-senders';
      commitBlock();
      await flushPromises();

      expect(harness.setDismissedNewSender).toHaveBeenCalledWith(sender.senderEmail, sender.lastMessageAt);
      expect(harness.selectThread).not.toHaveBeenCalled();
      expect(harness.refreshHead).toHaveBeenCalledOnce();
    } finally {
      wrapper.unmount();
    }
  });

  it('selects the sender thread and returns to the inbox when its copy is clicked', async () => {
    harness.threads.newSenderStack = makeStack([
      makeSender({ topThreadId: 'thread-to-open' }),
    ]);

    const wrapper = render();
    await wrapper.get('article .sender-copy').trigger('click');

    expect(harness.selectThread).toHaveBeenCalledWith('thread-to-open');
    expect(harness.push).toHaveBeenCalledWith({ name: 'inbox' });
  });

  it('warns when the display name claims a brand the address does not belong to', async () => {
    harness.threads.newSenderStack = makeStack([
      makeSender({ id: 'n26', displayName: 'N26', senderName: 'N26', senderEmail: 'kundensicherheitscenter@hashtagmediapoint.com' }),
      makeSender({ id: 'honest' }),
    ]);
    const wrapper = render();
    await flushPromises();

    const warnings = wrapper.findAll('.spoofing');
    expect(warnings).toHaveLength(1);
    expect(warnings[0]!.text()).toContain('N26');
  });
});
