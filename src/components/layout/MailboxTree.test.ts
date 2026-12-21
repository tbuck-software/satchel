// @vitest-environment jsdom
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useAccountsStore } from '@/stores/accounts';
import { useMailboxesStore } from '@/stores/mailboxes';
import { useListSearchStore } from '@/stores/listSearch';
import type { Account } from '@/types/mail';
import MailboxTree from './MailboxTree.vue';

const router = vi.hoisted(() => ({ push: vi.fn(), currentRoute: { value: { name: 'inbox' } } }));
vi.mock('vue-router', () => ({ useRouter: () => router, useRoute: () => router.currentRoute.value }));

function account(id: string, provider: Account['provider']): Account {
  return { id, email: `${id}@example.test`, provider, displayName: id, kind: 'email', color: '#000000' } as Account;
}

describe('the Drafts row', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    router.push.mockClear();
    const accounts = useAccountsStore();
    accounts.accounts = [account('imap', 'imap'), account('gmail', 'gmail'), account('graph', 'outlook'), account('pop', 'pop3')];
    accounts.capabilities = {
      email: { has_folders: true, can_compose: true },
      pop3: { has_folders: false, can_compose: true },
    } as unknown as typeof accounts.capabilities;
    useMailboxesStore().mailboxes = accounts.accounts.map(({ id }) => ({
      id: `${id}:drafts`, account_id: id, account_email: `${id}@example.test`,
      name: 'Drafts', mailbox_type: 'drafts', thread_count: 0, unread_count: 0,
    }));
  });

  async function openDrafts(accountId: string) {
    useAccountsStore().activeAccountId = accountId;
    const wrapper = mount(MailboxTree);
    await wrapper.findAll('button').find((button) => button.text() === 'Drafts')!.trigger('click');
    await vi.dynamicImportSettled();
    wrapper.unmount();
    return router.push.mock.lastCall?.[0];
  }

  it('opens the Drafts view for an account without server folders', async () => {
    expect(await openDrafts('pop')).toEqual({ name: 'drafts' });
  });

  it.each(['imap', 'gmail', 'graph'])('keeps the mailbox list for %s', async (id) => {
    expect(await openDrafts(id)).toEqual({ name: 'inbox' });
  });

  // The Drafts page lists server drafts as well; the mailbox view would hide the local ones.
  it('opens the Drafts view across accounts when one has no server folders', async () => {
    expect(await openDrafts('')).toEqual({ name: 'drafts' });
  });

  it('keeps the mailbox list across accounts that all have server folders', async () => {
    useAccountsStore().accounts = [account('imap', 'imap'), account('gmail', 'gmail')];
    expect(await openDrafts('')).toEqual({ name: 'inbox' });
  });

  it('opens the Drafts view across accounts when none has server folders', async () => {
    useAccountsStore().accounts = [account('pop', 'pop3')];
    expect(await openDrafts('')).toEqual({ name: 'drafts' });
  });
});

describe('picking a list in the sidebar', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    router.push.mockClear();
    useAccountsStore().accounts = [account('imap', 'imap')];
    useMailboxesStore().mailboxes = ['drafts', 'trash'].map((type) => ({
      id: `imap:${type}`, account_id: 'imap', account_email: 'imap@example.test',
      name: type, mailbox_type: type, thread_count: 0, unread_count: 0,
    }));
  });

  it.each(['Inbox', 'Later', 'Drafts', 'Trash'])('ends a running search: %s', async (label) => {
    const search = useListSearchStore();
    search.open('invoice', 'all');
    const wrapper = mount(MailboxTree);
    const row = wrapper.findAll('button').find((button) => button.text().startsWith(label));
    expect(row, label).toBeDefined();
    await row!.trigger('click');
    await vi.dynamicImportSettled();
    expect(search.active).toBe(false);
    expect(search.scope).toBe('mailbox');
    wrapper.unmount();
  });
});
