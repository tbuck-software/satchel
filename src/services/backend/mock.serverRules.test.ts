// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';

interface Account { account_id: string; email: string; enabled: boolean; host: string | null; source: string | null }
interface Overview { accounts: Account[] }
type Send = <T>(command: string, payload?: Record<string, unknown>) => Promise<T>;

let send: Send;

beforeEach(async () => {
  vi.resetModules();
  send = (await import('./mock')).sendCommand as Send;
});

it('while on, only the recorded server can be confirmed', async () => {
  const first = (await send<Overview>('get_server_rules_overview')).accounts[0]!;
  const accountId = first.account_id;
  await send('detect_server_rules', { accountId });
  await send('enable_server_rules', { input: { account_id: accountId, choice: 'ask' } });
  const host = `imap.${first.email.split('@')[1]}`;
  const set = (input: Record<string, unknown>) => Promise.resolve()
    .then(() => send<Overview>('set_server_rules_endpoint', { input: { account_id: accountId, ...input } }));

  for (const other of [
    { host: 'sieve.elsewhere.test' },
    { host, port: 2000 },
    { host, tls: 'tls' },
    { host: null },
  ]) {
    await expect(set(other)).rejects.toThrow('turnOffFirst');
  }
  const confirmed = (await set({ host: `${host.toUpperCase()}.`, port: 4190, tls: 'starttls' })).accounts[0]!;
  expect(confirmed).toMatchObject({ enabled: true, host, source: 'override' });
  await expect(set({ host })).rejects.toThrow('turnOffFirst');
});
