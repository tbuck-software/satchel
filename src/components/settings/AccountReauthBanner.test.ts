// @vitest-environment jsdom

import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useToast } from '@/composables/useToast';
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

describe('AccountReauthBanner while the keychain has to ask', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  const lock = { keyUnavailable: true, keyLost: false, unreadableAccounts: 0 };

  it.each([
    ['prompt', 'Continue', 'Always Allow'],
    ['denied', 'Try again', 'Keychain access was not allowed'],
  ] as const)('explains the %s state and asks only on request', async (keychain, label, text) => {
    const accounts = useAccountsStore();
    accounts.credentialLock = { ...lock, keychain };
    const unlock = vi.spyOn(accounts, 'unlockCredentialKey').mockResolvedValue(undefined);
    const wrapper = mount(AccountReauthBanner);

    expect(wrapper.text()).toContain(text);
    // The sidebar card clamps details; this one has to be read to the end.
    expect(wrapper.get('.banner__detail').classes()).toContain('banner__detail--full');
    // Not offered as a lost key: no reset.
    const buttons = wrapper.findAll('button');
    expect(buttons.map((button) => button.text())).toEqual([label]);
    expect(unlock).not.toHaveBeenCalled();

    await buttons[0]!.trigger('click');
    expect(unlock).toHaveBeenCalledOnce();
  });

  it('keeps the message and shows why when the retry is refused', async () => {
    const accounts = useAccountsStore();
    accounts.credentialLock = { ...lock, keychain: 'denied' };
    vi.spyOn(accounts, 'unlockCredentialKey')
      .mockRejectedValue(new Error(JSON.stringify({ key: 'backend.errors.keychainAccessDenied' })));
    const wrapper = mount(AccountReauthBanner);

    await wrapper.get('button').trigger('click');
    await flushPromises();

    expect(useToast().state.toasts.map((toast) => toast.message).join())
      .toContain('did not let Satchel read its key');
    expect(wrapper.text()).toContain('Try again');
    expect(wrapper.get('button').attributes('disabled')).toBeUndefined();
  });
});
