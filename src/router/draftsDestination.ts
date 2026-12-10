import type { Router } from 'vue-router';
import { useAccountsStore } from '@/stores/accounts';
import { useMailboxesStore } from '@/stores/mailboxes';
import { showMailList } from './mailViews';

/*
 * Where drafts and folders lead, which depends on whether an account has server
 * folders. Loaded with the first navigation that asks.
 */

/** Without server folders (POP3) drafts exist only locally, and no mailbox lists them. */
function draftsNeedPage(): boolean {
  const accounts = useAccountsStore();
  const scope = accounts.activeAccount
    ? [accounts.activeAccount]
    : accounts.emailAccounts.filter((account) => accounts.isVisible(account.id));
  // The page lists server drafts too, so one folderless account sends the whole scope there.
  return scope.some((account) => !accounts.capabilitiesFor(account).has_folders);
}

/** Where the current scope's drafts are; the sidebar row and a scope change share the answer. */
export function showDrafts(router: Router, state?: { keepSwitcher: true }) {
  if (draftsNeedPage()) return router.push({ name: 'drafts', state });
  showMailList('all', { kind: 'section', value: 'drafts' });
  return router.push({ name: 'inbox', state });
}

/** Show one account's folder. A folderless account's Drafts folder lists nothing: that is the page. */
export function openFolder(router: Router, accountId: string, path: string) {
  useAccountsStore().setActiveAccount(accountId);
  const drafts = useMailboxesStore().browsableFolders.some((folder) =>
    folder.accountId === accountId && folder.path === path && folder.mailboxType === 'drafts');
  if (drafts && draftsNeedPage()) return router.push({ name: 'drafts' });
  showMailList('all', { kind: 'folder', value: path });
  return router.push({ name: 'inbox' });
}
