// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

// The wizard against the mock transport: no forced native mode, no stubbed backend.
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

import { useSettingsStore } from '@/stores/settings';
import OnboardingFlow from './OnboardingFlow.vue';

const inputs = (command: string) => sent.filter((entry) => entry.command === command).map((entry) => entry.input);

async function settle() {
  await flushPromises();
  await vi.dynamicImportSettled();
  await flushPromises();
}

function button(wrapper: ReturnType<typeof mount>, label: string) {
  return wrapper.findAll('button').find((candidate) => candidate.text().includes(label))!;
}

beforeEach(() => {
  sent.length = 0;
});

describe('password setup against the mock transport', () => {
  it('goes through discovery and the certificate confirmations like the native one', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    useSettingsStore(pinia).resetOnboarding();
    const wrapper = mount(OnboardingFlow, { global: { plugins: [pinia] } });
    await settle();

    await wrapper.find('input[type="email"]').setValue('me@bridge.test');
    await wrapper.find('input[type="password"]').setValue('bridge-secret');
    // Servers first: nothing reaches a server before the person has named it.
    await wrapper.get('[data-testid="onboarding-enter-servers"]').trigger('click');
    await settle();
    expect(inputs('discover_account')).toEqual([]);
    const fields = wrapper.findAll('.manual-card input');
    await fields[1]!.setValue('127.0.0.1');
    await fields[2]!.setValue('1143');
    await fields[3]!.setValue('127.0.0.1');
    await fields[4]!.setValue('1025');

    await button(wrapper, 'Check again').trigger('click');
    await settle();
    const imapOffer = wrapper.get('[data-testid="local-certificate-offer"]');
    expect(imapOffer.text()).toContain('1143');
    await wrapper.get('[data-testid="local-certificate-trust"]').trigger('click');
    await settle();

    // The outgoing server answers with its own certificate to confirm.
    expect(wrapper.get('[data-testid="local-certificate-offer"]').text()).toContain('1025');
    await wrapper.get('[data-testid="local-certificate-trust"]').trigger('click');
    await settle();

    const discoveries = inputs('discover_account');
    expect(discoveries).toHaveLength(3);
    const setup = discoveries[0]!.setup_id;
    expect(setup).toEqual(expect.any(String));
    expect(discoveries.every((input) => input.setup_id === setup)).toBe(true);
    const trusted = inputs('trust_local_certificate');
    expect(trusted.map((input) => [input.protocol, input.port])).toEqual([['imap', 1143], ['smtp', 1025]]);
    expect(trusted.every((input) => input.setup_id === setup && String(input.refusal_id).length > 0)).toBe(true);

    const added = inputs('add_account');
    expect(added).toHaveLength(1);
    expect(added[0]).toMatchObject({ setup_id: setup, config: { imap: { host: '127.0.0.1', port: 1143 }, smtp: { port: 1025 } } });
    wrapper.unmount();
  });
});
