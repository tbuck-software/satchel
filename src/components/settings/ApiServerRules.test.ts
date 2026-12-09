// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils';
import { beforeEach, expect, it, vi } from 'vitest';
import ApiServerRules from './ApiServerRules.vue';

const backend = vi.hoisted(() => ({
  backendGetServerRulesOverview: vi.fn(),
  backendEnableApiServerRules: vi.fn(),
  backendDisableApiServerRules: vi.fn(),
  backendSyncApiServerRules: vi.fn(),
  backendResolveApiServerRule: vi.fn(),
  backendOauthStatus: vi.fn(),
  backendAcknowledgeGmailMatching: vi.fn(),
}));
const confirm = vi.hoisted(() => vi.fn());
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ ask: confirm }) }));
const store = vi.hoisted(() => ({ startReauth: vi.fn() }));
vi.mock('@/services/backend', () => backend);
vi.mock('@/services/backend/providerRules', () => backend);
const events = vi.hoisted(() => ({ handlers: new Map<string, () => void>(), unlisten: vi.fn() }));
vi.mock('@/services/appEvents', () => ({
  listenToBackend: async (name: string, handler: () => void) => {
    events.handlers.set(name, handler);
    return events.unlisten;
  },
}));
vi.mock('@/stores/accounts', () => ({ useAccountsStore: () => store }));

const SETTINGS = 'https://www.googleapis.com/auth/gmail.settings.basic';

function api(overrides: Record<string, unknown> = {}) {
  return {
    account_id: 'acc', display_name: 'Work', email: 'me@example.com', provider: 'gmail',
    enabled: false, syncing: false, synced_rule_count: 0, last_sync_at: null, last_error: null,
    cleanup_pending: false, gmail_matching_acknowledged: false, conflicts: [], foreign_rules: [], ...overrides,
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
  events.handlers.clear();
  confirm.mockResolvedValue(true);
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
  expect(confirm).toHaveBeenCalledWith(expect.objectContaining({ title: 'Run this rule at Gmail?' }));
  expect(backend.backendAcknowledgeGmailMatching).toHaveBeenCalledWith('acc');
  expect(backend.backendEnableApiServerRules).toHaveBeenCalledWith('acc');
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Syncing');
});

it('turns a Gmail account on only after the matching was confirmed', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api()));
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  confirm.mockResolvedValue(false);
  await button(wrapper, 'Turn on').trigger('click');
  await flushPromises();
  expect(backend.backendAcknowledgeGmailMatching).not.toHaveBeenCalled();
  expect(backend.backendEnableApiServerRules).not.toHaveBeenCalled();
});

it('does not ask an Outlook account or a confirmed Gmail account', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: ['https://graph.microsoft.com/MailboxSettings.ReadWrite'] });
  backend.backendEnableApiServerRules.mockResolvedValue(overview(api({ provider: 'outlook', enabled: true })));
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({ provider: 'outlook' })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  await button(wrapper, 'Turn on').trigger('click');
  await flushPromises();
  expect(confirm).not.toHaveBeenCalled();
  expect(backend.backendEnableApiServerRules).toHaveBeenCalledWith('acc');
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
  expect(wrapper.text()).not.toContain('me@home.test');
  const foreign = wrapper.get('[data-testid="api-rules-foreign"]');
  expect(foreign.text()).toContain('From: boss@x.test');
  expect(foreign.text()).toContain('Has an attachment');
  expect(foreign.text()).toContain('headerContains: x');
  expect(foreign.findAll('.fact--other')).toHaveLength(3);
  expect(foreign.text()).toContain('cannot be a Satchel rule');
  // Read-only: nothing here deletes or edits them.
  expect(foreign.findAll('button')).toHaveLength(0);
});

it('says a cleanup is pending until the provider confirmed it', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({
    enabled: false, cleanup_pending: true, last_error: 'backend.errors.serverRules.scopeMissing',
  })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).not.toBe('Off');
  expect(wrapper.find('[data-testid="api-rules-cleanup"]').exists()).toBe(true);
});

it('offers restore and release for a copy changed at the provider', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  const drifted = api({
    enabled: true, last_sync_at: '2026-12-01T10:00:00Z',
    conflicts: [{ rule_id: 'r1', rule_name: 'Billing', kind: 'drifted' }],
  });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(drifted));
  backend.backendResolveApiServerRule.mockResolvedValue(overview(api({ enabled: true, last_sync_at: '2026-12-01T10:00:00Z' })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  const conflicts = wrapper.get('[data-testid="api-rules-conflicts"]');
  expect(conflicts.text()).toContain('Billing');
  await button(wrapper, "Restore Satchel's version").trigger('click');
  await flushPromises();
  expect(backend.backendResolveApiServerRule).toHaveBeenCalledWith('acc', 'r1', 'restore');
  expect(wrapper.find('[data-testid="api-rules-conflicts"]').exists()).toBe(false);
});

it('offers release and retry, not restore, for a copy it cannot tell from a stranger\'s', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({
    enabled: true, last_sync_at: '2026-12-01T10:00:00Z',
    conflicts: [{ rule_id: 'r1', rule_name: null, kind: 'unresolved' }],
  })));
  backend.backendResolveApiServerRule.mockResolvedValue(overview(api({ enabled: true, last_sync_at: '2026-12-01T10:00:00Z' })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  const labels = wrapper.get('[data-testid="api-rules-conflicts"]').findAll('button').map((entry) => entry.text());
  expect(labels).toEqual(['Create again', 'Stop managing']);
  await wrapper.get('[data-testid="api-rules-retry"]').trigger('click');
  await flushPromises();
  expect(backend.backendResolveApiServerRule).toHaveBeenCalledWith('acc', 'r1', 'retry');
});

it('reads the outcome when the worker announces it, without polling', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview
    .mockResolvedValueOnce(overview(api({ enabled: true, syncing: true })))
    .mockResolvedValue(overview(api({ enabled: true, last_sync_at: '2026-12-01T10:00:00Z' })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Syncing');
  events.handlers.get('server-rules:changed')!();
  await flushPromises();
  expect(wrapper.get('[data-testid="api-rules-status"]').text()).toBe('Active');
  wrapper.unmount();
  expect(events.unlisten).toHaveBeenCalled();
});

it('offers no way to take over a rule the provider holds', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  const rule = {
    remote_id: 'filter-2', name: '',
    conditions: [{ kind: 'from', value: 'news@shop.test', mappable: true }],
    actions: [{ kind: 'archive', value: '', mappable: true }],
  };
  backend.backendGetServerRulesOverview.mockResolvedValue(
    overview(api({ enabled: true, gmail_matching_acknowledged: true, foreign_rules: [rule] })),
  );
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  expect(wrapper.find('[data-testid="api-rules-import"]').exists()).toBe(false);
  expect(wrapper.text()).toContain('news@shop.test');
  expect(wrapper.text()).toContain('Satchel cannot take over this rule exactly, so it stays as it is.');
});

it('offers no second create while a lost one may be forwarding', async () => {
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [SETTINGS] });
  backend.backendGetServerRulesOverview.mockResolvedValue(overview(api({
    enabled: true, conflicts: [{ rule_id: 'r1', rule_name: 'Books', kind: 'unresolvedForward' }],
  })));
  const wrapper = mount(ApiServerRules, { props: { accountId: 'acc' } });
  await flushPromises();
  const conflicts = wrapper.get('[data-testid="api-rules-conflicts"]');
  expect(conflicts.text()).toContain('So that nothing is forwarded twice');
  expect(conflicts.find('[data-testid="api-rules-retry"]').exists()).toBe(false);
  expect(conflicts.findAll('button').map((button) => button.text())).toEqual(['Stop managing']);
});
