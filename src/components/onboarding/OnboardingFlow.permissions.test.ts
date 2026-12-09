// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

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
vi.mock('./AlsoConnectStep.vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    // Lets `defineAsyncComponent` unwrap `default`.
    __esModule: true,
    default: defineComponent({
      props: { accountId: { type: String, required: true }, recovered: { type: Object, default: null } },
      emits: ['flow', 'done'],
      setup: (props, { emit }) => () => h('div', [
        h('span', { 'data-testid': 'recovered' }, String(props.recovered?.state)),
        h('button', { 'data-testid': 'started', onClick: () => emit('flow', 'started-here') }),
        h('button', { 'data-testid': 'done', onClick: () => emit('done') }),
      ]),
    }),
  };
});

import { sendCommand } from '@/services/backend/mock';
import { useSettingsStore } from '@/stores/settings';
import { useUiStore } from '@/stores/ui';
import OnboardingFlow from './OnboardingFlow.vue';

const WIZARD = ['calendar', 'calendar_write', 'rules'];
const ALL = ['calendar', 'calendar_write', 'contacts', 'contacts_write', 'rules'];
const inputs = (command: string) => sent.filter((entry) => entry.command === command).map((entry) => entry.input);
const pending = () => sendCommand<{ state: string; account_id: string } | null>('pending_permission_step');

/** The wizard asked for an optional consent for a new account, as the step does. */
async function startConsent(email: string) {
  const { id } = await sendCommand<{ id: string }>('add_account', {
    input: { display_name: 'A', label: null, email, provider: 'gmail', config: {} },
  });
  const { state } = await sendCommand<{ state: string }>('start_oauth_flow', {
    input: { account_id: id, provider: 'gmail', purpose: null, purposes: WIZARD, offered: ALL, wizard_step: true },
  });
  return { id, state };
}

async function mountWizard(setUp: (pinia: ReturnType<typeof createPinia>) => void = () => {}) {
  const pinia = createPinia();
  setActivePinia(pinia);
  setUp(pinia);
  const wrapper = mount(OnboardingFlow, { global: { plugins: [pinia] } });
  await flushPromises();
  await vi.dynamicImportSettled();
  await flushPromises();
  return { wrapper, pinia };
}

beforeEach(async () => {
  for (let left = await pending(); left; left = await pending()) {
    await sendCommand('finish_permission_step', { accountId: left.account_id, state: left.state });
  }
  sent.length = 0;
  replies.clear();
});

describe('the wizard after a restart during the optional consent', () => {
  it('returns to that step on first run', async () => {
    const { state } = await startConsent('first@gmail.test');
    const { wrapper } = await mountWizard((pinia) => useSettingsStore(pinia).resetOnboarding());

    expect(wrapper.get('[data-testid="recovered"]').text()).toBe(state);
    expect(inputs('list_open_oauth_flows')).toEqual([]);
    expect(inputs('finish_permission_step')).toEqual([]);
  });

  it('returns to it in account setup too, once onboarding is complete', async () => {
    const { state } = await startConsent('later@gmail.test');
    const { wrapper } = await mountWizard((pinia) => {
      useSettingsStore(pinia).completeOnboarding();
      useUiStore(pinia).openAccountSetup();
    });

    expect(wrapper.get('[data-testid="recovered"]').text()).toBe(state);
    // Account setup has no preferences step: the step's end is the last screen.
    await wrapper.get('[data-testid="done"]').trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-testid="recovered"]').exists()).toBe(false);
  });

  it('acknowledges the step it stands for when it is closed some other way', async () => {
    const { id } = await startConsent('closed@gmail.test');
    const { wrapper } = await mountWizard((pinia) => useSettingsStore(pinia).resetOnboarding());
    await wrapper.get('[data-testid="started"]').trigger('click');
    wrapper.unmount();
    await flushPromises();

    expect(inputs('finish_permission_step')).toEqual([{ accountId: id, state: 'started-here' }]);
  });

  it('does not acknowledge a step its own buttons already finished', async () => {
    await startConsent('done@gmail.test');
    const { wrapper } = await mountWizard((pinia) => useSettingsStore(pinia).resetOnboarding());
    await wrapper.get('[data-testid="done"]').trigger('click');
    wrapper.unmount();
    await flushPromises();

    expect(inputs('finish_permission_step')).toEqual([]);
  });

  it('clears a record whose account is gone instead of opening on it', async () => {
    const { id, state } = await startConsent('gone@gmail.test');
    replies.set('list_accounts', () => []);
    const { wrapper } = await mountWizard((pinia) => useSettingsStore(pinia).resetOnboarding());

    expect(wrapper.find('[data-testid="recovered"]').exists()).toBe(false);
    expect(inputs('finish_permission_step')).toEqual([{ accountId: id, state }]);
  });

  it('does not take an optional consent for a sign-in to resume', async () => {
    replies.set('list_open_oauth_flows', () => [
      { state: 'flow-2', account_id: 'account', provider: 'gmail', permission_step: true },
    ]);
    await mountWizard((pinia) => useSettingsStore(pinia).resetOnboarding());

    expect(inputs('poll_oauth_flow')).toEqual([]);
  });
});
