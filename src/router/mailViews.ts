import type { Router } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useThreadsStore } from '@/stores/threads';
import type { WorkflowFilter } from '@/types/workflow';
import { useListSearchStore } from '@/stores/listSearch';
import type { MailboxFilter } from '@/utils/threadList';

/**
 * The mail lists share one route (`inbox`); which list it shows is thread
 * store state. These are the lists with a name of their own, so the sidebar,
 * the `g` keys, the palette and the redirect routes all land on the same
 * scope instead of each setting the filters its own way.
 */
export type MailListView = 'inbox' | 'feeds' | 'later' | 'aside' | 'done' | 'sent';

/** Views that are a list scope rather than a page; each also has a redirect route. */
export const MAIL_LIST_VIEWS: readonly MailListView[] = ['inbox', 'feeds', 'later', 'aside', 'done', 'sent'];
/** Mailbox sections among them; the rest are workflow states. */
const SECTIONS: ReadonlySet<string> = new Set(['inbox', 'feeds', 'sent']);

/** Point the shared list at a scope. */
export function showMailList(workflow: WorkflowFilter, mailbox: MailboxFilter) {
  const threads = useThreadsStore();
  threads.workflowFilter = workflow;
  threads.setMailboxFilter(mailbox);
}

export function selectMailListView(view: MailListView, options: { account?: string } = {}) {
  if (view === 'feeds') {
    const accounts = useAccountsStore();
    if (options.account !== undefined) {
      // The caller names the scope: '' is every feed.
      accounts.setActiveAccount(options.account);
    } else if (accounts.activeAccount?.kind !== 'rss') {
      // A mail account's scope would leave the list empty: feeds are accounts of their own.
      accounts.setActiveAccount('');
    }
  }
  if (SECTIONS.has(view)) showMailList('all', { kind: 'section', value: view });
  else showMailList(view as WorkflowFilter, { kind: 'all', value: null });
}

/** Open a view by route name: a list scope on the inbox route, any other page as itself. */
export function openView(router: Router, name: string) {
  if ((MAIL_LIST_VIEWS as readonly string[]).includes(name)) {
    selectMailListView(name as MailListView);
    return router.push({ name: 'inbox' });
  }
  return router.push({ name });
}

/**
 * Open an account from the sidebar or the list's account picker: its Inbox,
 * with no search, no filter and no category left over from before. Picking
 * an account means "show me this account"; whoever wants its Trash opens
 * that next. Picking the open account again is the way back to its Inbox.
 */
export function openAccountInbox(router: Router, accountId: string) {
  useAccountsStore().setActiveAccount(accountId);
  useListSearchStore().clear();
  showMailList('all', { kind: 'section', value: 'inbox' });
  if (router.currentRoute.value.name !== 'inbox') void router.push({ name: 'inbox' });
}
