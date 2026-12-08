import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it } from 'vitest';
import { useAccountsStore } from '@/stores/accounts';
import { useThreadsStore } from '@/stores/threads';
import { selectMailListView } from './mailViews';

describe('selectMailListView feeds', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    const accounts = useAccountsStore();
    accounts.accounts = [
      { id: 'mail', displayName: 'Mail', email: 'm@example.com', provider: 'imap', kind: 'email', color: 'c' },
      { id: 'feed', displayName: 'Feed', email: 'f', provider: 'rss', kind: 'rss', color: 'c' },
    ];
  });

  it('keeps a feed scope but drops a mail account scope when entered without an account', () => {
    const accounts = useAccountsStore();
    accounts.setActiveAccount('feed');
    selectMailListView('feeds');
    expect(accounts.activeAccountId).toBe('feed');
    accounts.setActiveAccount('mail');
    selectMailListView('feeds');
    expect(accounts.activeAccountId).toBe('');
    expect(useThreadsStore().mailboxFilter).toEqual({ kind: 'section', value: 'feeds' });
  });

  it('sets the scope the caller names, including every feed', () => {
    const accounts = useAccountsStore();
    accounts.setActiveAccount('feed');
    selectMailListView('feeds', { account: '' });
    expect(accounts.activeAccountId).toBe('');
  });
});
