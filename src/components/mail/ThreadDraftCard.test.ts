// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import type { Message } from '@/types/mail';
import { toastObstacleRects } from '@/composables/useToastClearance';
import ThreadDraftCard from './ThreadDraftCard.vue';

function draft(overrides: Partial<Message> = {}): Message {
  return {
    id: 'draft-1',
    threadId: 'thread-1',
    from: { name: 'Tom', email: 'tom@example.com' },
    to: [{ name: 'Sarah Kim', email: 'sarah@example.com' }],
    subject: 'Re: Staging',
    bodyText: 'The fix is on staging.\n\nOn Tue, Sarah Kim wrote:\n> Users cannot sign in',
    timestamp: '2026-10-27T08:46:00Z',
    isRead: true,
    isDraft: true,
    attachments: [],
    ...overrides,
  };
}

function render(props: Partial<InstanceType<typeof ThreadDraftCard>['$props']> = {}) {
  return mount(ThreadDraftCard, {
    props: { message: draft(), recipient: 'Sarah Kim', identity: 'Work', ...props },
    // The reader's isolated renderer; its own tests cover the sandbox.
    global: { stubs: { EmailRenderer: true } },
  });
}

describe('ThreadDraftCard', () => {
  it('shows the whole draft: addressees, sender, subject and the full body', () => {
    const html = '<p>The fix is on staging.</p><p>Second paragraph.</p>';
    const wrapper = render({ message: draft({
      cc: [{ name: 'Ops', email: 'ops@example.com' }, { name: '', email: 'qa@example.com' }],
      bodyHtml: html,
    }) });

    expect(wrapper.get('.draft-card__label').text()).toBe('Draft · not sent');
    expect(wrapper.get('.draft-card__saved').text()).toMatch(/^Last saved /);
    const fields = wrapper.findAll('.draft-card__field').map((field) => field.text());
    expect(fields).toEqual([
      'ToSarah Kim',
      'CcOps, qa@example.com',
      // The account's face (its initial, hidden from assistive tech) precedes it.
      'FromW Work',
      'SubjectRe: Staging',
    ]);
    expect(wrapper.get('.draft-card__identity .account-avatar').attributes('aria-hidden')).toBe('true');
    const body = wrapper.findComponent({ name: 'EmailRenderer' });
    // The body goes to the isolated renderer, whole; never into this document.
    expect(body.props('html')).toBe(html);
    expect(body.props('text')).toContain('> Users cannot sign in');
    expect(body.props('normalizeQuotes')).toBe(true);
    expect(wrapper.html()).not.toContain('<p>The fix is on staging.</p>');
    expect(wrapper.get('article').attributes('data-thread-message-id')).toBe('draft-1');
  });

  it('uses the names the thread knows for its addressees', () => {
    const wrapper = render({
      message: draft({ to: [{ name: 'sarah@example.com', email: 'sarah@example.com' }] }),
      participantName: (person) => (person.email === 'sarah@example.com' ? 'Sarah Kim' : person.email),
    });
    expect(wrapper.get('.draft-card__recipients').text()).toBe('Sarah Kim');
  });

  it('says so when nothing is written or addressed yet', () => {
    const wrapper = render({ message: draft({ bodyText: '', to: [], subject: '' }), recipient: '' });
    expect(wrapper.get('.draft-card__empty').text()).toBe('No text yet');
    expect(wrapper.findComponent({ name: 'EmailRenderer' }).exists()).toBe(false);
    expect(wrapper.get('.draft-card__recipients').text()).toBe('No recipients yet');
    expect(wrapper.get('.draft-card__subject').text()).toBe('(no subject)');
    expect(wrapper.get('.draft-card__envelope').attributes('aria-label')).toBe('Continue your draft');
  });

  it('shows what it has while the body is still loading', () => {
    const wrapper = render({ message: draft({ bodyLoaded: false }) });
    expect(wrapper.get('.draft-card__pending').text()).toBe('The fix is on staging.');
    expect(wrapper.findComponent({ name: 'EmailRenderer' }).exists()).toBe(false);
  });

  it('continues editing from the envelope, its button and the empty stretch beside them', async () => {
    const wrapper = render();

    await wrapper.get('.draft-card__envelope').trigger('click');
    await wrapper.findAll('button').find((button) => button.text() === 'Continue editing')!.trigger('click');
    await wrapper.get('.draft-card__actions').trigger('click');
    expect(wrapper.emitted('edit')).toHaveLength(3);
    expect(wrapper.get('.draft-card__envelope').attributes('aria-label')).toBe('Continue your draft to Sarah Kim');
  });

  it('offers recovery instead of opening or previewing an unavailable draft', async () => {
    const wrapper = render({ message: draft({
      bodyText: 'stale draft text',
      contentError: JSON.stringify({ key: 'backend.errors.imapUidValidityChanged', params: { folder: 'Work/Drafts' } }),
    }) });
    try {
      expect(wrapper.get('[role="alert"]').text()).toContain('Work/Drafts');
      expect(wrapper.text()).toContain('Sync the folder');
      expect(wrapper.text()).not.toContain('stale draft text');
      expect(wrapper.find('.draft-card__envelope').exists()).toBe(false);
      const edit = wrapper.findAll('button').find(button => button.text() === 'Continue editing')!;
      expect(edit.attributes('disabled')).toBeDefined();
      await edit.trigger('click');
      await wrapper.get('.draft-card__actions').trigger('click');
      expect(wrapper.emitted('edit')).toBeUndefined();
      await wrapper.get('.error-state button').trigger('click');
      expect(wrapper.emitted('retry')).toHaveLength(1);
      await wrapper.setProps({ message: draft() });
      await wrapper.get('.draft-card__envelope').trigger('click');
      expect(wrapper.emitted('edit')).toHaveLength(1);
    } finally {
      wrapper.unmount();
    }
  });

  it('discards once, and not while a discard is running', async () => {
    const wrapper = render();
    const discard = () => wrapper.findAll('button').find((button) => button.text() === 'Discard')!;

    await discard().trigger('click');
    expect(wrapper.emitted('discard')).toHaveLength(1);
    expect(wrapper.emitted('edit')).toBeUndefined();

    await wrapper.setProps({ busy: true });
    expect(discard().attributes('disabled')).toBeDefined();
  });

  /*
   * The card replaces the reply bar at the foot of the reader, in the corner
   * the toast stack starts in. At 900x700 the stack lay on Continue editing.
   */
  it('keeps the toast stack off itself while it is mounted', () => {
    const rect = { top: 540, right: 860, bottom: 700, left: 280, width: 580, height: 160, x: 280, y: 540 };
    const spy = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect')
      .mockImplementation(function (this: HTMLElement) {
        return (this.classList.contains('draft-card') ? rect : { ...rect, width: 0, height: 0 }) as DOMRect;
      });
    // Cards the tests above mounted are still registered.
    const before = toastObstacleRects().length;
    const wrapper = render();
    expect(toastObstacleRects()).toHaveLength(before + 1);
    expect(toastObstacleRects()).toContainEqual(rect);
    wrapper.unmount();
    expect(toastObstacleRects()).toHaveLength(before);
    spy.mockRestore();
  });
});
