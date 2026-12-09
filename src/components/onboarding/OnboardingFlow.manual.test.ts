// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const backend = vi.hoisted(() => ({
  backendAddAccount: vi.fn(),
  backendCompleteOauthFlow: vi.fn(),
  backendDeactivateAccount: vi.fn(),
  backendDetectMailProvider: vi.fn(async (): Promise<'gmail' | 'outlook' | null> => null),
  backendDiscoverAccount: vi.fn(),
  backendListOpenOauthFlows: vi.fn(),
  backendPollOauthFlow: vi.fn(),
  backendStartOauthFlow: vi.fn(),
  backendSyncGroupware: vi.fn(),
  backendTestImapConnection: vi.fn(),
  backendTestPop3Connection: vi.fn(),
  backendUpsertSignature: vi.fn(),
}));
vi.mock('@/services/backend', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/services/backend')>()),
  backendCommandsAvailable: () => true,
  backendSupportsNativeCommands: () => true,
  ...backend,
}));

const trustLocal = vi.hoisted(() => vi.fn());
const discardSetup = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('@/services/backend/certificatePins', () => ({
  backendTrustLocalCertificate: trustLocal,
  backendDiscardCertificateSetup: discardSetup,
}));

const accounts = vi.hoisted(() => ({
  accounts: [
    { id: 'pending-account', displayName: 'Gmail', email: 'person@example.test', provider: 'gmail' },
  ],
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

import { normalizeInvokeError } from '@/services/backend/core';
import OnboardingFlow from './OnboardingFlow.vue';

/** Let the mounted component's own promise chain settle. */
async function settle() {
  for (let tick = 0; tick < 12; tick += 1) await Promise.resolve();
}

const OPEN_FLOW = {
  state: 'flow-1',
  account_id: 'pending-account',
  provider: 'gmail',
  created_at: new Date().toISOString(),
  expires_at: new Date(Date.now() + 600_000).toISOString(),
  created_account: false,
};

beforeEach(() => {
  vi.clearAllMocks();
  vi.useFakeTimers();
  accounts.load.mockResolvedValue(undefined);
  backend.backendListOpenOauthFlows.mockResolvedValue([]);
  backend.backendPollOauthFlow.mockResolvedValue({ status: 'pending' });
  backend.backendDeactivateAccount.mockResolvedValue(undefined);
  backend.backendUpsertSignature.mockResolvedValue(undefined);
});

afterEach(() => {
  vi.useRealTimers();
});

/** Run a resumed flow into its two-minute timeout. */
async function timeOutAResumedFlow(createdAccount = false) {
  backend.backendListOpenOauthFlows.mockResolvedValue([{ ...OPEN_FLOW, created_account: createdAccount }]);
  const wrapper = mount(OnboardingFlow);
  await settle();
  await vi.advanceTimersByTimeAsync(130_000);
  await settle();
  await wrapper.vm.$nextTick();
  return wrapper;
}

describe('finishing an OAuth sign-in by hand', () => {
  /**
   * The loopback callback is the only automatic way back in. When a firewall
   * or a remote desktop eats it, the wizard used to time out, throw the
   * account away and leave the user with nothing to try.
   */
  it('offers the state and code fields instead of discarding the account', async () => {
    const wrapper = await timeOutAResumedFlow();

    expect(wrapper.text()).toContain('Finish the sign-in by hand');
    expect(backend.backendDeactivateAccount).not.toHaveBeenCalled();
    const state = wrapper.findAll('input').find(
      (input) => (input.element as HTMLInputElement).value === 'flow-1',
    );
    expect(state, 'the state of the open flow is prefilled').toBeDefined();
  });

  it('spends the pasted pair and finishes the account', async () => {
    backend.backendCompleteOauthFlow.mockResolvedValue({});
    const wrapper = await timeOutAResumedFlow();

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('4/0Ax-code');
    const complete = wrapper.findAll('button').find(
      (button) => button.text() === 'Complete sign-in',
    );
    expect(complete).toBeDefined();
    await complete!.trigger('click');
    await settle();

    expect(backend.backendCompleteOauthFlow).toHaveBeenCalledWith({
      state: 'flow-1',
      code: '4/0Ax-code',
    });
    expect(backend.backendDeactivateAccount).not.toHaveBeenCalled();
  });

  it('does not call the backend before both fields are filled', async () => {
    const wrapper = await timeOutAResumedFlow();

    const complete = wrapper.findAll('button').find(
      (button) => button.text() === 'Complete sign-in',
    );
    expect(complete!.attributes('disabled')).toBeDefined();
    expect(backend.backendCompleteOauthFlow).not.toHaveBeenCalled();
  });

  /**
   * The backend consumes the PKCE session on every attempt. A wrong code is
   * therefore terminal — say so and clean up rather than offering a retry
   * that cannot work.
   */
  it('keeps an existing mailbox when its reauthorization is refused', async () => {
    // Started from the reauth banner: this setup did not create the account.
    backend.backendCompleteOauthFlow.mockRejectedValue(new Error('invalid_grant'));
    const wrapper = await timeOutAResumedFlow();

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('wrong');
    await wrapper.findAll('button')
      .find((button) => button.text() === 'Complete sign-in')!
      .trigger('click');
    await settle();

    expect(backend.backendCompleteOauthFlow).toHaveBeenCalled();
    expect(backend.backendDeactivateAccount).not.toHaveBeenCalled();
  });

  it('reports a refused pair and clears the half-connected account', async () => {
    backend.backendCompleteOauthFlow.mockRejectedValue(new Error('invalid_grant'));
    const wrapper = await timeOutAResumedFlow(true);

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('wrong');
    await wrapper.findAll('button')
      .find((button) => button.text() === 'Complete sign-in')!
      .trigger('click');
    await settle();
    await wrapper.vm.$nextTick();

    expect(backend.backendDeactivateAccount).toHaveBeenCalledWith('pending-account');
    expect(wrapper.find('.inline-error').text())
      .toContain('The stored sign-in is no longer accepted');
  });
});

describe('testing a hand-entered mail server', () => {
  async function openTheManualCard(protocol: 'imap' | 'pop3' = 'imap') {
    backend.backendDiscoverAccount.mockRejectedValue(new Error('connection refused'));
    const wrapper = mount(OnboardingFlow);
    await settle();
    await wrapper.find('input[type="email"]').setValue('person@example.test');
    if (protocol === 'pop3') {
      await wrapper.findAll('button').find((button) => button.text() === 'POP3')!.trigger('click');
    }
    await wrapper.find('input[type="password"]').setValue('hunter2');
    await wrapper.find('form').trigger('submit');
    await settle();
    await wrapper.vm.$nextTick();
    return wrapper;
  }

  function testButton(wrapper: ReturnType<typeof mount>) {
    return wrapper.findAll('button').find((button) => button.text() === 'Test connection');
  }

  it('sends the typed host and port and names the outcome', async () => {
    backend.backendTestImapConnection.mockResolvedValue({
      ok: true,
      folders: 7,
      folder_sample: [],
    });
    const wrapper = await openTheManualCard();

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('imap.example.test');
    await inputs[2]!.setValue('993');
    await testButton(wrapper)!.trigger('click');
    await settle();
    await wrapper.vm.$nextTick();

    expect(backend.backendTestImapConnection).toHaveBeenCalledWith({
      setupId: expect.any(String),
      email: 'person@example.test',
      config: {
        host: 'imap.example.test',
        port: 993,
        tls: true,
        username: 'person@example.test',
        password: 'hunter2',
      },
    });
    expect(wrapper.find('.inline-success').text()).toContain('7 folders found');
  });

  it('sends the chosen connection security and omits it when left on automatic', async () => {
    backend.backendTestImapConnection.mockResolvedValue({ ok: true, folders: 1, folder_sample: [] });
    const wrapper = await openTheManualCard();

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('127.0.0.1');
    await inputs[2]!.setValue('1143');
    await wrapper.findAll('.manual-card select')[0]!.setValue('starttls');
    await testButton(wrapper)!.trigger('click');
    await settle();

    expect(backend.backendTestImapConnection).toHaveBeenCalledWith({
      setupId: expect.any(String),
      email: 'person@example.test',
      config: expect.objectContaining({ port: 1143, security: 'starttls' }),
    });

    await wrapper.findAll('.manual-card select')[0]!.setValue('');
    await testButton(wrapper)!.trigger('click');
    await settle();
    const lastConfig = backend.backendTestImapConnection.mock.calls.at(-1)![0].config;
    expect(lastConfig).not.toHaveProperty('security');
  });

  it('probes the typed POP3 server without saving the account or claiming SMTP works', async () => {
    const wrapper = await openTheManualCard('pop3');
    try {
      expect(wrapper.text()).toContain('POP3 server');
      expect(wrapper.text()).not.toContain('IMAP server');
      const inputs = wrapper.findAll<HTMLInputElement>('.manual-card input');
      expect(inputs[1]!.element.value).toBe('pop.example.test');
      expect(inputs[2]!.element.value).toBe('995');
      await inputs[1]!.setValue('incoming.example.test');
      await inputs[2]!.setValue('1995');
      backend.backendTestPop3Connection.mockResolvedValueOnce({ ok: true });
      await testButton(wrapper)!.trigger('click');
      await settle();

      expect(backend.backendTestImapConnection).not.toHaveBeenCalled();
      expect(backend.backendDiscoverAccount).toHaveBeenCalledTimes(1); // initial auto-discovery only
      expect(backend.backendTestPop3Connection).toHaveBeenCalledExactlyOnceWith({
        setupId: expect.any(String),
        email: 'person@example.test',
        config: {
          host: 'incoming.example.test',
          port: 1995,
          username: 'person@example.test',
          password: 'hunter2',
        },
      });
      expect(backend.backendAddAccount).not.toHaveBeenCalled();
      expect(wrapper.get('.inline-success').text()).toContain('Receiving mail via POP3 works');
      expect(wrapper.get('.inline-success').text()).toContain('Sending has not been confirmed');
      await inputs[1]!.setValue('other.example.test');
      expect(wrapper.find('.inline-success').exists()).toBe(false);
    } finally {
      wrapper.unmount();
    }
  });

  it('does not label POP3 reachable without a successful incoming result', async () => {
    const wrapper = await openTheManualCard('pop3');
    try {
      backend.backendTestPop3Connection.mockResolvedValueOnce({ ok: false });
      await testButton(wrapper)!.trigger('click');
      await settle();

      expect(wrapper.find('.inline-success').exists()).toBe(false);
      expect(wrapper.get('[role="alert"]').text()).toContain('incoming POP3 connection could not be verified');
      expect(backend.backendAddAccount).not.toHaveBeenCalled();
    } finally {
      wrapper.unmount();
    }
  });

  it('ignores a successful POP3 probe if the server changes while it runs', async () => {
    const wrapper = await openTheManualCard('pop3');
    try {
      let resolveProbe!: (result: unknown) => void;
      backend.backendTestPop3Connection.mockImplementationOnce(() => new Promise((resolve) => {
        resolveProbe = resolve;
      }));
      await testButton(wrapper)!.trigger('click');
      await wrapper.findAll('.manual-card input')[1]!.setValue('other.example.test');
      resolveProbe({ ok: true });
      await settle();

      expect(wrapper.find('.inline-success').exists()).toBe(false);
      expect(backend.backendAddAccount).not.toHaveBeenCalled();
    } finally {
      wrapper.unmount();
    }
  });

  it('asks before adding a POP3 account without verified sending, and keeps receiving available', async () => {
    const wrapper = await openTheManualCard('pop3');
    const config = { pop3: { host: 'pop.example.test', port: 995 } };
    backend.backendDiscoverAccount.mockResolvedValueOnce({
      ready: true,
      username: 'person@example.test',
      config,
      services: [
        { kind: 'mail', status: 'connected', label: 'onboarding.services.mail', host: 'pop.example.test', port: 995 },
        { kind: 'smtp', status: 'needs_input', label: 'onboarding.services.smtp' },
      ],
    });
    backend.backendAddAccount.mockResolvedValueOnce({ id: 'pop3-account' });

    try {
      await wrapper.findAll('button').find((button) => button.text().includes('Check again'))!.trigger('click');
      await settle();
      expect(wrapper.text()).toContain('enter your SMTP server details and check again');
      expect(backend.backendAddAccount).not.toHaveBeenCalled();

      await wrapper.findAll('button').find((button) => button.text() === 'Continue without verified sending')!.trigger('click');
      await vi.advanceTimersByTimeAsync(800);
      await settle();
      expect(backend.backendAddAccount).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        provider: 'pop3', config,
      }));
      await wrapper.findAll('button').find((button) => button.text().includes('Next'))!.trigger('click');
      await settle();
      expect(wrapper.text()).toContain('Receiving is set up. Sending was not verified.');
    } finally {
      wrapper.unmount();
    }
  });

  it('drops the receive-only offer when an SMTP field changes and fills the selectors from discovery', async () => {
    const wrapper = await openTheManualCard('pop3');
    backend.backendDiscoverAccount.mockResolvedValueOnce({
      ready: true,
      username: 'person@example.test',
      config: { pop3: { host: 'pop.example.test', port: 110 } },
      services: [
        { kind: 'mail', status: 'connected', label: 'onboarding.services.mail', host: 'pop.example.test', port: 110, security: 'starttls' },
        { kind: 'smtp', status: 'needs_input', label: 'onboarding.services.smtp' },
      ],
    });
    try {
      await wrapper.findAll('button').find((button) => button.text().includes('Check again'))!.trigger('click');
      await settle();
      const selects = wrapper.findAll('select');
      expect((selects[0]!.element as HTMLSelectElement).value).toBe('starttls');
      expect(wrapper.text()).toContain('Continue without verified sending');

      await selects[1]!.setValue('implicit');
      await wrapper.vm.$nextTick();
      expect(wrapper.text()).not.toContain('Continue without verified sending');
    } finally {
      wrapper.unmount();
    }
  });

  it('forgets the incoming security choice when the protocol is switched', async () => {
    const wrapper = await openTheManualCard('imap');
    try {
      const incoming = () => wrapper.findAll('select')[0]!;
      await incoming().setValue('starttls');
      expect((incoming().element as HTMLSelectElement).value).toBe('starttls');
      await wrapper.findAll('button').find((button) => button.text() === 'Change credentials')!.trigger('click');
      await wrapper.vm.$nextTick();
      await wrapper.findAll('button').find((button) => button.text() === 'POP3')!.trigger('click');
      await wrapper.find('form').trigger('submit');
      await settle();
      await wrapper.vm.$nextTick();
      expect((incoming().element as HTMLSelectElement).value).toBe('');
    } finally {
      wrapper.unmount();
    }
  });

  it('shows the fingerprint of a local server and tests again only after the yes', async () => {
    // The shape `invoke` rejects with, not a bare string.
    const rejection = normalizeInvokeError({
      key: 'backend.errors.tlsCertificateRejected',
      params: {
        protocol: 'imap', host: '127.0.0.1', port: '1143',
        reason: 'unknownIssuer', fingerprint: 'AA:BB', exceptionAllowed: false, pinAllowed: true, refusalId: 'refusal-1',
      },
    });
    backend.backendTestImapConnection
      .mockRejectedValueOnce(rejection)
      .mockResolvedValue({ ok: true, folders: 3, folder_sample: [] });
    trustLocal.mockResolvedValue({});
    const wrapper = await openTheManualCard();

    await wrapper.findAll('.manual-card input')[1]!.setValue('127.0.0.1');
    await testButton(wrapper)!.trigger('click');
    await settle();
    await vi.dynamicImportSettled();
    await wrapper.vm.$nextTick();
    expect(wrapper.get('[data-testid="local-certificate-offer"]').text()).toContain('AA:BB');
    expect(trustLocal).not.toHaveBeenCalled();

    await wrapper.get('[data-testid="local-certificate-trust"]').trigger('click');
    await settle();
    await wrapper.vm.$nextTick();
    const [{ setupId }] = backend.backendTestImapConnection.mock.calls[0]!;
    expect(trustLocal).toHaveBeenCalledWith({
      setup_id: setupId, protocol: 'imap', host: '127.0.0.1', port: 1143, fingerprint: 'AA:BB', refusal_id: 'refusal-1',
    });
    expect(backend.backendTestImapConnection).toHaveBeenCalledTimes(2);
    expect(wrapper.find('[data-testid="local-certificate-offer"]').exists()).toBe(false);
    expect(wrapper.find('.inline-success').text()).toContain('3 folders found');
    expect(discardSetup).not.toHaveBeenCalled();
    wrapper.unmount();
    expect(discardSetup).toHaveBeenCalledExactlyOnceWith(setupId);
  });

  it('names the class of failure rather than the Rust chain', async () => {
    backend.backendTestImapConnection.mockRejectedValue(
      new Error('imap: connect: tls handshake: invalid peer certificate: UnknownIssuer'),
    );
    const wrapper = await openTheManualCard();

    const inputs = wrapper.findAll('.manual-card input');
    await inputs[1]!.setValue('imap.example.test');
    await testButton(wrapper)!.trigger('click');
    await settle();
    await wrapper.vm.$nextTick();

    expect(wrapper.find('.inline-error').text())
      .toContain('The encrypted connection could not be established');
    expect(wrapper.find('.inline-error').text()).not.toContain('UnknownIssuer');
    expect(wrapper.find('.inline-success').exists()).toBe(false);
  });
});
