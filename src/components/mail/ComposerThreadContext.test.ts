// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@/types/mail';

const harness = vi.hoisted(() => ({ messages: [] as Message[] }));

vi.mock('@/stores/messages', () => ({
  useMessagesStore: () => ({ getByThread: () => harness.messages, loadByThread: vi.fn() }),
}));
vi.mock('@/composables/useToast', () => ({
  useToast: () => ({ error: vi.fn() }),
}));

import ComposerThreadContext from './ComposerThreadContext.vue';

function message(id: string, isDraft = false): Message {
  return {
    id, threadId: 'thread-1', from: { name: 'Sarah', email: 'sarah@example.com' }, to: [],
    subject: 'Hello', bodyText: 'Hello', timestamp: '2026-12-01T00:00:00Z', isRead: true, isDraft, attachments: [],
  };
}

describe('ComposerThreadContext', () => {
  beforeEach(() => { harness.messages = []; });

  it('offers the conversation the draft answers', () => {
    harness.messages = [message('m-1'), message('d-1', true)];
    const wrapper = mount(ComposerThreadContext, { props: { threadId: 'thread-1' } });
    expect(wrapper.text()).toContain('Show conversation (1 message)');
  });

  // A new mail's draft is filed in a thread of its own; there is nothing to show.
  it('stays away for a thread that holds only the draft', () => {
    harness.messages = [message('d-1', true)];
    const wrapper = mount(ComposerThreadContext, { props: { threadId: 'thread-1' } });
    expect(wrapper.find('[data-composer-context]').exists()).toBe(false);
  });

  it('offers to load a conversation it does not know yet', () => {
    const wrapper = mount(ComposerThreadContext, { props: { threadId: 'thread-1' } });
    expect(wrapper.find('[data-composer-context]').exists()).toBe(true);
  });
});
