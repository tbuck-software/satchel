// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const sent = vi.hoisted(() => [] as Array<{ command: string; input: Record<string, unknown> }>);
vi.mock('@/services/backend/transport', async () => {
  const mock = await import('@/services/backend/mock');
  return {
    ...mock,
    sendCommand: (command: string, payload?: Record<string, unknown>) => {
      sent.push({ command, input: (payload?.input ?? payload ?? {}) as Record<string, unknown> });
      return mock.sendCommand(command, payload);
    },
  };
});

import { sendCommand } from '@/services/backend/mock';
import { useAccountsStore } from '@/stores/accounts';
import AlsoConnectStep from './AlsoConnectStep.vue';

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
      account_id: id, purpose: null, purposes: ['calendar', 'calendar_write', 'rules'],
    })]);
    // The box left unticked is not asked about again.
    expect(inputs('dismiss_permission_hint')).toEqual([{ accountId: id, purposes: ['contacts', 'contacts_write'] }]);
  });

  it('reports each offer when the provider screen left one out', async () => {
    window.history.replaceState({}, '', '/?mockDeclinePermission=rules');
    const { id, wrapper } = await mountStep();
    await tick(wrapper, 'calendar');
    await tick(wrapper, 'rules');
    await button(wrapper, 'Connect').trigger('click');
    await vi.waitFor(() => expect(wrapper.find('.outcome').exists()).toBe(true), { timeout: 4000 });

    expect(wrapper.findAll('.outcome li').map((item) => item.text()))
      .toEqual(['CalendarConnected', 'Server rulesNot granted']);
    expect(wrapper.emitted('done')).toBeUndefined();
    expect(inputs('dismiss_permission_hint')).toContainEqual({ accountId: id, purposes: ['rules'] });
    await button(wrapper, 'Continue').trigger('click');
    expect(wrapper.emitted('done')).toHaveLength(1);
  });

  it('skips without asking the provider', async () => {
    const { id, wrapper } = await mountStep();
    await button(wrapper, 'Skip').trigger('click');

    expect(wrapper.emitted('done')).toHaveLength(1);
    await vi.waitFor(() => expect(inputs('dismiss_permission_hint')).toEqual([{
      accountId: id, purposes: ['calendar', 'calendar_write', 'contacts', 'contacts_write', 'rules'],
    }]));
    expect(inputs('start_oauth_flow')).toEqual([]);
  });
});
