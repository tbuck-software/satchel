// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import ThreadGroupList from './ThreadGroupList.vue';
import type { NewSenderGroup, NewSenderStack } from '@/stores/threads';

function sender(index: number): NewSenderGroup {
  return {
    id: `new-sender-${index}`,
    senderName: `Sender ${index}`,
    senderEmail: `sender${index}@example.com`,
    accountId: 'account-1',
    subject: `Subject ${index}`,
    previewText: '',
    count: 1,
    unreadCount: 1,
    lastMessageAt: '2026-10-26T12:00:00Z',
    lastMessageAtMs: Date.parse('2026-10-26T12:00:00Z'),
    threadIds: [`thread-${index}`],
    topThreadId: `thread-${index}`,
    displayName: `Sender ${index}`,
  };
}

function stack(count: number): NewSenderStack {
  const senders = Array.from({ length: count }, (_, index) => sender(index + 1));
  return {
    id: 'new-sender-stack',
    label: 'New senders',
    count,
    unreadCount: count,
    threadIds: senders.flatMap((entry) => entry.threadIds),
    senders,
    domainSuggestion: { domain: 'example.com', senderCount: 2, threadIds: ['thread-1', 'thread-2'] },
  };
}

function mountSync(options: { expanded: boolean; setupComplete?: boolean; count?: number }) {
  return mount(ThreadGroupList, {
    props: {
      items: [{ kind: 'new-sender-stack', id: 'new-sender-stack', stack: stack(options.count ?? 5) }],
      selectedThreadIds: [],
      senderReviewSetupComplete: options.setupComplete ?? false,
      newSendersExpanded: options.expanded,
      bulkBusy: false,
    },
    global: { stubs: { Avatar: true } },
  });
}

/** The section loads as its own chunk. */
async function mountReview(options: Parameters<typeof mountSync>[0]) {
  const wrapper = mountSync(options);
  await vi.waitFor(async () => {
    await flushPromises();
    expect(wrapper.find('section[aria-label="New senders"]').exists()).toBe(true);
  });
  return wrapper;
}

const sectionHeight = (wrapper: ReturnType<typeof mountSync>) =>
  wrapper.get('section[aria-label="New senders"]').element.parentElement!.getAttribute('style');

describe('new-sender review in the list', () => {
  it('holds the row height while the section chunk loads', () => {
    const wrapper = mountSync({ expanded: false });

    expect(wrapper.find('section').exists()).toBe(false);
    expect(wrapper.find('[style*="height: 60px"]').exists()).toBe(true);
  });

  it('collapses to one line that names the senders and offers the review', async () => {
    const wrapper = await mountReview({ expanded: false });

    const toggle = wrapper.get('[data-list-target-key="new-senders:new-sender-stack"]');
    expect(toggle.attributes('aria-expanded')).toBe('false');
    expect(toggle.text()).toContain('Sender 1, Sender 2, Sender 3');
    expect(wrapper.findAll('[data-list-target-key^="new-sender:"]')).toHaveLength(0);
    // Section padding plus the banner, nothing else.
    expect(sectionHeight(wrapper)).toContain('height: 60px');

    await toggle.trigger('click');
    expect(wrapper.emitted('toggleNewSenders')).toHaveLength(1);

    const review = wrapper.findAll('button').find((button) => button.text() === 'Review');
    await review!.trigger('click');
    expect(wrapper.emitted('openNewSenders')).toHaveLength(1);
  });

  it('expands to the newest senders with their actions and both footer lines', async () => {
    const wrapper = await mountReview({ expanded: true });

    expect(wrapper.get('[data-list-target-key="new-senders:new-sender-stack"]').attributes('aria-expanded')).toBe('true');
    const rows = wrapper.findAll('[data-list-target-key^="new-sender:"]');
    expect(rows.map((row) => row.attributes('data-list-target-key'))).toEqual([
      'new-sender:new-sender-1',
      'new-sender:new-sender-2',
      'new-sender:new-sender-3',
    ]);
    expect(rows[1]!.text()).toContain('sender2@example.com');
    // Banner, three rows, domain line, rest line, card padding.
    expect(sectionHeight(wrapper)).toContain(`height: ${16 + 44 + 3 * 72 + 32 + 32 + 4}px`);

    const allow = wrapper.findAll('.review-card__row')[1]!.findAll('button').find((button) => button.text() === 'Allow');
    await allow!.trigger('click');
    expect(wrapper.emitted('newSenderAction')).toEqual([[{ sender: sender(2), action: 'accept' }]]);
    expect(wrapper.emitted('activate')).toBeUndefined();

    expect(wrapper.text()).toContain('+2 more senders');
    const allowAll = wrapper.findAll('button').find((button) => button.text() === 'Allow all 5 senders');
    await allowAll!.trigger('click');
    expect(wrapper.emitted('acceptExistingSenders')).toHaveLength(1);
  });

  it('drops the rest line when every sender is shown and setup is done', async () => {
    const wrapper = await mountReview({ expanded: true, setupComplete: true, count: 2 });

    expect(wrapper.findAll('[data-list-target-key^="new-sender:"]')).toHaveLength(2);
    expect(wrapper.text()).not.toContain('more sender');
    expect(sectionHeight(wrapper)).toContain(`height: ${16 + 44 + 2 * 72 + 32 + 4}px`);
  });

  it('shows the brand-mismatch warning in place of the subject', async () => {
    const wrapper = await mountReview({ expanded: true, count: 2 });
    await wrapper.setProps({
      items: [{
        kind: 'new-sender-stack',
        id: 'new-sender-stack',
        stack: { ...stack(2), senders: [{ ...sender(1), displayName: 'N26', senderEmail: 'kundensicherheitscenter@hashtagmediapoint.com' }, sender(2)] },
      }],
    });

    const rows = wrapper.findAll('.review-card__row');
    expect(rows[0]!.get('.text-accent-red').text()).toContain('N26');
    expect(rows[1]!.find('.text-accent-red').exists()).toBe(false);
    expect(rows[1]!.text()).toContain('Subject 2');
  });

  it('keeps Allow and Block out of the sender button, so neither opens the sender', async () => {
    const wrapper = await mountReview({ expanded: true });
    const row = wrapper.get('[data-list-target-key="new-sender:new-sender-1"]');

    expect(row.find('button').exists()).toBe(false);
    expect(row.element.closest('[role="button"]')).toBeNull();

    const allow = wrapper.findAll('button').find((button) => button.text() === 'Allow');
    await allow!.trigger('click');
    expect(wrapper.emitted('activate')).toBeUndefined();

    await row.trigger('click');
    expect(wrapper.emitted('activate')).toHaveLength(1);
  });
});
