// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const backend = vi.hoisted(() => ({
  backendPendingPermissionStep: vi.fn(),
  backendFinishPermissionStep: vi.fn(async () => {}),
  backendListOpenOauthFlows: vi.fn(),
  backendPollOauthFlow: vi.fn(),
}));
vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
  ...backend,
}));
vi.mock('./AlsoConnectStep.vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    // Lets `defineAsyncComponent` unwrap `default`.
    __esModule: true,
    default: defineComponent({
      props: { accountId: { type: String, required: true }, recovered: { type: Object, default: null } },
      emits: ['done'],
      setup: (props, { emit }) => () =>
        h('button', { 'data-testid': 'recovered', onClick: () => emit('done') }, String(props.recovered?.state)),
    }),
  };
});

const accounts = vi.hoisted(() => ({
  accounts: [{ id: 'account', displayName: 'Gmail', email: 'person@example.test', provider: 'gmail' }],
  activeAccountId: '',
  load: vi.fn(),
  setActiveAccount: vi.fn(),
}));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => accounts }));
vi.mock('@/stores/contacts', () => ({
  useContactsStore: () => ({ syncAvatars: vi.fn(), lastAvatarSyncError: '' }),
}));
vi.mock('@/stores/settings', () => ({
  useSettingsStore: () => ({
    onboardingComplete: false, theme: 'dark', vimModeEnabled: false,
    setTheme: vi.fn(), setVimMode: vi.fn(), completeOnboarding: vi.fn(),
  }),
}));
vi.mock('@/stores/ui', () => ({
  useUiStore: () => ({ accountSetupOpen: false, closeAccountSetup: vi.fn(), registerOverlay: () => () => {} }),
}));

import OnboardingFlow from './OnboardingFlow.vue';

async function mountWizard() {
  const wrapper = mount(OnboardingFlow);
  await flushPromises();
  await vi.dynamicImportSettled();
  await flushPromises();
  return wrapper;
}

beforeEach(() => {
  vi.clearAllMocks();
  backend.backendPendingPermissionStep.mockResolvedValue(null);
  backend.backendListOpenOauthFlows.mockResolvedValue([]);
});

describe('the wizard after a restart during the optional consent', () => {
  it('returns to that step once and consumes it on the way out', async () => {
    backend.backendPendingPermissionStep.mockResolvedValue(
      { state: 'flow-1', account_id: 'account', selected: ['calendar'], offered: ['calendar', 'rules'] },
    );
    const wrapper = await mountWizard();

    expect(wrapper.get('[data-testid="recovered"]').text()).toBe('flow-1');
    expect(backend.backendListOpenOauthFlows).not.toHaveBeenCalled();
    expect(backend.backendFinishPermissionStep).not.toHaveBeenCalled();

    await wrapper.get('[data-testid="recovered"]').trigger('click');
    await flushPromises();
    expect(backend.backendFinishPermissionStep).toHaveBeenCalledExactlyOnceWith('account');
  });

  it('does not take an optional consent for a sign-in to resume', async () => {
    backend.backendListOpenOauthFlows.mockResolvedValue(
      [{ state: 'flow-2', account_id: 'account', provider: 'gmail', permission_step: true }],
    );
    await mountWizard();

    expect(accounts.load).not.toHaveBeenCalled();
    expect(backend.backendPollOauthFlow).not.toHaveBeenCalled();
  });
});
