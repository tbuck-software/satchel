import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it } from 'vitest';
import { selectMailListView } from '@/router/mailViews';
import { useAccountsStore } from '@/stores/accounts';
import { useFeedsStore } from '@/stores/feeds';
import { useThreadsStore } from '@/stores/threads';
import type { Account, Thread } from '@/types/mail';

function account(id: string, kind: Account['kind']): Account {
  return { id, displayName: id, email: `${id}@example.com`, provider: kind === 'rss' ? 'rss' : 'imap', kind, color: 'var(--accent)' };
}

function thread(id: string, accountId: string, mailboxNames: string[]): Thread {
  const iso = new Date().toISOString();
  return {
    id, accountId, subject: id, participants: [], snippet: '', lastMessageAt: iso, lastMessageAtMs: Date.parse(iso),
    messageCount: 1, unreadCount: 1, hasAttachments: false, workflowState: 'inbox', priority: 0, isStarred: false,
    hasInvite: false, mailboxNames, tags: [],
  };
}

function feedRow(id: string, deliver: boolean) {
  return {
    id, display_name: id, identity: `https://${id}.test/rss`, kind: 'rss', provider: 'rss', poll_minutes: 30, notify: false,
    deliver_to_inbox: deliver, paused: false, unread_count: 1, item_count: 1,
  } as never;
}

describe('feed lists', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    const accounts = useAccountsStore();
    accounts.accounts = [account('mail', 'email'), account('feed-a', 'rss'), account('feed-b', 'rss')];
    useThreadsStore().threads = [
      thread('mail-1', 'mail', ['INBOX']),
      thread('a-1', 'feed-a', ['Feed']),
      thread('b-1', 'feed-b', ['Feed']),
    ];
  });

  const shown = () => useThreadsStore().visibleThreads.map((entry) => entry.id).sort();

  it('shows every subscription on a fresh visit, before the feed list has loaded', () => {
    // The `/feeds` redirect on a phone: no sidebar has loaded the feeds store.
    useAccountsStore().setActiveAccount('mail');
    selectMailListView('feeds');
    expect(useFeedsStore().items).toEqual([]);
    expect(useAccountsStore().activeAccountId).toBe('');
    expect(shown()).toEqual(['a-1', 'b-1']);
  });

  it('"All feeds" leaves a single feed scope, a feed row narrows to that feed', () => {
    const accounts = useAccountsStore();
    accounts.setActiveAccount('feed-a');
    selectMailListView('feeds', { account: '' });
    expect(accounts.activeAccountId).toBe('');
    expect(shown()).toEqual(['a-1', 'b-1']);
    selectMailListView('feeds', { account: 'feed-b' });
    expect(shown()).toEqual(['b-1']);
  });

  it('puts a feed in the Inbox by its delivery choice, not by its folder name', () => {
    useFeedsStore().items = [feedRow('feed-a', true), feedRow('feed-b', false)];
    selectMailListView('inbox');
    expect(shown()).toEqual(['a-1', 'mail-1']);
  });
});
