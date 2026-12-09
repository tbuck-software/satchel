// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h } from 'vue';

const replies = vi.hoisted(() => new Map<string, (run: () => Promise<unknown>) => Promise<unknown>>());
vi.mock('@/services/backend/transport', async () => {
  const mock = await import('@/services/backend/mock');
  return {
    ...mock,
    sendCommand: (command: string, payload?: Record<string, unknown>) => {
      const run = () => mock.sendCommand(command, payload);
      return replies.get(command)?.(run) ?? run();
    },
  };
});

import { sendCommand } from '@/services/backend/mock';
import { useAccountsStore } from '@/stores/accounts';
import { missingOffers } from '@/utils/permissionOffers';
import { usePermissionGrant } from './usePermissionGrant';

const CALENDAR = 'https://www.googleapis.com/auth/calendar.readonly';

async function setUp() {
  const { id } = await sendCommand<{ id: string }>('add_account', {
    input: { display_name: 'A', label: null, email: 'grant@gmail.test', provider: 'gmail', config: {} },
  });
  const accounts = useAccountsStore();
  await accounts.load();
  let grant!: ReturnType<typeof usePermissionGrant>['grant'];
  mount(defineComponent({ setup: () => { ({ grant } = usePermissionGrant()); return () => h('div'); } }));
  const account = () => accounts.accounts.find((entry) => entry.id === id)!;
  const offers = missingOffers('gmail', account().oauthScopes).filter((offer) => offer.id !== 'contacts');
  return { id, grant, account, offers };
}

const ids = (offers: { id: string }[]) => offers.map((offer) => offer.id);

beforeEach(() => {
  setActivePinia(createPinia());
  replies.clear();
  window.history.replaceState({}, '', '/?mockDeclinePermission=rules');
});
afterEach(() => window.history.replaceState({}, '', '/'));

describe('the outcome of a consent', () => {
  it('is known while the account reload is still running', async () => {
    const { id, grant, account, offers } = await setUp();
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    replies.set('list_accounts', async (run) => { await held; return run(); });

    const result = grant(id, offers);
    await vi.waitFor(() => expect(account().oauthScopes).toContain(CALENDAR), { timeout: 4000 });
    release();
    expect(ids(await result)).toEqual(['rules']);
  });

  it('does not come from a stale account list', async () => {
    const { id, grant, offers } = await setUp();
    const stale = await sendCommand('list_accounts');
    replies.set('list_accounts', async () => stale);

    expect(ids(await grant(id, offers))).toEqual(['rules']);
  });

  it('survives a failing account reload', async () => {
    const { id, grant, account, offers } = await setUp();
    replies.set('list_accounts', async () => { throw new Error('backend.errors.databaseUnavailable'); });

    expect(ids(await grant(id, offers))).toEqual(['rules']);
    expect(account().oauthScopes).toContain(CALENDAR);
    expect(account().dismissedPermissions).toEqual(['rules']);
  });
});
