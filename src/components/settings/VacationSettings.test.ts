// @vitest-environment jsdom
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendVacationSettings } from '@/services/backend';
import VacationSettings from './VacationSettings.vue';

const backend = vi.hoisted(() => ({
  backendCommandsAvailable: () => true,
  backendGetVacation: vi.fn(),
  backendSetVacation: vi.fn(),
  backendGetServerRulesOverview: vi.fn(),
  backendOauthStatus: vi.fn(),
  backendOpenExternalUrl: vi.fn(),
}));
const startReauth = vi.hoisted(() => vi.fn());

vi.mock('@/services/backend', () => backend);
vi.mock('@/stores/accounts', () => ({
  useAccountsStore: () => ({
    activeAccountId: 'a',
    load: async () => {},
    startReauth,
    emailAccounts: [
      { id: 'a', provider: 'gmail' },
      { id: 'b', provider: 'outlook' },
      { id: 'c', provider: 'imap' },
    ].map((account) => ({ ...account, email: account.id + '@example.test', displayName: account.id })),
  }),
}));

const state = {
  account_id: 'a', enabled: 1, body: 'Message from A', only_contacts: 0,
  subject: 'Away', starts_at: '2026-07-10T07:00:00.000Z', ends_at: null,
  updated_at: '2026-01-01T10:00:00.000Z', remote_confirmed: true,
} satisfies BackendVacationSettings;
const outlookState = { ...state, account_id: 'b', body: 'Message from B', starts_at: null };
const gmailScopes = ['https://www.googleapis.com/auth/gmail.settings.basic'];
const outlookScopes = ['MailboxSettings.ReadWrite'];

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: Error) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

enableAutoUnmount(afterEach);
beforeEach(() => {
  vi.resetAllMocks();
  backend.backendGetVacation.mockImplementation(async (id: string) => id === 'b' ? outlookState : state);
  backend.backendOauthStatus.mockImplementation(async (id: string) => ({
    granted_scopes: id === 'a' ? gmailScopes : outlookScopes,
  }));
  backend.backendSetVacation.mockImplementation(async (input: Parameters<
    typeof import('@/services/backend').backendSetVacation
  >[0]) => ({
    ...state,
    account_id: input.accountId,
    enabled: Number(input.enabled),
    subject: input.subject,
    body: input.body,
    starts_at: input.startsAt,
    ends_at: input.endsAt,
    only_contacts: Number(input.onlyContacts),
  }));
  backend.backendGetServerRulesOverview.mockResolvedValue({ accounts: [] });
});

it('keeps the reply for B when a late read for A arrives', async () => {
  const first = deferred<BackendVacationSettings>();
  backend.backendGetVacation.mockReturnValueOnce(first.promise);
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('b');
  await flushPromises();
  first.resolve(state);
  await flushPromises();
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).toHaveBeenLastCalledWith(
    expect.objectContaining({ accountId: 'b', body: 'Message from B' }),
  );
});

it('clears A as soon as B is selected and blocks saving through a failed B read', async () => {
  const badRead = deferred<BackendVacationSettings>();
  backend.backendGetVacation.mockResolvedValueOnce(state)
    .mockReturnValueOnce(badRead.promise).mockResolvedValueOnce(outlookState);
  const wrapper = mount(VacationSettings);
  await flushPromises();
  expect(wrapper.get('textarea').element.value).toBe(state.body);
  await wrapper.get('select').setValue('b');
  expect(wrapper.find('textarea').exists()).toBe(false);
  expect(wrapper.get('.actions button').attributes('disabled')).toBeDefined();
  badRead.reject(new Error('Account B is offline'));
  await flushPromises();
  expect(wrapper.get('[role="alert"]').text()).toContain('Account B is offline');
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).not.toHaveBeenCalled();
  await wrapper.get('[role="alert"] button').trigger('click');
  await flushPromises();
  expect(wrapper.get('textarea').element.value).toBe(outlookState.body);
});

it('ignores a late read from the first A visit after A → B → A', async () => {
  const first = deferred<BackendVacationSettings>();
  backend.backendGetVacation.mockReturnValueOnce(first.promise).mockResolvedValueOnce(outlookState)
    .mockResolvedValueOnce({ ...state, body: 'Current message from A' });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('b');
  await flushPromises();
  await wrapper.get('select').setValue('a');
  await flushPromises();
  first.resolve(state);
  await flushPromises();
  expect(wrapper.get('textarea').element.value).toBe('Current message from A');
});

it('waits for an in-flight A save before reading A again and ignores its old status', async () => {
  const pending = deferred<BackendVacationSettings>();
  backend.backendSetVacation.mockReturnValueOnce(pending.promise);
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('textarea').setValue('Edited A');
  await wrapper.get('.actions button').trigger('click');
  expect(wrapper.get('.actions button').attributes('disabled')).toBeDefined();
  expect(wrapper.get('textarea').attributes('disabled')).toBeDefined();
  await wrapper.get('select').setValue('b');
  await flushPromises();
  expect(wrapper.get('textarea').element.value).toBe(outlookState.body);
  expect(wrapper.get('.actions button').attributes('disabled')).toBeUndefined();
  await wrapper.get('select').setValue('a');
  expect(wrapper.get('.actions button').attributes('disabled')).toBeDefined();
  expect(backend.backendGetVacation.mock.calls).toEqual([['a'], ['b']]);
  const edited = { ...state, body: 'Edited A' };
  backend.backendGetVacation.mockResolvedValueOnce(edited);
  pending.resolve(edited);
  await flushPromises();
  expect(wrapper.get('textarea').element.value).toBe(edited.body);
  expect(wrapper.text()).not.toContain('Saved.');
});

it.each([
  state.starts_at,
  '2026-01-10T07:00:00.000Z',
  '2026-10-25T01:30:59.125Z',
])('preserves the instant of an unchanged vacation start %s', async (startsAt) => {
  backend.backendGetVacation.mockResolvedValue({ ...state, starts_at: startsAt });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  const localTime = new Intl.DateTimeFormat('sv-SE', {
    dateStyle: 'short',
    timeStyle: 'short',
  }).format(new Date(startsAt)).replace(' ', 'T');
  expect(wrapper.get<HTMLInputElement>('input[type="datetime-local"]').element.value).toBe(localTime);
  await wrapper.get('.actions button').trigger('click');
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).toHaveBeenCalledTimes(2);
  expect(backend.backendSetVacation).toHaveBeenLastCalledWith(expect.objectContaining({ startsAt }));
});

it.each([
  ['a', false, gmailScopes],
  ['b', true, outlookScopes],
] as const)('requires the existing rules consent to change replies for %s', async (id, enabled, scopes) => {
  backend.backendGetVacation.mockResolvedValue({ ...state, enabled: Number(enabled), starts_at: null });
  backend.backendOauthStatus.mockResolvedValue({ granted_scopes: [] });
  startReauth.mockImplementation(async () => {
    backend.backendOauthStatus.mockResolvedValue({ granted_scopes: scopes });
  });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue(id);
  await flushPromises();
  expect(wrapper.get('.actions button').attributes('disabled')).toBeDefined();
  expect(wrapper.get<HTMLInputElement>('[role="switch"]').element.checked).toBe(enabled);
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).not.toHaveBeenCalled();
  await wrapper.get('.banner button').trigger('click');
  await flushPromises();
  expect(startReauth).toHaveBeenCalledWith(id, 'rules');
  await wrapper.get('[role="switch"]').setValue(!enabled);
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).toHaveBeenCalledWith(expect.objectContaining({ accountId: id, enabled: !enabled }));
});

it.each([false, true])('keeps a failed change to enabled=%s visibly unconfirmed on reopening', async (enabled) => {
  const previous = { ...state, enabled: Number(!enabled) };
  backend.backendGetVacation.mockResolvedValue(previous);
  backend.backendSetVacation.mockRejectedValueOnce({ key: 'backend.errors.vacationRemoteUpdateFailed' });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('[role="switch"]').setValue(enabled);
  await wrapper.get('.actions button').trigger('click');
  await flushPromises();
  expect(wrapper.get('[role="alert"]').text()).toContain('could not be updated');
  expect(wrapper.text()).not.toContain('Saved.');

  backend.backendGetVacation.mockResolvedValue({ ...previous, remote_confirmed: false });
  await wrapper.get('select').setValue('b');
  await wrapper.get('select').setValue('a');
  await flushPromises();
  expect(wrapper.get<HTMLInputElement>('[role="switch"]').element.checked).toBe(!enabled);
  expect(wrapper.get('.banner--warning').text()).toContain('may differ from the server');
});

it('rejects partial and reversed Outlook schedules but still lets the user disable the reply', async () => {
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('b');
  await flushPromises();
  const start = wrapper.get('.pair .field:first-child input');
  const end = wrapper.get('.pair .field:last-child input');
  await start.setValue('2026-07-10T09:00');
  await wrapper.get('.actions button').trigger('click');
  expect(wrapper.get('[role="alert"]').text()).toContain('requires both a start and an end');
  await end.setValue('2026-07-09T09:00');
  await wrapper.get('.actions button').trigger('click');
  expect(wrapper.get('[role="alert"]').text()).toContain('must be after the start');
  expect(backend.backendSetVacation).not.toHaveBeenCalled();
  await wrapper.get('[role="switch"]').setValue(false);
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).toHaveBeenCalledWith(
    expect.objectContaining({ accountId: 'b', enabled: false, startsAt: null, endsAt: null }),
  );
});

it('keeps IMAP vacation available through Sieve without an OAuth grant', async () => {
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [{ account_id: 'c', enabled: true, server_active: true, pushed_vacation: true, vacation_available: true, vacation_window_available: false }],
  });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('c');
  await flushPromises();
  expect(backend.backendOauthStatus).not.toHaveBeenCalledWith('c');
  expect(wrapper.find('input[type="datetime-local"]').exists()).toBe(false);
  await wrapper.get('.actions button').trigger('click');
  expect(backend.backendSetVacation).toHaveBeenLastCalledWith(
    expect.objectContaining({ accountId: 'c', enabled: true, startsAt: null, endsAt: null }),
  );
});

it('keeps the warning if another window turned off Sieve before saving', async () => {
  backend.backendGetVacation.mockResolvedValue({ ...state, account_id: 'c' });
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [{ account_id: 'c', enabled: false, server_active: false, pushed_vacation: false }],
  });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('c');
  await flushPromises();
  expect(wrapper.get('.banner--warning').text()).toContain('may differ from the server');
  expect(wrapper.find('.actions button').exists()).toBe(false);
});

it('shows uncertainty when the active Sieve script still has a reply after a failed disable', async () => {
  backend.backendGetVacation.mockResolvedValue({ ...state, account_id: 'c', enabled: 0 });
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [{
      account_id: 'c', enabled: true, server_active: true,
      vacation_available: true, pushed_vacation: true,
    }],
  });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('c');
  await flushPromises();
  expect(wrapper.get('.banner--warning').text()).toContain('may differ from the server');
});

it('keeps an unconfirmed Sieve text change visible until the new script was pushed', async () => {
  const reply = { ...state, account_id: 'c', body: 'New text', remote_confirmed: false };
  backend.backendGetVacation.mockResolvedValue(reply);
  backend.backendGetServerRulesOverview.mockResolvedValue({
    accounts: [{ account_id: 'c', enabled: true, server_active: true, vacation_available: true, pushed_vacation: true }],
  });
  const wrapper = mount(VacationSettings);
  await flushPromises();
  await wrapper.get('select').setValue('c');
  await flushPromises();
  expect(wrapper.get('.banner--warning').text()).toContain('may differ from the server');
  await wrapper.get('select').setValue('a');
  await flushPromises();
  backend.backendGetVacation.mockResolvedValue({ ...reply, remote_confirmed: true });
  await wrapper.get('select').setValue('c');
  await flushPromises();
  expect(wrapper.find('.banner--warning').exists()).toBe(false);
});
