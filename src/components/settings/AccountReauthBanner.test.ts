// @vitest-environment jsdom

import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useAccountsStore } from '@/stores/accounts';
import { useUiStore } from '@/stores/ui';
import type { Account } from '@/types/mail';
import AccountReauthBanner from './AccountReauthBanner.vue';

const RESET = 'backend.errors.credentialsReset';

function account(id: string, provider: string, kind: Account['kind'] = 'email'): Account {
  return {
    id,
    email: `${id}@example.test`,
    provider,
    kind,
    displayName: id,
    color: '#000000',
    lastOauthError: RESET,
  } as Account;
}

describe('AccountReauthBanner after a credentials reset', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('offers each account the recovery that can work', async () => {
    const accounts = useAccountsStore();
    accounts.accounts = [
      account('oauth', 'gmail'),
      account('password', 'imap'),
      account('feed', 'rss', 'rss'),
      account('hook', 'webhook', 'webhook'),
    ];
    const reauth = vi.spyOn(accounts, 'startReauth').mockResolvedValue(undefined);
    const ui = useUiStore();
    const openSetup = vi.spyOn(ui, 'openAccountSetup');
    const wrapper = mount(AccountReauthBanner);

    const banners = wrapper.findAll('.banner');
    expect(banners).toHaveLength(4);
    expect(banners.map((banner) => banner.findAll('button').length)).toEqual([1, 1, 0, 0]);

    await banners[0]!.get('button').trigger('click');
    expect(reauth).toHaveBeenCalledWith('oauth');

    await banners[1]!.get('button').trigger('click');
    expect(openSetup).toHaveBeenCalledOnce();
    expect(reauth).toHaveBeenCalledTimes(1);
  });
});
