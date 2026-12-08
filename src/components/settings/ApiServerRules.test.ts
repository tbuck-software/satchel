// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, expect, it, vi } from 'vitest';
import ApiServerRules from './ApiServerRules.vue';

const backend = vi.hoisted(() => ({
  backendGetServerRulesOverview: vi.fn(),
  backendEnableApiServerRules: vi.fn(),
  backendDisableApiServerRules: vi.fn(),
  backendSyncApiServerRules: vi.fn(),
  backendOauthStatus: vi.fn(),
}));
const store = vi.hoisted(() => ({ startReauth: vi.fn() }));
vi.mock('@/services/backend', () => backend);
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => store }));

const SETTINGS = 'https://www.googleapis.com/auth/gmail.settings.basic';

function api(overrides: Record<string, unknown> = {}) {
  return {
    account_id: 'acc', display_name: 'Work', email: 'me@example.com', provider: 'gmail',
    enabled: false, syncing: false, synced_rule_count: 0, last_sync_at: null, last_error: null,
    forward_addresses: [], foreign_rules: [], ...overrides,
  };
}

const overview = (account: Record<string, unknown>) => ({ accounts: [], api_accounts: [account], rules: [] });

function button(wrapper: ReturnType<typeof mount>, text: string) {
  const found = wrapper.findAll('button').find((candidate) => candidate.text() === text);
  if (!found) throw new Error(`no button ${text}: ${wrapper.findAll('button').map((b) => b.text()).join(', ')}`);
  return found;
}

beforeEach(() => {
  vi.resetAllMocks();
});

it('asks for the extra permission before the first server rule, then turns them on', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api()));
  backend.backendOauthStatus
    .mockResolvedValueOnce({ granted_scopes: ['https://www.googleapis.com/auth/gmail.modify'] })
    .mockResolvedValue({ granted_scopes: [SETTINGS] });
  store.startReauth.mockResolvedValue(undefined);
  backend.backendEnableApiServerRules.mockResolvedValue(overview(api({ enabled: true, syncing: true })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Off');

  await button(wrapper, 'Turn on').trigger('click');
  await flushPromises();
  expect(store.startReauth).toHaveBeenCalledWith('acc', 'rules');
  expect(backend.backendEnableApiServerRules).toHaveBeenCalledWith('acc');
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Syncing');
});

it('does not turn rules on when the permission was not granted', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api()));
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: ['https://www.googleapis.com/auth/gmail.modify'] });
  store.startReauth.mockResolvedValue(undefined);
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  await button(wrapper, 'Turn on').trigger('click');
  await flushPromises();
  expect(backend.backendEnableApiServerRules).not.toHaveBeenCalled();
});

it('shows a missing permission as a banner that asks again, and other errors as text', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({
    enabled: true, last_sync_at: '2026-12-01T10:00:00Z',
    last_error: 'backend.errors.serverRules.scopeMissing',
  })));
  store.startReauth.mockResolvedValue(undefined);
  backend.backendSyncApiServerRules.mockResolvedValue(overview(api({ enabled: true, last_sync_at: '2026-12-01T10:05:00Z' })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Needs permission');
  await button(wrapper, 'Grant permission').trigger('click');
  await flushPromises();
  expect(store.startReauth).toHaveBeenCalledWith('acc', 'rules');
  expect(backend.backendSyncApiServerRules).toHaveBeenCalledWith('acc');
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Active');
});

it('lists the rules the provider holds read-only and marks what Satchel cannot say', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({
    enabled: true, last_sync_at: '2026-12-01T10:00:00Z', synced_rule_count: 2,
    forward_addresses: ['me@home.test'],
    foreign_rules: [{
      remote_id: 'f1', name: null, enabled: true,
      conditions: [
        { kind: 'from', value: 'boss@x.test', mappable: true },
        { kind: 'hasAttachment', value: null, mappable: false },
        { kind: 'headerContains', value: 'x', mappable: false },
      ],
      actions: [{ kind: 'archive', value: null, mappable: false }],
    }],
  })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.text()).toContain('2 rules run at the provider');
  expect(wrapper.text()).toContain('me@home.test');
  const foreign = wrapper.get('[data-testid="api-rules-foreign"]');
  expect(foreign.text()).toContain('From: boss@x.test');
  expect(foreign.text()).toContain('Has an attachment');
  expect(foreign.text()).toContain('headerContains: x');
  expect(foreign.findAll('.fact--other')).toHaveLength(3);
  expect(foreign.text()).toContain('cannot be a Satchel rule');
  // Read-only: nothing here deletes or edits them.
  expect(foreign.findAll('button')).toHaveLength(0);
});
