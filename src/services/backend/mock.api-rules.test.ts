// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';

type Account = { account_id: string; enabled: boolean };
type Overview = { api_accounts: Account[] };

beforeEach(() => {
  vi.resetModules();
  window.history.replaceState({}, '', '/?mockOutlookCalendar');
});

it('turns provider rules on and off per account', async () => {
  const { sendCommand } = await import('./mock');
  const id = 'acc-outlook';
  const find = (o: Overview) => o.api_accounts.find((a) => a.account_id === id);
  expect(find(await sendCommand<Overview>('get_server_rules_overview'))?.enabled).toBe(false);
  expect(find(await sendCommand<Overview>('enable_api_server_rules', { accountId: id }))?.enabled).toBe(true);
  expect(find(await sendCommand<Overview>('disable_api_server_rules', { accountId: id }))?.enabled).toBe(false);
});
