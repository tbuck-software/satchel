// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const sent = vi.hoisted(() => [] as Array<{ command: string; input: Record<string, unknown> }>);
/** Commands that answer with this instead of reaching the mock. */
const replies = vi.hoisted(() => new Map<string, () => unknown>());
vi.mock('@/services/backend/transport', async () => {
  const mock = await import('@/services/backend/mock');
  return {
    ...mock,
    sendCommand: (command: string, payload?: Record<string, unknown>) => {
      sent.push({ command, input: (payload?.input ?? payload ?? {}) as Record<string, unknown> });
      const reply = replies.get(command);
      return reply ? Promise.resolve().then(reply) : mock.sendCommand(command, payload);
    },
  };
});

import { sendCommand } from '@/services/backend/mock';
import { useAccountsStore } from '@/stores/accounts';
import AlsoConnectStep from './AlsoConnectStep.vue';

const ALL = ['calendar', 'calendar_write', 'contacts', 'contacts_write', 'rules'];

async function mountStep() {
  const { id } = await sendCommand<{ id: string }>('add_account', {
    input: { display_name: 'A', label: null, email: 'new@gmail.test', provider: 'gmail', config: {} },
  });
  await useAccountsStore().load();
  return { id, wrapper: mount(AlsoConnectStep, { props: { accountId: id } }) };
}

type Wrapper = Awaited<ReturnType<typeof mountStep>>['wrapper'];
const button = (wrapper: Wrapper, label: string) =>
  wrapper.findAll('button').find((candidate) => candidate.text() === label)!;
const tick = (wrapper: Wrapper, offer: string) => wrapper.get(`[data-offer="${offer}"] input`).setValue(true);
const inputs = (command: string) => sent.filter((entry) => entry.command === command).map((entry) => entry.input);

beforeEach(() => {
  setActivePinia(createPinia());
  sent.length = 0;
  replies.clear();
});
afterEach(() => window.history.replaceState({}, '', '/'));

describe('the "Also connect" step', () => {
  it('ticks nothing by itself and connects the ticked offers in one consent', async () => {
    const { id, wrapper } = await mountStep();
    expect(wrapper.findAll('input[type="checkbox"]').map((box) => (box.element as HTMLInputElement).checked))
      .toEqual([false, false, false]);
    expect(button(wrapper, 'Connect').attributes('disabled')).toBeDefined();

    await tick(wrapper, 'calendar');
    await tick(wrapper, 'rules');
    await button(wrapper, 'Connect').trigger('click');
    await vi.waitFor(() => expect(wrapper.emitted('done')).toHaveLength(1), { timeout: 4000 });

    expect(inputs('start_oauth_flow')).toEqual([expect.objectContaining({
      account_id: id,
      purpose: null,
      purposes: ['calendar', 'calendar_write', 'rules'],
      offered: ALL,
      wizard_step: true,
    })]);
    // The backend records the box left unticked with the flow's outcome.
    expect(inputs('dismiss_permission_hint')).toEqual([]);
    expect(useAccountsStore().accounts.find((entry) => entry.id === id)?.dismissedPermissions)
      .toEqual(['contacts', 'contacts_write']);
  });

  it('reports each offer when the provider screen left one out', async () => {
    window.history.replaceState({}, '', '/?mockDeclinePermission=rules');
    const { wrapper } = await mountStep();
    await tick(wrapper, 'calendar');
    await tick(wrapper, 'rules');
    await button(wrapper, 'Connect').trigger('click');
    await vi.waitFor(() => expect(wrapper.find('.outcome').exists()).toBe(true), { timeout: 4000 });

    expect(wrapper.findAll('.outcome li').map((item) => item.text()))
      .toEqual(['CalendarConnected', 'Server rulesNot granted']);
    expect(wrapper.emitted('done')).toBeUndefined();
    await button(wrapper, 'Continue').trigger('click');
    expect(wrapper.emitted('done')).toHaveLength(1);
  });

  it('skips without asking the provider', async () => {
    const { id, wrapper } = await mountStep();
    await button(wrapper, 'Skip').trigger('click');

    await vi.waitFor(() => expect(wrapper.emitted('done')).toHaveLength(1));
    expect(inputs('dismiss_permission_hint')).toEqual([{ accountId: id, purposes: ALL }]);
    expect(inputs('start_oauth_flow')).toEqual([]);
  });

  it('says when Skip could not be saved instead of moving on silently', async () => {
    const { wrapper } = await mountStep();
    replies.set('dismiss_permission_hint', () => { throw new Error('backend.errors.accountNotFound'); });
    await button(wrapper, 'Skip').trigger('click');

    await vi.waitFor(() => expect(wrapper.find('[role="alert"]').exists()).toBe(true));
    expect(wrapper.emitted('done')).toBeUndefined();
    await button(wrapper, 'Continue').trigger('click');
    expect(wrapper.emitted('done')).toHaveLength(1);
  });
});

describe('the "Also connect" step after a restart', () => {
  const selected = ['calendar', 'calendar_write', 'rules'];

  async function mountRecovered() {
    const { id } = await sendCommand<{ id: string }>('add_account', {
      input: { display_name: 'A', label: null, email: 'again@gmail.test', provider: 'gmail', config: {} },
    });
    const { state } = await sendCommand<{ state: string }>('start_oauth_flow', {
      input: { account_id: id, provider: 'gmail', purpose: null, purposes: selected, offered: ALL },
    });
    await useAccountsStore().load();
    const wrapper = mount(AlsoConnectStep, {
      props: { accountId: id, recovered: { state, account_id: id, selected, offered: ALL } },
    });
    return { id, wrapper };
  }

  it('shows the outcome without offering anything again', async () => {
    window.history.replaceState({}, '', '/?mockDeclinePermission=rules');
    const { wrapper } = await mountRecovered();
    await vi.waitFor(() => expect(wrapper.find('.outcome').exists()).toBe(true), { timeout: 4000 });

    expect(wrapper.findAll('.outcome li').map((item) => item.text()))
      .toEqual(['CalendarConnected', 'Server rulesNot granted']);
    expect(wrapper.find('input[type="checkbox"]').exists()).toBe(false);
    expect(inputs('start_oauth_flow')).toEqual([]);
  });

  it('takes a denial as "not now" for everything', async () => {
    replies.set('poll_oauth_flow', () => ({
      status: 'failed', result: null, error: 'backend.errors.oauthAuthorizationCancelled',
    }));
    const { id, wrapper } = await mountRecovered();
    await vi.waitFor(() => expect(wrapper.find('.outcome').exists()).toBe(true), { timeout: 4000 });

    expect(wrapper.findAll('.outcome li').map((item) => item.attributes('data-granted'))).toEqual(['false', 'false']);
    expect(useAccountsStore().accounts.find((entry) => entry.id === id)?.dismissedPermissions).toEqual(ALL);
  });

  it('keeps the ticks and allows another try after any other failure', async () => {
    replies.set('poll_oauth_flow', () => ({
      status: 'failed', result: null, error: 'backend.errors.oauthProviderRequestFailed',
    }));
    const { id, wrapper } = await mountRecovered();
    await vi.waitFor(() => expect(wrapper.find('[role="alert"]').exists()).toBe(true), { timeout: 4000 });

    expect(wrapper.findAll('input[type="checkbox"]').map((box) => (box.element as HTMLInputElement).checked))
      .toEqual([true, false, true]);
    expect(button(wrapper, 'Connect').attributes('disabled')).toBeUndefined();
    expect(useAccountsStore().accounts.find((entry) => entry.id === id)?.dismissedPermissions ?? []).toEqual([]);
  });
});
