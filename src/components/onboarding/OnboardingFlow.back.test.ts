// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const backend = vi.hoisted(() => ({
  backendDeactivateAccount: vi.fn(),
  backendDetectMailProvider: vi.fn(async (): Promise<'gmail' | 'outlook' | null> => null),
  backendListOpenOauthFlows: vi.fn(),
  backendPollOauthFlow: vi.fn(),
}));
vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
  ...backend,
}));
const stored = vi.hoisted(() => [] as unknown[]);
vi.mock('@/stores/accounts', () => ({
  useAccountsStore: () => ({ accounts: stored, activeAccountId: '', load: vi.fn(), setActiveAccount: vi.fn() }),
}));
vi.mock('@/stores/contacts', () => ({ useContactsStore: () => ({ syncAvatars: vi.fn(), lastAvatarSyncError: '' }) }));
vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({ onboardingComplete: false, theme: 'dark', setThemePreference: vi.fn(), completeOnboarding: vi.fn() }),
}));

type Overlay = { isOpen: () => boolean; dismiss: () => void };
const overlays = vi.hoisted(() => [] as Overlay[]);
vi.mock('@/stores/ui', () => ({
  useUiStore: () => ({
    accountSetupOpen: false,
    registerOverlay: (entry: Overlay) => { overlays.push(entry); return () => {}; },
  }),
}));

import OnboardingFlow from './OnboardingFlow.vue';

/** What the system Back does: the newest open surface closes. */
function back(): boolean {
  const top = overlays.filter((entry) => entry.isOpen()).at(-1);
  top?.dismiss();
  return Boolean(top);
}

async function settle() {
  for (let tick = 0; tick < 12; tick += 1) await Promise.resolve();
}

beforeEach(() => {
  overlays.length = 0;
  stored.length = 0;
  vi.useFakeTimers();
  backend.backendListOpenOauthFlows.mockResolvedValue([]);
  backend.backendPollOauthFlow.mockResolvedValue({ status: 'pending' });
});
afterEach(() => { vi.useRealTimers(); });

const button = (wrapper: ReturnType<typeof mount>, label: string) =>
  wrapper.findAll('button').find((entry) => entry.text().startsWith(label))!;
const heading = (wrapper: ReturnType<typeof mount>) =>
  wrapper.findAll('.onboarding-steps [aria-current="step"], [aria-current="step"]').at(0)!.text();

describe('Back through the first-run wizard', () => {
  it('returns from the screens after "Later" instead of doing nothing', async () => {
    const wrapper = mount(OnboardingFlow);
    await settle();
    const first = heading(wrapper);
    await button(wrapper, 'Later').trigger('click');
    const preferences = heading(wrapper);
    expect(preferences).not.toBe(first);

    await button(wrapper, 'Next').trigger('click');
    expect(heading(wrapper)).not.toBe(preferences);
    expect(back()).toBe(true);
    await wrapper.vm.$nextTick();
    expect(heading(wrapper)).toBe(preferences);

    expect(back()).toBe(true);
    await wrapper.vm.$nextTick();
    expect(heading(wrapper)).toBe(first);
    expect(back()).toBe(false);
  });

  it('cancels an open sign-in by hand', async () => {
    backend.backendListOpenOauthFlows.mockResolvedValue([{
      state: 'flow-1', account_id: 'pending-account', provider: 'gmail', created_account: true,
      created_at: new Date().toISOString(), expires_at: new Date(Date.now() + 600_000).toISOString(),
    }]);
    backend.backendDeactivateAccount.mockResolvedValue(undefined);
    const wrapper = mount(OnboardingFlow);
    await settle();
    await vi.advanceTimersByTimeAsync(130_000);
    await settle();
    expect(wrapper.find('.manual-card').exists()).toBe(true);

    expect(back()).toBe(true);
    await settle();
    await wrapper.vm.$nextTick();
    expect(backend.backendDeactivateAccount).toHaveBeenCalledWith('pending-account');
    expect(wrapper.find('.manual-card').exists()).toBe(false);
  });

  it('leaves the optional permissions for a blank first screen, not a form that adds the account again', async () => {
    stored.push({ id: 'pending-account', email: 'person@example.test', provider: 'gmail', oauthScopes: [] });
    backend.backendListOpenOauthFlows.mockResolvedValue([{
      state: 'flow-1', account_id: 'pending-account', provider: 'gmail', created_account: true,
      created_at: new Date().toISOString(), expires_at: new Date(Date.now() + 600_000).toISOString(),
    }]);
    backend.backendPollOauthFlow.mockResolvedValue({ status: 'completed', result: { account_id: 'pending-account' } });
    const wrapper = mount(OnboardingFlow);
    await settle();
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();
    expect(heading(wrapper)).toContain('Also connect');

    expect(back()).toBe(true);
    await wrapper.vm.$nextTick();
    expect(heading(wrapper)).not.toContain('Also connect');
    expect(wrapper.text()).not.toContain('Also connect');
    const email = wrapper.find('input[type="email"]');
    expect((email.element as HTMLInputElement).value).toBe('');
  });
});
