// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
  backendListOpenOauthFlows: vi.fn(async () => []),
  backendDetectMailProvider: vi.fn(async () => null),
}));
vi.mock('@/stores/accounts', () => ({
  useAccountsStore: () => ({ accounts: [], activeAccountId: '', load: vi.fn(async () => undefined), setActiveAccount: vi.fn() }),
}));
vi.mock('@/stores/contacts', () => ({
  useContactsStore: () => ({ syncAvatars: vi.fn(), lastAvatarSyncError: '' }),
}));
vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({
    onboardingComplete: false,
    theme: 'dark',
    vimModeEnabled: false,
    setTheme: vi.fn(),
    setVimMode: vi.fn(),
    completeOnboarding: vi.fn(),
  }),
}));
vi.mock('@/stores/ui', () => ({
  useUiStore: () => ({ accountSetupOpen: false, closeAccountSetup: vi.fn(), registerOverlay: () => () => {} }),
}));

import OnboardingFlow from './OnboardingFlow.vue';

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  vi.useRealTimers();
  document.body.innerHTML = '';
});

describe('onboarding step changes', () => {
  it('marks the current step in the step list', async () => {
    const wrapper = mount(OnboardingFlow);
    await vi.advanceTimersByTimeAsync(0);

    const items = wrapper.findAll('.step-list li');
    expect(items.map((item) => item.attributes('aria-current'))).toEqual(['step', undefined, undefined, undefined]);
    wrapper.unmount();
  });

  it('gives every step heading a focus target', async () => {
    const wrapper = mount(OnboardingFlow);
    await vi.advanceTimersByTimeAsync(0);
    expect(wrapper.get('.panel h2').attributes('tabindex')).toBe('-1');
    wrapper.unmount();
  });

  it('moves focus into the new step on the way forward and back', async () => {
    const wrapper = mount(OnboardingFlow, { attachTo: document.body, global: { stubs: { transition: false } } });
    const vm = wrapper.vm as unknown as { step: number };
    await vi.advanceTimersByTimeAsync(300);

    vm.step = 3;
    await vi.advanceTimersByTimeAsync(600);
    expect(document.activeElement?.tagName).toBe('H2');
    expect(document.activeElement?.closest('.panel')).not.toBeNull();

    vm.step = 1;
    await vi.advanceTimersByTimeAsync(600);
    expect(document.activeElement?.tagName).toBe('INPUT');
    expect(document.activeElement?.getAttribute('type')).toBe('email');
    wrapper.unmount();
    await vi.runAllTimersAsync();
  });
});
