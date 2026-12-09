// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, expect, it, vi } from 'vitest';
import ServerRulesSettings from './ServerRulesSettings.vue';

const backend = vi.hoisted(() => ({
  backendGetServerRulesOverview: vi.fn(),
  backendDetectServerRules: vi.fn(),
  backendEnableServerRules: vi.fn(),
  backendDisableServerRules: vi.fn(),
  backendSetServerRulesEndpoint: vi.fn(),
}));
const confirm = vi.hoisted(() => ({ ask: vi.fn() }));
vi.mock('@/services/backend', () => backend);
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => confirm }));

function account(overrides: Record<string, unknown> = {}) {
  return {
    account_id: 'acc',
    display_name: 'Work',
    email: 'me@example.com',
    availability: 'available',
    host: 'imap.example.com',
    port: 4190,
    tls: 'starttls',
    source: 'imap_host',
    host_override: null,
    port_override: null,
    tls_override: null,
    suggested_host: null,
    suggested_port: null,
    suggested_tls: null,
    implementation: 'Dovecot',
    extensions: ['include', 'imap4flags', 'vacation'],
    checked_at: null,
    enabled: false,
    server_active: false,
    activation_mode: null,
    previous_active_script: null,
    consent_script: null,
    scripts: [],
    include_available: true,
    vacation_available: true,
    vacation_window_available: false,
    pushed_vacation: false,
    pushed_rule_count: 0,
    last_push_at: null,
    last_error: null,
    ...overrides,
  };
}

function button(wrapper: ReturnType<typeof mount>, text: string) {
  const found = wrapper.findAll('button').find((candidate) => candidate.text() === text);
  if (!found) throw new Error(`no button ${text}: ${wrapper.findAll('button').map((b) => b.text()).join(', ')}`);
  return found;
}

beforeEach(() => {
  vi.resetAllMocks();
});

it('turns server rules on without taking over another script', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({ accounts: [account()], api_accounts: [], rules: [] });
  backend.backendEnableServerRules.mockResolvedValue({
    accounts: [account({ enabled: true, consent_script: 'roundcube' })],
    rules: [],
  });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.text()).toContain('Available');
  expect(wrapper.text()).toContain('imap.example.com:4190 · STARTTLS');

  await button(wrapper, 'Turn on').trigger('click');
  await flushPromises();
  expect(backend.backendEnableServerRules).toHaveBeenCalledWith('acc', 'ask', null);
  expect(wrapper.text()).toContain('Your script “roundcube” is active');
  expect(wrapper.text()).toContain('Needs your choice');
});

it('runs both scripts only after an explicit confirmation', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, consent_script: 'roundcube' })],
    rules: [],
  });
  backend.backendEnableServerRules.mockResolvedValue({
    accounts: [account({ enabled: true, server_active: true, activation_mode: 'wrapper', previous_active_script: 'roundcube', pushed_rule_count: 2 })],
    rules: [],
  });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();

  confirm.ask.mockResolvedValueOnce(false);
  await button(wrapper, 'Run both').trigger('click');
  await flushPromises();
  expect(backend.backendEnableServerRules).not.toHaveBeenCalled();

  confirm.ask.mockResolvedValueOnce(true);
  await button(wrapper, 'Run both').trigger('click');
  await flushPromises();
  expect(backend.backendEnableServerRules).toHaveBeenCalledWith('acc', 'wrapper', 'roundcube');
  expect(wrapper.text()).toContain('Active on server');
  expect(wrapper.text()).toContain('2 rules on the server');
  expect(wrapper.text()).toContain('after Satchel\'s: “roundcube”');
  expect(wrapper.findAll('button').some((b) => b.text() === 'Enter server manually')).toBe(false);
});

it('offers no wrapper when the server lacks include, and keeps rules local on request', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, consent_script: 'main', include_available: false })],
    rules: [],
  });
  backend.backendDisableServerRules.mockResolvedValue({ accounts: [account()], api_accounts: [], rules: [] });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.findAll('button').some((b) => b.text() === 'Run both')).toBe(false);
  await button(wrapper, 'Keep rules in Satchel').trigger('click');
  await flushPromises();
  expect(backend.backendDisableServerRules).toHaveBeenCalledWith('acc');
});

it('saves a manual server address', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({ accounts: [account({ availability: 'unavailable' })], rules: [] });
  backend.backendSetServerRulesEndpoint.mockResolvedValue({
    accounts: [account({ availability: 'unknown', host: 'sieve.example.com', host_override: 'sieve.example.com', port: 2000, tls: 'tls' })],
    rules: [],
  });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.text()).toContain('Not available');
  await button(wrapper, 'Enter server manually').trigger('click');
  const inputs = wrapper.findAll('form input');
  await inputs[0]!.setValue(' sieve.example.com ');
  await inputs[1]!.setValue('2000');
  await button(wrapper, 'TLS').trigger('click');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  expect(backend.backendSetServerRulesEndpoint).toHaveBeenCalledWith({
    accountId: 'acc', host: 'sieve.example.com', port: 2000, tls: 'tls',
  });
  expect(wrapper.text()).toContain('sieve.example.com:2000 · TLS');
});

it('shows a stored push error as text', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, last_error: 'backend.errors.serverRules.authFailed' })],
    rules: [],
  });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.text()).toContain("The filter server refused the account's password.");
});

it('signs in to a server on another domain only after the person accepts it', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ availability: 'unavailable', suggested_host: 'sieve.hoster.net', suggested_port: 4190, suggested_tls: 'starttls' })],
    rules: [],
  });
  backend.backendSetServerRulesEndpoint.mockResolvedValue({ accounts: [account()], api_accounts: [], rules: [] });
  backend.backendDetectServerRules.mockResolvedValue({ accounts: [account({ host: 'sieve.hoster.net', source: 'override' })], rules: [] });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.text()).toContain('Sign in to sieve.hoster.net:4190?');
  expect(backend.backendDetectServerRules).not.toHaveBeenCalled();
  await button(wrapper, 'Use this server').trigger('click');
  await flushPromises();
  expect(backend.backendSetServerRulesEndpoint).toHaveBeenCalledWith({
    accountId: 'acc', host: 'sieve.hoster.net', port: 4190, tls: 'starttls',
  });
  expect(backend.backendDetectServerRules).toHaveBeenCalledWith('acc');
});

it('replaces only the script that was shown', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, consent_script: 'main' })],
    rules: [],
  });
  backend.backendEnableServerRules.mockResolvedValue({ accounts: [account({ enabled: true, server_active: true })], rules: [] });
  confirm.ask.mockResolvedValueOnce(true);
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  await button(wrapper, 'Use Satchel\'s instead').trigger('click');
  await flushPromises();
  expect(backend.backendEnableServerRules).toHaveBeenCalledWith('acc', 'replace', 'main');
});

it('offers a turn-off without the server only after a failed one, and asks first', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, server_active: true, last_error: 'backend.errors.serverRules.unreachable' })],
    rules: [],
  });
  backend.backendDisableServerRules
    .mockRejectedValueOnce(new Error('unreachable'))
    .mockResolvedValueOnce({ accounts: [account()], api_accounts: [], rules: [] });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  const force = 'Turn off without contacting the server';
  expect(wrapper.findAll('button').some((b) => b.text() === force)).toBe(false);

  await button(wrapper, 'Turn off').trigger('click');
  await flushPromises();
  expect(backend.backendDisableServerRules).toHaveBeenLastCalledWith('acc');

  confirm.ask.mockResolvedValueOnce(false);
  await button(wrapper, force).trigger('click');
  await flushPromises();
  expect(backend.backendDisableServerRules).toHaveBeenCalledTimes(1);
  expect(confirm.ask).toHaveBeenLastCalledWith(expect.objectContaining({ tone: 'danger' }));

  confirm.ask.mockResolvedValueOnce(true);
  await button(wrapper, force).trigger('click');
  await flushPromises();
  expect(backend.backendDisableServerRules).toHaveBeenLastCalledWith('acc', true);
  expect(wrapper.findAll('button').some((b) => b.text() === force)).toBe(false);
});

it('offers the forced turn-off when keeping rules local fails too', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({ enabled: true, consent_script: 'main' })],
    rules: [],
  });
  backend.backendDisableServerRules.mockRejectedValueOnce(new Error('unreachable'));
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  await button(wrapper, 'Keep rules in Satchel').trigger('click');
  await flushPromises();
  expect(wrapper.findAll('button').some((b) => b.text() === 'Turn off without contacting the server')).toBe(true);
});

it('shows the other scripts on the server read-only', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({
      enabled: true,
      server_active: true,
      activation_mode: 'wrapper',
      previous_active_script: 'roundcube',
      scripts: [
        { name: 'roundcube', active: false, content: 'if true {\n    discard;\n}', truncated: false, after_satchel: true },
        { name: 'old', active: false, content: null, truncated: false, after_satchel: false },
        { name: 'huge', active: false, content: 'keep;', truncated: true, after_satchel: false },
      ],
    })],
    rules: [],
  });
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  const items = wrapper.get('[data-testid="server-scripts"]').findAll('li');
  expect(items).toHaveLength(3);
  expect(items[0]!.text()).toContain('Runs after Satchel’s');
  expect(items[0]!.get('pre').text()).toContain('discard;');
  expect(items[1]!.text()).toContain('Not active');
  expect(items[1]!.text()).toContain('Its content was not read.');
  expect(items[2]!.text()).toContain('Only the beginning is shown.');
  expect(wrapper.get('[data-testid="server-scripts"]').find('button, input, textarea').exists()).toBe(false);
});

it('asks about an unconfirmed server while server rules are on', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [account({
      enabled: true,
      host: 'sieve.example.com',
      suggested_host: 'sieve.example.com',
      suggested_port: 4190,
      suggested_tls: 'starttls',
      last_error: 'backend.errors.serverRules.hostUnconfirmed',
    })],
    rules: [],
  });
  const confirmed = { accounts: [account({ enabled: true, host: 'sieve.example.com', source: 'override' })], rules: [] };
  backend.backendSetServerRulesEndpoint.mockResolvedValue(confirmed);
  backend.backendDetectServerRules.mockResolvedValue(confirmed);
  const wrapper = mount(ServerRulesSettings);
  await flushPromises();
  expect(wrapper.text()).toContain('Sign in to sieve.example.com:4190?');
  await button(wrapper, 'Use this server').trigger('click');
  await flushPromises();
  expect(backend.backendSetServerRulesEndpoint).toHaveBeenCalledWith({
    accountId: 'acc', host: 'sieve.example.com', port: 4190, tls: 'starttls',
  });
  expect(backend.backendDetectServerRules).toHaveBeenCalledWith('acc');
  expect(wrapper.text()).not.toContain('Sign in to sieve.example.com:4190?');
});
